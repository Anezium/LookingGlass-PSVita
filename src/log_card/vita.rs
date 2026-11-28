use super::{valid_path, Buffer, FILE_LIMIT, PENDING_LIMIT};
use std::{
    ffi::{c_char, c_void, CString},
    io::{self, Write},
    sync::{atomic::{AtomicBool, Ordering}, Mutex, MutexGuard},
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

    fn sync_and_close(self) -> io::Result<()> {
        let sync = status(unsafe { sceIoSyncByFd(self.0, 0) });
        let close = status(unsafe { sceIoClose(self.0) });
        sync.and(close)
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
        Ok(()) // Direct sceIoWrite. We sync the card when closing.
    }
}

enum Capture {
    Off,
    Config(Buffer),
    On(Buffer, CardFile),
}

static CAPTURING: AtomicBool = AtomicBool::new(false);
static CAPTURE: Mutex<Capture> = Mutex::new(Capture::Off);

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

pub(crate) fn configure(enabled: bool, path: &str) {
    CAPTURING.store(false, Ordering::Release);
    let initial = std::mem::replace(&mut *capture(), Capture::Off);
    if !enabled {
        return;
    }
    if !valid_path(path) {
        eprintln!("[lg/log-card] invalid log_to_card_path; capture disabled");
        return;
    }
    let mut bytes = match initial {
        Capture::Config(bytes) => bytes,
        _ => Buffer::new(),
    };
    if let Err(error) = bytes.reserve(PENDING_LIMIT) {
        eprintln!("[lg/log-card] reserving log buffer failed: {error}");
        return;
    }
    match CardFile::open(path) {
        Ok(file) => {
            *capture() = Capture::On(bytes, file);
            CAPTURING.store(true, Ordering::Release);
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                previous(info);
                finish();
            }));
        }
        Err(error) => eprintln!("[lg/log-card] opening {path} failed: {error}"),
    }
}

fn report_error(result: io::Result<()>) {
    if let Err(error) = result {
        // Capture is disabled and the state lock has been released.
        let _ = writeln!(io::stderr(), "[lg/log-card] write or close failed: {error}");
    }
}

pub(crate) fn flush() {
    if !CAPTURING.load(Ordering::Acquire) {
        return;
    }
    let mut state = capture();
    if let Capture::On(bytes, file) = &mut *state {
        if let Err(error) = bytes.drain(file, false) {
            CAPTURING.store(false, Ordering::Release);
            if let Capture::On(_, file) = std::mem::replace(&mut *state, Capture::Off) {
                let _ = file.sync_and_close();
            }
            drop(state);
            report_error(Err(error));
        }
    }
}

fn finish() {
    // Concurrent exit and panic must wait until the active close has synced.
    let mut state = capture();
    CAPTURING.store(false, Ordering::Release);
    if let Capture::On(mut bytes, mut file) = std::mem::replace(&mut *state, Capture::Off) {
        let write = bytes.drain(&mut file, true);
        let close = file.sync_and_close();
        drop(state);
        report_error(write.and(close));
    }
}

// Both Rust's write() and newlib's FILE writes lower to _write_r. Mirror the
// submitted bytes even if the regular sink fails. Leave its return and errno
// alone, and never hold the state lock across a PrincessLog call.
#[no_mangle]
unsafe extern "C" fn __wrap__write_r(
    reent: *mut c_void, fd: i32, bytes: *const u8, len: usize,
) -> isize {
    if (fd == 1 || fd == 2) && len != 0 && CAPTURING.load(Ordering::Acquire) {
        // The newlib ABI requires a readable buffer for the duration of write.
        let input = unsafe { std::slice::from_raw_parts(bytes, len) };
        match &mut *capture() {
            Capture::Off => {}
            Capture::Config(buffer) => buffer.push(input, CONFIG_BUFFER, FILE_LIMIT),
            Capture::On(buffer, _) => buffer.push(input, PENDING_LIMIT, FILE_LIMIT),
        }
    }
    unsafe { __real__write_r(reent, fd, bytes, len) }
}

// Newlib calls _exit after running exit handlers and flushing its FILE streams.
// This covers the normal return from main as well as std::process::exit.
#[no_mangle]
unsafe extern "C" fn __wrap__exit(status: i32) -> ! {
    finish();
    unsafe { __real__exit(status) }
}
