//! Cache the ZIP directory, not the pack's contents. zip remains the authority
//! for validation and decompression; ordinary ZIP32 metadata needs no local I/O.
//!
//! `load_read_window_kib` adds one bounded sequential read window per thread. During a load,
//! a payload read that misses it refills it from the current position, never past the end of
//! the member that holds that position (the next member's local header, or the central
//! directory). The local header and the inflater's 32 KiB refills of one member then cost one
//! card read instead of four or more. The window only changes how bytes reach zip: zip still
//! parses the local header, bounds the payload, inflates and checks the CRC.
//!
//! Descriptor recovery (`pk3_reopen_on_enodev`) gives the reader a new id, so nothing cached
//! from the old descriptor stays reachable: the window and the 1 KiB read-ahead are dropped,
//! and a fill that spans the reopen starts again. With the window on, the reader also knows
//! which member it is delivering: a reopen inside a member that already handed payload to zip,
//! through the window, the read-ahead or a direct read alike, fails with [`MemberRestart`] so
//! `Assets` reads that member again from its local header on the new descriptor. The mark
//! starts afresh at each member's local header and at the end of every load.
//!
//! Memory bound: one window in the whole process (the first loading thread to fill one holds
//! it until its load ends; any other thread reads directly), at most `MAX_READ_WINDOW_KIB`.
//! With the window on, each mounted pack also keeps 8 B per member for the extent table.
use anyhow::{ensure, Result};
use std::{cell::RefCell, fs::File, io::{self, Read, Seek, SeekFrom}, path::{Path, PathBuf},
    sync::{atomic::{AtomicU64, Ordering::Relaxed}, Arc, OnceLock}, time::SystemTime};
use zip::ZipArchive;
#[path = "pk3_optional.rs"]
mod optional;
#[path = "pk3_stream.rs"]
mod stream;
pub(crate) use stream::{Codec, MemberStream, Placement};
#[cfg(test)]
pub(crate) use stream::StreamStats;

const TAIL: u64 = 22 + u16::MAX as u64;
const MAX_DIRECTORY: u64 = 16 * 1024 * 1024;
/// Newlib (Vita), Linux and macOS all number ENODEV 19. The Vita reports it for a
/// descriptor opened before a PS-button suspend (D5 receiver logs, "os error 19").
const ENODEV: i32 = 19;

/// The pack's OS descriptor. Unit tests route its calls through a fault plan keyed by path.
pub(super) struct Handle {
    file: File,
    #[cfg(test)]
    fault: Option<(std::sync::Arc<faults::Plan>, u64)>,
}
impl Handle {
    pub fn open(path: &Path) -> io::Result<Self> {
        #[cfg(test)]
        let fault = faults::find(path);
        #[cfg(test)]
        if let Some(plan) = &fault { plan.on_open()?; }
        let file = File::open(path)?;
        Ok(Self {
            file,
            #[cfg(test)]
            fault: fault.map(|plan| { let generation = plan.generation(); (plan, generation) }),
        })
    }
    pub(super) fn plain(file: File) -> Self {
        Self { file, #[cfg(test)] fault: None }
    }
    fn seek(&mut self, pos: u64) -> io::Result<()> {
        #[cfg(test)]
        if let Some((plan, generation)) = &self.fault { plan.check(faults::Op::Seek, *generation, pos)?; }
        self.file.seek(SeekFrom::Start(pos)).map(drop)
    }
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        #[cfg(test)]
        if let Some((plan, generation)) = &self.fault {
            let at = self.file.stream_position()?;
            plan.check(faults::Op::Read, *generation, at)?;
        }
        #[cfg(test)]
        let at = if self.fault.is_some() { self.file.stream_position()? } else { 0 };
        #[cfg(test)]
        let bytes = match &self.fault {
            Some((plan, _)) => { let max = plan.max_read.load(std::sync::atomic::Ordering::SeqCst); if max > 0 && bytes.len() > max { &mut bytes[..max] } else { bytes } }
            None => bytes,
        };
        let count = self.file.read(bytes)?;
        #[cfg(test)]
        if let Some((plan, _)) = &self.fault { plan.record_read(at, count); plan.after_read(); }
        Ok(count)
    }
}

// Retain the local header and the start of its compressed payload across ZIP's
// small reads and virtual seeks. Large reads still go straight to the descriptor.
const READ_AHEAD: usize = 1024;
const SMALL_READ: usize = 512;
struct ReadAhead {
    start: u64,
    len: usize,
    bytes: Box<[u8]>,
}

/// Largest `load_read_window_kib` the renderer config accepts.
#[cfg_attr(not(feature = "vita_renderer"), allow(dead_code))]
pub(crate) const MAX_READ_WINDOW_KIB: u32 = 1024;

/// The bounded read window. One per thread, shared by every mounted pack on it: only the
/// most recent fill is kept, tagged with the reader that made it.
#[derive(Default)]
struct Window {
    /// `PackReader::id` of the fill; 0 when the window holds nothing.
    owner: u64,
    start: u64,
    fill: usize,
    bytes: Vec<u8>,
}
thread_local! {
    static WINDOW: RefCell<Window> = RefCell::new(Window::default());
    /// This thread's current load, from `NEXT_READER`: a member mark made in an earlier load
    /// never matches a later one.
    static LOAD_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
fn load_epoch() -> u64 {
    LOAD_EPOCH.try_with(|cell| {
        if cell.get() == 0 { cell.set(NEXT_READER.fetch_add(1, Relaxed)); }
        cell.get()
    }).unwrap_or(0)
}
static NEXT_READER: AtomicU64 = AtomicU64::new(1);

/// The single process-wide window slot: 0 when free, else the token of the thread holding it.
/// Bounds the total to one window however many threads load at once.
mod slot {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    static HOLDER: AtomicU64 = AtomicU64::new(0);
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    /// Gives the slot back if this thread exits while holding it.
    pub(super) struct Token(u64);
    impl Drop for Token {
        fn drop(&mut self) { let _ = HOLDER.compare_exchange(self.0, 0, SeqCst, SeqCst); }
    }
    thread_local! {
        static TOKEN: Token = Token(NEXT_TOKEN.fetch_add(1, SeqCst));
    }
    /// Take the slot for this thread, or confirm it already holds it.
    pub(super) fn acquire() -> bool {
        TOKEN.try_with(|token| {
            HOLDER.load(SeqCst) == token.0 || HOLDER.compare_exchange(0, token.0, SeqCst, SeqCst).is_ok()
        }).unwrap_or(false)
    }
    pub(super) fn release() {
        let _ = TOKEN.try_with(|token| HOLDER.compare_exchange(token.0, 0, SeqCst, SeqCst));
    }
}

/// A member read that had already delivered bytes when its descriptor had to be replaced.
/// Those bytes predate the new descriptor, so the member is read again from its start
/// (`Assets::read_limited`, the stream openers) and its CRC is checked against the fresh
/// descriptor only.
#[derive(Debug)]
pub(crate) struct MemberRestart;
impl std::fmt::Display for MemberRestart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PK3 descriptor replaced in the middle of a member read; read it again")
    }
}
impl std::error::Error for MemberRestart {}

/// True when `error` asks for the member read to start again (see [`MemberRestart`]).
pub(crate) fn is_member_restart(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<MemberRestart>()
        || cause.downcast_ref::<io::Error>().and_then(|e| e.get_ref()).is_some_and(|inner| inner.is::<MemberRestart>()))
}

/// Fills happen only while a load is running: a startup phase or a loading screen is open
/// on this thread. Reads during play take the original path and allocate nothing.
fn window_allowed() -> bool {
    crate::startup::in_phase() || crate::loading_screen::is_active()
}

/// End of this thread's load: free the window and the process-wide slot, and retire every
/// member mark made during the load. Called when the last load phase or loading screen of
/// this thread closes.
#[inline(never)]
pub(crate) fn release_read_window() {
    let _ = LOAD_EPOCH.try_with(|cell| cell.set(NEXT_READER.fetch_add(1, Relaxed)));
    free_window();
}
/// Free the window's buffer and the process-wide slot; a windowed reader that finds no load
/// running calls this.
fn free_window() {
    let _ = WINDOW.try_with(|cell| {
        if let Ok(mut window) = cell.try_borrow_mut() {
            if window.bytes.capacity() > 0 || window.owner != 0 {
                *window = Window::default();
            }
        }
    });
    slot::release();
}

/// Bytes the window buffer holds on this thread, for tests and the memory line.
pub(crate) fn read_window_bytes() -> usize {
    WINDOW.try_with(|cell| cell.borrow().bytes.capacity()).unwrap_or(0)
}

/// Per-thread pack read accounting: one bounded `load_read` line per outermost load phase or
/// loading screen. `elapsed_ms` is time spent inside pack file reads only.
pub(crate) mod read_stats {
    use std::cell::Cell;
    #[derive(Clone, Copy, Default)]
    struct Snapshot { calls: u64, bytes: u64, micros: u64, seeks: u64 }
    thread_local! {
        static IO: Cell<Snapshot> = const { Cell::new(Snapshot { calls: 0, bytes: 0, micros: 0, seeks: 0 }) };
        static REPORTED: Cell<Snapshot> = const { Cell::new(Snapshot { calls: 0, bytes: 0, micros: 0, seeks: 0 }) };
    }
    pub(super) fn note_read(bytes: usize, micros: u64) {
        let _ = IO.try_with(|cell| {
            let mut s = cell.get();
            s.calls += 1;
            s.bytes += bytes as u64;
            s.micros += micros;
            cell.set(s);
        });
    }
    pub(super) fn note_seek() {
        let _ = IO.try_with(|cell| {
            let mut s = cell.get();
            s.seeks += 1;
            cell.set(s);
        });
    }
    /// Pack file reads on this thread so far: (calls, bytes).
    #[cfg(test)]
    pub(crate) fn totals() -> (u64, u64) {
        IO.try_with(|cell| { let s = cell.get(); (s.calls, s.bytes) }).unwrap_or_default()
    }
    /// The reads since the previous report, then the running byte total. Nothing is printed
    /// for a slice without reads.
    pub(crate) fn report(scope: &str) {
        let Ok(now) = IO.try_with(Cell::get) else { return };
        let before = REPORTED.try_with(|cell| cell.replace(now)).unwrap_or_default();
        let calls = now.calls.saturating_sub(before.calls);
        if calls == 0 { return; }
        eprintln!("[lg/startup] load_read scope={scope} calls={calls} bytes={} seeks={} elapsed_ms={:.3} total_bytes={} window_kib={}",
            now.bytes.saturating_sub(before.bytes), now.seeks.saturating_sub(before.seeks),
            now.micros.saturating_sub(before.micros) as f64 / 1000., now.bytes, super::read_window_bytes() / 1024);
    }
}

pub(super) struct PackReader {
    file: Handle,
    /// The pack to reopen after ENODEV (`pk3_reopen_on_enodev`). None keeps the original I/O path.
    reopen: Option<PathBuf>,
    mounted_mtime: Option<SystemTime>,
    len: u64,
    pos: u64,
    file_pos: u64,
    tail_start: u64,
    tail: Vec<u8>,
    directory_start: u64,
    directory: Vec<u8>,
    read_ahead: Option<ReadAhead>,
    /// Tags this reader's fills of the shared window. A new descriptor gets a new id.
    id: u64,
    /// Local header offset and load epoch of the member this reader has been delivering
    /// payload bytes from, on the current descriptor. Set only when the member table is known
    /// (window on), whether or not the directory is cached; cleared at each member's local
    /// header and by a reopen.
    delivered: Option<(u64, u64)>,
    /// Largest window fill in bytes; 0 keeps the original read path.
    window_size: usize,
    /// Sorted local-header offsets of every member, set once the mount has resolved them
    /// (window on). They mark member operations for the reopen check on every such pack.
    /// Window fills also need each member's end: the next start, or `directory_start` for the
    /// last one, so only a pack with a cached directory has extents (`member_record`).
    member_starts: Arc<OnceLock<Box<[u64]>>>,
    #[cfg(test)]
    pub reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}
impl PackReader {
    #[cfg(test)]
    pub fn new(file: File) -> io::Result<Self> {
        Self::with(Handle::plain(file), None)
    }
    /// Open `path` for a streamed entry; `reopen` arms the ENODEV recovery.
    pub fn open(path: &Path, reopen: bool) -> io::Result<Self> {
        Self::with(Handle::open(path)?, reopen.then(|| path.to_path_buf()))
    }
    pub fn with(file: Handle, reopen: Option<PathBuf>) -> io::Result<Self> {
        let stat = file.file.metadata()?;
        let len = stat.len();
        let mounted_mtime = reopen.as_ref().and_then(|_| stat.modified().ok());
        let mut reader = Self {
            file, reopen, mounted_mtime, len, pos: 0, file_pos: u64::MAX,
            tail_start: len.saturating_sub(TAIL),
            tail: Vec::new(), directory_start: 0, directory: Vec::new(),
            read_ahead: None,
            id: NEXT_READER.fetch_add(1, Relaxed),
            delivered: None,
            window_size: 0,
            member_starts: Arc::default(),
            #[cfg(test)]
            reads: Default::default(),
        };
        reader.seek_file(reader.tail_start)?;
        reader.tail = reader.read_region((len - reader.tail_start) as usize)?;
        // Unusual/ZIP64 archives still go through zip's original parser. Only
        // cache a bounded ZIP32 directory with an unambiguous terminal footer.
        if let Some(end) = reader.tail.windows(4).rposition(|b| b == b"PK\x05\x06") {
            let footer = &reader.tail[end..];
            if footer.len() >= 22 && footer.len() == 22 + u16_at(footer, 20) as usize {
                let size = u32_at(footer, 12) as u64;
                let offset = u32_at(footer, 16);
                let end_pos = reader.tail_start + end as u64;
                let zip64 = u16_at(footer, 10) == u16::MAX || offset == u32::MAX
                    || size == u32::MAX as u64
                    || (end >= 20 && &reader.tail[end - 20..end - 16] == b"PK\x06\x07");
                if !zip64 && size <= MAX_DIRECTORY && size <= end_pos
                    && offset as u64 <= end_pos - size {
                    reader.directory_start = end_pos - size;
                    reader.seek_file(reader.directory_start)?;
                    reader.directory = reader.read_region(size as usize)?;
                }
            }
        }
        Ok(reader)
    }
    fn file_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        #[cfg(test)]
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let started = std::time::Instant::now();
        let count = self.file.read(bytes)?;
        read_stats::note_read(count, started.elapsed().as_micros() as u64);
        self.file_pos += count as u64;
        Ok(count)
    }
    fn seek_file(&mut self, pos: u64) -> io::Result<()> {
        if self.file_pos != pos {
            read_stats::note_seek();
            self.file.seek(pos)?;
            self.file_pos = pos;
        }
        Ok(())
    }
    fn read_region(&mut self, len: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; len];
        let mut done = 0;
        while done < len {
            match self.file_read(&mut bytes[done..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
        Ok(bytes)
    }
}
impl Read for PackReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() { return Ok(0); }
        // zip opens every member read with its local header signature: a new member operation.
        let member = self.member_header(self.pos);
        if member == Some(self.pos) {
            self.delivered = None;
        }
        let cached = if self.pos >= self.directory_start
            && self.pos - self.directory_start < self.directory.len() as u64 {
            Some((&self.directory, self.directory_start))
        } else if self.pos >= self.tail_start && self.pos < self.len {
            Some((&self.tail, self.tail_start))
        } else { None };
        let count = if let Some((bytes, start)) = cached {
            let offset = (self.pos - start) as usize;
            let count = output.len().min(bytes.len() - offset);
            output[..count].copy_from_slice(&bytes[offset..offset + count]);
            count
        } else {
            let count = self.read_payload(output)?;
            // The cached tail and directory are compared on every reopen; payload is not.
            if let (true, Some(start)) = (count > 0, member) {
                self.delivered = Some((start, load_epoch()));
            }
            count
        };
        self.pos += count as u64;
        Ok(count)
    }
}
impl PackReader {
    fn read_payload(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.window_size > 0 {
            if let Some(count) = self.read_windowed(output)? {
                return Ok(count);
            }
        }
        // A short hit must not split a large inflater refill into tiny reads.
        if output.len() > SMALL_READ {
            return self.read_physical(output);
        }
        if let Some(mut buffer) = self.read_ahead.take() {
            if let Some(offset) = self.pos.checked_sub(buffer.start).filter(|&i| i < buffer.len as u64) {
                let offset = offset as usize;
                let count = output.len().min(buffer.len - offset);
                output[..count].copy_from_slice(&buffer.bytes[offset..offset + count]);
                self.read_ahead = Some(buffer);
                return Ok(count);
            }
            buffer.start = self.pos;
            buffer.len = 0;
            // With the window on, every read stays inside the current member's record.
            let limit = match self.window_size {
                0 => READ_AHEAD,
                _ => self.member_end(self.pos).map_or(READ_AHEAD, |end| (end - self.pos).min(READ_AHEAD as u64) as usize),
            };
            let result = self.read_physical(&mut buffer.bytes[..limit]);
            let result = result.map(|available| {
                buffer.len = available;
                let count = output.len().min(available);
                output[..count].copy_from_slice(&buffer.bytes[..count]);
                count
            });
            self.read_ahead = Some(buffer);
            return result;
        }
        self.read_physical(output)
    }

    /// The record [start, end) of the member whose local record holds `pos`, when the mount
    /// resolved the members, the cached directory bounds the last one and `pos` lies inside one.
    fn member_record(&self, pos: u64) -> Option<(u64, u64)> {
        if self.directory.is_empty() {
            return None;
        }
        let starts = self.member_starts.get()?;
        let next = starts.partition_point(|&start| start <= pos);
        if next == 0 {
            return None;
        }
        let end = starts.get(next).copied().unwrap_or(self.directory_start).min(self.len);
        (pos < end).then_some((starts[next - 1], end))
    }
    fn member_end(&self, pos: u64) -> Option<u64> {
        self.member_record(pos).map(|(_, end)| end)
    }
    /// Local header offset of the member operation that `pos` belongs to. Without a cached
    /// directory the last member has no known end: the last header at or before `pos` stands
    /// in, which can only ask for a restart that was not needed, never miss one.
    fn member_header(&self, pos: u64) -> Option<u64> {
        if !self.directory.is_empty() {
            return self.member_record(pos).map(|(start, _)| start);
        }
        let starts = self.member_starts.get()?;
        starts.partition_point(|&start| start <= pos).checked_sub(1).map(|i| starts[i])
    }

    /// Serve `output` from the window, refilling it first when that is worth a read. `None`
    /// sends the request down the original path: no load running, no known member at this
    /// position, or a request that one direct read covers as well.
    #[inline(never)]
    fn read_windowed(&mut self, output: &mut [u8]) -> io::Result<Option<usize>> {
        if !window_allowed() {
            free_window();
            return Ok(None);
        }
        let pos = self.pos;
        let copy = |id: u64, window: &Window, output: &mut [u8]| {
            let offset = pos.checked_sub(window.start).filter(|&o| window.owner == id && o < window.fill as u64)?;
            let offset = offset as usize;
            let count = output.len().min(window.fill - offset);
            output[..count].copy_from_slice(&window.bytes[offset..offset + count]);
            Some(count)
        };
        let id = self.id;
        if let Some(count) = WINDOW.with(|cell| copy(id, &cell.borrow(), output)) {
            return Ok(Some(count));
        }
        if output.len() >= self.window_size {
            return Ok(None);
        }
        let Some(end) = self.member_end(pos) else { return Ok(None) };
        let want = (self.window_size as u64).min(end - pos) as usize;
        if want <= output.len() || !slot::acquire() {
            return Ok(None);
        }
        // Take the buffer out while the pack reads into it; it keeps its allocation.
        let mut bytes = WINDOW.with(|cell| std::mem::take(&mut *cell.borrow_mut()).bytes);
        if bytes.len() < self.window_size {
            bytes = vec![0; self.window_size];
        }
        let (mut done, mut restarts, mut fill_id) = (0, 0, self.id);
        let mut result = Ok(());
        while done < want {
            match self.read_physical_at(pos + done as u64, &mut bytes[done..want]) {
                Ok(0) => break,
                // The descriptor was replaced inside that read: its bytes are fresh, the ones
                // before it are not. Fill again from the start on the new descriptor.
                Ok(_) if self.id != fill_id && done > 0 => {
                    restarts += 1;
                    fill_id = self.id;
                    done = 0;
                    if restarts > 2 {
                        result = Err(io::Error::other(MemberRestart));
                        break;
                    }
                }
                Ok(n) => { fill_id = self.id; done += n; }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => { result = Err(e); break; }
            }
        }
        let id = self.id;
        let window = Window { owner: if result.is_ok() { id } else { 0 }, start: pos, fill: done, bytes };
        let count = WINDOW.with(|cell| {
            *cell.borrow_mut() = window;
            copy(id, &cell.borrow(), output)
        });
        result?;
        Ok(count)
    }

    fn read_physical(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.read_physical_at(self.pos, output)
    }

    fn read_physical_at(&mut self, at: u64, output: &mut [u8]) -> io::Result<usize> {
        match self.physical_read(at, output) {
            Ok(count) => Ok(count),
            Err((op, error)) => self.reopen_and_retry(at, output, op, error),
        }
    }

    fn physical_read(&mut self, at: u64, output: &mut [u8]) -> Result<usize, (&'static str, io::Error)> {
        self.seek_file(at).map_err(|e| ("seek", e))?;
        self.file_read(output).map_err(|e| ("read", e))
    }
    /// One recovery per failing read: a stale descriptor (ENODEV) is replaced by a fresh one on
    /// the same, unchanged pack, then the seek and read are repeated once at the same offset.
    /// Any other error, a second failure or a changed pack is returned to the caller. When this
    /// reader already delivered payload of the member at `at` in the current load, by any
    /// path, the read returns [`MemberRestart`] instead of mixing those older bytes with fresh
    /// ones.
    #[inline(never)]
    #[cold]
    fn reopen_and_retry(&mut self, at: u64, output: &mut [u8], op: &'static str, error: io::Error)
        -> io::Result<usize> {
        if self.reopen.is_none() || error.raw_os_error() != Some(ENODEV) {
            return Err(error);
        }
        // The kernel cursor of the failed descriptor is unknown: force the next seek.
        self.file_pos = u64::MAX;
        let path = self.reopen.clone().unwrap();
        let offset = at;
        let started = std::time::Instant::now();
        let served = self.delivered.is_some_and(|(start, epoch)| epoch == load_epoch()
            && self.member_header(at) == Some(start));
        let result = self.reopen_same_pack(&path).and_then(|()| match served {
            true => Err(io::Error::other(MemberRestart)),
            false => self.physical_read(at, output).map_err(|(_, e)| e),
        });
        // The reopen rereads the pack's tail and central directory: `ms` prices the hitch and
        // `thread` tells the mounted readers from the film stream worker.
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let current = std::thread::current();
        let thread = current.name().unwrap_or("unnamed");
        let restart = result.as_ref().err().and_then(|e| e.get_ref()).is_some_and(|e| e.is::<MemberRestart>());
        let line = match &result {
            Ok(bytes) => format!("[lg/pk3] reopen pack={} thread={thread} op={op} offset={offset} errno={ENODEV} outcome=ok bytes={bytes} ms={ms:.1}\n",
                path.display()),
            Err(_) if restart => format!("[lg/pk3] reopen pack={} thread={thread} op={op} offset={offset} errno={ENODEV} outcome=restart-member ms={ms:.1}\n",
                path.display()),
            Err(e) => format!("[lg/pk3] reopen pack={} thread={thread} op={op} offset={offset} errno={ENODEV} outcome=failed error={e} ms={ms:.1}\n",
                path.display()),
        };
        crate::logging::write_record(crate::logging::Stream::Err, line.as_bytes());
        #[cfg(test)]
        if let Some((plan, _)) = &self.file.fault { plan.record_reopen(op, offset, result.is_ok() || restart); }
        result
    }
    /// Retain the mounted length, footer and cached directory. Only a pack without a
    /// cached directory also needs a matching modification time: the cached bytes cover
    /// the others, and a system clock or time zone change during a suspend must not
    /// refuse an unchanged pack.
    fn reopen_same_pack(&mut self, path: &Path) -> io::Result<()> {
        let mut fresh = Handle::open(path)?;
        let changed = || io::Error::new(io::ErrorKind::InvalidData,
            "PK3 changed on disk since it was mounted; relaunch to use it");
        let stat = fresh.file.metadata()?;
        let mtime = stat.modified().ok();
        if stat.len() != self.len
            || (self.directory.is_empty() && (mtime.is_none() || mtime != self.mounted_mtime)) {
            return Err(changed());
        }
        if !same_bytes(&mut fresh, self.tail_start, &self.tail)?
            || !same_bytes(&mut fresh, self.directory_start, &self.directory)? {
            return Err(changed());
        }
        self.file = fresh;
        self.file_pos = u64::MAX;
        // Nothing read through the old descriptor may be served again: a new id orphans its
        // window fill, the small read-ahead starts empty, and no member counts as delivered.
        self.id = NEXT_READER.fetch_add(1, Relaxed);
        self.delivered = None;
        if let Some(buffer) = &mut self.read_ahead { buffer.len = 0; }
        Ok(())
    }
}
fn same_bytes(file: &mut Handle, start: u64, expected: &[u8]) -> io::Result<bool> {
    if expected.is_empty() { return Ok(true); }
    file.seek(start)?;
    let mut chunk = vec![0; expected.len().min(64 * 1024)];
    let mut done = 0;
    while done < expected.len() {
        let want = (expected.len() - done).min(chunk.len());
        match file.read(&mut chunk[..want]) {
            Ok(0) => return Ok(false),
            Ok(n) if chunk[..n] != expected[done..done + n] => return Ok(false),
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}
impl Seek for PackReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let pos = match from {
            SeekFrom::Start(pos) => pos as i128,
            SeekFrom::Current(delta) => self.pos as i128 + delta as i128,
            SeekFrom::End(delta) => self.len as i128 + delta as i128,
        };
        if !(0..=u64::MAX as i128).contains(&pos) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.pos = pos as u64;
        Ok(self.pos)
    }
}
fn u16_at(b: &[u8], i: usize) -> u16 { u16::from_le_bytes(b[i..i + 2].try_into().unwrap()) }
fn u32_at(b: &[u8], i: usize) -> u32 { u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) }

pub(super) struct Metadata {
    pub name: String,
    pub size: u64,
    pub crc: u32,
    #[cfg(test)]
    pub compressed_size: u64,
    /// Local header offset in the file, including any bytes prepended to the archive.
    pub header_start: u64,
    #[cfg(test)]
    pub central_start: u64,
}
// Return None for encodings/ZIP64 that need zip's full metadata handling.
fn metadata(reader: &PackReader) -> Option<Vec<Metadata>> {
    let mut bytes = reader.directory.as_slice();
    let mut entries = Vec::new();
    while !bytes.is_empty() {
        if bytes.len() < 46 || &bytes[..4] != b"PK\x01\x02" { return None; }
        let flags = u16_at(bytes, 8);
        let size = u32_at(bytes, 24);
        let compressed_size = u32_at(bytes, 20);
        let offset = u32_at(bytes, 42);
        let name_len = u16_at(bytes, 28) as usize;
        let len = 46 + name_len + u16_at(bytes, 30) as usize + u16_at(bytes, 32) as usize;
        if len > bytes.len() || flags & 1 != 0
            || !matches!(u16_at(bytes, 10), 0 | 8)
            || [size, compressed_size, offset].contains(&u32::MAX) { return None; }
        let raw = &bytes[46..46 + name_len];
        let name = if flags & (1 << 11) != 0 {
            String::from_utf8_lossy(raw).into_owned()
        } else if raw.is_ascii() {
            String::from_utf8(raw.to_vec()).ok()?
        } else { return None; };
        // ZIP64 extra fields can override otherwise ordinary 32-bit fields.
        let mut extra = &bytes[46 + name_len..46 + name_len + u16_at(bytes, 30) as usize];
        while extra.len() >= 4 {
            let n = u16_at(extra, 2) as usize;
            if matches!(u16_at(extra, 0), 1 | 0x9901) || n + 4 > extra.len() { return None; }
            extra = &extra[n + 4..];
        }
        entries.push(Metadata {
            name, size: size as u64, crc: u32_at(bytes, 16),
            #[cfg(test)] compressed_size: compressed_size as u64,
            header_start: offset as u64,
            #[cfg(test)] central_start: reader.directory_start + (reader.directory.len() - bytes.len()) as u64,
        });
        bytes = &bytes[len..];
    }
    Some(entries)
}
#[cfg(test)]
pub(super) fn open(file: File) -> Result<(ZipArchive<PackReader>, Vec<Metadata>)> {
    open_reader(PackReader::new(file)?)
}
/// Mount `path` from its already opened descriptor; `reopen` arms the ENODEV recovery.
#[cfg(test)]
pub(super) fn open_mounted(file: Handle, path: &Path, reopen: bool)
    -> Result<(ZipArchive<PackReader>, Vec<Metadata>)> {
    open_mounted_configured(file, path, reopen, false, 0)
}

/// `window` is the largest read-window fill in bytes (`load_read_window_kib`); 0 keeps the
/// original read path. With a window, `buffered` (`load_pk3_buffer`) still applies to the
/// reads the window declines.
pub(super) fn open_mounted_configured(file: Handle, path: &Path, reopen: bool, buffered: bool, window: usize)
    -> Result<(ZipArchive<PackReader>, Vec<Metadata>)> {
    let mut reader = PackReader::with(file, reopen.then(|| path.to_path_buf()))?;
    reader.window_size = window;
    if buffered {
        reader.read_ahead = Some(ReadAhead { start: 0, len: 0, bytes: vec![0; READ_AHEAD].into_boxed_slice() });
    }
    open_reader(reader)
}
#[cfg(test)]
pub(super) fn open_counted(file: File) -> Result<(ZipArchive<PackReader>, Vec<Metadata>, usize)> {
    let reader = PackReader::new(file)?;
    let reads = reader.reads.clone();
    let (pack, entries) = open_reader(reader)?;
    Ok((pack, entries, reads.load(std::sync::atomic::Ordering::Relaxed)))
}
pub(super) fn open_optional(file: Handle) -> Result<ZipArchive<PackReader>> {
    optional::open(PackReader::with(file, None)?)
}

/// A save catalog needs central CRC/size and ZIP's original name decoding,
/// never a crypto reader or decompressed payload.
pub(super) fn optional_metadata(file: Handle) -> Result<Vec<Metadata>> {
    optional::metadata(PackReader::with(file, None)?)
}

fn entry_metadata(e: &zip::read::ZipFile<'_>) -> Metadata {
    Metadata {
        name: e.name().to_owned(), size: e.size(), crc: e.crc32(),
        #[cfg(test)] compressed_size: e.compressed_size(),
        header_start: e.header_start(),
        #[cfg(test)] central_start: e.central_header_start(),
    }
}

fn open_reader(reader: PackReader) -> Result<(ZipArchive<PackReader>, Vec<Metadata>)> {
    let window = reader.window_size > 0;
    let (directory_empty, directory_start) = (reader.directory.is_empty(), reader.directory_start);
    let member_starts = Arc::clone(&reader.member_starts);
    let cached = metadata(&reader);
    let mut pack = ZipArchive::new(reader)?;
    let entries = if let Some(mut entries) = cached.filter(|e| e.len() == pack.len()) {
        // The central directory's offsets are relative to the archive, not the file.
        for entry in &mut entries { entry.header_start += pack.offset(); }
        entries
    } else {
        (0..pack.len()).map(|i| {
            let e = pack.by_index(i)?;
            Ok(entry_metadata(&e))
        }).collect::<Result<Vec<_>>>()?
    };
    ensure!(entries.len() == pack.len(), "PK3 metadata count mismatch");
    // Every windowed pack gets the header table, so a reopen after delivered payload restarts
    // the member. Only a pack whose central directory is cached has a known end for its last
    // member, and only that one fills the window (`member_record`).
    if window {
        let mut starts = entries.iter().map(|entry| entry.header_start)
            .filter(|&start| directory_empty || start < directory_start).collect::<Vec<_>>();
        starts.sort_unstable();
        starts.dedup();
        let _ = member_starts.set(starts.into_boxed_slice());
    }
    Ok((pack, entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn zip64_reopen_requires_unchanged_stat_even_with_identical_tail() -> Result<()> {
        use std::{fs, time::{Duration, UNIX_EPOCH}};

        let temp = crate::config_input::TestDir::new("reopen-zip64");
        let path = temp.0.join("zip64.pk3");
        let mut writer = zip::ZipWriter::new(File::create(&path)?);
        writer.start_file("payload.bin", zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Stored))?;
        writer.write_all(&vec![b'a'; 100_000])?;
        for index in 0..u16::MAX as usize {
            writer.add_directory(format!("dir{index}/"), zip::write::FileOptions::default())?;
        }
        let file = writer.finish()?;
        let mounted_at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        file.set_modified(mounted_at)?;
        drop(file);

        let original = fs::read(&path)?;
        let plan = faults::install(&path);
        let mut reader = PackReader::open(&path, true)?;
        assert!(reader.directory.is_empty());
        let mut payload = [0; 1];
        reader.seek(SeekFrom::Start(10_000))?;
        plan.suspend();
        reader.read_exact(&mut payload)?;
        assert_eq!(payload, [b'a']);

        let mut replacement = original.clone();
        replacement[10_001] = b'b';
        assert_eq!(original.len(), replacement.len());
        assert_eq!(original[reader.tail_start as usize..], replacement[reader.tail_start as usize..]);
        let next = temp.0.join("replacement.pk3");
        fs::write(&next, replacement)?;
        File::open(&next)?.set_modified(mounted_at + Duration::from_secs(60))?;
        fs::rename(next, &path)?;
        plan.suspend();
        let error = reader.read_exact(&mut payload).unwrap_err();
        assert!(error.to_string().contains("changed on disk"), "{error}");
        assert_eq!(payload, [b'a']);
        Ok(())
    }

    // The optional 1 KiB read-ahead keeps nothing from the old descriptor: a reopen made by a
    // large read empties it, so a later small read in its old range sees the pack as it is now.
    #[test]
    fn a_reopen_empties_the_small_read_ahead() -> Result<()> {
        let temp = crate::config_input::TestDir::new("reopen-read-ahead");
        let path = temp.0.join("small.pk3");
        let mut writer = zip::ZipWriter::new(File::create(&path)?);
        writer.start_file("payload.bin", zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Stored))?;
        writer.write_all(&(0..200_000u32).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>())?;
        drop(writer.finish()?);
        let plan = faults::install(&path);
        let mut reader = PackReader::open(&path, true)?;
        assert!(!reader.directory.is_empty());
        reader.read_ahead = Some(ReadAhead { start: 0, len: 0, bytes: vec![0; READ_AHEAD].into_boxed_slice() });
        let (at, mut small) = (1_000, [0; 8]);
        reader.seek(SeekFrom::Start(at))?;
        reader.read_exact(&mut small)?;
        let before = small;
        let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
        file.seek(SeekFrom::Start(at))?;
        file.write_all(&[before[0] ^ 0xff])?;
        drop(file);
        plan.suspend();
        let mut large = vec![0; 4096];
        reader.seek(SeekFrom::Start(50_000))?;
        reader.read_exact(&mut large)?;
        assert_eq!(plan.reopens.lock().unwrap().len(), 1);
        reader.seek(SeekFrom::Start(at))?;
        reader.read_exact(&mut small)?;
        assert_eq!(small[0], before[0] ^ 0xff, "a small read after the reopen comes from the new descriptor");
        assert_eq!(small[1..], before[1..]);
        Ok(())
    }

    #[test]
    fn a_cached_directory_pack_reopens_when_only_its_modification_time_moved() -> Result<()> {
        use std::time::{Duration, UNIX_EPOCH};

        // A clock or time zone change during a suspend can move the reported mtime of an
        // unchanged pack; with a cached directory the bytes decide, not the time.
        let temp = crate::config_input::TestDir::new("reopen-mtime");
        let path = temp.0.join("small.pk3");
        let mut writer = zip::ZipWriter::new(File::create(&path)?);
        writer.start_file("payload.bin", zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Stored))?;
        writer.write_all(&vec![b'a'; 100_000])?;
        let file = writer.finish()?;
        let mounted_at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        file.set_modified(mounted_at)?;
        drop(file);

        let plan = faults::install(&path);
        let mut reader = PackReader::open(&path, true)?;
        assert!(!reader.directory.is_empty());
        let mut payload = [0; 1];
        reader.seek(SeekFrom::Start(10_000))?;
        File::open(&path)?.set_modified(mounted_at + Duration::from_secs(3_600))?;
        plan.suspend();
        reader.read_exact(&mut payload)?;
        assert_eq!(payload, [b'a']);
        Ok(())
    }

    #[test]
    fn cp437_metadata_uses_zip_fallback_and_corrupt_directories_still_fail() -> Result<()> {
        let path = std::env::temp_dir().join(format!("lg-pk3-cp437-{}.zip", std::process::id()));
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        writer.start_file("cafe.tga", zip::write::FileOptions::default())?;
        writer.write_all(b"pixels")?;
        let mut bytes = writer.finish()?.into_inner();
        let central = bytes.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
        bytes[central + 46 + 3] = 0x82; // CP437 é, with the UTF-8 flag unset.
        bytes[30 + 3] = 0x82;
        std::fs::write(&path, &bytes)?;
        let reader = PackReader::new(File::open(&path)?)?;
        assert!(metadata(&reader).is_none());
        let (mut pack, entries) = open_reader(reader)?;
        assert_eq!(entries[0].name, "café.tga");
        let mut payload = Vec::new();
        pack.by_index(0)?.read_to_end(&mut payload)?;
        assert_eq!(payload, b"pixels");
        drop(pack);
        bytes[central] = 0;
        std::fs::write(&path, bytes)?;
        assert!(ZipArchive::new(File::open(&path)?).is_err());
        assert!(open(File::open(&path)?).is_err());
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn buffered_directory_preserves_prepended_comments_duplicates_and_zip64() -> Result<()> {
        let path = std::env::temp_dir().join(format!("lg-pk3-{}.zip", std::process::id()));
        for zip64 in [false, true] {
            let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
            writer.set_comment("footer with a comment");
            for name in ["dir/", "same", "same", "textures/é.tga"] {
                writer.start_file(name, zip::write::FileOptions::default().large_file(zip64))?;
                writer.write_all(b"payload")?;
            }
            let bytes = writer.finish()?.into_inner();
            std::fs::write(&path, [b"prepended".as_slice(), &bytes].concat())?;
            let mut original = ZipArchive::new(File::open(&path)?)?;
            let reader = PackReader::new(File::open(&path)?)?;
            let reads = reader.reads.clone();
            let (mut buffered, entries) = open_reader(reader)?;
            if !zip64 { assert!(reads.load(std::sync::atomic::Ordering::Relaxed) <= 2); }
            for (i, metadata) in entries.iter().enumerate() {
                let old = original.by_index(i)?;
                let mut new = buffered.by_index(i)?;
                assert_eq!(metadata.name, old.name());
                assert_eq!((metadata.size, metadata.crc, metadata.compressed_size, metadata.header_start, metadata.central_start),
                    (old.size(), old.crc32(), old.compressed_size(), old.header_start(), old.central_header_start()));
                let mut payload = Vec::new();
                new.read_to_end(&mut payload)?;
                assert_eq!(payload, b"payload");
            }
        }
        std::fs::write(&path, b"PK\x05\x06broken")?;
        assert!(open(File::open(&path)?).is_err());
        std::fs::remove_file(path)?;
        Ok(())
    }
}

/// Test-only fault plan: simulated PS-button suspends make every descriptor opened before them
/// fail at the chosen calls, the way the Vita reports ENODEV for pre-suspend descriptors.
#[cfg(test)]
pub(super) mod faults {
    use std::{io, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize,
        Ordering::SeqCst}, Arc, Mutex}};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Op { Seek, Read }
    pub struct Plan {
        generation: AtomicU64,
        /// errno a stale descriptor returns (ENODEV by default).
        pub errno: AtomicI32,
        pub stale_seek: AtomicBool,
        pub stale_read: AtomicBool,
        /// Every open and every call fails with `errno`: the mount itself is gone.
        pub persistent: AtomicBool,
        /// Suspend after this many more successful reads; 0 disarms.
        pub suspend_after_reads: AtomicUsize,
        pub opens: AtomicUsize,
        pub seeks: AtomicUsize,
        pub reads: AtomicUsize,
        pub failures: Mutex<Vec<(Op, u64)>>,
        pub reopens: Mutex<Vec<(&'static str, u64, bool)>>,
        /// Offset and length of every successful descriptor read.
        pub reads_at: Mutex<Vec<(u64, usize)>>,
        /// Largest byte count one descriptor read returns; 0 leaves reads whole.
        pub max_read: AtomicUsize,
        /// Runs once when `suspend_after_reads` fires, before the next call sees the suspend:
        /// the test changes the pack on disk between two reads of one fill.
        pub on_suspend: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }
    static PLANS: Mutex<Vec<(PathBuf, Arc<Plan>)>> = Mutex::new(Vec::new());
    pub fn install(path: &Path) -> Arc<Plan> {
        let plan = Arc::new(Plan {
            generation: AtomicU64::new(0), errno: AtomicI32::new(super::ENODEV),
            stale_seek: AtomicBool::new(true), stale_read: AtomicBool::new(true),
            persistent: AtomicBool::new(false), suspend_after_reads: AtomicUsize::new(0),
            opens: AtomicUsize::new(0), seeks: AtomicUsize::new(0), reads: AtomicUsize::new(0),
            failures: Mutex::new(Vec::new()), reopens: Mutex::new(Vec::new()),
            reads_at: Mutex::new(Vec::new()),
            max_read: AtomicUsize::new(0), on_suspend: Mutex::new(None),
        });
        let mut plans = PLANS.lock().unwrap();
        plans.retain(|(p, _)| p != path);
        plans.push((path.to_path_buf(), plan.clone()));
        plan
    }
    pub(super) fn find(path: &Path) -> Option<Arc<Plan>> {
        PLANS.lock().unwrap().iter().find(|(p, _)| p == path).map(|(_, plan)| plan.clone())
    }
    impl Plan {
        pub fn suspend(&self) { self.generation.fetch_add(1, SeqCst); }
        pub fn generation(&self) -> u64 { self.generation.load(SeqCst) }
        fn error(&self) -> io::Error { io::Error::from_raw_os_error(self.errno.load(SeqCst)) }
        pub(super) fn on_open(&self) -> io::Result<()> {
            if self.persistent.load(SeqCst) { return Err(self.error()); }
            self.opens.fetch_add(1, SeqCst);
            Ok(())
        }
        pub(super) fn check(&self, op: Op, opened: u64, at: u64) -> io::Result<()> {
            let stale = opened < self.generation() && match op {
                Op::Seek => self.stale_seek.load(SeqCst),
                Op::Read => self.stale_read.load(SeqCst),
            };
            if stale || self.persistent.load(SeqCst) {
                self.failures.lock().unwrap().push((op, at));
                return Err(self.error());
            }
            match op { Op::Seek => &self.seeks, Op::Read => &self.reads }.fetch_add(1, SeqCst);
            Ok(())
        }
        pub(super) fn after_read(&self) {
            let mut left = self.suspend_after_reads.load(SeqCst);
            while left > 0 {
                match self.suspend_after_reads.compare_exchange(left, left - 1, SeqCst, SeqCst) {
                    Ok(_) => {
                        if left == 1 {
                            if let Some(hook) = self.on_suspend.lock().unwrap().take() { hook(); }
                            self.suspend();
                        }
                        break;
                    }
                    Err(actual) => left = actual,
                }
            }
        }
        pub(super) fn record_read(&self, at: u64, count: usize) {
            self.reads_at.lock().unwrap().push((at, count));
        }
        pub(super) fn record_reopen(&self, op: &'static str, offset: u64, ok: bool) {
            self.reopens.lock().unwrap().push((op, offset, ok));
        }
    }
}
