//! `pk3_reopen_on_enodev`: simulated PS-button suspends against synthetic packs.
use super::pk3::{self, faults::{self, Op, Plan}};
use super::*;
use std::{fs::File, io::Write, sync::atomic::Ordering::SeqCst};

pub(super) const STORED: &str = "maps/stored.bsp";
pub(super) const DEFLATED: &str = "sound/deflated.wav";
pub(super) const OTHER: &str = "other.txt";
pub(super) const SHARED: &str = "shared.txt";
pub(super) const FILM: &str = "video/film.roq";

pub(super) fn noise(len: usize, mut seed: u32) -> Vec<u8> {
    (0..len).map(|_| { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 24) as u8 }).collect()
}
/// Deflates well but still spans many 32 KiB inflate refills.
pub(super) fn words(len: usize, seed: u32) -> Vec<u8> {
    let noise = noise(len / 16 + 1, seed);
    let mut out = Vec::with_capacity(len);
    let mut i = 0;
    while out.len() < len {
        out.extend_from_slice(b"alice ");
        out.extend_from_slice(format!("{:02x} ", noise[i % noise.len()]).as_bytes());
        i += 1;
    }
    out.truncate(len);
    out
}

pub(super) struct Corpus { pub dir: PathBuf, pub pak0: PathBuf, pub pak1: PathBuf, pub files: BTreeMap<&'static str, Vec<u8>> }
impl Drop for Corpus {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.dir); }
}
pub(super) fn write_pack(path: &Path, entries: &[(&str, &[u8], bool)]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for &(name, bytes, deflate) in entries {
        let method = if deflate { zip::CompressionMethod::Deflated } else { zip::CompressionMethod::Stored };
        writer.start_file(name, zip::write::FileOptions::default().compression_method(method)).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}
/// Two packs; pak1 overrides `shared.txt`. Trailing padding keeps every tested local header
/// and payload outside the reader's cached 64 KiB tail.
pub(super) fn corpus(tag: &str) -> Corpus {
    let dir = std::env::temp_dir().join(format!("lg-pk3-reopen-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let files = BTreeMap::from([
        (STORED, noise(300_000, 1)), (DEFLATED, words(400_000, 2)), (OTHER, noise(20_000, 3)),
        (SHARED, b"pak1 wins".to_vec()), (FILM, words(250_000, 4)),
    ]);
    let pad = noise(100_000, 5);
    let (pak0, pak1) = (dir.join("pak0.pk3"), dir.join("pak1.pk3"));
    write_pack(&pak0, &[(STORED, &files[STORED], false), (DEFLATED, &files[DEFLATED], true),
        (OTHER, &files[OTHER], false), (SHARED, b"pak0 loses", false), ("pad0.bin", &pad, false)]);
    write_pack(&pak1, &[(FILM, &files[FILM], true), (SHARED, &files[SHARED], false), ("pad1.bin", &pad, false)]);
    Corpus { dir, pak0, pak1, files }
}
/// Bitwise CRC-32 (IEEE), independent of the zip crate's own check.
pub(super) fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |mut c, &b| {
        c ^= b as u32;
        for _ in 0..8 { c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 }; }
        c
    })
}
pub(super) fn read_exact(assets: &mut Assets, corpus: &Corpus, name: &str) {
    let bytes = assets.read(name).unwrap_or_else(|e| panic!("{name}: {e:#}"));
    assert_eq!(bytes.len(), corpus.files[name].len(), "{name}");
    assert!(bytes == corpus.files[name], "{name} bytes differ");
    assert_eq!(crc(&bytes), assets.entries[&normalize(name)].3, "{name} CRC");
}
fn stream_exact(assets: &mut Assets, corpus: &Corpus, name: &str, plan: &Plan, suspend_at: usize) {
    let mut reader = assets.open_stream(name).unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0; 1000];
    let mut suspended = false;
    loop {
        if !suspended && bytes.len() >= suspend_at { plan.suspend(); suspended = true; }
        let count = reader.read(&mut chunk).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        if count == 0 { break; }
        bytes.extend_from_slice(&chunk[..count]);
    }
    assert!(suspended);
    assert!(bytes == corpus.files[name], "{name} streamed bytes differ");
}
pub(super) fn reopens(plan: &Plan) -> Vec<(&'static str, u64, bool)> { plan.reopens.lock().unwrap().clone() }
pub(super) fn failures(plan: &Plan) -> Vec<(Op, u64)> { plan.failures.lock().unwrap().clone() }

#[test]
fn stored_and_deflated_reads_recover_at_the_failed_seek_or_read_offset() {
    for (stage, op) in [(Op::Read, "read"), (Op::Seek, "seek")] {
        for name in [STORED, DEFLATED] {
            for after in [1, 3] {
                let corpus = corpus(&format!("direct-{op}-{after}-{}", name.len()));
                let plan = faults::install(&corpus.pak0);
                plan.stale_seek.store(stage == Op::Seek, SeqCst);
                plan.stale_read.store(stage == Op::Read, SeqCst);
                let mut assets = Assets::open_with(&corpus.dir, true).unwrap();
                let opens = plan.opens.load(SeqCst);
                plan.suspend_after_reads.store(after, SeqCst);
                read_exact(&mut assets, &corpus, name);
                // A later read on the same pack needs a seek; it must use the fresh descriptor.
                read_exact(&mut assets, &corpus, OTHER);
                let case = format!("{op} {name} after {after}");
                let failed = failures(&plan);
                assert_eq!(failed.len(), 1, "{case}: {failed:?}");
                assert_eq!(failed[0].0, stage, "{case}");
                assert_eq!(reopens(&plan), [(op, failed[0].1, true)], "{case}");
                assert_eq!(plan.opens.load(SeqCst), opens + 1, "{case}");
            }
        }
    }
}

#[test]
fn a_stored_entry_resumes_at_the_exact_offset_after_a_partial_read() {
    let corpus = corpus("partial");
    let plan = faults::install(&corpus.pak0);
    let (mut pack, _) = pk3::open_mounted(pk3::Handle::open(&corpus.pak0).unwrap(), &corpus.pak0, true).unwrap();
    let mut entry = pack.by_name(STORED).unwrap();
    let start = entry.data_start();
    let mut bytes = vec![0; 5000];
    entry.read_exact(&mut bytes).unwrap();
    plan.suspend();
    entry.read_to_end(&mut bytes).unwrap(); // zip checks the CRC at the end of the entry
    assert!(bytes == corpus.files[STORED]);
    assert_eq!(reopens(&plan), [("read", start + 5000, true)]);
}

#[test]
fn streamed_entries_recover_inside_the_worker() {
    for (name, pack) in [(FILM, 1), (STORED, 0)] {
        let corpus = corpus(&format!("stream-{pack}"));
        let plan = faults::install(if pack == 1 { &corpus.pak1 } else { &corpus.pak0 });
        let mut assets = Assets::open_with(&corpus.dir, true).unwrap();
        stream_exact(&mut assets, &corpus, name, &plan, 10_000);
        let reopened = reopens(&plan);
        assert_eq!(reopened.len(), 1, "{name}: {reopened:?}");
        assert!(reopened[0].2 && reopened[0].1 > 0, "{name}: {reopened:?}");
        // The mounted descriptor of the same pack recovers on its own next read.
        read_exact(&mut assets, &corpus, if pack == 1 { SHARED } else { OTHER });
        assert_eq!(reopens(&plan).len(), 2, "{name}");
    }
}

#[test]
fn a_second_suspend_gets_its_own_reopen_and_each_pack_recovers_independently() {
    let corpus = corpus("twice");
    let (plan0, plan1) = (faults::install(&corpus.pak0), faults::install(&corpus.pak1));
    let mut assets = Assets::open_with(&corpus.dir, true).unwrap();
    plan0.suspend_after_reads.store(2, SeqCst);
    read_exact(&mut assets, &corpus, DEFLATED);
    assert_eq!(reopens(&plan0).len(), 1);
    plan0.suspend();
    plan1.suspend();
    read_exact(&mut assets, &corpus, STORED);
    read_exact(&mut assets, &corpus, SHARED);
    read_exact(&mut assets, &corpus, FILM);
    assert!(reopens(&plan0).iter().all(|r| r.2) && reopens(&plan0).len() == 2);
    assert!(reopens(&plan1).iter().all(|r| r.2) && reopens(&plan1).len() == 1);
}

#[test]
fn persistent_enodev_fails_once_per_read_then_recovers_when_the_mount_returns() {
    let corpus = corpus("persistent");
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_with(&corpus.dir, true).unwrap();
    plan.suspend();
    plan.persistent.store(true, SeqCst);
    let error = format!("{:#}", assets.read(STORED).unwrap_err());
    assert!(error.contains("os error 19"), "{error}");
    assert_eq!(reopens(&plan).len(), 1);
    assert!(!reopens(&plan)[0].2);
    plan.persistent.store(false, SeqCst);
    read_exact(&mut assets, &corpus, STORED);
    assert_eq!(reopens(&plan).iter().map(|r| r.2).collect::<Vec<_>>(), [false, true]);
}

#[test]
fn other_errors_and_the_off_path_are_returned_untouched() {
    for (reopen, errno) in [(true, 5), (false, 19)] {
        let corpus = corpus(&format!("untouched-{reopen}"));
        let plan = faults::install(&corpus.pak0);
        plan.errno.store(errno, SeqCst);
        let mut assets = Assets::open_with(&corpus.dir, reopen).unwrap();
        let opens = plan.opens.load(SeqCst);
        plan.suspend();
        for name in [STORED, DEFLATED] {
            let error = format!("{:#}", assets.read(name).unwrap_err());
            assert!(error.contains(&format!("os error {errno}")), "{error}");
        }
        assert!(reopens(&plan).is_empty());
        assert_eq!(plan.opens.load(SeqCst), opens);
        let mut stream = assets.open_stream(FILM).unwrap(); // pak1 has no fault plan
        assert!(stream.read_to_end(&mut Vec::new()).is_ok());
    }
}

#[test]
fn a_replaced_pack_is_rejected() {
    for change in ["length", "metadata"] {
        let corpus = corpus(&format!("replaced-{change}"));
        let plan = faults::install(&corpus.pak0);
        let mut assets = Assets::open_with(&corpus.dir, true).unwrap();
        let mut bytes = fs::read(&corpus.pak0).unwrap();
        if change == "length" {
            bytes.push(0);
        } else {
            let central = bytes.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
            bytes[central + 16] ^= 0xff; // the first entry's CRC
        }
        fs::write(&corpus.pak0, &bytes).unwrap();
        plan.suspend();
        let error = format!("{:#}", assets.read(OTHER).unwrap_err());
        assert!(error.contains("changed on disk"), "{change}: {error}");
        assert_eq!(reopens(&plan).len(), 1);
        assert!(!reopens(&plan)[0].2);
    }
}

#[test]
fn healthy_reads_make_the_same_file_calls_with_the_key_on() {
    let mut counts = Vec::new();
    for reopen in [false, true] {
        let corpus = corpus(&format!("healthy-{reopen}"));
        let plans = [faults::install(&corpus.pak0), faults::install(&corpus.pak1)];
        let mut assets = Assets::open_with(&corpus.dir, reopen).unwrap();
        for name in [STORED, DEFLATED, OTHER, SHARED, FILM] { read_exact(&mut assets, &corpus, name); }
        let mut stream = assets.open_stream(FILM).unwrap();
        let mut film = Vec::new();
        stream.read_to_end(&mut film).unwrap();
        assert!(film == corpus.files[FILM]);
        drop(stream);
        counts.push(plans.iter().map(|p| {
            assert!(reopens(p).is_empty() && failures(p).is_empty());
            (p.opens.load(SeqCst), p.seeks.load(SeqCst), p.reads.load(SeqCst))
        }).collect::<Vec<_>>());
    }
    assert_eq!(counts[0], counts[1]);
}

#[test]
fn buffered_mounted_reads_keep_entry_bytes_and_reduce_descriptor_calls() {
    let mut counts = Vec::new();
    for buffered in [false, true] {
        let corpus = corpus(&format!("buffered-counts-{buffered}"));
        let plan = faults::install(&corpus.pak0);
        let mut assets = Assets::open_configured(&corpus.dir, true, buffered, None).unwrap();
        let initial_reads = plan.reads.load(SeqCst);
        let initial_seeks = plan.seeks.load(SeqCst);
        for name in [STORED, DEFLATED, OTHER, SHARED, FILM, STORED] {
            read_exact(&mut assets, &corpus, name);
        }
        counts.push((plan.reads.load(SeqCst) - initial_reads, plan.seeks.load(SeqCst) - initial_seeks));
    }
    println!("Mounted PK3 descriptor reads and seeks, off/on: {counts:?}");
    assert!(counts[1].0 < counts[0].0);
    assert!(counts[1].1 < counts[0].1);
}

#[test]
fn buffered_mounted_refill_recovers_from_a_stale_descriptor() {
    let corpus = corpus("buffered-resume");
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_configured(&corpus.dir, true, true, None).unwrap();
    // The local header read fills the buffer. The stored payload needs a
    // refill well before its CRC, so a stale descriptor must reopen.
    plan.suspend_after_reads.store(1, SeqCst);
    read_exact(&mut assets, &corpus, STORED);
    read_exact(&mut assets, &corpus, DEFLATED);
    assert_eq!(reopens(&plan).iter().map(|r| r.2).collect::<Vec<_>>(), [true]);
}

#[test]
fn art_read_cache_reuses_bytes_only_within_the_install() {
    let corpus = corpus("art-read-cache");
    let plan = faults::install(&corpus.pak0);
    let mut assets = Assets::open_with(&corpus.dir, true).unwrap();
    assets.with_art_read_cache(|assets| {
        read_exact(assets, &corpus, OTHER);
        let reads = plan.reads.load(SeqCst);
        read_exact(assets, &corpus, OTHER);
        assert_eq!(plan.reads.load(SeqCst), reads);
        read_exact(assets, &corpus, SHARED);
        assert!(assets.read("missing.tik").is_err());
        Ok(())
    }).unwrap();
    assert!(assets.art_read_cache.is_none());
    let reads = plan.reads.load(SeqCst);
    read_exact(&mut assets, &corpus, OTHER);
    assert!(plan.reads.load(SeqCst) > reads);
}

#[test]
fn language_packs_override_assets_without_changing_save_identity() {
    let corpus = corpus("language");
    let mut english = Assets::open(&corpus.dir).unwrap();
    let fingerprint = english.fingerprint().unwrap();
    assert!(Assets::available_languages(&corpus.dir).is_empty());
    let loc = corpus.dir.join("loc");
    fs::create_dir(&loc).unwrap();
    fs::create_dir(loc.join("base_g.pk3")).unwrap();
    write_pack(&loc.join("base_f.pk3"), &[(SHARED, b"fr", false)]);
    assert_eq!(Assets::available_languages(&corpus.dir), [PackLanguage::French]);
    fs::remove_dir(loc.join("base_g.pk3")).unwrap();
    write_pack(&loc.join("base_g.pk3"), &[(SHARED, b"de", false)]);
    write_pack(&loc.join("base_s.pk3"), &[(SHARED, b"es", false)]);
    for (language, text) in [(PackLanguage::French, b"fr"), (PackLanguage::German, b"de"), (PackLanguage::Spanish, b"es")] {
        let mut localized = Assets::open_configured(&corpus.dir, false, false, Some(language)).unwrap();
        assert_eq!(localized.read(SHARED).unwrap(), text);
        assert_eq!(localized.read(OTHER).unwrap(), corpus.files[OTHER]);
        assert_eq!(localized.fingerprint().unwrap(), fingerprint);
    }
}

#[test]
fn retry_bsp_read_recovers_a_suspended_pk3_without_losing_collision() {
    let source = std::env::var_os("LOOKING_GLASS_TEST_DATA").map(PathBuf::from)
        .unwrap_or_else(|| "/Users/anezium/vita-work/alice-data/Alice1/bin/base".into());
    if !source.is_dir() {
        println!("skipping shipped map case: {} absent", source.display());
        return;
    }
    let entry = "maps/hedge3.bsp";
    let bsp = Assets::open(&source).unwrap().read(entry).unwrap();
    let scratch = crate::config_input::TestDir::new("retry-suspend");
    let pack = scratch.0.join("pak0.pk3");
    let pad = noise(100_000, 6);
    // Keep both the BSP header and its read cursor outside the cached ZIP tail.
    write_pack(&pack, &[(entry, &bsp, true), ("pad.bin", &pad, false)]);
    let plan = faults::install(&pack);
    let mut assets = Assets::open_with(&scratch.0, true).unwrap();
    let mut timing = crate::startup::Phase::new("retry_suspend_test");
    let (_, mut outgoing) = crate::render::Scene::load_retry_map(
        &mut assets, "hedge3", Default::default(), None, &mut timing).unwrap();
    let identity = outgoing.audio_geometry();
    let collision = outgoing.take_retry_collision().expect("player collision");
    drop(outgoing);

    // Invalidate the handle on the second physical read of the retry's BSP.
    plan.suspend_after_reads.store(2, SeqCst);
    let (_, restored) = crate::render::Scene::load_retry_map(
        &mut assets, "hedge3", Default::default(), Some(collision), &mut timing).unwrap();
    assert_eq!(plan.generation(), 1);
    let recovered = reopens(&plan);
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    assert!(recovered[0].2 && recovered[0].1 > 0, "{recovered:?}");
    assert!(std::sync::Arc::ptr_eq(&identity, &restored.audio_geometry()));
}

#[cfg(feature = "vita_renderer")]
#[test]
fn parsed_load_hit_then_suspend_reopens_on_miss_and_clears_on_error() {
    use crate::render::vita_renderer::with_config;
    let scratch = crate::config_input::TestDir::new("parsed-suspend");
    let pack = scratch.0.join("pak0.pk3");
    let first = b"setup { path models/one skelmodel one.skb }";
    let second = b"setup { path models/two skelmodel two.skb }";
    let pad = noise(100_000, 10);
    write_pack(&pack, &[("one.tik", first, false), ("two.tik", second, true),
                        ("invalid.tik", b"malformed", false), ("pad.bin", &pad, false)]);
    let plan = faults::install(&pack);
    let mut assets = Assets::open_with(&scratch.0, true).unwrap();
    let mut live = None;
    with_config(|c| c.load_fast_r3 = true, || {
        assert!(assets.with_parsed_load(|a| {
            let one = a.parsed_definition("one.tik")?;
            plan.suspend();
            let hits = plan.reads.load(SeqCst);
            let reuse = a.parsed_definition("ONE.TIK")?;
            assert!(std::ptr::eq(&*one, &*reuse));
            assert_eq!(hits, plan.reads.load(SeqCst));
            assert!(reopens(&plan).is_empty());
            assert_eq!(a.parsed_definition("two.tik")?.model, "two.skb");
            assert_eq!(reopens(&plan).len(), 1);
            live = Some(one);
            a.parsed_definition("invalid.tik")
        }).is_err());
        assert!(assets.parsed_load.is_none());
        assets.with_parsed_load(|a| {
            let fresh = a.parsed_definition("one.tik")?;
            assert!(!std::ptr::eq(&*fresh, &**live.as_ref().unwrap()));
            Ok(())
        }).unwrap();
        assert!(assets.parsed_load.is_none());
    });
}
