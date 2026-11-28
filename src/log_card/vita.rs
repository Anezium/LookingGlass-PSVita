use super::{valid_path, Buffer, GAP_MAX, PENDING_LIMIT};
use std::{
    ffi::{c_char, c_void, CString},
    io::{self, Write},
    sync::{atomic::{AtomicBool, Ordering}, Mutex, MutexGuard},
    time::Instant,
};

const CONFIG_BUFFER: usize = 16 * 1024;
// VitaSDK psp2common/kernel/iofilemgr.h.
const CREATE_NEW: i32 = 0x0002 | 0x0200 | 0x0800; // WRONLY | CREAT | EXCL

extern "C" {
    fn __real__write_r(reent: *mut c_void, fd: i32, bytes: *const u8, len: usize) -> isize;
    fn __real__exit(status: i32) -> !;
    fn sceIoOpen(path: *const c_char, flags: i32, mode: i32) -> i32;
    fn sceIoWrite(fd: i32, bytes: *const u8, len: usize) -> i32;
    fn sceIoSyncByFd(fd: i32, flag: i32) -> i32;
    fn sceIoClose(fd: i32) -> i32;
}

struct CardFile(i32);

impl CardFile {
    fn open(path: &str) -> io::Result<Self> {
        // Bypass newlib's path normalization as well as its descriptor table.
        let path = CString::new(path.replacen("ux0:", "ux0:/", 1))?;
        let fd = unsafe { sceIoOpen(path.as_ptr(), CREATE_NEW, 0o600) };
        status(fd).map(|()| Self(fd))
    }

    fn sync(&self) -> io::Result<()> {
        status(unsafe { sceIoSyncByFd(self.0, 0) })
    }

    fn close(self) -> io::Result<()> {
        status(unsafe { sceIoClose(self.0) })
    }
}

fn status(code: i32) -> io::Result<()> {
    if code < 0 {
        return Err(io::Error::other(format!("Vita I/O error {:#010x}", code as u32)));
    }
    Ok(())
}

impl Write for CardFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = unsafe { sceIoWrite(self.0, bytes.as_ptr(), bytes.len()) };
        status(n).map(|()| n as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(()) // Direct sceIoWrite. We sync the card explicitly.
    }
}

enum Capture {
    Off,
    Config(Buffer),
    On(Buffer),
}

static CAPTURING: AtomicBool = AtomicBool::new(false);
static CAPTURE: Mutex<Capture> = Mutex::new(Capture::Off);

// Only flushers take this mutex. Writers can continue filling CAPTURE while
// the staged bytes are on their way to the card.
struct CardIo {
    file: Option<CardFile>,
    ready: Vec<u8>,
}

static CARD_IO: Mutex<CardIo> = Mutex::new(CardIo { file: None, ready: Vec::new() });

fn capture() -> MutexGuard<'static, Capture> {
    CAPTURE.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) fn begin_config() {
    let mut bytes = Buffer::new();
    if bytes.reserve(CONFIG_BUFFER).is_ok() {
        *capture() = Capture::Config(bytes);
        CAPTURING.store(true, Ordering::Release);
    }
}

pub(crate) fn configure(enabled: bool, path: &str) -> bool {
    CAPTURING.store(false, Ordering::Release);
    let initial = std::mem::replace(&mut *capture(), Capture::Off);
    if !enabled {
        return false;
    }
    if !valid_path(path) {
        eprintln!("[lg/log-card] invalid log_to_card_path; capture disabled");
        return false;
    }
    let mut bytes = match initial {
        Capture::Config(bytes) => bytes,
        _ => Buffer::new(),
    };
    let capacity = PENDING_LIMIT + GAP_MAX;
    let mut ready = Vec::new();
    if let Err(error) = bytes.reserve(capacity).and_then(|()| ready.try_reserve_exact(capacity)) {
        eprintln!("[lg/log-card] reserving log buffers failed: {error}");
        return false;
    }
    match CardFile::open(path) {
        Ok(file) => {
            let mut sink = CARD_IO.lock().unwrap_or_else(|error| error.into_inner());
            *sink = CardIo { file: Some(file), ready };
            *capture() = Capture::On(bytes);
            CAPTURING.store(true, Ordering::Release);
            drop(sink);
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                previous(info);
                drain(Boundary::Panic);
            }));
            true
        }
        Err(error) => {
            eprintln!("[lg/log-card] opening {path} failed: {error}");
            false
        }
    }
}

#[derive(Clone, Copy)]
enum Boundary {
    Flush,
    Panic,
    Exit,
}

pub(crate) fn flush() {
    if CAPTURING.load(Ordering::Acquire) {
        drain(Boundary::Flush);
    }
}

fn drain(boundary: Boundary) {
    let exiting = matches!(boundary, Boundary::Exit);
    let syncing = !matches!(boundary, Boundary::Flush);
    let mut sink = CARD_IO.lock().unwrap_or_else(|error| error.into_inner());
    let CardIo { file, ready } = &mut *sink;
    let Some(card) = file.as_mut() else { return; };
    {
        let mut state = capture();
        ready.clear();
        if let Capture::On(bytes) = &mut *state {
            bytes.stage(ready, syncing);
        }
        if exiting {
            CAPTURING.store(false, Ordering::Release);
            *state = Capture::Off;
        }
    }

    let bytes = ready.len();
    let start = Instant::now();
    let write = card.write_all(ready);
    let elapsed = start.elapsed();
    let sync = if syncing { card.sync() } else { Ok(()) };
    let close = if exiting {
        file.take().map_or(Ok(()), CardFile::close)
    } else {
        Ok(())
    };
    let result = write.and(sync).and(close);
    if result.is_err() && !exiting {
        CAPTURING.store(false, Ordering::Release);
        *capture() = Capture::Off;
    }
    drop(sink);

    // Reporting can go back through the wrapper, so release both locks first.
    if let Err(error) = result {
        let _ = writeln!(io::stderr(), "[lg/log-card] write, sync or close failed: {error}");
    } else if bytes != 0 && !exiting {
        let _ = writeln!(io::stderr(), "[lg/log-card] flush bytes={bytes} ms={:.3}",
            elapsed.as_secs_f64() * 1000.);
    }
}

// Both Rust's write() and newlib's FILE writes lower to _write_r. Only the
// accepted prefix is final; the caller can retry the tail or an interrupted call.
#[no_mangle]
unsafe extern "C" fn __wrap__write_r(
    reent: *mut c_void, fd: i32, bytes: *const u8, len: usize,
) -> isize {
    let accepted = unsafe { __real__write_r(reent, fd, bytes, len) };
    if (fd == 1 || fd == 2) && accepted > 0 && accepted as usize <= len
        && CAPTURING.load(Ordering::Acquire)
    {
        let input = unsafe { std::slice::from_raw_parts(bytes, accepted as usize) };
        match &mut *capture() {
            Capture::Off => {}
            Capture::Config(buffer) => buffer.push(input, CONFIG_BUFFER),
            Capture::On(buffer) => buffer.push(input, PENDING_LIMIT),
        }
    }
    accepted
}

// Newlib calls _exit after running exit handlers and flushing its FILE streams.
// This covers the normal return from main as well as std::process::exit.
#[no_mangle]
unsafe extern "C" fn __wrap__exit(status: i32) -> ! {
    drain(Boundary::Exit);
    unsafe { __real__exit(status) }
}
