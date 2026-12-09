//! Member streams over synthetic packs, simulated PS-button suspends, and the retail `alice.mp3`.
use super::super::faults::{self, Op};
use super::*;
use crate::{assets::Assets, config_input::TestDir};
use std::{io::Write, sync::atomic::Ordering::SeqCst};

const DEFLATED: &str = "sound/music/track.mp3";
const STORED: &str = "sound/music/stored.mp3";
const ALICE: &str = "sound/music/final/alice.mp3";

fn noise(len: usize, mut seed: u32) -> Vec<u8> {
    (0..len).map(|_| { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 24) as u8 }).collect()
}
/// Compresses to about two thirds, so the payload spans many 64 KiB input refills.
fn mixed(len: usize, seed: u32) -> Vec<u8> {
    let noise = noise(len, seed);
    let mut out = Vec::with_capacity(len);
    for block in noise.chunks(256) {
        out.extend_from_slice(&block[..block.len().min(160)]);
        out.extend(b"alice ".iter().cycle().take(block.len().saturating_sub(160)));
    }
    out
}
/// Reads until the stream has made `reopens` reopens, so a suspend is known to have hit.
fn read_until_reopen(s: &mut MemberStream, out: &mut Vec<u8>, reopens: u64) {
    let stats = s.stats();
    let mut chunk = vec![0; 16 * 1024];
    while stats.reopens.load(SeqCst) < reopens {
        let n = s.read(&mut chunk).unwrap();
        assert!(n > 0, "the member ended before the suspend was seen");
        out.extend_from_slice(&chunk[..n]);
    }
}

struct Fixture {
    dir: TestDir,
    pack: std::path::PathBuf,
    deflated: Vec<u8>,
    stored: Vec<u8>,
}
fn fixture(label: &str) -> Fixture {
    let dir = TestDir::new(label);
    let pack = dir.0.join("pak2.pk3");
    let (deflated, stored) = (mixed(2_000_000, 7), noise(300_000, 9));
    let mut writer = zip::ZipWriter::new(fs::File::create(&pack).unwrap());
    for (name, bytes, method) in [(DEFLATED, &deflated, zip::CompressionMethod::Deflated),
        (STORED, &stored, zip::CompressionMethod::Stored)] {
        writer.start_file(name, zip::write::FileOptions::default().compression_method(method)).unwrap();
        writer.write_all(bytes).unwrap();
    }
    // Padding keeps both payloads outside the mount's cached 64 KiB tail.
    writer.start_file("pad.bin", zip::write::FileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)).unwrap();
    writer.write_all(&noise(100_000, 3)).unwrap();
    writer.finish().unwrap();
    Fixture { dir, pack, deflated, stored }
}
fn mount(f: &Fixture, reopen: bool) -> Assets {
    Assets::open_with(&f.dir.0, reopen).unwrap()
}
/// Reads to the end in a repeating pattern of odd chunk sizes.
fn drain(stream: &mut MemberStream) -> io::Result<Vec<u8>> {
    let sizes = [1, 7, 4096, 13, 70_000, 333, 65_536, 2];
    let mut out = Vec::new();
    let mut chunk = vec![0; 70_000];
    for i in 0.. {
        let n = stream.read(&mut chunk[..sizes[i % sizes.len()]])?;
        if n == 0 { break; }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}
fn read_at(stream: &mut MemberStream, pos: u64, len: usize) -> Vec<u8> {
    assert_eq!(stream.seek(SeekFrom::Start(pos)).unwrap(), pos);
    let mut out = vec![0; len];
    stream.read_exact(&mut out).unwrap();
    out
}

#[test]
fn deflate_and_stored_members_stream_their_exact_bytes() {
    let f = fixture("stream-bytes");
    let mut assets = mount(&f, false);
    for (name, expected, codec) in [(DEFLATED, &f.deflated, Codec::Deflated), (STORED, &f.stored, Codec::Stored)] {
        let mut stream = assets.open_member_stream(name).unwrap();
        assert_eq!(stream.codec(), codec);
        assert_eq!(stream.size(), expected.len() as u64);
        assert_eq!(&drain(&mut stream).unwrap(), expected, "{name}");
        assert_eq!(stream.read(&mut [0; 16]).unwrap(), 0, "end of member");
        // The CRC-32 check ran and passed on the sequential pass.
        assert!(stream.running.is_none());
    }
    // A member the mount does not know is an error, not a panic.
    assert!(assets.open_member_stream("sound/music/missing.mp3").is_err());
}

#[test]
fn seeks_cover_probe_rewinds_loop_wraps_and_far_targets() {
    let f = fixture("stream-seeks");
    let mut assets = mount(&f, false);
    let mut s = assets.open_member_stream(DEFLATED).unwrap();
    let stats = s.stats();
    let data = &f.deflated;
    let len = data.len() as u64;
    // A length probe: `End(0)` comes from the central directory and inflates nothing.
    assert_eq!(s.seek(SeekFrom::End(0)).unwrap(), len);
    assert_eq!(s.read(&mut [0; 4]).unwrap(), 0);
    assert_eq!(s.seek(SeekFrom::Start(0)).unwrap(), 0);
    assert_eq!((stats.skipped.load(SeqCst), stats.restarts.load(SeqCst)), (0, 0));
    // A probe reads a header, asks for its position and steps back: served from the history.
    let mut header = [0; 12];
    s.read_exact(&mut header).unwrap();
    assert_eq!(s.seek(SeekFrom::Current(0)).unwrap(), 12);
    assert_eq!(read_at(&mut s, 0, 100), data[..100]);
    assert_eq!(stats.history_seeks.load(SeqCst), 1);
    // A forward target inflates and discards the gap.
    assert_eq!(read_at(&mut s, 200_000, 50_000), data[200_000..250_000]);
    assert_eq!(stats.skipped.load(SeqCst), 200_000 - 100);
    // A rewind of the full 32 KiB history inflates nothing again.
    let back = 250_000 - HISTORY as u64;
    assert_eq!(read_at(&mut s, back, 1000), data[back as usize..back as usize + 1000]);
    assert_eq!(stats.restarts.load(SeqCst), 0, "inside the 32 KiB history");
    assert_eq!(stats.history_seeks.load(SeqCst), 2);
    // One byte older restarts the member and inflates up to the target.
    let far = back - 1;
    assert_eq!(read_at(&mut s, far, 10), data[far as usize..far as usize + 10]);
    assert_eq!(stats.restarts.load(SeqCst), 1);
    // The loop wrap: `Start(0)` restarts without inflating anything first.
    let skipped = stats.skipped.load(SeqCst);
    assert_eq!(read_at(&mut s, 0, 4096), data[..4096]);
    assert_eq!((stats.restarts.load(SeqCst), stats.skipped.load(SeqCst)), (2, skipped));
    // After a wrap the whole member still reads back exactly (and passes its CRC-32).
    assert_eq!(drain(&mut s).unwrap(), data[4096..]);
    // Past the end reads nothing; before the start is an error that leaves the position.
    assert_eq!(s.seek(SeekFrom::End(10)).unwrap(), len + 10);
    assert_eq!(s.read(&mut [0; 4]).unwrap(), 0);
    let error = s.seek(SeekFrom::Current(-(len as i64) - 20)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(s.seek(SeekFrom::Current(0)).unwrap(), len + 10);
}

#[test]
fn stored_members_jump_to_far_targets_without_reading_the_gap() {
    let f = fixture("stream-stored-jump");
    let mut assets = mount(&f, false);
    let mut s = assets.open_member_stream(STORED).unwrap();
    let stats = s.stats();
    assert_eq!(read_at(&mut s, 250_000, 100), f.stored[250_000..250_100]);
    assert_eq!(read_at(&mut s, 10, 100), f.stored[10..110]);
    assert_eq!(read_at(&mut s, 0, 300_000), f.stored);
    assert_eq!(stats.restarts.load(SeqCst), 2);
    // Only the forward jump from 0 to 250,000 inflated (copied) anything to skip.
    assert_eq!(stats.skipped.load(SeqCst), 250_000);
}

#[test]
fn the_reader_is_send_sync_and_holds_bounded_buffers() {
    fn send_sync<T: Send + Sync + 'static>() {}
    send_sync::<MemberStream>();
    let f = fixture("stream-bounded");
    let mut assets = mount(&f, false);
    let mut s = assets.open_member_stream(DEFLATED).unwrap();
    // Input buffer, history and the local header kept for the reopen check.
    let header = 30 + DEFLATED.len();
    assert_eq!(s.buffer_bytes(), INPUT_BUFFER + HISTORY + header);
    let before = s.buffer_bytes();
    drain(&mut s).unwrap();
    assert_eq!(s.buffer_bytes(), before, "no buffer grows while streaming");
}

#[test]
fn a_suspend_mid_member_reopens_at_the_compressed_offset_and_resumes_exactly() {
    let f = fixture("stream-suspend");
    let mut assets = mount(&f, true);
    // Installed after the mount: only the stream's own descriptor sees the suspends.
    let plan = faults::install(&f.pack);
    let mut s = assets.open_member_stream(DEFLATED).unwrap();
    let stats = s.stats();
    let mut out = vec![0; 100_000];
    s.read_exact(&mut out).unwrap();
    plan.suspend();
    read_until_reopen(&mut s, &mut out, 1);
    assert_eq!(plan.failures.lock().unwrap()[0].0, Op::Read, "the cursor was known: no seek first");
    // The inflater kept its state: no restart and nothing inflated twice.
    assert_eq!((stats.restarts.load(SeqCst), stats.skipped.load(SeqCst)), (0, 0));
    assert_eq!(out, f.deflated[..out.len()]);
    // A suspend right after a loop wrap fails on the seek the restart needs.
    s.seek(SeekFrom::Start(0)).unwrap();
    plan.suspend();
    let mut head = vec![0; 1000];
    s.read_exact(&mut head).unwrap();
    assert_eq!(head, f.deflated[..1000]);
    assert_eq!(plan.failures.lock().unwrap()[1].0, Op::Seek);
    assert_eq!(stats.reopens.load(SeqCst), 2);
    // Back to where the first pass stopped, then suspends after every second file read.
    s.seek(SeekFrom::Start(out.len() as u64)).unwrap();
    let mut chunk = vec![0; 30_000];
    while out.len() < f.deflated.len() {
        if plan.suspend_after_reads.load(SeqCst) == 0 {
            plan.suspend_after_reads.store(2, SeqCst);
        }
        let n = s.read(&mut chunk).unwrap();
        assert!(n > 0);
        out.extend_from_slice(&chunk[..n]);
    }
    assert_eq!(out, f.deflated);
    // Every suspend that fired was followed by a read, except possibly the last one.
    let fired = plan.generation();
    assert!(fired >= 6 && stats.reopens.load(SeqCst) + 1 >= fired, "{fired} {stats:?}");
}

#[test]
fn a_lost_mount_fails_the_read_and_the_next_read_recovers() {
    let f = fixture("stream-lost-mount");
    let mut assets = mount(&f, true);
    let plan = faults::install(&f.pack);
    let mut s = assets.open_member_stream(DEFLATED).unwrap();
    let mut out = vec![0; 150_000];
    s.read_exact(&mut out).unwrap();
    plan.persistent.store(true, SeqCst);
    plan.suspend();
    let mut chunk = vec![0; 16 * 1024];
    let error = loop {
        match s.read(&mut chunk) {
            Ok(n) => { assert!(n > 0); out.extend_from_slice(&chunk[..n]); }
            Err(error) => break error,
        }
    };
    assert_eq!(error.raw_os_error(), Some(super::super::ENODEV));
    // The mount is back: the reader resumes where it stopped.
    plan.persistent.store(false, SeqCst);
    out.extend(drain(&mut s).unwrap());
    assert_eq!(out, f.deflated);
}

#[test]
fn enodev_without_the_reopen_key_or_on_a_changed_pack_is_an_error() {
    let f = fixture("stream-no-reopen");
    let mut assets = mount(&f, false);
    let plan = faults::install(&f.pack);
    let mut s = assets.open_member_stream(DEFLATED).unwrap();
    plan.suspend();
    // The first file read after the suspend fails: nothing has been staged yet.
    assert_eq!(s.read(&mut [0; 100]).unwrap_err().raw_os_error(), Some(super::super::ENODEV));
    drop(s);

    let mut assets = mount(&f, true);
    let plan = faults::install(&f.pack);
    let mut s = assets.open_member_stream(DEFLATED).unwrap();
    // Same length, one byte of the member's local header (its modification time) differs.
    let mut bytes = fs::read(&f.pack).unwrap();
    let header = bytes.windows(4).position(|w| w == b"PK\x03\x04").unwrap();
    bytes[header + 10] ^= 1;
    let next = f.dir.0.join("next.pk3");
    fs::write(&next, bytes).unwrap();
    fs::rename(&next, &f.pack).unwrap();
    plan.suspend();
    let error = s.read(&mut [0; 100]).unwrap_err();
    assert!(error.to_string().contains("changed on disk"), "{error}");
}

#[test]
fn a_corrupt_payload_fails_the_crc_check() {
    let f = fixture("stream-crc");
    let mut assets = mount(&f, false);
    let mut bytes = fs::read(&f.pack).unwrap();
    let at = bytes.windows(64).position(|w| w == &f.stored[..64]).unwrap();
    bytes[at + 1000] ^= 0x55;
    fs::write(&f.pack, bytes).unwrap();
    let mut s = assets.open_member_stream(STORED).unwrap();
    let error = drain(&mut s).unwrap_err();
    assert!(error.to_string().contains("CRC-32"), "{error}");
}

#[test]
fn loose_files_stream_as_stored_members_and_survive_a_suspend() {
    let dir = TestDir::new("stream-loose");
    let path = dir.0.join("alice.mp3");
    let data = noise(200_000, 11);
    fs::write(&path, &data).unwrap();
    let plan = faults::install(&path);
    let mut s = MemberStream::open_file(&path, true).unwrap();
    assert_eq!((s.codec(), s.size()), (Codec::Stored, 200_000));
    assert_eq!(s.buffer_bytes(), INPUT_BUFFER + HISTORY + LOOSE_ANCHOR);
    let mut out = vec![0; 70_000];
    s.read_exact(&mut out).unwrap();
    plan.suspend();
    out.extend(drain(&mut s).unwrap());
    assert_eq!(out, data);
    assert_eq!(s.stats().reopens.load(SeqCst), 1);
    // A different file under the same name is refused on the next reopen.
    let mut other = data.clone();
    other[0] ^= 1;
    fs::write(dir.0.join("next"), other).unwrap();
    fs::rename(dir.0.join("next"), &path).unwrap();
    s.seek(SeekFrom::Start(0)).unwrap();
    plan.suspend();
    assert!(s.read(&mut [0; 10]).unwrap_err().to_string().contains("changed on disk"));
}

/// The retail track: a Deflate member whose streamed bytes equal the inflated file.
#[test]
fn retail_alice_mp3_streams_byte_identical_from_its_deflate_member() {
    let Some((_dir, _link, mut assets)) = crate::assets::retail_pak2("stream-alice", false) else { return };
    let whole = assets.read(ALICE).unwrap();
    assert_eq!(whole.len(), 8_947_840);
    let mut s = assets.open_member_stream(ALICE).unwrap();
    assert_eq!(s.codec(), Codec::Deflated);
    assert_eq!(s.body.staged_ref().raw.placement.packed, 8_732_896);
    assert_eq!(s.seek(SeekFrom::End(0)).unwrap(), 8_947_840);
    assert_eq!(s.seek(SeekFrom::Start(0)).unwrap(), 0);
    let streamed = drain(&mut s).unwrap();
    assert!(streamed == whole, "streamed alice.mp3 differs from the inflated member");
    let header = 30 + ALICE.len();
    assert!(s.buffer_bytes() <= INPUT_BUFFER + HISTORY + header + 64, "{}", s.buffer_bytes());
    let stats = s.stats();
    assert_eq!((stats.restarts.load(SeqCst), stats.skipped.load(SeqCst)), (0, 0));
    // 8,732,896 packed bytes in 64 KiB reads.
    assert_eq!(stats.file_reads.load(SeqCst), 8_732_896_u64.div_ceil(INPUT_BUFFER as u64));
}
