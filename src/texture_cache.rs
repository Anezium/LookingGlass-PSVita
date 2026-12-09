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
use std::{ffi::c_void, path::{Path,PathBuf}, time::Instant};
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
        pub fn vglGetTexDataPointer(target:u32)->*mut c_void;
        pub static fast_texture_compression:u8;
    }
}
/// A stand-in for one vitaGL texture slot with the allocation rules of
/// `gpu_alloc_compressed_texture`: level 0 replaces the allocation, a level past it grows the
/// chain once (keeping its bytes), a level inside it is written in place, null zero-fills.
#[cfg(test)]
mod api {
    use super::*;
    use std::cell::RefCell;
    #[derive(Default)]
    struct Mock {pixels:Vec<u8>,base:(u32,u32),mip_count:u32,compressions:usize,grows:usize,levels:Vec<(i32,bool)>,fail:bool}
    thread_local! {static MOCK:RefCell<Mock>=RefCell::default();}
    #[allow(non_upper_case_globals)]
    pub static fast_texture_compression:u8=0;
    pub fn reset(){MOCK.with(|m|*m.borrow_mut()=Mock::default());}
    pub fn fail_next_allocation(){MOCK.with(|m|m.borrow_mut().fail=true);}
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
            if level==0 {
                if m.fail{m.fail=false;m.pixels.clear();m.mip_count=0;return;}
                m.base=(width as u32,height as u32);m.mip_count=1;
            }
            let (bw,bh)=m.base;
            let offset=mipmap::vitagl_mip_offset(level as u32,bw,bh);
            let end=mipmap::vitagl_mip_offset(level as u32+1,bw,bh);
            if level==0 {m.pixels=vec![0;end];}
            else if level as u32>=m.mip_count {m.pixels.resize(end,0);m.mip_count=level as u32+1;m.grows+=1;}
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

unsafe fn upload_preswizzled(width: i32, height: i32, bytes: &[u8]) -> bool {
    api::upload(TEXTURE_2D, 0, DXT5, width, height, 0, RGBA, UNSIGNED_BYTE, std::ptr::null());
    let destination = api::vglGetTexDataPointer(TEXTURE_2D);
    if destination.is_null() { return false; }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination.cast(), bytes.len());
    true
}

/// Allocate the whole chain, then copy it in once: level 0 with no pixels, then the smallest
/// level with no pixels, which grows the allocation to `layout.total` and sets the mip count
/// (`gpu_alloc_compressed_texture`, `source/utils/gpu_utils.c:698`).
unsafe fn install_chain(layout: &Layout, bytes: &[u8]) -> bool {
    if bytes.len() != layout.total { return false; }
    let first = layout.levels[0];
    api::upload(TEXTURE_2D, 0, DXT5, first.width.into(), first.height.into(), 0, RGBA, UNSIGNED_BYTE, std::ptr::null());
    if let Some(last) = layout.levels.last().filter(|_| layout.levels.len() > 1) {
        let level = layout.levels.len() as i32 - 1;
        api::upload(TEXTURE_2D, level, DXT5, last.width.into(), last.height.into(), 0, RGBA, UNSIGNED_BYTE, std::ptr::null());
    }
    let destination = api::vglGetTexDataPointer(TEXTURE_2D);
    if destination.is_null() { return false; }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination.cast(), bytes.len());
    true
}

/// Level 0 with its pixels, then levels `n - 1` down to 1 from the box-filtered chain. vitaGL
/// compresses each level into the one allocation the smallest level sized.
unsafe fn upload_levels(layout: &Layout, pixels: &[u8]) {
    let first = layout.levels[0];
    api::upload(TEXTURE_2D, 0, DXT5, first.width.into(), first.height.into(), 0, RGBA, UNSIGNED_BYTE, pixels.as_ptr().cast());
    let chain = mipmap::build_chain(first.width, first.height, pixels);
    for index in mipmap::upload_order(layout.levels.len() as u8) {
        let image = &chain[index - 1];
        api::upload(TEXTURE_2D, index as i32, DXT5, image.width.into(), image.height.into(), 0, RGBA, UNSIGNED_BYTE, image.pixels.as_ptr().cast());
    }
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

/// A world image's level 0 with a chain request armed: the worker's chain, then a v2 disk
/// entry, then explicit level uploads (written back to disk when the cache is on).
unsafe fn upload_chain(request: Request, prepared: Option<PreparedChain>, pixels: &[u8]) -> Source {
    let layout = Layout::new(request.width, request.height, request.levels).expect("validated chain request");
    if let Some(prepared) = prepared.filter(|p| p.levels == request.levels) {
        if install_chain(&layout, &prepared.bytes) { return Source::Prepared; }
    }
    let start = Instant::now();
    let cached = enabled().then(|| { let key = chain_key(&request, pixels); (key, path(&key)) });
    if let Some((key, file)) = &cached {
        if let Some(binary) = shader_cache::read(file, key) {
            match decode_chain(&binary, &request, &layout) {
                Some(chain) if install_chain(&layout, chain) => {
                    eprintln!("[lg/texture-cache] key={} cache=disk-chain levels={} bytes={} elapsed_ms={:.3}",shader_cache::hex(key),request.levels,layout.total,start.elapsed().as_secs_f64()*1000.);
                    return Source::Disk;
                }
                Some(_) => eprintln!("[lg/texture-cache] key={} chain_allocation_failed fallback=compress",shader_cache::hex(key)),
                None => eprintln!("[lg/texture-cache] key={} chain_entry_rejected fallback=compress",shader_cache::hex(key)),
            }
        }
    }
    upload_levels(&layout, pixels);
    if let Some((key, file)) = &cached {
        let compressed = api::vglGetTexDataPointer(TEXTURE_2D);
        if !compressed.is_null() {
            let chain = std::slice::from_raw_parts(compressed.cast::<u8>(), layout.total);
            if let Err(e) = shader_cache::write(file, key, &encode_chain(&request, &layout, chain)) {
                eprintln!("[lg/texture-cache] write_failed key={} error={e}",shader_cache::hex(key));
            }
        }
        eprintln!("[lg/texture-cache] key={} cache=compress-chain levels={} bytes={} elapsed_ms={:.3}",shader_cache::hex(key),request.levels,layout.total,start.elapsed().as_secs_f64()*1000.);
    }
    Source::Explicit
}

/// Runs after Miniquad's immutable-upload shim chooses DXT5. Dynamic images,
/// render targets, fonts, movies and NPOT inputs keep their existing upload path.
#[no_mangle]
pub unsafe extern "C" fn __wrap_glTexImage2D(target:u32,level:i32,internal:i32,width:i32,height:i32,border:i32,format:u32,kind:u32,data:*const c_void) {
    let eligible = eligible(target,level,internal,width,height,border,format,kind,data);
    if eligible {
        let prepared = PREPARED.with(|slot| slot.borrow_mut().take())
            .filter(|(w, h, _)| (*w, *h) == (width, height)).map(|(_, _, chain)| chain);
        let request = CHAIN.with(|slot| {
            let mut slot = slot.borrow_mut();
            let request = slot.request.take()
                .filter(|r| (i32::from(r.width), i32::from(r.height)) == (width, height) && r.levels > 1);
            request.filter(|r| Layout::new(r.width, r.height, r.levels).is_some())
        });
        if let Some(request) = request {
            let pixels = std::slice::from_raw_parts(data.cast::<u8>(), width as usize * height as usize * 4);
            let source = upload_chain(request, prepared, pixels);
            CHAIN.with(|slot| slot.borrow_mut().installed = Some(source));
            return;
        }
        // Level 0 of a prepared chain sits at offset 0; a `nomipmaps` image uses only that.
        if let Some(chain) = prepared {
            let size = width as usize * height as usize;
            let total = u16::try_from(width).ok().zip(u16::try_from(height).ok())
                .and_then(|(w, h)| Layout::new(w, h, chain.levels)).map(|l| l.total);
            if total == Some(chain.bytes.len()) && upload_preswizzled(width, height, &chain.bytes[..size]) {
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

    #[test] fn explicit_chain_uploads_level0_then_smallest_then_descending_with_one_grow(){
        api::reset();
        let pixels = image(64, 64, 1);
        assert_eq!(chained(64, 64, &pixels), Some(Source::Explicit));
        assert_eq!(api::levels(), vec![(0, false), (4, false), (3, false), (2, false), (1, false)]);
        assert_eq!(api::grows(), 1, "the smallest level sizes the allocation once");
        assert_eq!(api::mip_count(), 5);
        assert_eq!(api::compressions(), 5);
        assert_eq!(api::pixels(), expected_chain(64, 64, &pixels));
        // Long and thin: 8 x 512 has level 1 at 4 x 256 and nothing after it.
        api::reset();
        let thin = image(8, 512, 2);
        assert_eq!(chained(8, 512, &thin), Some(Source::Explicit));
        assert_eq!(api::levels(), vec![(0, false), (1, false)]);
        assert_eq!((api::mip_count(), api::grows()), (2, 1));
        assert_eq!(api::pixels(), expected_chain(8, 512, &thin));
        api::reset();
        let wide = image(512, 8, 3);
        assert_eq!(chained(512, 8, &wide), Some(Source::Explicit));
        assert_eq!(api::pixels(), expected_chain(512, 8, &wide));
    }

    #[test] fn prepared_chain_installs_with_one_grow_and_one_copy(){unsafe{
        api::reset();
        let pixels = image(32, 64, 4);
        let chain = mipmap::compress_chain(32, 64, &pixels, 4, |dst, rgba, _, _| api::compress(dst, rgba)).unwrap();
        let ((), source) = with_chain(request(32, 64), || with_prepared(32, 64, Some(chain.clone()), || shim(32, 64, &pixels)));
        assert_eq!(source, Some(Source::Prepared));
        assert_eq!(api::compressions(), 0, "the worker already compressed every level");
        assert_eq!(api::levels(), vec![(0, true), (3, true)]);
        assert_eq!((api::mip_count(), api::grows()), (4, 1));
        assert_eq!(api::pixels(), chain.bytes);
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
        assert_eq!(api::levels(), vec![(0, true), (3, true)]);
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
        let single = mipmap::compress_chain(64, 64, &pixels, 1, |dst, rgba, _, _| api::compress(dst, rgba)).unwrap();
        with_prepared(64, 64, Some(single), || shim(64, 64, &pixels));
        assert_eq!(api::levels(), vec![(0, true)]);
        assert_eq!((api::mip_count(), api::compressions()), (1, 0));
        assert_eq!(api::pixels(), level0);
    }}
}
