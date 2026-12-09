//! Explicit DXT5 mip chains for power-of-two world images on the Vita (`world_dxt5_mipmaps`,
//! default off). With the key off nothing here runs and every upload is the level-0 path.
//!
//! vitaGL facts this rests on (pinned vitaGL `dca4b9d`):
//! - `glGenerateMipmap` (`source/textures.c:2179`) stores `GL_INVALID_OPERATION` (0x502) and
//!   returns for the PVRT..UBC3 formats. DXT5 is `UBC3_ABGR`, so a DXT5 world image keeps one
//!   level unless its levels are uploaded one by one.
//! - `glTexImage2D(level > 0, GL_COMPRESSED_RGBA_S3TC_DXT5_EXT, w, h, 0, GL_RGBA,
//!   GL_UNSIGNED_BYTE, rgba)` reaches `gpu_alloc_compressed_texture(level, ...)`
//!   (`source/utils/gpu_utils.c:698`). A level past the current allocation reallocates it to the
//!   chain `0..=level`, keeping the bytes already there, and sets `mip_count = level + 1`. A level
//!   inside the allocation is written in place. Non-null pixels go through `dxt_compress` at the
//!   level's offset; a null pointer zero-fills the level.
//! - The chain is contiguous. Level `n` starts at `gpu_get_compressed_mip_offset(n)`, the sum of
//!   the sizes of levels `0..n`; each UBC3 level is `ceil(w / 4) * ceil(h / 4) * 16` bytes with
//!   both sides halved per level (floor 1). [`vitagl_mip_offset`] restates that formula and the
//!   tests hold [`Layout`] to it.
//!
//! Level 0, then the smallest level, then the rest in descending level order therefore grows the
//! allocation exactly once past level 0. The level-0 wrapper in `texture_cache.rs` performs those
//! uploads, or installs a prepared or cached contiguous chain with one copy.
// Host builds keep the module for the worker's chain builder and the tests.
#![cfg_attr(not(target_os = "vita"), allow(dead_code))]
use crate::texture::RgbaImage;
use std::cell::Cell;

/// Smallest level side: one DXT block.
pub(crate) const MIN_LEVEL_SIDE: u16 = 4;
/// `GL_COMPRESSED_RGBA_S3TC_DXT5_EXT`, the format the miniquad Vita shim stores world images in.
pub(crate) const DXT5_FORMAT: u32 = 0x83f3;
/// The downsampling rule recorded in cache keys: a 2 x 2 box filter of the previous level, both
/// sides halving together, stopping at the 4 x 4 block floor. Change it with the filter.
pub(crate) const POLICY_BOX2X2_FLOOR4: u8 = 1;

/// The miniquad Vita shim stores a POT RGBA8 level 0 of at least 4 x 4 as DXT5.
pub(crate) fn stored_as_dxt5(width: u16, height: u16) -> bool {
    width.is_power_of_two() && height.is_power_of_two() && width >= MIN_LEVEL_SIDE && height >= MIN_LEVEL_SIDE
}

/// Sizes of levels 1.. for a level 0 of `width` x `height`. Both sides halve together and the
/// chain stops before either side would drop below one DXT block, so `8 x 512` ends at
/// `4 x 256`. Empty unless a DXT5 level 0 is at least 8 x 8.
pub(crate) fn chain_sizes(width: u16, height: u16) -> Vec<(u16, u16)> {
    let mut sizes = Vec::new();
    if !stored_as_dxt5(width, height) {
        return sizes;
    }
    let (mut w, mut h) = (width, height);
    while w / 2 >= MIN_LEVEL_SIDE && h / 2 >= MIN_LEVEL_SIDE {
        w /= 2;
        h /= 2;
        sizes.push((w, h));
    }
    sizes
}

/// Levels in the full chain, level 0 included. 0 when level 0 is not stored as DXT5.
pub(crate) fn level_count(width: u16, height: u16) -> u8 {
    if !stored_as_dxt5(width, height) {
        return 0;
    }
    // A 512-side image has at most 8 levels; a u16 side at most 15.
    1 + chain_sizes(width, height).len() as u8
}

/// Bytes of one DXT5 level as vitaGL sizes it: 16 bytes per 4 x 4 block
/// (`gpu_get_compressed_mip_size`).
pub(crate) fn dxt5_level_bytes(width: u16, height: u16) -> usize {
    usize::from(width).div_ceil(4) * usize::from(height).div_ceil(4) * 16
}

/// `gpu_get_compressed_mip_offset(level, width, height, UBC3)` (`source/utils/gpu_utils.c:580`):
/// the sizes of levels `0..level`, each side halved per level with a floor of 1. The tests and
/// the mock driver hold [`Layout`] to it.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn vitagl_mip_offset(level: u32, width: u32, height: u32) -> usize {
    let (mut w, mut h, mut size) = (width, height, 0usize);
    for _ in 0..level {
        size += (w as usize).div_ceil(4) * (h as usize).div_ceil(4) * 16;
        if w > 1 {
            w /= 2;
        }
        if h > 1 {
            h /= 2;
        }
    }
    size
}

/// One level of a contiguous swizzled DXT5 chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Level {
    pub width: u16,
    pub height: u16,
    pub offset: usize,
    pub size: usize,
}

/// Where each level of a `levels`-level chain sits in vitaGL's allocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub levels: Vec<Level>,
    pub total: usize,
}

impl Layout {
    /// The first `levels` levels of the chain for a DXT5 level 0 of `width` x `height`. `None`
    /// for a level 0 that is not DXT5, for no levels, or for more levels than the chain has.
    pub(crate) fn new(width: u16, height: u16, levels: u8) -> Option<Self> {
        if levels == 0 || levels > level_count(width, height) {
            return None;
        }
        let mut out = Vec::with_capacity(usize::from(levels));
        let (mut w, mut h, mut offset) = (width, height, 0);
        for _ in 0..levels {
            let size = dxt5_level_bytes(w, h);
            out.push(Level { width: w, height: h, offset, size });
            offset += size;
            w /= 2;
            h /= 2;
        }
        Some(Self { levels: out, total: offset })
    }
}

/// Upload order for levels 1..`levels`: the smallest level first, which sizes vitaGL's
/// allocation for the whole chain in one realloc, then the others in descending level order,
/// each written in place.
pub(crate) fn upload_order(levels: u8) -> impl Iterator<Item = usize> {
    (1..usize::from(levels)).rev()
}

/// RGBA levels 1.., each a 2 x 2 box filter of the previous level, from the exact level-0 bytes
/// the upload stores (already under the size cap).
pub(crate) fn build_chain(width: u16, height: u16, pixels: &[u8]) -> Vec<RgbaImage> {
    let mut levels: Vec<RgbaImage> = Vec::new();
    for (w, h) in chain_sizes(width, height) {
        let (pw, ph, previous) = levels
            .last()
            .map_or((width, height, pixels), |l| (l.width, l.height, l.pixels.as_slice()));
        let (nw, nh, next) = crate::texture::downsample_2x(pw, ph, previous);
        debug_assert_eq!((nw, nh), (w, h));
        levels.push(RgbaImage { width: nw, height: nh, pixels: next });
    }
    levels
}

/// A swizzled DXT5 chain prepared off the owner thread, levels `0..levels` in vitaGL's layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedChain {
    pub levels: u8,
    pub bytes: Vec<u8>,
}

/// Compress level 0 and, for `levels > 1`, the box-filtered levels after it into one contiguous
/// buffer at the [`Layout`] offsets. `compress(dst, rgba, w, h)` writes one swizzled level.
pub(crate) fn compress_chain(
    width: u16,
    height: u16,
    level0: &[u8],
    levels: u8,
    mut compress: impl FnMut(&mut [u8], &[u8], u16, u16),
) -> Option<PreparedChain> {
    let layout = Layout::new(width, height, levels)?;
    if level0.len() != usize::from(width) * usize::from(height) * 4 {
        return None;
    }
    let mut bytes = vec![0; layout.total];
    let first = layout.levels[0];
    compress(&mut bytes[first.offset..][..first.size], level0, width, height);
    if levels > 1 {
        let chain = build_chain(width, height, level0);
        for (level, image) in layout.levels[1..].iter().zip(&chain) {
            compress(&mut bytes[level.offset..][..level.size], &image.pixels, image.width, image.height);
        }
    }
    Some(PreparedChain { levels, bytes })
}

/// The chain an immutable upload of a `width` x `height` world image should carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    /// Stored level-0 size, after the upload cap.
    pub width: u16,
    pub height: u16,
    /// Level count including level 0, at least 2.
    pub levels: u8,
    /// The size cap applied to level 0.
    pub cap: u16,
}

/// `world_dxt5_mipmaps` from the renderer config. Always off without the Vita renderer.
pub(crate) fn enabled() -> bool {
    #[cfg(feature = "vita_renderer")]
    return super::vita_renderer::config().world_dxt5_mipmaps;
    #[cfg(not(feature = "vita_renderer"))]
    false
}

/// The chain request for a world image of source size `width` x `height` under the size cap
/// `cap`. `None` when level 0 would not be stored as DXT5 or has no level above one block.
pub(crate) fn request_for(width: u16, height: u16, cap: Option<u16>) -> Option<Request> {
    let (w, h) = crate::texture::stored_size(width, height, cap);
    let levels = level_count(w, h);
    (levels > 1).then(|| Request { width: w, height: h, levels, cap: cap.unwrap_or(0) })
}

/// The chain request for one mipmapped world upload, or `None` when the key is off, off the
/// Vita (host GL builds its own levels), or for an image the shim keeps out of DXT5.
pub(crate) fn request(width: u16, height: u16) -> Option<Request> {
    if !cfg!(target_os = "vita") || !enabled() {
        return None;
    }
    request_for(width, height, crate::texture::immutable_upload_cap())
}

/// Where an installed chain came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// The texture worker's contiguous chain, copied once.
    Prepared,
    /// A validated `vitaGL-swizzled-DXT5-chain-v2` disk entry, copied once.
    Disk,
    /// Level 0, then levels `n - 1` down to 1, compressed by vitaGL.
    Explicit,
}

/// Run one immutable upload with `request` armed for the level-0 wrapper. Returns the upload and
/// whether the full chain went up; when it did not, the caller keeps the old generate path.
/// `None` runs `upload` untouched.
pub(crate) fn upload<T>(request: Option<Request>, upload: impl FnOnce() -> T) -> (T, bool) {
    let Some(request) = request else { return (upload(), false) };
    #[cfg(target_os = "vita")]
    {
        let (value, source) = crate::texture_cache::with_chain(request, upload);
        note(request, source);
        (value, source.is_some())
    }
    #[cfg(not(target_os = "vita"))]
    {
        let _ = request;
        (upload(), false)
    }
}

#[derive(Clone, Copy, Default)]
struct Totals {
    textures: u32,
    extra_bytes: usize,
    prepared: u32,
    disk: u32,
    explicit: u32,
    skipped: u32,
    /// Open reports: a load that retries inside itself prints once, for the outer load.
    depth: u32,
}

thread_local! {
    static TOTALS: Cell<Totals> = const { Cell::new(Totals { textures: 0, extra_bytes: 0, prepared: 0, disk: 0, explicit: 0, skipped: 0, depth: 0 }) };
}

fn note(request: Request, source: Option<Source>) {
    TOTALS.with(|t| {
        let mut v = t.get();
        match source {
            None => v.skipped += 1,
            Some(source) => {
                v.textures += 1;
                v.extra_bytes += Layout::new(request.width, request.height, request.levels)
                    .map_or(0, |l| l.total - l.levels[0].size);
                match source {
                    Source::Prepared => v.prepared += 1,
                    Source::Disk => v.disk += 1,
                    Source::Explicit => v.explicit += 1,
                }
            }
        }
        t.set(v);
    });
}

/// One world load: resets the counters; when the outermost report drops it prints them once,
/// only with the key on.
pub(crate) struct LoadReport;

impl LoadReport {
    pub(crate) fn begin() -> Self {
        TOTALS.with(|t| {
            let v = t.get();
            t.set(if v.depth == 0 { Totals { depth: 1, ..Totals::default() } } else { Totals { depth: v.depth + 1, ..v } });
        });
        LoadReport
    }
}

impl Drop for LoadReport {
    fn drop(&mut self) {
        let t = TOTALS.with(|t| {
            let v = Totals { depth: t.get().depth.saturating_sub(1), ..t.get() };
            t.set(v);
            v
        });
        if t.depth > 0 || !cfg!(target_os = "vita") || !enabled() {
            return;
        }
        eprintln!(
            "[lg/mipmap] world_dxt5_mipmaps=true textures={} extra_vram_kib={} prepared={} disk={} explicit={} skipped={}",
            t.textures,
            t.extra_bytes.div_ceil(1024),
            t.prepared,
            t.disk,
            t.explicit,
            t.skipped,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_halves_both_sides_and_stops_at_one_block() {
        assert_eq!(chain_sizes(256, 256), vec![(128, 128), (64, 64), (32, 32), (16, 16), (8, 8), (4, 4)]);
        assert_eq!(chain_sizes(256, 64), vec![(128, 32), (64, 16), (32, 8), (16, 4)]);
        assert_eq!(chain_sizes(8, 8), vec![(4, 4)]);
        for (w, h) in [(4, 4), (4, 64), (64, 4)] {
            assert!(chain_sizes(w, h).is_empty(), "{w}x{h} has no level above one block");
            assert_eq!(level_count(w, h), 1);
        }
        for (w, h) in [(48, 64), (64, 100), (2, 2), (0, 8), (3, 512)] {
            assert!(chain_sizes(w, h).is_empty(), "{w}x{h} is not stored as DXT5");
            assert_eq!(level_count(w, h), 0);
            assert!(request_for(w, h, Some(512)).is_none());
        }
        assert_eq!(level_count(512, 512), 8);
        for (w, h) in [(512u16, 512u16), (256, 32), (1024, 8), (8, 512), (512, 8)] {
            for (lw, lh) in chain_sizes(w, h) {
                assert!(lw >= MIN_LEVEL_SIDE && lh >= MIN_LEVEL_SIDE);
            }
        }
    }

    #[test]
    fn long_thin_images_stop_when_the_short_side_reaches_one_block() {
        assert_eq!(chain_sizes(8, 512), vec![(4, 256)]);
        assert_eq!(chain_sizes(512, 8), vec![(256, 4)]);
        assert_eq!(level_count(8, 512), 2);
        let pixels = [7u8, 8, 9, 10].repeat(8 * 512);
        let levels = build_chain(8, 512, &pixels);
        assert_eq!(levels.len(), 1);
        assert_eq!((levels[0].width, levels[0].height), (4, 256));
        assert_eq!(levels[0].pixels.len(), 4 * 256 * 4);
        assert!(levels[0].pixels.chunks_exact(4).all(|p| p == [7, 8, 9, 10]));
        let layout = Layout::new(8, 512, 2).unwrap();
        assert_eq!(layout.levels[1], Level { width: 4, height: 256, offset: 8 * 512, size: 4 * 256 });
        assert_eq!(request_for(8, 512, Some(512)), Some(Request { width: 8, height: 512, levels: 2, cap: 512 }));
        assert_eq!(request_for(512, 8, Some(512)), Some(Request { width: 512, height: 8, levels: 2, cap: 512 }));
        // 4 x 512 has no level above one block.
        assert!(request_for(4, 512, Some(512)).is_none());
    }

    #[test]
    fn box_filter_levels_average_each_2x2_block() {
        // 8 x 8: each 2 x 2 block holds 0, 4, 8, 12 in every channel: (24 + 2) >> 2 = 6.
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for y in 0..8 {
            for x in 0..8 {
                let v = ((y % 2) * 2 + (x % 2)) as u8 * 4;
                pixels[(y * 8 + x) * 4..][..4].copy_from_slice(&[v, v, v, v]);
            }
        }
        let levels = build_chain(8, 8, &pixels);
        assert_eq!(levels.len(), 1);
        assert_eq!((levels[0].width, levels[0].height), (4, 4));
        assert!(levels[0].pixels.iter().all(|&p| p == 6), "{:?}", levels[0].pixels);

        // Each level filters the previous one, not level 0.
        let ramp: Vec<u8> = (0..16 * 16).flat_map(|i| [(i % 256) as u8, (i / 16) as u8, 0, 255]).collect();
        let levels = build_chain(16, 16, &ramp);
        let (_, _, direct) = crate::texture::downsample_2x(8, 8, &levels[0].pixels);
        assert_eq!(levels[1].pixels, direct);

        // A flat image stays flat at every level; every level has its exact byte size.
        let flat = [10u8, 20, 30, 255].repeat(64 * 16);
        let levels = build_chain(64, 16, &flat);
        assert_eq!(levels.iter().map(|l| (l.width, l.height)).collect::<Vec<_>>(), chain_sizes(64, 16));
        for l in &levels {
            assert_eq!(l.pixels.len(), usize::from(l.width) * usize::from(l.height) * 4);
            assert!(l.pixels.chunks_exact(4).all(|p| p == [10, 20, 30, 255]));
        }
        assert!(build_chain(4, 4, &[0; 64]).is_empty());
        assert!(build_chain(48, 64, &vec![0; 48 * 64 * 4]).is_empty());
    }

    #[test]
    fn layout_offsets_match_vitagl_mip_offsets() {
        for (w, h) in [(4u16, 4u16), (8, 8), (512, 512), (256, 64), (64, 256), (8, 512), (512, 8), (16, 4), (32, 128)] {
            let count = level_count(w, h);
            let layout = Layout::new(w, h, count).unwrap();
            assert_eq!(layout.levels.len(), usize::from(count));
            for (index, level) in layout.levels.iter().enumerate() {
                assert_eq!(level.offset, vitagl_mip_offset(index as u32, w.into(), h.into()), "{w}x{h} level {index}");
                assert_eq!(level.size, dxt5_level_bytes(level.width, level.height));
                assert_eq!((level.width, level.height), (w >> index, h >> index));
            }
            assert_eq!(layout.total, vitagl_mip_offset(count.into(), w.into(), h.into()));
            // Every shorter chain is a prefix of the full one.
            for shorter in 1..count {
                let prefix = Layout::new(w, h, shorter).unwrap();
                assert_eq!(prefix.levels[..], layout.levels[..usize::from(shorter)]);
            }
        }
        // 512 x 512: 256 KiB level 0 plus about a third more.
        let full = Layout::new(512, 512, 8).unwrap();
        assert_eq!(full.total, 262_144 + 65_536 + 16_384 + 4_096 + 1_024 + 256 + 64 + 16);
        assert!(Layout::new(512, 512, 9).is_none());
        assert!(Layout::new(512, 512, 0).is_none());
        assert!(Layout::new(48, 64, 1).is_none());
        // Past the 4 x 4 floor vitaGL still rounds each side up to one block: 8 x 8, 4 x 4,
        // then 2 x 2 and 1 x 1 each padded to one 16-byte block.
        assert_eq!(vitagl_mip_offset(4, 8, 8), 64 + 16 + 16 + 16);
    }

    #[test]
    fn upload_order_is_smallest_level_then_descending() {
        assert_eq!(upload_order(8).collect::<Vec<_>>(), vec![7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(upload_order(2).collect::<Vec<_>>(), vec![1]);
        assert_eq!(upload_order(1).count(), 0);
    }

    #[test]
    fn compress_chain_places_each_level_at_its_offset() {
        let pixels: Vec<u8> = (0..32 * 16 * 4).map(|i| (i * 7 % 251) as u8).collect();
        let mut calls = Vec::new();
        let chain = compress_chain(32, 16, &pixels, 3, |dst, rgba, w, h| {
            calls.push((w, h, dst.len(), rgba.len()));
            dst.fill(w as u8 ^ h as u8);
        })
        .unwrap();
        assert_eq!(calls, vec![(32, 16, 512, 2048), (16, 8, 128, 512), (8, 4, 32, 128)]);
        let layout = Layout::new(32, 16, 3).unwrap();
        assert_eq!(chain.levels, 3);
        assert_eq!(chain.bytes.len(), layout.total);
        for level in &layout.levels {
            assert!(chain.bytes[level.offset..][..level.size].iter().all(|&b| b == level.width as u8 ^ level.height as u8));
        }
        // One level is the old level-0 payload: one call, w * h bytes.
        let single = compress_chain(32, 16, &pixels, 1, |dst, _, _, _| dst.fill(1)).unwrap();
        assert_eq!(single.bytes, vec![1; 512]);
        assert!(compress_chain(32, 16, &pixels[4..], 1, |_, _, _, _| ()).is_none());
        assert!(compress_chain(32, 16, &pixels, 4, |_, _, _, _| ()).is_none());
    }

    #[test]
    fn request_applies_the_size_cap_to_level_zero() {
        assert_eq!(request_for(1024, 1024, Some(512)), Some(Request { width: 512, height: 512, levels: 8, cap: 512 }));
        // 1024 x 16 under a 256 cap stores 256 x 4: one block high, no level above it.
        assert_eq!(crate::texture::stored_size(1024, 16, Some(256)), (256, 4));
        assert!(request_for(1024, 16, Some(256)).is_none());
        assert_eq!(request_for(64, 64, Some(16)), Some(Request { width: 16, height: 16, levels: 3, cap: 16 }));
        assert_eq!(request_for(64, 64, None), Some(Request { width: 64, height: 64, levels: 5, cap: 0 }));
    }

    #[test]
    fn nested_load_reports_keep_one_set_of_totals() {
        let outer = LoadReport::begin();
        note(Request { width: 64, height: 64, levels: 5, cap: 512 }, Some(Source::Explicit));
        {
            let _inner = LoadReport::begin();
            note(Request { width: 8, height: 512, levels: 2, cap: 512 }, Some(Source::Disk));
            note(Request { width: 8, height: 8, levels: 2, cap: 512 }, None);
        }
        let t = TOTALS.with(Cell::get);
        assert_eq!((t.depth, t.textures, t.explicit, t.disk, t.skipped), (1, 2, 1, 1, 1));
        assert_eq!(t.extra_bytes, (1024 + 256 + 64 + 16) + 4 * 256);
        drop(outer);
        assert_eq!(TOTALS.with(Cell::get).depth, 0);
        let _next = LoadReport::begin();
        assert_eq!(TOTALS.with(Cell::get).textures, 0, "a new load starts from zero");
    }

    #[test]
    fn host_builds_never_request_a_chain() {
        // Host GL keeps glGenerateMipmap; only the Vita stores world images as DXT5.
        assert!(request(64, 64).is_none());
        let (value, chained) = upload(None, || 7);
        assert_eq!((value, chained), (7, false));
    }

    #[cfg(feature = "vita_renderer")]
    #[test]
    fn key_follows_world_dxt5_mipmaps_and_defaults_off() {
        use crate::render::vita_renderer::{with_config, with_ship_profile};
        assert!(!with_config(|_| (), enabled));
        assert!(!with_ship_profile(enabled));
        assert!(with_config(|c| c.world_dxt5_mipmaps = true, enabled));
        // Key off: no request, so the upload runs untouched and keeps glGenerateMipmap.
        with_config(|_| (), || {
            assert!(request(256, 256).is_none());
            assert_eq!(upload(request(256, 256), || 1), (1, false));
        });
    }
}
