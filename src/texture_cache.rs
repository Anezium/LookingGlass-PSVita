//! Optional persistence of vitaGL's exact swizzled DXT5 allocation, not a new compressor.
//!
//! Two entry kinds share the cache directory and never read each other's files, because the key
//! domain is part of the file name:
//! - `vitaGL-swizzled-DXT5-level0-v1`: level 0 only, the payload is the raw swizzled level.
//! - `vitaGL-swizzled-DXT5-chain-v2`: a world image's full mip chain (`world_dxt5_mipmaps`). The
//!   payload is a validated header ([`encode_chain`]) and the contiguous chain in vitaGL's
//!   `gpu_get_compressed_mip_offset` layout, installed with one copy.
#![cfg(any(target_os="vita",test))]
#![allow(non_snake_case)]
use crate::{render::mipmap::{self, Layout, PreparedChain, Request, Source}, shader_cache};
use std::{ffi::c_void, path::{Path,PathBuf}, ptr::{self, NonNull}, time::Instant};
const GL_NO_ERROR: u32 = 0;
const TEXTURE_2D:u32=0x0de1;
const RGBA:u32=0x1908;
const UNSIGNED_BYTE:u32=0x1401;
const DXT5:i32=0x83f3;
#[cfg(target_os="vita")]
mod api {
    use super::*;
    extern "C" {
        #[link_name="__real_glTexImage2D"]
        pub fn upload(target:u32,level:i32,internal:i32,width:i32,height:i32,border:i32,format:u32,kind:u32,data:*const c_void);
        pub fn glGetError() -> u32;
        pub fn vglGetTexDataPointer(target:u32)->*mut c_void;
        pub static fast_texture_compression:u8;
        fn gpu_alloc_mapped_aligned_for_gpu(alignment: usize, size: usize) -> *mut c_void;
        fn vglFree(data: *mut c_void);
        fn vglSetupTexture(target: u32, data: *mut c_void, format: u32, kind: u32, width: i32, height: i32, levels: i32);
        fn dxt_compress(dst: *mut u8, src: *const u8, width: i32, height: i32, dxt5: i32);
    }

    pub(super) unsafe fn allocate_chain(size: usize) -> *mut c_void {
        // Same mapped, aligned allocator as vitaGL's DXT5 level 0.
        gpu_alloc_mapped_aligned_for_gpu(16, size)
    }

    pub(super) unsafe fn free_chain(data: *mut c_void) {
        vglFree(data);
    }

    pub(super) unsafe fn set_chain(data: *mut c_void, width: u16, height: u16, levels: u8) {
        // Match gpu_alloc_compressed_texture's 2D descriptor, including for POT images.
        const UBC3_ABGR: u32 = 0x8700_0000;
        const SWIZZLED_ARBITRARY: u32 = 0xa000_0000;
        vglSetupTexture(TEXTURE_2D, data, UBC3_ABGR, SWIZZLED_ARBITRARY, width.into(), height.into(), levels.into());
    }

    pub(super) unsafe fn compress_base(dst: NonNull<u8>, rgba: &[u8], width: u16, height: u16) {
        dxt_compress(dst.as_ptr(), rgba.as_ptr(), width.into(), height.into(), 1);
    }
}
/// A stand-in for one vitaGL texture slot. Entering unchecked mip realloc is a test failure.
#[cfg(test)]
mod api {
    use super::*;
    use std::cell::RefCell;
    #[derive(Default)]
    struct Mock {
        pixels: Vec<u8>,
        pending: Vec<u8>,
        base: (u32, u32),
        mip_count: u32,
        compressions: usize,
        grows: usize,
        allocations: usize,
        copies: usize,
        levels: Vec<(i32, bool)>,
        error: u32,
        fail_base: bool,
        fail_grow: bool,
        fail_setup: bool,
        fail_level: Option<i32>,
    }
    pub(super) const OUT_OF_MEMORY: u32 = 0x0505;
    thread_local! {static MOCK:RefCell<Mock>=RefCell::default();}
    #[allow(non_upper_case_globals)]
    pub static fast_texture_compression:u8=0;
    pub fn reset(){MOCK.with(|m|*m.borrow_mut()=Mock::default());}
    pub fn fail_next_allocation() { MOCK.with(|m| m.borrow_mut().fail_base = true); }
    pub fn fail_growth() { MOCK.with(|m| m.borrow_mut().fail_grow = true); }
    pub fn fail_setup() { MOCK.with(|m| m.borrow_mut().fail_setup = true); }
    pub fn fail_level(level: i32) { MOCK.with(|m| m.borrow_mut().fail_level = Some(level)); }
    pub fn set_stale_error() { MOCK.with(|m| m.borrow_mut().error = OUT_OF_MEMORY); }
    pub fn allocations() -> usize { MOCK.with(|m| m.borrow().allocations) }
    pub fn copies() -> usize { MOCK.with(|m| m.borrow().copies) }
    pub(super) fn note_copy(dst: NonNull<u8>, len: usize) {
        MOCK.with(|m| {
            let mut m = m.borrow_mut();
            assert_eq!(dst.as_ptr(), m.pixels.as_mut_ptr());
            assert!(len <= m.pixels.len(), "copy exceeds allocation");
            m.copies += 1;
        });
    }
    pub(super) unsafe fn glGetError() -> u32 {
        MOCK.with(|m| std::mem::take(&mut m.borrow_mut().error))
    }
    pub(super) unsafe fn allocate_chain(size: usize) -> *mut c_void {
        MOCK.with(|m| {
            let mut m = m.borrow_mut();
            m.allocations += 1;
            assert_eq!(m.mip_count, 1, "checked level 0 must precede allocation");
            if std::mem::take(&mut m.fail_grow) {
                // Native gpu_alloc_mapped_aligned_for_gpu can return null without setting a GL error.
                return ptr::null_mut();
            }
            m.pending = vec![0; size];
            m.pending.as_mut_ptr().cast()
        })
    }
    pub(super) unsafe fn free_chain(data: *mut c_void) {
        MOCK.with(|m| {
            let mut m = m.borrow_mut();
            assert_eq!(data, m.pending.as_mut_ptr().cast());
            m.pending = Vec::new();
        });
    }
    pub(super) unsafe fn set_chain(data: *mut c_void, width: u16, height: u16, levels: u8) {
        MOCK.with(|m| {
            let mut m = m.borrow_mut();
            assert_eq!(data, m.pending.as_mut_ptr().cast());
            assert_eq!(m.base, (width.into(), height.into()));
            if std::mem::take(&mut m.fail_setup) {
                // A pointer query alone would still see valid level-0 data.
                return;
            }
            m.pixels = std::mem::take(&mut m.pending);
            m.mip_count = levels.into();
            m.grows += 1;
        });
    }
    pub(super) unsafe fn compress_base(dst: NonNull<u8>, rgba: &[u8], width: u16, height: u16) {
        MOCK.with(|m| {
            let mut m = m.borrow_mut();
            assert_eq!(dst.as_ptr(), m.pixels.as_mut_ptr());
            m.compressions += 1;
            compress(&mut m.pixels[..usize::from(width) * usize::from(height)], rgba);
        });
    }
    pub fn pixels()->Vec<u8>{MOCK.with(|m|m.borrow().pixels.clone())}
    pub fn compressions()->usize{MOCK.with(|m|m.borrow().compressions)}
    pub fn mip_count()->u32{MOCK.with(|m|m.borrow().mip_count)}
    /// Allocations that grew past level 0.
    pub fn grows()->usize{MOCK.with(|m|m.borrow().grows)}
    /// Every call as (level, null data), in order.
    pub fn levels()->Vec<(i32,bool)>{MOCK.with(|m|m.borrow().levels.clone())}
    /// Deterministic stand-in for `dxt_compress`: one byte per texel, which is also DXT5's size.
    pub fn compress(dst:&mut [u8],rgba:&[u8]){for (d,p) in dst.iter_mut().zip(rgba.chunks_exact(4)){*d=p[0]^p[1]^p[2]^p[3];}}
    pub unsafe fn upload(_target:u32,level:i32,internal:i32,width:i32,height:i32,_border:i32,_format:u32,_kind:u32,data:*const c_void) {
        MOCK.with(|m|{let mut m=m.borrow_mut();m.levels.push((level,data.is_null()));
            if m.fail_level == Some(level) {
                m.fail_level = None;
                m.error = OUT_OF_MEMORY;
                return;
            }
            if level==0 {
                if std::mem::take(&mut m.fail_base) {
                    m.pixels.clear();
                    m.mip_count = 0;
                    return;
                }
                m.base=(width as u32,height as u32);m.mip_count=1;
            }
            let (bw,bh)=m.base;
            let offset=mipmap::vitagl_mip_offset(level as u32,bw,bh);
            let end=mipmap::vitagl_mip_offset(level as u32+1,bw,bh);
            if level==0 {m.pixels=vec![0;end];}
            else {assert!((level as u32) < m.mip_count, "unsafe driver growth reached");}
            let len=width as usize*height as usize;
            assert_eq!(len,end-offset,"level {level} size");
            if data.is_null(){m.pixels[offset..end].fill(0);return;}
            if internal==DXT5 {m.compressions+=1;}
            let input=std::slice::from_raw_parts(data.cast::<u8>(),len*4);
            compress(&mut m.pixels[offset..end],input);
        });
    }
    pub unsafe fn vglGetTexDataPointer(_target:u32)->*mut c_void {MOCK.with(|m|{let mut m=m.borrow_mut();if m.pixels.is_empty(){std::ptr::null_mut()}else{m.pixels.as_mut_ptr().cast()}})}
}
#[cfg(test)]
thread_local! {static TEST_ROOT:std::cell::RefCell<Option<PathBuf>>=const{std::cell::RefCell::new(None)};}
fn enabled()->bool {
    #[cfg(test)] {TEST_ROOT.with(|r|r.borrow().is_some())}
    #[cfg(all(target_os="vita",feature="vita_renderer"))] {crate::render::vita_renderer::config().texture_cache=="on"}
    #[cfg(all(target_os="vita",not(feature="vita_renderer")))] {false}
}
fn path(key:&[u8;32])->PathBuf {
    #[cfg(test)]
    if let Some(root)=TEST_ROOT.with(|r|r.borrow().clone()){return root.join(format!("{}.bin",shader_cache::hex(key)));}
    Path::new("ux0:data/alice/private/cache/textures").join(format!("{}.bin",shader_cache::hex(key)))
}
fn identity()->&'static str {
    #[cfg(test)] {"mock-vitaGL"}
    #[cfg(target_os="vita")] {env!("LG_VITAGL_ID")}
}
fn eligible(target:u32,level:i32,internal:i32,width:i32,height:i32,border:i32,format:u32,kind:u32,data:*const c_void)->bool {
    target==TEXTURE_2D && level==0 && internal==DXT5 && border==0 && format==RGBA && kind==UNSIGNED_BYTE && !data.is_null()
        && (4..=512).contains(&width) && (4..=512).contains(&height) && (width as u32).is_power_of_two() && (height as u32).is_power_of_two()
}
thread_local! {
    static PREPARED: std::cell::RefCell<Option<(i32, i32, PreparedChain)>> =
        const { std::cell::RefCell::new(None) };
}

/// Only the single owner-thread upload in this scope can consume these bytes.
pub(crate) fn with_prepared<T>(width: u16, height: u16, chain: Option<PreparedChain>, f: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { PREPARED.with(|slot| { slot.borrow_mut().take(); }); }
    }
    PREPARED.with(|slot| slot.replace(chain.map(|chain| (width.into(), height.into(), chain))));
    let _reset = Reset;
    f()
}

/// The chain request armed for one upload, and the source that installed it.
struct ChainSlot { request: Option<Request>, installed: Option<Source> }
thread_local! {
    static CHAIN: std::cell::RefCell<ChainSlot> =
        const { std::cell::RefCell::new(ChainSlot { request: None, installed: None }) };
}

/// Arm `request` for the single level-0 upload in this scope. Returns where its chain came
/// from, or `None` when the upload never reached an eligible DXT5 level 0 of that size.
pub(crate) fn with_chain<T>(request: Request, f: impl FnOnce() -> T) -> (T, Option<Source>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { CHAIN.with(|slot| *slot.borrow_mut() = ChainSlot { request: None, installed: None }); }
    }
    CHAIN.with(|slot| *slot.borrow_mut() = ChainSlot { request: Some(request), installed: None });
    let _reset = Reset;
    let value = f();
    (value, CHAIN.with(|slot| slot.borrow().installed))
}

/// The pinned driver can return without a GL error on OOM, while a non-null data pointer
/// alone cannot distinguish an upload error from stale data.
unsafe fn upload_base(width: i32, height: i32, data: *const c_void) -> Option<NonNull<u8>> {
    // vitaGL has one latched error, cleared by glGetError.
    api::glGetError();
    api::upload(TEXTURE_2D, 0, DXT5, width, height, 0, RGBA, UNSIGNED_BYTE, data);
    let ok = api::glGetError() == GL_NO_ERROR;
    let base = api::vglGetTexDataPointer(TEXTURE_2D);
    if ok { NonNull::new(base.cast()) } else { None }
}

unsafe fn copy_to_texture(destination: NonNull<u8>, bytes: &[u8]) {
    #[cfg(test)]
    api::note_copy(destination, bytes.len());
    ptr::copy_nonoverlapping(bytes.as_ptr(), destination.as_ptr(), bytes.len());
}

unsafe fn upload_preswizzled(width: i32, height: i32, bytes: &[u8]) -> bool {
    api::upload(TEXTURE_2D, 0, DXT5, width, height, 0, RGBA, UNSIGNED_BYTE, ptr::null());
    let Some(destination) = NonNull::new(api::vglGetTexDataPointer(TEXTURE_2D).cast()) else { return false };
    copy_to_texture(destination, bytes);
    true
}

/// Replace the base with a full allocation, without entering vitaGL's unchecked mip realloc
/// fallback. vglMemFree reports aggregate free memory, not a contiguous allocation. Neither
/// glGetError nor vglGetTexDataPointer proves capacity, and the SDK has no glGetTexLevelParameter
/// for it. A successful allocation of layout.total is the capacity proof. vglSetupTexture sets
/// vitaGL's internal mip count and takes ownership, so further uploads within that count cannot
/// enter the driver growth path (gpu_alloc_compressed_texture in the pinned SDK).
unsafe fn grow_chain(layout: &Layout) -> Option<NonNull<u8>> {
    api::glGetError();
    let data = api::allocate_chain(layout.total);
    let alloc_ok = api::glGetError() == GL_NO_ERROR;
    if data.is_null() || !alloc_ok {
        if !data.is_null() { api::free_chain(data); }
        return None;
    }
    let first = layout.levels[0];
    api::set_chain(data, first.width, first.height, layout.levels.len() as u8);
    let ok = api::glGetError() == GL_NO_ERROR;
    if api::vglGetTexDataPointer(TEXTURE_2D) != data {
        api::free_chain(data);
        return None;
    }
    if ok { NonNull::new(data.cast()) } else { None }
}

/// The chain is already allocated. Check every level upload before claiming success or
/// reading its compressed bytes back.
unsafe fn upload_levels(layout: &Layout, destination: NonNull<u8>, pixels: &[u8]) -> bool {
    let first = layout.levels[0];
    api::compress_base(destination, pixels, first.width, first.height);
    let chain = mipmap::build_chain(first.width, first.height, pixels);
    for index in mipmap::upload_order(layout.levels.len() as u8) {
        let image = &chain[index - 1];
        api::upload(TEXTURE_2D, index as i32, DXT5, image.width.into(), image.height.into(), 0, RGBA, UNSIGNED_BYTE, image.pixels.as_ptr().cast());
        if api::glGetError() != GL_NO_ERROR || api::vglGetTexDataPointer(TEXTURE_2D) != destination.as_ptr().cast() {
            return false;
        }
    }
    true
}

const CHAIN_DOMAIN: &[u8] = b"vitaGL-swizzled-DXT5-chain-v2";
const CHAIN_MAGIC: &[u8; 8] = b"LGDXTCH2";
/// The payload layout below. Change it with the header.
const CHAIN_LAYOUT_VERSION: u32 = 2;
/// magic, version, width, height, format, cap, policy, levels, checksum, total.
const CHAIN_HEADER: usize = 8 + 4 + 2 + 2 + 4 + 2 + 1 + 1 + 8 + 4;
/// offset, size, width, height.
const CHAIN_LEVEL: usize = 4 + 4 + 2 + 2;

/// Source pixels, stored size, format, cap, mip policy, level count and layout version.
fn chain_key(request: &Request, pixels: &[u8]) -> [u8; 32] {
    shader_cache::key(identity(), CHAIN_DOMAIN, &[
        &request.width.to_le_bytes(), &request.height.to_le_bytes(), &mipmap::DXT5_FORMAT.to_le_bytes(),
        &request.cap.to_le_bytes(), &[mipmap::POLICY_BOX2X2_FLOOR4, request.levels],
        &CHAIN_LAYOUT_VERSION.to_le_bytes(), &[fast_compression()], pixels,
    ])
}

/// vitaGL's compressor quality switch, part of every key.
fn fast_compression() -> u8 {
    #[allow(unused_unsafe)]
    unsafe { api::fast_texture_compression }
}

/// FNV-1a over little-endian 64-bit words. Every DXT5 level is a multiple of 16 bytes.
fn chain_checksum(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for word in bytes.chunks(8) {
        let mut padded = [0; 8];
        padded[..word.len()].copy_from_slice(word);
        hash = (hash ^ u64::from_le_bytes(padded)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn encode_chain(request: &Request, layout: &Layout, chain: &[u8]) -> Vec<u8> {
    debug_assert_eq!(chain.len(), layout.total);
    let mut b = Vec::with_capacity(CHAIN_HEADER + CHAIN_LEVEL * layout.levels.len() + chain.len());
    b.extend_from_slice(CHAIN_MAGIC);
    b.extend_from_slice(&CHAIN_LAYOUT_VERSION.to_le_bytes());
    b.extend_from_slice(&request.width.to_le_bytes());
    b.extend_from_slice(&request.height.to_le_bytes());
    b.extend_from_slice(&mipmap::DXT5_FORMAT.to_le_bytes());
    b.extend_from_slice(&request.cap.to_le_bytes());
    b.push(mipmap::POLICY_BOX2X2_FLOOR4);
    b.push(request.levels);
    b.extend_from_slice(&chain_checksum(chain).to_le_bytes());
    b.extend_from_slice(&(layout.total as u32).to_le_bytes());
    for level in &layout.levels {
        b.extend_from_slice(&(level.offset as u32).to_le_bytes());
        b.extend_from_slice(&(level.size as u32).to_le_bytes());
        b.extend_from_slice(&level.width.to_le_bytes());
        b.extend_from_slice(&level.height.to_le_bytes());
    }
    b.extend_from_slice(chain);
    b
}

/// The chain bytes of a v2 payload, only when every header field and level record matches
/// `request` and the vitaGL layout exactly and the checksum holds.
fn decode_chain<'a>(payload: &'a [u8], request: &Request, layout: &Layout) -> Option<&'a [u8]> {
    let mut at = 0usize;
    let mut take = |n: usize| { let s = payload.get(at..at.checked_add(n)?)?; at += n; Some(s) };
    let u16_at = |s: &[u8]| u16::from_le_bytes([s[0], s[1]]);
    let u32_at = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    if take(8)? != CHAIN_MAGIC || u32_at(take(4)?) != CHAIN_LAYOUT_VERSION { return None; }
    if u16_at(take(2)?) != request.width || u16_at(take(2)?) != request.height { return None; }
    if u32_at(take(4)?) != mipmap::DXT5_FORMAT || u16_at(take(2)?) != request.cap { return None; }
    if take(1)?[0] != mipmap::POLICY_BOX2X2_FLOOR4 || take(1)?[0] != request.levels { return None; }
    if layout.levels.len() != usize::from(request.levels) { return None; }
    let checksum = u64::from_le_bytes(take(8)?.try_into().ok()?);
    if u32_at(take(4)?) as usize != layout.total { return None; }
    for level in &layout.levels {
        let record = take(CHAIN_LEVEL)?;
        if u32_at(&record[0..]) as usize != level.offset || u32_at(&record[4..]) as usize != level.size
            || u16_at(&record[8..]) != level.width || u16_at(&record[10..]) != level.height { return None; }
    }
    let chain = take(layout.total)?;
    (at == payload.len() && chain_checksum(chain) == checksum).then_some(chain)
}

/// Try the worker or disk bytes before compressing on the owner. Any failed allocation
/// leaves the chain uninstalled and never reads back or copies a full payload.
unsafe fn upload_chain(request: Request, layout: &Layout, prepared: Option<PreparedChain>, pixels: &[u8]) -> Option<Source> {
    let first = layout.levels[0];
    let (width, height) = (first.width.into(), first.height.into());
    let base = upload_base(width, height, ptr::null())?;
    let Some(destination) = grow_chain(layout) else {
        // The freshly allocated level 0 survives an allocation or setup rejection.
        // If binding changed despite an error, ask vitaGL to reset it to a fresh level 0.
        if api::vglGetTexDataPointer(TEXTURE_2D) == base.as_ptr().cast() {
            api::compress_base(base, pixels, first.width, first.height);
        } else {
            upload_base(width, height, pixels.as_ptr().cast());
        }
        return None;
    };
    if let Some(prepared) = prepared.filter(|p| p.levels == request.levels && p.bytes.len() == layout.total) {
        copy_to_texture(destination, &prepared.bytes);
        return Some(Source::Prepared);
    }
    let start = Instant::now();
    let cached = enabled().then(|| { let key = chain_key(&request, pixels); (key, path(&key)) });
    if let Some((key, file)) = &cached {
        if let Some(binary) = shader_cache::read(file, key) {
            if let Some(chain) = decode_chain(&binary, &request, layout) {
                copy_to_texture(destination, chain);
                eprintln!("[lg/texture-cache] key={} cache=disk-chain levels={} bytes={} elapsed_ms={:.3}",shader_cache::hex(key),request.levels,layout.total,start.elapsed().as_secs_f64()*1000.);
                return Some(Source::Disk);
            }
            eprintln!("[lg/texture-cache] key={} chain_entry_rejected fallback=compress",shader_cache::hex(key));
        }
    }
    if !upload_levels(layout, destination, pixels) {
        upload_base(width, height, pixels.as_ptr().cast());
        return None;
    }
    if let Some((key, file)) = &cached {
        let chain = std::slice::from_raw_parts(destination.as_ptr(), layout.total);
        if let Err(e) = shader_cache::write(file, key, &encode_chain(&request, layout, chain)) {
            eprintln!("[lg/texture-cache] write_failed key={} error={e}",shader_cache::hex(key));
        }
        eprintln!("[lg/texture-cache] key={} cache=compress-chain levels={} bytes={} elapsed_ms={:.3}",shader_cache::hex(key),request.levels,layout.total,start.elapsed().as_secs_f64()*1000.);
    }
    Some(Source::Explicit)
}

#[cfg(target_os = "vita")]
fn chain_enabled() -> bool {
    mipmap::enabled()
}

#[cfg(test)]
fn chain_enabled() -> bool {
    CHAIN.with(|slot| slot.borrow().request.is_some())
}

/// Runs after Miniquad's immutable-upload shim chooses DXT5. Dynamic images,
/// render targets, fonts, movies and NPOT inputs keep their existing upload path.
#[no_mangle]
pub unsafe extern "C" fn __wrap_glTexImage2D(target:u32,level:i32,internal:i32,width:i32,height:i32,border:i32,format:u32,kind:u32,data:*const c_void) {
    let eligible = eligible(target,level,internal,width,height,border,format,kind,data);
    if eligible {
        let prepared = PREPARED.with(|slot| slot.borrow_mut().take())
            .filter(|(w, h, _)| (*w, *h) == (width, height)).map(|(_, _, chain)| chain);
        if chain_enabled() {
            let request = CHAIN.with(|slot| slot.borrow_mut().request.take())
                .filter(|r| (i32::from(r.width), i32::from(r.height)) == (width, height) && r.levels > 1);
            if let Some((request, layout)) = request.and_then(|r| Layout::new(r.width, r.height, r.levels).map(|layout| (r, layout))) {
                let pixels = std::slice::from_raw_parts(data.cast::<u8>(), width as usize * height as usize * 4);
                let source = upload_chain(request, &layout, prepared, pixels);
                CHAIN.with(|slot| slot.borrow_mut().installed = source);
                return;
            }
        }
        // The S22 single-level payload needs no layout table. For a prepared chain the
        // level-0 prefix serves a nomipmaps material.
        if let Some(chain) = prepared {
            let size = width as usize * height as usize;
            let valid = if chain.levels == 1 {
                chain.bytes.len() == size
            } else {
                Layout::new(width as u16, height as u16, chain.levels).is_some_and(|layout| layout.total == chain.bytes.len())
            };
            if valid && upload_preswizzled(width, height, &chain.bytes[..size]) {
                return;
            }
        }
    }
    if !eligible || !enabled() {
        api::upload(target,level,internal,width,height,border,format,kind,data);return;
    }
    let start=Instant::now(); let size=width as usize*height as usize;
    let pixels=std::slice::from_raw_parts(data.cast::<u8>(),size*4);
    let key=shader_cache::key(identity(),b"vitaGL-swizzled-DXT5-level0-v1",&[&width.to_le_bytes(),&height.to_le_bytes(),&[api::fast_texture_compression],pixels]);
    let file=path(&key);
    if let Some(binary)=shader_cache::read(&file,&key).filter(|b|b.len()==size) {
        // Allocate with the same format and dimensions, but no compression work.
        // The public pointer addresses the initialized driver-owned GPU allocation.
        if upload_preswizzled(width, height, &binary) {
            eprintln!("[lg/texture-cache] key={} cache=disk bytes={size} elapsed_ms={:.3}",shader_cache::hex(&key),start.elapsed().as_secs_f64()*1000.);return;
        }
        eprintln!("[lg/texture-cache] key={} allocation_failed fallback=compress",shader_cache::hex(&key));
    }
    api::upload(target,level,internal,width,height,border,format,kind,data);
    let compressed=api::vglGetTexDataPointer(target);
    if !compressed.is_null() {
        let bytes=std::slice::from_raw_parts(compressed.cast::<u8>(),size);
        if let Err(e)=shader_cache::write(&file,&key,bytes){eprintln!("[lg/texture-cache] write_failed key={} error={e}",shader_cache::hex(&key));}
    }
    eprintln!("[lg/texture-cache] key={} cache=compress bytes={size} elapsed_ms={:.3}",shader_cache::hex(&key),start.elapsed().as_secs_f64()*1000.);
}
#[cfg(test)]
mod tests {
    use super::*;
    unsafe fn upload(pixels:&[u8],internal:i32) {__wrap_glTexImage2D(TEXTURE_2D,0,internal,8,4,0,RGBA,UNSIGNED_BYTE,pixels.as_ptr().cast());}
    #[test] fn second_launch_reuses_exact_compressed_bytes_and_invalid_entries_rewrite(){unsafe{
        let root=std::env::temp_dir().join(format!("lg-j7-textures-{}",std::process::id()));TEST_ROOT.with(|r|*r.borrow_mut()=Some(root.clone()));api::reset();
        let pixels=(0..128).map(|v|v as u8).collect::<Vec<_>>();upload(&pixels,DXT5);let expected=api::pixels();assert_eq!(api::compressions(),1);
        api::reset();upload(&pixels,DXT5);assert_eq!(api::pixels(),expected);assert_eq!(api::compressions(),0);
        api::fail_next_allocation();upload(&pixels,DXT5);assert_eq!(api::pixels(),expected);assert_eq!(api::compressions(),1);
        let file=std::fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();std::fs::write(&file,b"truncated").unwrap();upload(&pixels,DXT5);assert_eq!(api::compressions(),2);assert_eq!(api::pixels(),expected);
        let mut different=pixels;different[0]^=1;upload(&different,DXT5);assert_eq!(api::compressions(),3);assert_ne!(api::pixels(),expected);
        TEST_ROOT.with(|r|*r.borrow_mut()=None);std::fs::remove_dir_all(root).unwrap();
    }}
    #[test] fn dynamic_and_unsupported_uploads_bypass_cache(){
        let p=[0u8;128];let ptr=p.as_ptr().cast();
        assert!(eligible(TEXTURE_2D,0,DXT5,8,4,0,RGBA,UNSIGNED_BYTE,ptr));
        for (level,internal,w,h,border,data) in [(0,RGBA as i32,8,4,0,ptr),(1,DXT5,8,4,0,ptr),(0,DXT5,7,4,0,ptr),(0,DXT5,8,2,0,ptr),(0,DXT5,1024,4,0,ptr),(0,DXT5,8,4,1,ptr),(0,DXT5,8,4,0,std::ptr::null())] {
            assert!(!eligible(TEXTURE_2D,level,internal,w,h,border,RGBA,UNSIGNED_BYTE,data));
        }
        unsafe {api::reset();upload(&p,RGBA as i32);assert_eq!(api::compressions(),0);}
    }

    /// A scratch cache directory for one test thread, removed on drop.
    struct Root(PathBuf);
    impl Root {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("lg-a01-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            TEST_ROOT.with(|r| *r.borrow_mut() = Some(root.clone()));
            Self(root)
        }
        fn files(&self) -> Vec<PathBuf> {
            let mut files: Vec<_> = std::fs::read_dir(&self.0).map(|d| d.map(|e| e.unwrap().path()).collect()).unwrap_or_default();
            files.sort();
            files
        }
    }
    impl Drop for Root {
        fn drop(&mut self) { TEST_ROOT.with(|r| *r.borrow_mut() = None); let _ = std::fs::remove_dir_all(&self.0); }
    }
    fn image(width: u16, height: u16, seed: u32) -> Vec<u8> {
        (0..u32::from(width) * u32::from(height) * 4).map(|i| (i.wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8).collect()
    }
    fn request(width: u16, height: u16) -> Request { mipmap::request_for(width, height, Some(512)).unwrap() }
    /// One level-0 upload through the wrapper, as the miniquad shim makes it.
    unsafe fn shim(width: u16, height: u16, pixels: &[u8]) {
        __wrap_glTexImage2D(TEXTURE_2D, 0, DXT5, width.into(), height.into(), 0, RGBA, UNSIGNED_BYTE, pixels.as_ptr().cast());
    }
    fn chained(width: u16, height: u16, pixels: &[u8]) -> Option<Source> {
        with_chain(request(width, height), || unsafe { shim(width, height, pixels) }).1
    }
    /// The chain the explicit path builds, assembled the way the worker does.
    fn expected_chain(width: u16, height: u16, pixels: &[u8]) -> Vec<u8> {
        let levels = mipmap::level_count(width, height);
        mipmap::compress_chain(width, height, pixels, levels, |dst, rgba, _, _| api::compress(dst, rgba)).unwrap().bytes
    }

    #[test] fn explicit_chain_uploads_each_level_in_one_checked_allocation(){
        api::reset();
        let pixels = image(64, 64, 1);
        assert_eq!(chained(64, 64, &pixels), Some(Source::Explicit));
        assert_eq!(api::levels(), vec![(0, true), (4, false), (3, false), (2, false), (1, false)]);
        assert_eq!(api::grows(), 1, "allocate the whole chain before uploading mip levels");
        assert_eq!(api::mip_count(), 5);
        assert_eq!(api::compressions(), 5);
        assert_eq!(api::pixels(), expected_chain(64, 64, &pixels));
        // Long and thin: 8 x 512 has level 1 at 4 x 256 and nothing after it.
        api::reset();
        let thin = image(8, 512, 2);
        assert_eq!(chained(8, 512, &thin), Some(Source::Explicit));
        assert_eq!(api::levels(), vec![(0, true), (1, false)]);
        assert_eq!((api::mip_count(), api::grows()), (2, 1));
        assert_eq!(api::pixels(), expected_chain(8, 512, &thin));
        api::reset();
        let wide = image(512, 8, 3);
        assert_eq!(chained(512, 8, &wide), Some(Source::Explicit));
        assert_eq!(api::pixels(), expected_chain(512, 8, &wide));
    }

    #[test] fn prepared_chain_installs_with_one_binding_and_one_copy(){unsafe{
        api::reset();
        let pixels = image(32, 64, 4);
        let chain = mipmap::compress_chain(32, 64, &pixels, 4, |dst, rgba, _, _| api::compress(dst, rgba)).unwrap();
        let ((), source) = with_chain(request(32, 64), || with_prepared(32, 64, Some(chain.clone()), || shim(32, 64, &pixels)));
        assert_eq!(source, Some(Source::Prepared));
        assert_eq!(api::compressions(), 0, "the worker already compressed every level");
        assert_eq!(api::levels(), vec![(0, true)]);
        assert_eq!((api::mip_count(), api::grows()), (4, 1));
        assert_eq!(api::pixels(), chain.bytes);
        assert_eq!(api::copies(), 1);
        // A `nomipmaps` upload of the same prepared image keeps level 0 only.
        api::reset();
        with_prepared(32, 64, Some(chain.clone()), || shim(32, 64, &pixels));
        assert_eq!((api::mip_count(), api::compressions()), (1, 0));
        assert_eq!(api::pixels(), chain.bytes[..32 * 64]);
        // A level-0-only prepared payload cannot satisfy a chain request: explicit path instead.
        api::reset();
        let single = mipmap::compress_chain(32, 64, &pixels, 1, |dst, rgba, _, _| api::compress(dst, rgba)).unwrap();
        let ((), source) = with_chain(request(32, 64), || with_prepared(32, 64, Some(single), || shim(32, 64, &pixels)));
        assert_eq!(source, Some(Source::Explicit));
        assert_eq!(api::pixels(), chain.bytes);
    }}

    #[test]
    fn failed_base_upload_does_not_allocate_or_copy_a_chain() {
        let root = Root::new("base-failure");
        let pixels = image(16, 16, 13);
        api::reset();
        api::fail_next_allocation(); // Null pointer, even without a GL error.
        assert_eq!(chained(16, 16, &pixels), None);
        assert_eq!(api::levels(), [(0, true)]);
        assert_eq!((api::allocations(), api::copies(), api::compressions()), (0, 0, 0));
        assert!(root.files().is_empty());

        api::reset();
        unsafe { upload_base(16, 16, pixels.as_ptr().cast()).unwrap() };
        api::fail_level(0); // GL error, even with a non-null old pointer.
        assert_eq!(chained(16, 16, &pixels), None);
        assert_eq!(api::levels(), [(0, false), (0, true)]);
        assert_eq!((api::allocations(), api::copies()), (0, 0));
        assert!(root.files().is_empty());
    }

    #[test]
    fn failed_growth_leaves_the_old_base_and_never_uses_it_as_a_chain() {
        let root = Root::new("growth-failure");
        let pixels = image(16, 16, 14);
        let prepared = mipmap::compress_chain(16, 16, &pixels, 3, |dst, rgba, _, _| api::compress(dst, rgba)).unwrap();
        for (fail, prepared) in [(api::fail_growth as fn(), None), (api::fail_setup, Some(prepared.clone()))] {
            api::reset();
            fail();
            let ((), source) = with_chain(request(16, 16), || with_prepared(16, 16, prepared, || unsafe {
                shim(16, 16, &pixels);
            }));
            assert_eq!(source, None);
            assert_eq!(unsafe { api::glGetError() }, GL_NO_ERROR, "silent null/setup failure leaves no GL error");
            assert_eq!(api::levels(), [(0, true)]);
            assert_eq!((api::allocations(), api::copies(), api::mip_count()), (1, 0, 1));
            assert_eq!(api::pixels(), prepared_level0(&pixels), "the old non-null base stays usable");
            assert!(root.files().is_empty(), "never write back an undersized allocation");
        }

        api::reset();
        assert_eq!(chained(16, 16, &pixels), Some(Source::Explicit));
        let file = root.files().remove(0);
        let cached = std::fs::read(&file).unwrap();
        api::reset();
        api::fail_growth();
        assert_eq!(chained(16, 16, &pixels), None);
        assert_eq!(api::copies(), 0, "valid cached bytes cannot be copied into the old base");
        assert_eq!(std::fs::read(file).unwrap(), cached);
    }

    fn prepared_level0(pixels: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; pixels.len() / 4];
        api::compress(&mut bytes, pixels);
        bytes
    }

    #[test]
    fn explicit_level_error_aborts_and_restores_single_level() {
        let root = Root::new("explicit-level-failure");
        let pixels = image(32, 32, 15);
        api::reset();
        api::set_stale_error();
        api::fail_level(2);
        assert_eq!(chained(32, 32, &pixels), None);
        assert_eq!(api::levels(), [(0, true), (3, false), (2, false), (0, false)]);
        assert_eq!(api::mip_count(), 1);
        assert_eq!(api::pixels(), prepared_level0(&pixels));
        assert!(root.files().is_empty());
    }

    #[test] fn chain_request_is_scoped_to_one_matching_level0(){unsafe{
        api::reset();
        let pixels = image(16, 16, 5);
        // A request for another size leaves the upload on the old path.
        let ((), source) = with_chain(request(32, 32), || shim(16, 16, &pixels));
        assert_eq!(source, None);
        assert_eq!((api::mip_count(), api::levels()), (1, vec![(0, false)]));
        // Consumed by the first eligible upload; the next one in the scope is level 0 only.
        api::reset();
        let ((), source) = with_chain(request(16, 16), || { shim(16, 16, &pixels); shim(16, 16, &pixels); });
        assert_eq!(source, Some(Source::Explicit));
        assert_eq!(api::mip_count(), 1);
        // Nothing leaks out of the scope.
        api::reset();
        shim(16, 16, &pixels);
        assert_eq!(api::levels(), vec![(0, false)]);
        CHAIN.with(|slot| assert!(slot.borrow().request.is_none() && slot.borrow().installed.is_none()));
    }}

    #[test] fn chain_v2_round_trips_and_second_launch_skips_compression(){
        let root = Root::new("chain-round-trip");
        api::reset();
        let pixels = image(64, 32, 6);
        assert_eq!(chained(64, 32, &pixels), Some(Source::Explicit));
        let expected = api::pixels();
        let files = root.files();
        assert_eq!(files.len(), 1);
        let key = chain_key(&request(64, 32), &pixels);
        assert_eq!(files[0], path(&key));
        let payload = shader_cache::read(&files[0], &key).unwrap();
        let layout = Layout::new(64, 32, 4).unwrap();
        assert_eq!(decode_chain(&payload, &request(64, 32), &layout).unwrap(), expected.as_slice());
        assert_eq!(payload.len(), CHAIN_HEADER + 4 * CHAIN_LEVEL + layout.total);
        api::reset();
        assert_eq!(chained(64, 32, &pixels), Some(Source::Disk));
        assert_eq!(api::compressions(), 0);
        assert_eq!(api::levels(), vec![(0, true)]);
        assert_eq!((api::mip_count(), api::grows()), (4, 1));
        assert_eq!(api::pixels(), expected);
        // Different pixels are a different entry.
        api::reset();
        let mut other = pixels.clone();
        other[0] ^= 1;
        assert_eq!(chained(64, 32, &other), Some(Source::Explicit));
        assert_eq!(root.files().len(), 2);
    }

    #[test] fn chain_v2_header_records_vitagl_offsets(){
        let pixels = image(128, 32, 7);
        let request = request(128, 32);
        let layout = Layout::new(128, 32, request.levels).unwrap();
        let chain = expected_chain(128, 32, &pixels);
        let payload = encode_chain(&request, &layout, &chain);
        assert_eq!(&payload[..8], CHAIN_MAGIC);
        assert_eq!(payload[CHAIN_HEADER - 13], request.levels);
        assert_eq!(u32::from_le_bytes(payload[CHAIN_HEADER - 4..CHAIN_HEADER].try_into().unwrap()) as usize, layout.total);
        for index in 0..usize::from(request.levels) {
            let record = &payload[CHAIN_HEADER + index * CHAIN_LEVEL..][..CHAIN_LEVEL];
            let offset = u32::from_le_bytes(record[..4].try_into().unwrap()) as usize;
            assert_eq!(offset, mipmap::vitagl_mip_offset(index as u32, 128, 32));
            let size = u32::from_le_bytes(record[4..8].try_into().unwrap()) as usize;
            assert_eq!(offset + size, mipmap::vitagl_mip_offset(index as u32 + 1, 128, 32));
        }
        assert_eq!(&payload[payload.len() - chain.len()..], chain.as_slice());
        assert_eq!(decode_chain(&payload, &request, &layout), Some(chain.as_slice()));
    }

    #[test] fn chain_v2_rejects_truncated_corrupt_and_mismatched_entries(){
        let pixels = image(32, 32, 8);
        let request = request(32, 32);
        let layout = Layout::new(32, 32, request.levels).unwrap();
        let chain = expected_chain(32, 32, &pixels);
        let good = encode_chain(&request, &layout, &chain);
        assert!(decode_chain(&good, &request, &layout).is_some());
        for cut in [0, 7, CHAIN_HEADER - 1, CHAIN_HEADER, CHAIN_HEADER + CHAIN_LEVEL, good.len() - 1] {
            assert!(decode_chain(&good[..cut], &request, &layout).is_none(), "truncated at {cut}");
        }
        let mut long = good.clone();
        long.push(0);
        assert!(decode_chain(&long, &request, &layout).is_none(), "trailing byte");
        // Flip one byte anywhere: magic, every header field, every level record, the chain.
        for at in (0..good.len()).step_by(3).chain([good.len() - 1]) {
            let mut bad = good.clone();
            bad[at] ^= 0x40;
            assert!(decode_chain(&bad, &request, &layout).is_none(), "byte {at}");
        }
        // A different cap, level count or size never accepts this payload.
        let other_cap = Request { cap: 256, ..request };
        assert!(decode_chain(&good, &other_cap, &layout).is_none());
        let fewer = Request { levels: request.levels - 1, ..request };
        assert!(decode_chain(&good, &fewer, &Layout::new(32, 32, fewer.levels).unwrap()).is_none());
        // A v1 level-0 payload under any name is not a chain.
        assert!(decode_chain(&chain[..32 * 32], &request, &layout).is_none());
    }

    #[test] fn corrupt_or_truncated_chain_file_is_rebuilt_and_rewritten(){
        let root = Root::new("chain-rebuild");
        api::reset();
        let pixels = image(16, 64, 9);
        assert_eq!(chained(16, 64, &pixels), Some(Source::Explicit));
        let expected = api::pixels();
        let file = root.files().remove(0);
        let original = std::fs::read(&file).unwrap();
        for damage in [original[..original.len() / 2].to_vec(), b"truncated".to_vec(), {
            let mut v = original.clone(); let n = v.len(); v[n - 5] ^= 1; v }] {
            std::fs::write(&file, &damage).unwrap();
            api::reset();
            assert_eq!(chained(16, 64, &pixels), Some(Source::Explicit), "damaged entry rebuilt");
            assert_eq!(api::pixels(), expected);
            assert_eq!(std::fs::read(&file).unwrap(), original, "rewritten through tmp + rename");
            assert!(!file.with_extension("tmp").exists());
            api::reset();
            assert_eq!(chained(16, 64, &pixels), Some(Source::Disk));
        }
        // A valid envelope whose chain header disagrees is also rebuilt.
        let key = chain_key(&request(16, 64), &pixels);
        let mut payload = shader_cache::read(&file, &key).unwrap();
        payload[8] ^= 1;
        shader_cache::write(&file, &key, &payload).unwrap();
        api::reset();
        assert_eq!(chained(16, 64, &pixels), Some(Source::Explicit));
        assert_eq!(std::fs::read(&file).unwrap(), original);
    }

    #[test] fn v1_and_v2_entries_never_read_or_touch_each_other(){unsafe{
        let root = Root::new("v1-v2");
        let pixels = image(16, 16, 10);
        // Key off: the v1 level-0 entry.
        api::reset();
        shim(16, 16, &pixels);
        assert_eq!(api::compressions(), 1);
        let v1_level0 = api::pixels();
        let v1_files = root.files();
        assert_eq!(v1_files.len(), 1);
        let v1_bytes = std::fs::read(&v1_files[0]).unwrap();
        // Key on: the v1 file is no chain; v2 compresses and writes its own file.
        api::reset();
        assert_eq!(chained(16, 16, &pixels), Some(Source::Explicit));
        assert_eq!(api::compressions(), 3);
        let files = root.files();
        assert_eq!(files.len(), 2);
        assert_eq!(std::fs::read(&v1_files[0]).unwrap(), v1_bytes, "the v1 entry is left as it was");
        assert_eq!(api::pixels()[..16 * 16], v1_level0[..], "both paths store the same level 0");
        // Key off again: still the v1 hit, untouched by the chain entry.
        api::reset();
        shim(16, 16, &pixels);
        assert_eq!((api::compressions(), api::mip_count()), (0, 1));
        assert_eq!(api::pixels(), v1_level0);
        // A v1-shaped payload stored under the v2 key is rejected and replaced.
        let v2_key = chain_key(&request(16, 16), &pixels);
        let v2_file = path(&v2_key);
        shader_cache::write(&v2_file, &v2_key, &v1_level0).unwrap();
        api::reset();
        assert_eq!(chained(16, 16, &pixels), Some(Source::Explicit));
        api::reset();
        assert_eq!(chained(16, 16, &pixels), Some(Source::Disk));
        assert_eq!(std::fs::read(&v1_files[0]).unwrap(), v1_bytes);
    }}

    #[test] fn chain_key_covers_size_cap_policy_and_levels(){
        let pixels = image(64, 64, 11);
        let base = request(64, 64);
        let key = chain_key(&base, &pixels);
        assert_ne!(key, chain_key(&Request { cap: 256, ..base }, &pixels));
        assert_ne!(key, chain_key(&Request { levels: base.levels - 1, ..base }, &pixels));
        assert_ne!(key, chain_key(&Request { width: 32, ..base }, &pixels));
        let mut other = pixels.clone();
        other[100] ^= 1;
        assert_ne!(key, chain_key(&base, &other));
        let v1 = shader_cache::key(identity(), b"vitaGL-swizzled-DXT5-level0-v1", &[&64i32.to_le_bytes(), &64i32.to_le_bytes(), &[0], &pixels]);
        assert_ne!(key, v1);
    }

    #[test] fn key_off_uploads_keep_the_level0_path_exactly(){unsafe{
        // Without a request the wrapper makes the same single level-0 call as before.
        api::reset();
        let pixels = image(64, 64, 12);
        shim(64, 64, &pixels);
        assert_eq!(api::levels(), vec![(0, false)]);
        assert_eq!((api::mip_count(), api::grows(), api::compressions()), (1, 0, 1));
        let mut level0 = vec![0; 64 * 64];
        api::compress(&mut level0, &pixels);
        assert_eq!(api::pixels(), level0);
        // A level-0-only prepared payload, as the worker sends with the key off.
        api::reset();
        api::set_stale_error();
        let single = mipmap::compress_chain(64, 64, &pixels, 1, |dst, rgba, _, _| api::compress(dst, rgba)).unwrap();
        with_prepared(64, 64, Some(single), || shim(64, 64, &pixels));
        assert_eq!(api::levels(), vec![(0, true)]);
        assert_eq!((api::mip_count(), api::compressions()), (1, 0));
        assert_eq!(api::pixels(), level0);
        assert_eq!(api::glGetError(), api::OUT_OF_MEMORY, "key-off prepared upload must preserve caller GL error");
        // Key-off v1 disk cache compress and hit paths also preserve caller GL error.
        let _root = Root::new("key-off-gl-error");
        api::reset();
        api::set_stale_error();
        shim(64, 64, &pixels);
        assert_eq!((api::mip_count(), api::compressions()), (1, 1));
        assert_eq!(api::pixels(), level0);
        assert_eq!(api::glGetError(), api::OUT_OF_MEMORY, "key-off v1 compress must preserve caller GL error");
        api::reset();
        api::set_stale_error();
        shim(64, 64, &pixels);
        assert_eq!((api::mip_count(), api::compressions()), (1, 0));
        assert_eq!(api::pixels(), level0);
        assert_eq!(api::glGetError(), api::OUT_OF_MEMORY, "key-off v1 disk hit must preserve caller GL error");
    }}
}
