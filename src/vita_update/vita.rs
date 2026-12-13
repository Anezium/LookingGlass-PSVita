use super::messages::{for_language, Messages};
use super::package::{self, Device, Failure};
use super::release::{self, Release};
use crate::preferences::Preferences;
use macroquad::prelude::{clear_background, next_frame, BLACK};
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
    Arc,
};
use std::thread::{self, JoinHandle};

const APP: &str = "ux0:app/ALICELG01";
const SCRATCH: &str = "ux0:data/ALICELG01-update";
const API: &CStr = c"https://api.github.com/repos/Anezium/LookingGlass-PSVita/releases?per_page=10";
const ROOTS: &[u8] = include_bytes!("roots.pem");

extern "C" {
    fn lg_https(
        url: *const c_char,
        roots: *const u8,
        len: usize,
        download: i32,
        limit: usize,
        write: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> i32,
        ctx: *mut c_void,
    ) -> i32;
    fn lg_dialog_start(text: *const c_char, question: i32, progress: i32) -> i32;
    fn lg_dialog_running() -> i32;
    fn lg_dialog_finish() -> i32;
    fn lg_dialog_progress(value: u32, change: *const c_char);
    fn lg_dialog_close();
    fn lg_restart() -> i32;
    fn sceAppMgrGetDevInfo(dev: *const c_char, total: *mut u64, free: *mut u64) -> i32;
    fn sceAppMgrUmount(name: *const c_char) -> i32;
    fn sceIoRename(from: *const c_char, to: *const c_char) -> i32;
    fn sceIoSync(dev: *const c_char, flags: u32) -> i32;
    fn sceKernelExitProcess(status: i32) -> i32;
}

// All HTTPS requests and file writes run outside the rendering thread.
// libcurl calls the sink synchronously and never retains these pointers.
struct Sink<'a> {
    writer: &'a mut dyn Write,
    progress: Option<&'a AtomicU8>,
    used: usize,
    limit: usize,
}
unsafe extern "C" fn append(ctx: *mut c_void, data: *const u8, n: usize) -> i32 {
    let sink = &mut *ctx.cast::<Sink<'_>>();
    if n > sink.limit - sink.used
        || sink
            .writer
            .write_all(std::slice::from_raw_parts(data, n))
            .is_err()
    {
        return 0;
    }
    sink.used += n;
    if let Some(p) = sink.progress {
        p.store((sink.used * 68 / sink.limit) as u8, Relaxed);
    }
    1
}
fn get(url: &CStr, writer: &mut dyn Write, limit: usize, progress: Option<&AtomicU8>) -> bool {
    let mut sink = Sink {
        writer,
        progress,
        used: 0,
        limit,
    };
    unsafe {
        lg_https(
            url.as_ptr(),
            ROOTS.as_ptr(),
            ROOTS.len(),
            progress.is_some() as i32,
            limit,
            append,
            (&mut sink as *mut Sink<'_>).cast(),
        ) != 0
    }
}

struct Vita(Arc<AtomicU8>);
impl Device for Vita {
    fn fetch(&self, release: &Release, file: &mut File) -> bool {
        CString::new(release.url.as_str())
            .is_ok_and(|url| get(&url, file, release.size as usize, Some(&self.0)))
    }
    fn space(&self, needed: u64) -> bool {
        let (mut total, mut free) = (0, 0);
        unsafe {
            sceAppMgrGetDevInfo(c"ux0:".as_ptr(), &mut total, &mut free) == 0 && free >= needed
        }
    }
    fn progress(&self, p: u8) {
        self.0.store(p, Relaxed);
    }
    fn sync(&self) -> bool {
        unsafe { sceIoSync(c"ux0:".as_ptr(), 0) >= 0 }
    }
    fn unmount(&self) -> bool {
        unsafe { sceAppMgrUmount(c"app0:".as_ptr()) == 0 }
    }
    fn move_file(&self, from: &Path, to: &Path) -> bool {
        let (Ok(a), Ok(b)) = (
            CString::new(from.as_os_str().as_encoded_bytes()),
            CString::new(to.as_os_str().as_encoded_bytes()),
        ) else {
            return false;
        };
        unsafe { sceIoRename(a.as_ptr(), b.as_ptr()) == 0 }
    }
}

fn worker() -> thread::Builder {
    thread::Builder::new()
        .name("alice-update".into())
        .stack_size(512 * 1024)
}

#[derive(Default)]
pub(crate) struct Check(Option<JoinHandle<Option<(u16, Release)>>>);

impl Check {
    pub(crate) fn begin(prefs: &Preferences) -> Self {
        if prefs.disable_update_check {
            return Self::default();
        }
        Self(
            worker()
                .spawn(|| {
                    let version = package::installed(Path::new(APP))?;
                    let mut body = Vec::new();
                    if !get(API, &mut body, release::MAX_FEED, None) {
                        return None;
                    }
                    Some((version, release::select(&body, version)?))
                })
                .ok(),
        )
    }

    /// Called only from the focused title screen. A slow or offline check
    /// never blocks leaving the menu. A decision consumes the offer once.
    pub(crate) async fn poll(&mut self, prefs: &Preferences) -> bool {
        if prefs.disable_update_check {
            self.0 = None;
            return false;
        }
        if !self.0.as_ref().is_some_and(JoinHandle::is_finished) {
            return false;
        }
        let Some((current, release)) = self.0.take().and_then(|job| job.join().ok()).flatten()
        else {
            return false;
        };
        let words = for_language(&prefs.language);
        let text = format!(
            "Alice   {}  →  {}   ({:.1} MiB)\n\n{}",
            release::label(current),
            release::label(release.version),
            release.size as f64 / 1048576.,
            words.prompt
        );
        if message(&text, true).await {
            let result = install(current, release, words).await;
            let (notice, exit) = match result {
                Ok(()) => {
                    if unsafe { lg_restart() } != 0 {
                        exit_app();
                    }
                    (words.relaunch, true)
                }
                Err(Failure::Restored) => (words.restored, true),
                Err(Failure::Recovery | Failure::Existing) => (words.recovery, true),
                Err(Failure::Storage) => (words.storage, false),
                Err(Failure::Download | Failure::Invalid) => (words.failed, false),
            };
            message(notice, false).await;
            if exit {
                exit_app();
            }
        }
        true
    }
}

fn exit_app() -> ! {
    unsafe {
        sceKernelExitProcess(0);
    }
    std::process::exit(0)
}

// vitaGL draws SceCommonDialog in its regular swap. Do not initialize a
// second graphics context, submit extra buffers or block the display queue.
static DIALOG: AtomicBool = AtomicBool::new(false);
pub(crate) fn dialog_active() -> bool {
    DIALOG.load(Relaxed)
}

struct Dialog(CString);
impl Dialog {
    fn open(text: &str, question: bool, progress: bool) -> Option<Self> {
        let dialog = Self(CString::new(text).ok()?);
        if unsafe { lg_dialog_start(dialog.0.as_ptr(), question as i32, progress as i32) } == 0 {
            return None;
        }
        DIALOG.store(true, Relaxed);
        Some(dialog)
    }
    async fn finish(self) -> bool {
        while unsafe { lg_dialog_running() } != 0 {
            background().await;
        }
        let yes = unsafe { lg_dialog_finish() } != 0;
        DIALOG.store(false, Relaxed);
        yes
    }
}

async fn background() {
    clear_background(BLACK);
    next_frame().await;
}

async fn message(text: &str, question: bool) -> bool {
    let Some(dialog) = Dialog::open(text, question, false) else {
        return false;
    };
    dialog.finish().await
}

async fn install(current: u16, release: Release, words: &Messages) -> Result<(), Failure> {
    let writing = CString::new(words.writing).map_err(|_| Failure::Invalid)?;
    let dialog = Dialog::open(words.getting, false, true).ok_or(Failure::Invalid)?;
    let progress = Arc::new(AtomicU8::new(0));
    let dev = Vita(Arc::clone(&progress));
    let job = worker().spawn(move || {
        package::install(Path::new(APP), Path::new(SCRATCH), current, &release, &dev)
    });
    let mut notified = false;
    if let Ok(handle) = &job {
        while !handle.is_finished() {
            let p = progress.load(Relaxed);
            let change = if !notified && p >= 96 {
                notified = true;
                writing.as_ptr()
            } else {
                std::ptr::null()
            };
            unsafe {
                lg_dialog_progress(p.into(), change);
            }
            background().await;
        }
    }
    unsafe {
        lg_dialog_close();
    }
    dialog.finish().await;
    job.map_err(|_| Failure::Storage)?
        .join()
        .unwrap_or(Err(Failure::Recovery))
}
