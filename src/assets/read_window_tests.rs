//! `load_read_window_kib`: the bounded sequential read window against synthetic packs.
use super::pk3::{self, faults};
use super::reopen_tests::{corpus, failures, read_exact, reopens, Corpus, DEFLATED, FILM, OTHER, SHARED, STORED};
use super::*;
use std::{fs::File, sync::atomic::Ordering::SeqCst};

const KIB_256: usize = 256 * 1024;
const ORDER: [&str; 9] = [STORED, DEFLATED, OTHER, SHARED, FILM, STORED, DEFLATED, OTHER, FILM];

/// Each member's local record in `pack`: [local header, next local header or central directory).
fn extents(pack: &Path) -> BTreeMap<String, (u64, u64)> {
    let mut zip = zip::ZipArchive::new(File::open(pack).unwrap()).unwrap();
    let mut starts = Vec::new();
    let mut directory = u64::MAX;
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).unwrap();
        starts.push((entry.header_start(), entry.name().to_owned()));
        directory = directory.min(entry.central_header_start());
    }
    starts.sort();
    starts.iter().enumerate().map(|(i, (start, name))| {
        let end = starts.get(i + 1).map_or(directory, |next| next.0);
        (name.clone(), (*start, end))
    }).collect()
}

/// Mount the corpus with `window` bytes, read `ORDER` inside a load phase and return the
/// descriptor reads of both packs after the mount.
fn read_all(corpus: &Corpus, window: usize) -> usize {
    let plans = [faults::install(&corpus.pak0), faults::install(&corpus.pak1)];
    let mut assets = Assets::open_windowed(&corpus.dir, true, false, window, None).unwrap();
    let mounted = plans.iter().map(|p| p.reads.load(SeqCst)).sum::<usize>();
    let phase = crate::startup::Phase::new("read_window_test");
    for name in ORDER { read_exact(&mut assets, corpus, name); }
    // A second pass in reverse order crosses between packs and members.
    for name in ORDER.iter().rev() { read_exact(&mut assets, corpus, name); }
    drop(phase);
    plans.iter().for_each(|p| assert!(reopens(p).is_empty() && failures(p).is_empty()));
    plans.iter().map(|p| p.reads.load(SeqCst)).sum::<usize>() - mounted
}

// The window may change how many reads fetch an entry, never the bytes or CRC zip returns.
#[test]
fn windowed_reads_return_the_same_bytes_from_fewer_file_reads() {
    let mut counts = Vec::new();
    for window in [0, 64, 4096, 33 * 1024, KIB_256, 1024 * 1024] {
        let corpus = corpus(&format!("window-bytes-{window}"));
        counts.push((window, read_all(&corpus, window)));
    }
    println!("Mounted PK3 descriptor reads per window size: {counts:?}");
    let off = counts[0].1;
    for &(window, reads) in &counts[1..] {
        assert!(reads < off, "a {window} B window must save reads: {counts:?}");
    }
    let at_256 = counts[4].1;
    assert!(at_256 * 3 < off, "256 KiB must cut reads by more than two thirds: {counts:?}");
}

// Every descriptor read made while one entry is read lies inside that entry's local record:
// read-ahead never fetches a neighbour's bytes, even when the window is larger than the member.
#[test]
fn window_fills_stay_inside_the_member_being_read() {
    let corpus = corpus("window-extent");
    let records = [(corpus.pak0.clone(), extents(&corpus.pak0)), (corpus.pak1.clone(), extents(&corpus.pak1))];
    let plans = [faults::install(&corpus.pak0), faults::install(&corpus.pak1)];
    let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
    let _phase = crate::startup::Phase::new("read_window_extent_test");
    for name in ORDER {
        plans.iter().for_each(|p| p.reads_at.lock().unwrap().clear());
        read_exact(&mut assets, &corpus, name);
        let pack = if [FILM, SHARED].contains(&name) { 1 } else { 0 };
        let (start, end) = records[pack].1[name];
        let reads = plans[pack].reads_at.lock().unwrap().clone();
        assert!(plans[1 - pack].reads_at.lock().unwrap().is_empty(), "{name} read the other pack");
        for (at, count) in reads {
            assert!(at >= start && at + count as u64 <= end,
                "{name}: read {at}+{count} leaves its record {start}..{end} in {}", records[pack].0.display());
        }
    }
}

// Outside a load the reader takes the original path and holds no buffer; inside one the buffer
// exists, and it is freed when the last phase or loading screen closes.
#[test]
fn the_window_exists_only_while_a_load_is_open() {
    let corpus = corpus("window-scope");
    let plan = faults::install(&corpus.pak0);
    let mut plain = Assets::open_windowed(&corpus.dir, true, false, 0, None).unwrap();
    let mut windowed = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
    pk3::release_read_window();
    let count = |plan: &faults::Plan, assets: &mut Assets| {
        let before = plan.reads.load(SeqCst);
        read_exact(assets, &corpus, DEFLATED);
        plan.reads.load(SeqCst) - before
    };
    let off = count(&plan, &mut plain);
    assert_eq!(count(&plan, &mut windowed), off, "no load open: the original reads");
    assert_eq!(pk3::read_window_bytes(), 0);

    let phase = crate::startup::Phase::new("read_window_scope_test");
    let nested = crate::startup::Phase::new("read_window_scope_nested");
    assert!(count(&plan, &mut windowed) < off);
    assert_eq!(pk3::read_window_bytes(), KIB_256);
    drop(nested);
    assert_eq!(pk3::read_window_bytes(), KIB_256, "an inner phase keeps the window");
    drop(phase);
    assert_eq!(pk3::read_window_bytes(), 0, "the last phase frees it");

    // A loading screen holds the load open between its phases.
    let screen = crate::loading_screen::begin_for_test("read_window_test").expect("screen");
    let phase = crate::startup::Phase::new("read_window_screen_phase");
    assert!(count(&plan, &mut windowed) < off);
    drop(phase);
    assert_eq!(pk3::read_window_bytes(), KIB_256, "the screen keeps the window between phases");
    assert!(count(&plan, &mut windowed) < off, "reads between phases still use it");
    drop(screen);
    assert_eq!(pk3::read_window_bytes(), 0, "the end of the screen frees it");
    assert_eq!(count(&plan, &mut windowed), off);
    assert_eq!(pk3::read_window_bytes(), 0);
}

// A suspend between window fills: the next fill gets ENODEV, reopens the same pack once and
// continues at the same offset.
#[test]
fn a_window_fill_recovers_from_a_stale_descriptor() {
    for after in [1, 2] {
        let corpus = corpus(&format!("window-resume-{after}"));
        let plan = faults::install(&corpus.pak0);
        let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
        let _phase = crate::startup::Phase::new("read_window_resume_test");
        plan.suspend_after_reads.store(after, SeqCst);
        read_exact(&mut assets, &corpus, DEFLATED);
        read_exact(&mut assets, &corpus, STORED);
        read_exact(&mut assets, &corpus, OTHER);
        let recovered = reopens(&plan);
        assert_eq!(recovered.len(), 1, "after {after}: {recovered:?}");
        assert!(recovered[0].2, "after {after}: {recovered:?}");
    }
}

// With the window off, a mount makes exactly the descriptor calls it made before the key.
#[test]
fn a_zero_window_keeps_the_original_descriptor_calls() {
    let mut counts = Vec::new();
    for windowed in [false, true] {
        let corpus = corpus(&format!("window-zero-{windowed}"));
        let plans = [faults::install(&corpus.pak0), faults::install(&corpus.pak1)];
        let mut assets = if windowed {
            Assets::open_windowed(&corpus.dir, true, false, 0, None).unwrap()
        } else {
            Assets::open_with(&corpus.dir, true).unwrap()
        };
        let _phase = crate::startup::Phase::new("read_window_zero_test");
        for name in ORDER { read_exact(&mut assets, &corpus, name); }
        counts.push(plans.iter().map(|p| (p.opens.load(SeqCst), p.seeks.load(SeqCst), p.reads.load(SeqCst)))
            .collect::<Vec<_>>());
    }
    assert_eq!(counts[0], counts[1]);
}

// Every resolved entry of the real packs, read with the window off and at 256 KiB inside one
// load: identical bytes, and the read counts for the record.
#[test]
#[ignore = "requires user-supplied PK3s; set LG_PK3_TEST_DATA"]
fn real_packs_read_identically_through_the_window() -> anyhow::Result<()> {
    use sha2::{Digest, Sha256};
    let base = PathBuf::from(std::env::var("LG_PK3_TEST_DATA")?);
    let mut plain = Assets::open_windowed(&base, false, false, 0, None)?;
    let mut windowed = Assets::open_windowed(&base, false, false, KIB_256, None)?;
    let names = plain.names().map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(names, windowed.names().map(str::to_owned).collect::<Vec<_>>());
    let _phase = crate::startup::Phase::new("read_window_real_test");
    let (mut off, mut on) = ((0, 0), (0, 0));
    let (mut hash_off, mut hash_on, mut bytes) = (Sha256::new(), Sha256::new(), 0usize);
    for name in &names {
        let before = pk3::read_stats::totals();
        let a = plain.read(name)?;
        let middle = pk3::read_stats::totals();
        let b = windowed.read(name)?;
        let after = pk3::read_stats::totals();
        assert!(a == b, "{name} differs through the window");
        off = (off.0 + middle.0 - before.0, off.1 + middle.1 - before.1);
        on = (on.0 + after.0 - middle.0, on.1 + after.1 - middle.1);
        for hash in [&mut hash_off, &mut hash_on] { hash.update((name.len() as u64).to_le_bytes()); hash.update(name.as_bytes()); }
        hash_off.update(&a);
        hash_on.update(&b);
        bytes += a.len();
    }
    let (hash_off, hash_on) = (format!("{:x}", hash_off.finalize()), format!("{:x}", hash_on.finalize()));
    println!("REAL_PK3_WINDOW entries={} expanded_bytes={bytes} off_reads={} off_file_bytes={} on_reads={} on_file_bytes={} sha256_off={hash_off} sha256_on={hash_on}",
        names.len(), off.0, off.1, on.0, on.1);
    assert_eq!(hash_off, hash_on);
    assert!(on.0 < off.0);
    Ok(())
}
