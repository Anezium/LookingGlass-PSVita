//! A bounded `Read + Seek` view of one pack member, for a long track that must not sit in
//! memory whole. `alice.mp3` is a Deflate member of `pak2.pk3` (8,732,896 bytes packed,
//! 8,947,840 inflated); this reader keeps a 64 KiB input buffer, a 32 KiB history of the
//! inflated bytes and the inflater's own state instead of the 8.53 MiB file.
//!
//! A seek only records the target; the next read positions the inflater. Targets follow what
//! the MP3 decoder asks for:
//! - `SeekFrom::End` uses the member's uncompressed size from the central directory, so a
//!   length probe inflates nothing.
//! - A target inside the last 32 KiB of inflated bytes is served from the history. The WAV
//!   probe and the MP3 frame search only step back a few bytes.
//! - A forward target inflates and discards up to it.
//! - Any older target restarts the member: `SeekFrom::Start(0)` at the loop wrap costs no
//!   inflate work, and an older target inflates again from the start up to it (a Stored
//!   member jumps straight there).
//!
//! A PS-button suspend leaves every open descriptor stale (ENODEV on the Vita). The inflater
//! state lives in memory and survives it, so recovery only needs a fresh descriptor on the
//! same, unchanged pack, positioned at the compressed offset the inflater had reached. Nothing
//! is inflated twice.
use super::{Handle, ENODEV};
use flate2::bufread::DeflateDecoder;
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, AtomicU64, Ordering::Relaxed}, Arc},
};

/// Compressed bytes staged per file read.
pub(crate) const INPUT_BUFFER: usize = 64 * 1024;
/// Inflated bytes kept for short backward seeks.
pub(crate) const HISTORY: usize = 32 * 1024;
/// Bytes of a loose file compared on reopen, in place of a pack member's local header.
const LOOSE_ANCHOR: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Stored,
    Deflated,
}

/// Where a member's payload sits in its file.
#[derive(Clone, Debug)]
pub(crate) struct Placement {
    pub path: PathBuf,
    pub codec: Codec,
    /// The local header (or, for a loose file, the payload itself) starts here.
    pub header_start: u64,
    /// The first payload byte.
    pub data_start: u64,
    pub packed: u64,
    pub size: u64,
    /// Central-directory CRC-32 of the inflated bytes, when known.
    pub crc: Option<u32>,
    /// Index and central header offset in the mounted archive. Loose files have neither.
    pub central: Option<(usize, u64)>,
}

impl Placement {
    /// Resolve the entry anew from the fresh descriptor's footer and central directory.
    /// The local header may have zero sizes and CRC when ZIP uses a data descriptor.
    fn matches_directory(&self, file: &mut fs::File) -> zip::result::ZipResult<bool> {
        let Some((index, central_start)) = self.central else { return Ok(true) };
        let mut archive = zip::ZipArchive::new(BufReader::with_capacity(INPUT_BUFFER, file))?;
        let entry = archive.by_index_raw(index)?;
        let method = match self.codec {
            Codec::Stored => zip::CompressionMethod::Stored,
            Codec::Deflated => zip::CompressionMethod::Deflated,
        };
        Ok(entry.central_header_start() == central_start
            && entry.header_start() == self.header_start
            && entry.data_start() == self.data_start
            && entry.compressed_size() == self.packed
            && entry.size() == self.size
            && entry.compression() == method
            && Some(entry.crc32()) == self.crc)
    }
}

/// Counters a test or a log line can read while the stream lives on the mixer side.
#[derive(Debug, Default)]
pub(crate) struct StreamStats {
    pub seeks: AtomicU64,
    /// Seeks served from the history without touching the inflater.
    pub history_seeks: AtomicU64,
    /// Restarts from the start of the member (the loop wrap is one).
    pub restarts: AtomicU64,
    /// Inflated bytes thrown away to reach a forward or restarted target.
    pub skipped: AtomicU64,
    /// Stale descriptors replaced after ENODEV.
    pub reopens: AtomicU64,
    pub file_reads: AtomicU64,
}

/// The member's payload in its file, read through one descriptor that is replaced after a
/// suspend. `pos` counts payload bytes, so a reopen resumes exactly where the inflater was.
struct Raw {
    file: Handle,
    placement: Placement,
    file_len: u64,
    /// Bytes that must still match on a fresh descriptor: the member's local header, or the
    /// start of a loose file.
    anchor: Box<[u8]>,
    reopen: bool,
    pos: u64,
    /// The descriptor's cursor, `u64::MAX` when unknown.
    file_pos: u64,
    stats: Arc<StreamStats>,
}
impl Raw {
    fn open(placement: Placement, reopen: bool, stats: Arc<StreamStats>) -> io::Result<Self> {
        let mut file = Handle::open(&placement.path)?;
        let file_len = file.file.metadata()?.len();
        // A pack member is checked by its local header, a loose file by its first bytes.
        let anchor_len = if placement.header_start == placement.data_start {
            placement.packed.min(LOOSE_ANCHOR as u64)
        } else {
            placement.data_start.saturating_sub(placement.header_start)
        };
        if placement.data_start < placement.header_start || anchor_len > 30 + 2 * u16::MAX as u64
            || placement.data_start.checked_add(placement.packed).is_none_or(|end| end > file_len) {
            return Err(invalid("member lies outside its file"));
        }
        let mut anchor = vec![0; anchor_len as usize].into_boxed_slice();
        file.seek(placement.header_start)?;
        read_full(&mut file, &mut anchor)?;
        if placement.header_start != placement.data_start {
            check_local_header(&anchor, &placement)?;
        }
        Ok(Self {
            file, placement, file_len, anchor, reopen, pos: 0,
            file_pos: u64::MAX, stats,
        })
    }
    fn physical(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let at = self.placement.data_start + self.pos;
        if self.file_pos != at {
            self.file_pos = u64::MAX;
            self.file.seek(at)?;
            self.file_pos = at;
        }
        self.stats.file_reads.fetch_add(1, Relaxed);
        let count = self.file.read(output)?;
        self.file_pos += count as u64;
        Ok(count)
    }
    /// A fresh descriptor on the same pack and member, or the same loose file.
    fn reopen_same(&mut self) -> io::Result<()> {
        let changed = || invalid("pack changed on disk since the stream opened; relaunch to use it");
        let mut fresh = Handle::open(&self.placement.path)?;
        if fresh.file.metadata()?.len() != self.file_len {
            return Err(changed());
        }
        let mut check = vec![0; self.anchor.len()];
        fresh.seek(self.placement.header_start)?;
        read_full(&mut fresh, &mut check)?;
        if *check != *self.anchor {
            return Err(changed());
        }
        let same_member = self.placement.matches_directory(&mut fresh.file).map_err(|error| {
            match error {
                zip::result::ZipError::Io(error) => error,
                _ => changed(),
            }
        })?;
        if !same_member {
            return Err(changed());
        }
        self.file = fresh;
        self.file_pos = u64::MAX;
        Ok(())
    }
}
impl Read for Raw {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let left = self.placement.packed - self.pos;
        let want = (output.len() as u64).min(left) as usize;
        if want == 0 {
            return Ok(0);
        }
        let count = match self.physical(&mut output[..want]) {
            Ok(count) => count,
            Err(error) if self.reopen && error.raw_os_error() == Some(ENODEV) => {
                let offset = self.placement.data_start + self.pos;
                let started = std::time::Instant::now();
                let result = self.reopen_same().and_then(|()| self.physical(&mut output[..want]));
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                let line = match &result {
                    Ok(bytes) => format!("[lg/pk3] stream reopen pack={} offset={offset} errno={ENODEV} outcome=ok bytes={bytes} ms={ms:.1}\n",
                        self.placement.path.display()),
                    Err(e) => format!("[lg/pk3] stream reopen pack={} offset={offset} errno={ENODEV} outcome=failed error={e} ms={ms:.1}\n",
                        self.placement.path.display()),
                };
                crate::logging::write_record(crate::logging::Stream::Err, line.as_bytes());
                if result.is_ok() {
                    self.stats.reopens.fetch_add(1, Relaxed);
                }
                result?
            }
            Err(error) => return Err(error),
        };
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "pack member truncated"));
        }
        self.pos += count as u64;
        Ok(count)
    }
}

/// The compressed bytes between file reads.
struct Staged {
    raw: Raw,
    buffer: Box<[u8]>,
    start: usize,
    end: usize,
}
impl Staged {
    /// Drop staged bytes and continue the payload at `pos`.
    fn rewind(&mut self, pos: u64) {
        self.raw.pos = pos;
        self.start = 0;
        self.end = 0;
    }
}
impl Read for Staged {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}
impl BufRead for Staged {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.start == self.end {
            let count = self.raw.read(&mut self.buffer)?;
            self.start = 0;
            self.end = count;
        }
        Ok(&self.buffer[self.start..self.end])
    }
    fn consume(&mut self, count: usize) {
        self.start = (self.start + count).min(self.end);
    }
}

enum Body {
    Stored(Staged),
    Deflated(DeflateDecoder<Staged>),
}
impl Body {
    fn staged_ref(&self) -> &Staged {
        match self {
            Body::Stored(staged) => staged,
            Body::Deflated(decoder) => decoder.get_ref(),
        }
    }
    fn staged(&mut self) -> &mut Staged {
        match self {
            Body::Stored(staged) => staged,
            Body::Deflated(decoder) => decoder.get_mut(),
        }
    }
}

/// Enough information to return the same failure on every later operation.
enum StreamError {
    Os(i32),
    Other(io::ErrorKind, String),
}
impl StreamError {
    fn capture(error: &io::Error) -> Self {
        match error.raw_os_error() {
            Some(code) => Self::Os(code),
            None => Self::Other(error.kind(), error.to_string()),
        }
    }
    fn to_io(&self) -> io::Error {
        match self {
            Self::Os(code) => io::Error::from_raw_os_error(*code),
            Self::Other(kind, message) => io::Error::new(*kind, message.clone()),
        }
    }
}

/// A seekable, bounded view of one inflated member. `Send + Sync`, so rodio's decoder can own it.
pub(crate) struct MemberStream {
    body: Body,
    size: u64,
    /// Virtual position the caller sees.
    pos: u64,
    /// Inflated bytes produced since the member last restarted.
    produced: u64,
    /// Ring of the last `filled` produced bytes; byte `o` lives at `o % HISTORY`.
    history: Box<[u8]>,
    filled: usize,
    crc: Option<u32>,
    /// Running CRC of a pass that started at byte 0; `None` after a stored jump.
    running: Option<flate2::Crc>,
    verified_end: bool,
    failure: Option<StreamError>,
    failed: Arc<AtomicBool>,
    stats: Arc<StreamStats>,
}
impl MemberStream {
    /// Stream a pack member found through the mounted central directory.
    pub(crate) fn open(placement: Placement, reopen: bool) -> io::Result<Self> {
        let stats = Arc::new(StreamStats::default());
        let codec = placement.codec;
        let (size, crc) = (placement.size, placement.crc);
        if size > crate::assets::MAX_ENTRY {
            return Err(invalid("member exceeds the 128 MiB entry limit"));
        }
        if codec == Codec::Stored && placement.packed != size {
            return Err(invalid("stored member sizes disagree"));
        }
        let staged = Staged {
            raw: Raw::open(placement, reopen, stats.clone())?,
            buffer: vec![0; INPUT_BUFFER].into_boxed_slice(),
            start: 0,
            end: 0,
        };
        let body = match codec {
            Codec::Stored => Body::Stored(staged),
            Codec::Deflated => Body::Deflated(DeflateDecoder::new(staged)),
        };
        Ok(Self {
            body, size, pos: 0, produced: 0,
            history: vec![0; HISTORY].into_boxed_slice(), filled: 0,
            crc, running: crc.map(|_| flate2::Crc::new()),
            verified_end: false, failure: None, failed: Arc::new(AtomicBool::new(false)), stats,
        })
    }
    /// Stream a loose file on disk as a stored member. The engine resolves every asset through
    /// its packs today, so nothing outside the tests reaches this yet.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn open_file(path: &Path, reopen: bool) -> io::Result<Self> {
        let size = fs::metadata(path)?.len();
        Self::open(Placement {
            path: path.to_path_buf(), codec: Codec::Stored, header_start: 0, data_start: 0,
            packed: size, size, crc: None, central: None,
        }, reopen)
    }
    /// Playback may distinguish a failed read from a clean loop wrap without a lock.
    pub(crate) fn error_status(&self) -> Arc<AtomicBool> {
        self.failed.clone()
    }
    fn check_failure(&self) -> io::Result<()> {
        self.failure.as_ref().map_or(Ok(()), |error| Err(error.to_io()))
    }
    pub(crate) fn size(&self) -> u64 {
        self.size
    }
    #[cfg(test)]
    pub(crate) fn stats(&self) -> Arc<StreamStats> {
        self.stats.clone()
    }
    /// Bytes this reader allocated for its own buffers. A Deflate member adds the inflater's
    /// state on top: 43,296 bytes with flate2 1.1.10's Rust backend (a 32 KiB window plus
    /// Huffman tables).
    pub(crate) fn buffer_bytes(&self) -> usize {
        let staged = self.body.staged_ref();
        staged.buffer.len() + self.history.len() + staged.raw.anchor.len()
    }
    pub(crate) fn codec(&self) -> Codec {
        match self.body {
            Body::Stored(_) => Codec::Stored,
            Body::Deflated(_) => Codec::Deflated,
        }
    }
    /// Inflate up to `limit` bytes straight into the history ring.
    fn produce(&mut self, limit: u64) -> io::Result<usize> {
        let at = (self.produced % HISTORY as u64) as usize;
        let want = (self.history.len() - at) as u64;
        let want = want.min(limit).min(self.size - self.produced) as usize;
        if want == 0 {
            return Ok(0);
        }
        let slot = &mut self.history[at..at + want];
        let count = match &mut self.body {
            Body::Stored(staged) => read_retrying_interrupts(staged, slot)?,
            Body::Deflated(decoder) => read_retrying_interrupts(decoder, slot)?,
        };
        if count == 0 {
            return Err(invalid(&format!(
                "member ended after {} of {} inflated bytes", self.produced, self.size)));
        }
        if let Some(running) = &mut self.running {
            running.update(&slot[..count]);
        }
        self.produced += count as u64;
        self.filled = (self.filled + count).min(HISTORY);
        if self.produced == self.size {
            self.verify_end()?;
        }
        Ok(count)
    }
    fn verify_end(&mut self) -> io::Result<()> {
        if self.verified_end {
            return Ok(());
        }
        if let Body::Deflated(decoder) = &mut self.body {
            // The declared output length is not proof the inflater saw a final block.
            if read_retrying_interrupts(decoder, &mut [0])? != 0 {
                return Err(invalid("deflate member expands beyond its declared size"));
            }
            if decoder.total_in() != decoder.get_ref().raw.placement.packed {
                return Err(invalid("trailing bytes after the deflate stream"));
            }
        }
        if let (Some(expected), Some(running)) = (self.crc, self.running.take()) {
            if running.sum() != expected {
                return Err(invalid("member CRC-32 mismatch"));
            }
        }
        self.verified_end = true;
        Ok(())
    }
    /// Produce and discard until `target` (clamped to the member's size).
    fn skip_to(&mut self, target: u64) -> io::Result<()> {
        let target = target.min(self.size);
        let from = self.produced;
        while self.produced < target {
            if self.produce(target - self.produced)? == 0 {
                return Err(invalid("member made no progress toward seek target"));
            }
        }
        self.stats.skipped.fetch_add(target.saturating_sub(from), Relaxed);
        Ok(())
    }
    /// Back to byte 0 of the member: no file I/O until the next read.
    fn restart(&mut self) {
        self.stats.restarts.fetch_add(1, Relaxed);
        self.body.staged().rewind(0);
        if let Body::Deflated(decoder) = &mut self.body {
            decoder.reset_data();
        }
        self.produced = 0;
        self.filled = 0;
        self.verified_end = false;
        self.running = self.crc.map(|_| flate2::Crc::new());
    }
}
impl Drop for MemberStream {
    /// One line per closed stream: a Vita run shows how often the decoder seeked and whether a
    /// suspend forced a reopen.
    fn drop(&mut self) {
        let s = &self.stats;
        let path = &self.body.staged_ref().raw.placement.path;
        let line = format!(
            "[lg/pk3] stream closed pack={} size={} seeks={} history_seeks={} restarts={} skipped={} reopens={} file_reads={}\n",
            path.display(), self.size, s.seeks.load(Relaxed), s.history_seeks.load(Relaxed),
            s.restarts.load(Relaxed), s.skipped.load(Relaxed), s.reopens.load(Relaxed),
            s.file_reads.load(Relaxed));
        crate::logging::write_record(crate::logging::Stream::Err, line.as_bytes());
    }
}
impl Read for MemberStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.check_failure()?;
        match self.read_member(output) {
            Ok(count) => Ok(count),
            Err(error) => {
                self.failure = Some(StreamError::capture(&error));
                self.failed.store(true, Relaxed);
                Err(error)
            }
        }
    }
}
impl MemberStream {
    fn read_member(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.size == 0 {
            self.verify_end()?;
        }
        if self.pos >= self.size {
            return Ok(0);
        }
        self.position()?;
        if self.pos == self.produced {
            self.produce(output.len() as u64)?;
        }
        let back = (self.produced - self.pos) as usize;
        debug_assert!(back > 0 && back <= self.filled);
        let at = (self.pos % HISTORY as u64) as usize;
        let count = output.len().min(back).min(HISTORY - at);
        output[..count].copy_from_slice(&self.history[at..at + count]);
        self.pos += count as u64;
        Ok(count)
    }
    /// Bring the inflater to where a read at `pos` can be served: from the history, by
    /// inflating forward, or after a restart. Seeks only record the target, so an
    /// `End(0)` length probe followed by a seek back costs nothing.
    fn position(&mut self) -> io::Result<()> {
        if self.pos < self.produced - self.filled as u64 {
            self.restart();
            if self.pos != 0 {
                if let Body::Stored(staged) = &mut self.body {
                    // A stored member jumps straight to a nonzero target, skipping the CRC prefix.
                    staged.rewind(self.pos);
                    self.produced = self.pos;
                    self.running = None;
                }
            }
        }
        if self.pos > self.produced {
            self.skip_to(self.pos)?;
        }
        Ok(())
    }
}
impl Seek for MemberStream {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.check_failure()?;
        let target = match from {
            SeekFrom::Start(pos) => pos as i128,
            SeekFrom::Current(delta) => self.pos as i128 + delta as i128,
            SeekFrom::End(delta) => self.size as i128 + delta as i128,
        };
        if !(0..=u64::MAX as i128).contains(&target) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before the start of the member"));
        }
        let target = target as u64;
        if !matches!(from, SeekFrom::Current(0)) {
            self.stats.seeks.fetch_add(1, Relaxed);
            if target < self.produced && target >= self.produced - self.filled as u64 {
                self.stats.history_seeks.fetch_add(1, Relaxed);
            }
        }
        self.pos = target;
        Ok(target)
    }
}

fn read_retrying_interrupts(reader: &mut impl Read, output: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(output) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}
fn read_full(file: &mut Handle, bytes: &mut [u8]) -> io::Result<()> {
    let mut done = 0;
    while done < bytes.len() {
        match file.read(&mut bytes[done..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
/// The local header must agree with the central directory on what follows it. Encrypted
/// members are refused.
fn check_local_header(header: &[u8], placement: &Placement) -> io::Result<()> {
    let method = match placement.codec { Codec::Stored => 0, Codec::Deflated => 8 };
    if header.len() < 30 || &header[..4] != b"PK\x03\x04"
        || super::u16_at(header, 6) & 1 != 0
        || super::u16_at(header, 8) != method
        || 30 + super::u16_at(header, 26) as u64 + super::u16_at(header, 28) as u64
            != placement.data_start - placement.header_start {
        return Err(invalid("local header does not match the central directory"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "pk3_stream_tests.rs"]
mod tests;
