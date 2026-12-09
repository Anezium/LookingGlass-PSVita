//! `load_read_window_kib`: the bounded sequential read window against synthetic packs.
use super::pk3::{self, faults};
use super::reopen_tests::{corpus, failures, noise, read_exact, reopens, write_pack, Corpus, DEFLATED, FILM, OTHER, SHARED, STORED};
use super::*;
use std::{fs::File, io::{Seek, SeekFrom, Write}, sync::{atomic::Ordering::SeqCst, Mutex, MutexGuard}};

const KIB_256: usize = 256 * 1024;

/// One process-wide window slot: tests that fill windows take turns.
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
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
    let _serial = serial();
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
    let _serial = serial();
    // The optional 1 KiB read-ahead (`load_pk3_buffer`) takes the short reads the window
    // declines; with the window on it stays inside the member too.
    for buffered in [false, true] {
    let corpus = corpus(&format!("window-extent-{buffered}"));
    let records = [(corpus.pak0.clone(), extents(&corpus.pak0)), (corpus.pak1.clone(), extents(&corpus.pak1))];
    let plans = [faults::install(&corpus.pak0), faults::install(&corpus.pak1)];
    let mut assets = Assets::open_windowed(&corpus.dir, true, buffered, KIB_256, None).unwrap();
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
}

// Outside a load the reader takes the original path and holds no buffer; inside one the buffer
// exists, and it is freed when the last phase or loading screen closes.
#[test]
fn the_window_exists_only_while_a_load_is_open() {
    let _serial = serial();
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
    let _serial = serial();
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

/// zip on a plain file, logging every read it makes: the oracle for the zero-window reader.
struct Recording { file: File, pos: u64, log: std::sync::Arc<Mutex<Vec<(u64, usize)>>> }
impl std::io::Read for Recording {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let count = self.file.read(bytes)?;
        self.log.lock().unwrap().push((self.pos, count));
        self.pos += count as u64;
        Ok(count)
    }
}
impl Seek for Recording {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        self.pos = self.file.seek(from)?;
        Ok(self.pos)
    }
}

// With the window off, every descriptor read is one zip asked for, at the same offset and size:
// the reads zip makes through a plain file, minus those the cached tail and directory answer.
// The oracle shares no code with the reader, so a regression common to every mounted path shows.
#[test]
fn a_zero_window_reads_what_zip_asks_for() {
    let corpus = corpus("window-zero-oracle");
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_windowed(&corpus.dir, true, false, 0, None).unwrap();
    let _phase = crate::startup::Phase::new("read_window_zero_test");
    let len = std::fs::metadata(&corpus.pak0).unwrap().len();
    let tail_start = len.saturating_sub(22 + u16::MAX as u64);
    let log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let mut oracle = zip::ZipArchive::new(Recording { file: File::open(&corpus.pak0).unwrap(), pos: 0, log: log.clone() }).unwrap();
    let directory = (0..oracle.len()).map(|i| oracle.by_index_raw(i).unwrap().central_header_start()).min().unwrap();
    for name in [STORED, DEFLATED, OTHER, STORED] {
        plan.reads_at.lock().unwrap().clear();
        log.lock().unwrap().clear();
        read_exact(&mut assets, &corpus, name);
        let actual = plan.reads_at.lock().unwrap().clone();
        let expected = {
            let mut entry = oracle.by_name(name).unwrap();
            let mut data = Vec::with_capacity(entry.size() as usize);
            std::io::Read::read_to_end(&mut std::io::Read::take(&mut entry, MAX_ENTRY + 1), &mut data).unwrap();
            assert!(data == corpus.files[name]);
            drop(entry);
            let log = std::mem::take(&mut *log.lock().unwrap());
            log.into_iter().filter(|&(at, _)| at < tail_start && at < directory).collect::<Vec<_>>()
        };
        assert!(!expected.is_empty(), "{name}");
        assert_eq!(actual, expected, "{name}: zero-window descriptor reads");
    }
}

/// A single stored member just over one 256 KiB fill, then padding: a whole read takes one
/// fill and one direct read for the last bytes.
fn damage_fixture(tag: &str) -> (Corpus, u64) {
    let dir = std::env::temp_dir().join(format!("lg-pk3-window-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let big = noise(262_272, 7);
    let pak0 = dir.join("pak0.pk3");
    write_pack(&pak0, &[("big.bin", &big, false), ("pad0.bin", &noise(100_000, 8), false)]);
    let data_start = zip::ZipArchive::new(File::open(&pak0).unwrap()).unwrap().by_name("big.bin").unwrap().data_start();
    let corpus = Corpus { pak1: dir.join("unused.pk3"), dir, pak0, files: BTreeMap::from([("big.bin", big)]) };
    (corpus, data_start)
}
/// Flip one payload byte in place: same length, tail and central directory (whose CRC no
/// longer matches the payload).
fn damage(pack: &Path, at: u64) {
    let mut file = std::fs::OpenOptions::new().read(true).write(true).open(pack).unwrap();
    let mut byte = [0];
    file.seek(SeekFrom::Start(at)).unwrap();
    std::io::Read::read_exact(&mut file, &mut byte).unwrap();
    file.seek(SeekFrom::Start(at)).unwrap();
    file.write_all(&[byte[0] ^ 0xff]).unwrap();
}
fn checksum_error(result: Result<Vec<u8>>) -> String {
    let error = format!("{:#}", result.expect_err("the damaged member must fail its CRC"));
    assert!(error.contains("checksum"), "{error}");
    error
}

// After a reopen nothing read through the old descriptor is served again. The member was read
// once through the window; on disk one payload byte then changes, keeping the length, tail and
// directory, and a suspend makes the descriptor stale. The next reads must fail the CRC as the
// original path does, not return the bytes the window cached before the suspend.
#[test]
fn a_reopen_drops_window_bytes_read_through_the_old_descriptor() {
    let _serial = serial();
    let (corpus, data_start) = damage_fixture("stale");
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
    let _phase = crate::startup::Phase::new("read_window_stale_test");
    read_exact(&mut assets, &corpus, "big.bin");
    damage(&corpus.pak0, data_start + 512);
    plan.suspend();
    checksum_error(assets.read("big.bin"));
    checksum_error(assets.read("big.bin"));
    assert!(reopens(&plan).iter().all(|r| r.2), "{:?}", reopens(&plan));
    assert!(!reopens(&plan).is_empty());
    // The original path gives the same verdict.
    let mut plain = Assets::open_windowed(&corpus.dir, true, false, 0, None).unwrap();
    checksum_error(plain.read("big.bin"));
}

// The common case, an unchanged pack: the member read that had taken window bytes before the
// suspend starts again on the new descriptor and returns the exact bytes.
#[test]
fn a_member_read_through_the_window_restarts_after_a_reopen() {
    let _serial = serial();
    let (corpus, _) = damage_fixture("restart");
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
    let _phase = crate::startup::Phase::new("read_window_restart_test");
    read_exact(&mut assets, &corpus, "big.bin");
    plan.suspend();
    plan.reads_at.lock().unwrap().clear();
    read_exact(&mut assets, &corpus, "big.bin");
    let header = extents(&corpus.pak0)["big.bin"].0;
    let reads = plan.reads_at.lock().unwrap().clone();
    // After the reopen's own tail and directory checks, the member is read again from its header.
    assert!(reads.iter().any(|r| r.0 == header), "the restart reads the member from its header: {reads:?}");
    assert_eq!(reopens(&plan).len(), 1, "{:?}", reopens(&plan));
}

// A fill that spans a reopen keeps nothing from before it. Descriptor reads return at most
// 64 KiB, the suspend lands after the fill's first read and changes a byte that read returned.
// The published window must come from the new descriptor, so the CRC sees the change.
#[test]
fn a_fill_that_spans_a_reopen_starts_again() {
    let _serial = serial();
    for damaged in [false, true] {
        let (corpus, data_start) = damage_fixture(&format!("span-{damaged}"));
        let plan = faults::install(&corpus.pak0);
        let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
        let _phase = crate::startup::Phase::new("read_window_span_test");
        plan.max_read.store(64 * 1024, SeqCst);
        plan.suspend_after_reads.store(1, SeqCst);
        if damaged {
            let pack = corpus.pak0.clone();
            *plan.on_suspend.lock().unwrap() = Some(Box::new(move || damage(&pack, data_start + 512)));
        }
        plan.reads_at.lock().unwrap().clear();
        let result = assets.read("big.bin");
        let header = extents(&corpus.pak0)["big.bin"].0;
        let starts = plan.reads_at.lock().unwrap().iter().filter(|r| r.0 == header).count();
        assert_eq!(starts, 2, "the fill reads the member start again after the reopen");
        assert_eq!(reopens(&plan).len(), 1, "{:?}", reopens(&plan));
        if damaged { checksum_error(result); } else { assert!(result.unwrap() == corpus.files["big.bin"]); }
    }
}

// One window in the process: while one thread's load holds it, another loading thread reads
// directly and allocates nothing; once the first load ends the other can take it.
#[test]
fn only_one_thread_holds_a_window() {
    let _serial = serial();
    let corpus = std::sync::Arc::new(corpus("window-slot"));
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
    let phase = crate::startup::Phase::new("read_window_slot_test");
    read_exact(&mut assets, &corpus, DEFLATED);
    assert_eq!(pk3::read_window_bytes(), KIB_256);
    let other = |corpus: std::sync::Arc<Corpus>| std::thread::spawn(move || {
        let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
        let _phase = crate::startup::Phase::new("read_window_slot_other");
        let before = pk3::read_stats::totals().0;
        read_exact(&mut assets, &corpus, DEFLATED);
        (pk3::read_stats::totals().0 - before, pk3::read_window_bytes())
    }).join().unwrap();
    let (direct_reads, held) = other(corpus.clone());
    assert_eq!(held, 0, "the second thread holds no window while the first load runs");
    drop(phase);
    assert_eq!(pk3::read_window_bytes(), 0);
    let (windowed_reads, held) = other(corpus.clone());
    assert_eq!(held, KIB_256, "after the first load ends the slot is free");
    assert!(windowed_reads < direct_reads, "{windowed_reads} vs {direct_reads}");
    drop(plan);
}

// The last member's fill stops at the central directory. The pack ends with an incompressible
// member that starts before the reader's cached tail, so its local header and first payload
// bytes come from the descriptor through the window: the fill is nonempty and ends exactly at
// the directory.
#[test]
fn the_last_member_fill_stops_at_the_central_directory() {
    let _serial = serial();
    let dir = std::env::temp_dir().join(format!("lg-pk3-window-tail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b, c) = (noise(150_000, 11), noise(40_000, 12), noise(120_000, 13));
    let pak0 = dir.join("pak0.pk3");
    write_pack(&pak0, &[("a.bin", &a, false), ("b.bin", &b, true), ("c.bin", &c, true)]);
    let corpus = Corpus { pak1: dir.join("unused.pk3"), dir, pak0, files: BTreeMap::from([("a.bin", a), ("b.bin", b), ("c.bin", c)]) };
    let records = extents(&corpus.pak0);
    let (last_start, directory) = records["c.bin"];
    let tail_start = std::fs::metadata(&corpus.pak0).unwrap().len() - (22 + u16::MAX as u64);
    assert!(last_start < tail_start && directory > tail_start,
        "c.bin {last_start}..{directory} must start before the cached tail at {tail_start} and end inside it");
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
    let _phase = crate::startup::Phase::new("read_window_tail_test");
    for name in ["c.bin", "a.bin", "b.bin", "c.bin"] {
        plan.reads_at.lock().unwrap().clear();
        read_exact(&mut assets, &corpus, name);
        let (start, end) = records[name];
        let reads = plan.reads_at.lock().unwrap().clone();
        assert!(!reads.is_empty(), "{name} took no descriptor read");
        for &(at, count) in &reads {
            assert!(at >= start && at + count as u64 <= end, "{name}: {at}+{count} outside {start}..{end}");
        }
        if name == "c.bin" {
            assert_eq!(reads[0], (last_start, (directory - last_start) as usize),
                "one fill from the local header to the central directory: {reads:?}");
        }
    }
}

// The stream openers after a load: a member read through the window, the load ends, a suspend,
// then a stream opens on the same unchanged member. Its first header read reopens the pack and
// carries on; nothing from the finished read may ask for a restart. Both stream kinds, called
// without the restart retry.
#[test]
fn streams_open_after_a_suspend_on_an_unchanged_pack() {
    let _serial = serial();
    for member_stream in [false, true] {
        let (corpus, _) = damage_fixture(&format!("stream-open-{member_stream}"));
        let plan = faults::install(&corpus.pak0);
        let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
        let phase = crate::startup::Phase::new("read_window_stream_test");
        read_exact(&mut assets, &corpus, "big.bin");
        drop(phase);
        plan.suspend();
        let mut bytes = Vec::new();
        if member_stream {
            let mut stream = assets.open_member_stream_once("big.bin")
                .unwrap_or_else(|e| panic!("member stream after the suspend: {e:#}"));
            stream.read_to_end(&mut bytes).unwrap();
        } else {
            let mut stream = assets.open_stream_once("big.bin")
                .unwrap_or_else(|e| panic!("entry stream after the suspend: {e:#}"));
            stream.read_to_end(&mut bytes).unwrap();
        }
        assert!(bytes == corpus.files["big.bin"], "member_stream={member_stream}");
        assert_eq!(reopens(&plan).len(), 1, "{:?}", reopens(&plan));
        assert!(reopens(&plan)[0].2, "{:?}", reopens(&plan));
    }
}

// A reader denied the process-wide window reads directly; a reopen in the middle of a member it
// has started delivering must restart that member as the windowed path does. Another thread
// holds the window. Descriptor reads return at most 4 KiB; the pack changes right after the
// first payload read and the next read reopens it. The member then fails its CRC as a fresh
// read does, with the 1 KiB read-ahead off and on.
#[test]
fn a_reader_without_the_window_restarts_a_member_after_a_reopen() {
    let _serial = serial();
    let holder_corpus = corpus("window-holder");
    let mut holder = Assets::open_windowed(&holder_corpus.dir, true, false, KIB_256, None).unwrap();
    let _holding = crate::startup::Phase::new("read_window_holder");
    read_exact(&mut holder, &holder_corpus, DEFLATED);
    assert_eq!(pk3::read_window_bytes(), KIB_256, "this thread holds the window");
    for buffered in [false, true] {
        let (corpus, data_start) = damage_fixture(&format!("direct-{buffered}"));
        let corpus = std::sync::Arc::new(corpus);
        let plan = faults::install(&corpus.pak0);
        plan.max_read.store(4096, SeqCst);
        let run = |damage_after: Option<usize>| {
            let corpus = corpus.clone();
            let plan = plan.clone();
            std::thread::spawn(move || {
                let mut assets = Assets::open_windowed(&corpus.dir, true, buffered, KIB_256, None).unwrap();
                let _phase = crate::startup::Phase::new("read_window_direct_test");
                plan.reads_at.lock().unwrap().clear();
                if let Some(reads) = damage_after {
                    let pack = corpus.pak0.clone();
                    *plan.on_suspend.lock().unwrap() = Some(Box::new(move || damage(&pack, data_start + 1)));
                    plan.suspend_after_reads.store(reads, SeqCst);
                }
                let result = assets.read("big.bin");
                assert_eq!(pk3::read_window_bytes(), 0, "this thread was denied the window");
                (result, plan.reads_at.lock().unwrap().clone())
            }).join().unwrap()
        };
        // A clean pass gives the read sequence; the suspend lands after its first payload read.
        let (clean, reads) = run(None);
        assert!(clean.unwrap() == corpus.files["big.bin"]);
        let first_payload = reads.iter().position(|&(at, _)| at >= data_start).expect("a payload read");
        let (result, _) = run(Some(first_payload + 1));
        let error = checksum_error(result);
        assert_eq!(reopens(&plan).len(), 1, "buffered={buffered}: {:?} {error}", reopens(&plan));
        let mut fresh = Assets::open_windowed(&corpus.dir, true, buffered, 0, None).unwrap();
        checksum_error(fresh.read("big.bin"));
    }
}

// A pack whose directory the reader does not cache still marks its member operations. One
// trailing byte after the footer: zip mounts the pack, the exact-footer check declines it, so
// no member has a known end and the window never fills. Descriptor reads return at most 4 KiB;
// right after the first payload read the second payload byte changes on disk, the mounted
// modification time is put back, and the next read reopens the pack. The read must restart the
// member and fail its CRC as a fresh read does, not finish with the bytes read before the reopen.
#[test]
fn a_pack_without_a_cached_directory_restarts_a_member_after_a_reopen() {
    let _serial = serial();
    let (corpus, data_start) = damage_fixture("uncached-directory");
    std::fs::OpenOptions::new().append(true).open(&corpus.pak0).unwrap().write_all(&[0]).unwrap();
    let mounted_at = std::fs::metadata(&corpus.pak0).unwrap().modified().unwrap();
    let corpus = std::sync::Arc::new(corpus);
    let plan = faults::install(&corpus.pak0);
    plan.max_read.store(4096, SeqCst);
    let run = |damage_after: Option<usize>| {
        let corpus = corpus.clone();
        let plan = plan.clone();
        std::thread::spawn(move || {
            let mut assets = Assets::open_windowed(&corpus.dir, true, false, KIB_256, None).unwrap();
            let _phase = crate::startup::Phase::new("read_window_uncached_test");
            plan.reads_at.lock().unwrap().clear();
            if let Some(reads) = damage_after {
                let pack = corpus.pak0.clone();
                *plan.on_suspend.lock().unwrap() = Some(Box::new(move || {
                    damage(&pack, data_start + 1);
                    File::options().write(true).open(&pack).unwrap().set_modified(mounted_at).unwrap();
                }));
                plan.suspend_after_reads.store(reads, SeqCst);
            }
            let result = assets.read("big.bin");
            assert_eq!(pk3::read_window_bytes(), 0, "a pack without a cached directory never fills the window");
            (result, plan.reads_at.lock().unwrap().clone())
        }).join().unwrap()
    };
    let (clean, reads) = run(None);
    assert!(clean.unwrap() == corpus.files["big.bin"]);
    assert!(reopens(&plan).is_empty());
    let first_payload = reads.iter().position(|&(at, _)| at >= data_start).expect("a payload read");
    let (result, _) = run(Some(first_payload + 1));
    let error = checksum_error(result);
    assert_eq!(std::fs::metadata(&corpus.pak0).unwrap().modified().unwrap(), mounted_at);
    let reopened = reopens(&plan);
    assert_eq!(reopened.len(), 1, "{reopened:?} {error}");
    assert!(reopened[0].1 > data_start && reopened[0].2, "a restart inside the payload: {reopened:?}");
    let mut fresh = Assets::open_windowed(&corpus.dir, true, false, 0, None).unwrap();
    checksum_error(fresh.read("big.bin"));
}

// Every resolved entry of the real packs, read with the window off and at 256 KiB inside one
// load: identical bytes, and the read counts for the record.
#[test]
#[ignore = "requires user-supplied PK3s; set LG_PK3_TEST_DATA"]
fn real_packs_read_identically_through_the_window() -> anyhow::Result<()> {
    let _serial = serial();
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
