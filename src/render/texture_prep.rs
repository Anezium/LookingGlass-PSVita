//! One prepared BSP texture ahead of the owner's ordered GPU uploads.
use crate::{
    assets::Assets,
    texture::{self, RgbaImage},
};
use anyhow::Result;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Compressor = unsafe extern "C" fn(*mut u8, *const u8, i32, i32, i32);

#[cfg(target_os = "vita")]
fn compressor() -> Option<Compressor> {
    extern "C" {
        fn dxt_compress(dst: *mut u8, src: *const u8, w: i32, h: i32, dxt5: i32);
    }
    Some(dxt_compress)
}

#[cfg(not(target_os = "vita"))]
fn compressor() -> Option<Compressor> {
    #[cfg(all(feature = "sim_maps_probe", target_os = "linux"))]
    {
        static FUNCTION: std::sync::OnceLock<Option<Compressor>> = std::sync::OnceLock::new();
        *FUNCTION.get_or_init(|| {
            use std::{ffi::CString, os::unix::ffi::OsStrExt};
            let path = std::env::var_os("LOOKING_GLASS_PREP_DXT_LIBRARY")?;
            let path = CString::new(path.as_os_str().as_bytes()).expect("DXT probe library path");
            unsafe {
                // Keep the host diagnostic image loaded for the life of the function pointer.
                let handle = libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                assert!(!handle.is_null(), "cannot load the DXT probe library");
                let symbol = libc::dlsym(handle, c"dxt_compress".as_ptr());
                assert!(!symbol.is_null(), "DXT probe library lacks dxt_compress");
                Some(std::mem::transmute::<*mut libc::c_void, Compressor>(symbol))
            }
        })
    }
    #[cfg(not(all(feature = "sim_maps_probe", target_os = "linux")))]
    None
}

fn compress(function: Compressor, image: &RgbaImage, cap: u16) -> Option<Vec<u8>> {
    let (w, h) = (image.width, image.height);
    if !w.is_power_of_two() || !h.is_power_of_two() || w.min(h) < 4 || w.max(h) > cap {
        return None;
    }
    let mut bytes = vec![0; usize::from(w) * usize::from(h)];
    unsafe {
        function(
            bytes.as_mut_ptr(),
            image.pixels.as_ptr(),
            w.into(),
            h.into(),
            1,
        )
    };
    Some(bytes)
}

fn cap() -> u16 {
    #[cfg(feature = "vita_renderer")]
    if let Some(cap) = super::vita_renderer::config().max_texture_dimension {
        return cap.min(texture::VITA_TEXTURE_MAX_DIM);
    }
    texture::VITA_TEXTURE_MAX_DIM
}

/// Match the worker's DXT CPU work in the host control arm. The host GL
/// backend still uploads RGBA8 and can compare rendered pixels as usual.
#[cfg(not(target_os = "vita"))]
pub(super) fn host_serial_dxt(path: &str, image: &RgbaImage) {
    if path.ends_with(".ftx") {
        if let Some(function) = compressor() {
            std::hint::black_box(compress(function, image, cap()));
        }
    }
}

struct Job {
    path: String,
    bytes: Result<Vec<u8>>,
}

struct Prepared {
    image: RgbaImage,
    dxt: Option<Vec<u8>>,
    cpu: Duration,
    compressed: Duration,
}

pub(super) struct Prep {
    todo: VecDeque<String>,
    seen: BTreeSet<String>,
    pending: Option<String>,
    send: Option<SyncSender<Job>>,
    receive: Receiver<Result<Prepared>>,
    worker: Option<JoinHandle<()>>,
    count: u32,
    dxt_count: u32,
    decode_ms: f64,
    dxt_ms: f64,
    wait_ms: f64,
}

impl Prep {
    pub(super) fn begin() -> Option<Self> {
        #[cfg(not(feature = "vita_renderer"))]
        return None;
        #[cfg(feature = "vita_renderer")]
        {
            if !super::vita_renderer::config().load_texture_worker {
                return None;
            }
            if super::vita_renderer::config().texture_cache == "on" {
                return None;
            }
            Self::spawn()
        }
    }

    fn spawn() -> Option<Self> {
        let function = compressor();
        let cap = cap();
        // vitaGL's compressor initializes static STB lookup tables on its first
        // call. Finish that call on the graphics owner before starting the worker.
        if let Some(function) = function {
            let rgba = [0; 64];
            let mut dxt = [0; 16];
            unsafe { function(dxt.as_mut_ptr(), rgba.as_ptr(), 4, 4, 1) };
        }
        let (send, jobs) = mpsc::sync_channel::<Job>(1);
        let (results, receive) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("world-texture".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                while let Ok(Job { path, bytes }) = jobs.recv() {
                    let result = bytes.and_then(|bytes| {
                        let time = Instant::now();
                        let image =
                            texture::decode_ftx(&bytes).map_err(|error| error.context(path))?;
                        drop(bytes);
                        let cpu = time.elapsed();
                        let time = Instant::now();
                        let dxt = function.and_then(|function| compress(function, &image, cap));
                        Ok(Prepared {
                            image,
                            dxt,
                            cpu,
                            compressed: time.elapsed(),
                        })
                    });
                    if results.send(result).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            todo: VecDeque::new(),
            seen: BTreeSet::new(),
            pending: None,
            send: Some(send),
            receive,
            worker: Some(worker),
            count: 0,
            dxt_count: 0,
            decode_ms: 0.,
            dxt_ms: 0.,
            wait_ms: 0.,
        })
    }

    pub(super) fn add(&mut self, assets: &Assets, path: String) {
        const MAX_FTX_BYTES: u64 = 12 + 512 * 512 * 4;
        if path.ends_with(".ftx")
            && assets
                .entry_size(&path)
                .is_some_and(|size| size <= MAX_FTX_BYTES)
            && self.seen.insert(path.clone())
        {
            self.todo.push_back(path);
        }
    }

    pub(super) fn prime(&mut self, assets: &mut Assets) {
        if self.pending.is_some() {
            return;
        }
        let Some(sender) = &self.send else {
            return;
        };
        let Some(path) = self.todo.pop_front() else {
            return;
        };
        let bytes = texture::read_bytes(assets, &path);
        if sender
            .send(Job {
                path: path.clone(),
                bytes,
            })
            .is_ok()
        {
            self.pending = Some(path);
        }
    }

    pub(super) fn upload(&mut self, assets: &mut Assets, path: &str, mipmaps: bool) -> Result<super::Texture2D> {
        let upload = |image| super::upload_sampled(image, mipmaps);
        if self.pending.as_deref() != Some(path) {
            return texture::decode(assets, path).map(upload);
        }
        self.pending = None;
        let time = Instant::now();
        let ready = self.receive.recv();
        self.wait_ms += time.elapsed().as_secs_f64() * 1000.;
        // The next decode/transcode is in flight during this upload and the
        // remaining owner-side layer and sampler work.
        self.prime(assets);
        let Ok(result) = ready else {
            return texture::decode(assets, path).map(upload);
        };
        let Prepared {
            image,
            dxt,
            cpu,
            compressed,
        } = result?;
        self.count += 1;
        self.dxt_count += u32::from(dxt.is_some());
        self.decode_ms += cpu.as_secs_f64() * 1000.;
        self.dxt_ms += compressed.as_secs_f64() * 1000.;
        #[cfg(target_os = "vita")]
        return Ok(crate::texture_cache::with_prepared(
            image.width,
            image.height,
            dxt,
            || upload(image),
        ));
        #[cfg(not(target_os = "vita"))]
        {
            #[cfg(feature = "sim_maps_probe")]
            {
                static VERIFY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *VERIFY
                    .get_or_init(|| std::env::var_os("LOOKING_GLASS_PREP_DXT_VERIFY").is_some())
                {
                    let serial =
                        compressor().and_then(|function| compress(function, &image, cap()));
                    anyhow::ensure!(dxt == serial, "off-owner DXT differs for {path}");
                }
            }
            std::hint::black_box(dxt);
            Ok(upload(image))
        }
    }
}

impl Drop for Prep {
    fn drop(&mut self) {
        // At most one outstanding job and one result slot, so a worker can
        // finish even when an early return stopped receiving results.
        drop(self.send.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        eprintln!(
            "[lg/texture-prep] images={} dxt={} decode_ms={:.3} dxt_ms={:.3} wait_ms={:.3}",
            self.count, self.dxt_count, self.decode_ms, self.dxt_ms, self.wait_ms
        );
    }
}
