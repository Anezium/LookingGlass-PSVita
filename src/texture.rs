use crate::assets::Assets;
use anyhow::{ensure, Context, Result};
use macroquad::prelude::Texture2D;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// Longest side, in pixels, of an RGBA8 texture uploaded on Vita.
/// The Android fork's profiles use 1024, 512 and 256. Vita uses the middle value.
/// Desktop uploads ignore this cap.
#[cfg_attr(not(any(test, target_os = "vita")), allow(dead_code))]
pub const VITA_TEXTURE_MAX_DIM: u16 = 512;

/// The sampler state an upload is keyed for. Wrap and filter are GPU state, not
/// texels, so a readback cannot see them: a shared upload never changes its
/// sampler after a consumer receives it. Repeat has its own key and is set at
/// upload, before the texture is handed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sampler {
    Clamp,
    Repeat,
}

impl Sampler {
    /// The cache key for one path at one sampler state. Clamp keeps the bare
    /// path, so the clamp entries read exactly as they did before.
    fn key(self, path: &str) -> String {
        match self {
            Sampler::Clamp => path.to_owned(),
            Sampler::Repeat => format!("{path}\u{1}repeat"),
        }
    }
}

/// The launch's shared uploads for `load_texture_share`, and how they were served.
#[derive(Default)]
struct Shared {
    uploaded: BTreeMap<String, Entry>,
    hits: u32,
    misses: u32,
}

struct Entry {
    texture: Texture2D,
    zero_alpha: bool,
    color_without_alpha: bool,
    sampler: Sampler,
}

thread_local! {
    static SHARED: RefCell<Shared> = RefCell::new(Shared::default());
    // Image-only equivalence within one original base upload. Never stores a Surface.
    static MATERIAL_IMAGES: RefCell<BTreeMap<String, SharedTexture>> = RefCell::new(BTreeMap::new());
    /// Loads whose textures may be cached. Outside a window the cache is inert.
    static SHARE_WINDOW: Cell<u32> = const { Cell::new(0) };
}

/// One load's window on the shared-upload cache. Outside a window nothing is
/// retained; dropping the last guard clears every entry. A load holds one from
/// its first upload to its last, so an early `?` or a failed recovery cannot
/// keep strong texture owners across a load, map or retirement boundary.
/// The guard is `#[must_use]`: dropping it at once would cache nothing.
#[must_use = "the load window closes as soon as the guard drops"]
pub(crate) struct LoadScope(());

impl Drop for LoadScope {
    fn drop(&mut self) {
        let closed = SHARE_WINDOW.with(|depth| {
            let left = depth.get().saturating_sub(1);
            depth.set(left);
            left == 0
        });
        if closed {
            release_shared();
        }
    }
}

/// Open a load window. Nested scopes share one window; the outermost drop clears.
pub(crate) fn load_scope() -> LoadScope {
    SHARE_WINDOW.with(|depth| depth.set(depth.get() + 1));
    LoadScope(())
}

fn share_window() -> bool {
    SHARE_WINDOW.with(|depth| depth.get() > 0)
}

/// One uploaded texture and the facts a caller cannot recompute after a reuse.
#[derive(Clone)]
pub(crate) struct SharedTexture {
    pub texture: Texture2D,
    /// Every texel is fully transparent, as `fill_cuts` reads it.
    pub zero_alpha: bool,
    /// Every texel is fully transparent but some texel has colour: a
    /// `GL_ONE GL_ONE` stage still adds that colour (`roguespray/water1`).
    pub color_without_alpha: bool,
    /// Unique per request, even on a cache hit: the private upload OFF would create.
    pub upload_identity: u64,
}

fn zero_alpha(pixels: &[u8]) -> bool {
    !pixels.is_empty() && pixels.chunks_exact(4).all(|p| p[3] == 0)
}

pub(crate) fn color_without_alpha(pixels: &[u8]) -> bool {
    zero_alpha(pixels) && pixels.chunks_exact(4).any(|p| p[..3] != [0, 0, 0])
}

/// `load_texture_share` is on in the RC12 release input and off in every earlier one;
/// without `vita_renderer` the key has no reader, so off.
fn share_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SHARE.with(|v| v.get()) { return on; }
    #[cfg(feature = "vita_renderer")]
    { crate::render::vita_renderer::config().load_texture_share }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}

#[cfg(test)]
thread_local! { static TEST_SHARE: Cell<Option<bool>> = const { Cell::new(None) }; }
#[cfg(test)]
pub(crate) fn set_share_for_test(on: Option<bool>) { TEST_SHARE.with(|v| v.set(on)); }

/// Whether this upload may be kept and reused. The key alone never retains a
/// texture between loads; the load window is required as well.
fn retains_shared_uploads() -> bool {
    share_enabled() && share_window()
}

/// Decode and upload one asset path, or reuse the copy this load already uploaded.
///
/// Two callers that name the same resolved path and sampler get the same pixels
/// from the same archive entry, so the second read, decode and GPU allocation are
/// pure repetition. The texture is returned as a strong clone, so a shared entry
/// is never freed while any of its users lives. The load guard clears the keys at
/// the end of its window (`release_shared`), on success and every error alike.
pub(crate) fn decode_upload_shared(assets: &mut Assets, path: &str) -> Result<Texture2D> {
    decode_upload_shared_sampled(assets, path, Sampler::Clamp)
}

/// The same, keeping the zero-alpha verdict for `fill_cuts`.
pub(crate) fn decode_upload_shared_full(assets: &mut Assets, path: &str) -> Result<SharedTexture> {
    decode_upload_keyed(assets, path, Sampler::Clamp)
}

/// The same, for a caller that samples with repeat wrap. Repeat and clamp cannot
/// share a GPU texture without changing sampling, so they use distinct keys and
/// the repeat upload sets its wrap once, before any consumer sees it.
pub(crate) fn decode_upload_shared_tiling(assets: &mut Assets, path: &str) -> Result<Texture2D> {
    decode_upload_shared_sampled(assets, path, Sampler::Repeat)
}

/// The same, for a caller that names the sampler its base texture needs.
pub(crate) fn decode_upload_shared_sampled(
    assets: &mut Assets,
    path: &str,
    sampler: Sampler,
) -> Result<Texture2D> {
    decode_upload_keyed(assets, path, sampler).map(|s| s.texture)
}

/// RC11 registered several surfaces against a locally cached base image. Its
/// last-registration lookup gave those surfaces the same stage images. Preserve
/// that image equivalence without selecting anyone else's material recipe.
/// The original base upload, layer slot and animation frame fence independent
/// uploads/frames, even if load_texture_share gives all of them one GPU binding.
pub(crate) fn material_image(
    assets: &mut Assets, base: &Texture2D, base_identity: Option<u64>,
    layer: usize, frame: usize, path: &str, sampler: Sampler,
) -> Result<SharedTexture> {
    let owner = base_identity.map_or_else(
        || format!("private:{:?}", base.raw_miniquad_id()), |id| format!("upload:{id}"));
    let key = format!("{owner}:{layer}:{frame}:{}", sampler.key(path));
    if share_window() {
        if let Some(image) = MATERIAL_IMAGES.with(|images| images.borrow().get(&key).cloned()) {
            return Ok(image);
        }
    }
    let image = decode_upload_keyed(assets, path, sampler)?;
    if share_window() {
        MATERIAL_IMAGES.with(|images| images.borrow_mut().insert(key, image.clone()));
    }
    Ok(image)
}

pub(crate) fn decode_upload_keyed(assets: &mut Assets, path: &str, sampler: Sampler) -> Result<SharedTexture> {
    thread_local! { static NEXT_UPLOAD: Cell<u64> = const { Cell::new(1) }; }
    let upload_identity = NEXT_UPLOAD.with(|n| { let v = n.get(); n.set(v.checked_add(1).expect("upload identity overflow")); v });
    let share = retains_shared_uploads();
    let key = sampler.key(path);
    if share {
        let hit = SHARED.with(|s| {
            let mut s = s.borrow_mut();
            match s.uploaded.get(&key) {
                Some(entry) => {
                    let found = (entry.texture.clone(), entry.zero_alpha, entry.color_without_alpha, entry.sampler);
                    s.hits += 1;
                    Some(found)
                }
                None => { s.misses += 1; None }
            }
        });
        if let Some((texture, zero_alpha, color_without_alpha, stored)) = hit {
            ensure!(
                stored == sampler,
                "shared upload {path} was reused with a different sampler"
            );
            let shared = SharedTexture { texture, zero_alpha, color_without_alpha, upload_identity };
            verify_hit(assets, path, &shared)?;
            return Ok(shared);
        }
    }
    let image = decode(assets, path)?;
    let texture = upload_rgba8(image.width, image.height, &image.pixels);
    texture.set_filter(macroquad::texture::FilterMode::Linear);
    #[cfg(feature = "vita_renderer")]
    {
        let config = crate::render::vita_renderer::config();
        if config.actor_zero_glow || config.actor_glow_subset {
            crate::render_fx::retained::zero_glow::note_texture(path, &texture, &image);
        }
    }
    if sampler == Sampler::Repeat {
        set_wrap_repeat(&texture);
    }
    let shared = SharedTexture {
        texture,
        zero_alpha: zero_alpha(&image.pixels),
        color_without_alpha: color_without_alpha(&image.pixels),
        upload_identity,
    };
    if share {
        SHARED.with(|s| {
            let mut s = s.borrow_mut();
            s.uploaded.insert(key, Entry {
                texture: shared.texture.clone(),
                zero_alpha: shared.zero_alpha,
                color_without_alpha: shared.color_without_alpha,
                sampler,
            });
        });
    }
    Ok(shared)
}

/// The one place a shared upload's wrap is set: at upload, before it is handed
/// out. No caller mutates a shared texture's sampler afterwards, because wrap is
/// not part of the pixel bytes the reuse check compares.
fn set_wrap_repeat(texture: &Texture2D) {
    unsafe {
        macroquad::prelude::get_internal_gl().quad_context.texture_set_wrap(
            texture.raw_miniquad_id(),
            macroquad::miniquad::TextureWrap::Repeat,
            macroquad::miniquad::TextureWrap::Repeat,
        );
    }
}

/// Host check only: a reused upload must read back exactly like a fresh one.
/// Off unless `LOOKING_GLASS_TEXTURE_SHARE_VERIFY` is set; the Vita has no readback.
fn verify_hit(assets: &mut Assets, path: &str, shared: &SharedTexture) -> Result<()> {
    #[cfg(not(target_os = "vita"))]
    if std::env::var_os("LOOKING_GLASS_TEXTURE_SHARE_VERIFY").is_some() {
        let image = decode(assets, path)?;
        let fresh = upload_rgba8(image.width, image.height, &image.pixels);
        let (a, b) = (fresh.get_texture_data(), shared.texture.get_texture_data());
        ensure!(
            a.width == b.width && a.height == b.height && a.bytes == b.bytes,
            "shared upload differs from a fresh one: {path}"
        );
    }
    #[cfg(target_os = "vita")]
    let _ = (assets, path, shared);
    Ok(())
}

/// End one load's sharing window and report what it saved, as one line. Also
/// called directly before a retirement sequence and after a rebuild attempt.
pub(crate) fn release_shared() {
    MATERIAL_IMAGES.with(|images| images.borrow_mut().clear());
    SHARED.with(|s| {
        let mut s = s.borrow_mut();
        if (s.hits, s.misses) != (0, 0) {
            eprintln!("[lg/texture-share] hits={} misses={} uploaded={}", s.hits, s.misses, s.uploaded.len());
        }
        *s = Shared::default();
    });
}

/// Upload immutable game pixels in DXT5 on Vita; dynamic textures use the
/// separate upload helper so ordinary subimage updates remain valid.
pub(crate) fn upload_rgba8(width: u16, height: u16, pixels: &[u8]) -> Texture2D {
    #[cfg(target_os = "vita")]
    let texture = macroquad::miniquad::native::vita::with_dxt5_uploads(|| upload_pixels(width,height,pixels,true));
    #[cfg(not(target_os = "vita"))]
    let texture = upload_pixels(width,height,pixels,true);
    #[cfg(feature="vita_renderer")]
    crate::render_fx::corpse_opaque::note_texture(&texture,pixels);
    texture
}

/// One BSP lightmap page: 128 x 128 RGB texels (`LIGHTMAP_PAGE * LIGHTMAP_PAGE * 3` bytes).
pub(crate) const LIGHTMAP_PAGE: usize = 128;
/// Lightmap pages per atlas row.
pub(crate) const LIGHTMAP_ATLAS_COLUMNS: usize = 8;
/// The largest texture side the Vita GPU samples.
pub(crate) const VITA_GPU_MAX_DIM: usize = 4096;

/// Width and height of the lightmap atlas for `pages` BSP pages.
pub(crate) fn lightmap_atlas_size(pages: usize) -> (usize, usize) {
    let rows = pages.div_ceil(LIGHTMAP_ATLAS_COLUMNS).max(1);
    (LIGHTMAP_ATLAS_COLUMNS * LIGHTMAP_PAGE, rows * LIGHTMAP_PAGE)
}

#[cfg(test)]
/// GPU bytes of the lightmap atlas: uploaded at full size in RGBA8 (DR-02), and what the generic
/// path stored on Vita before, halved under [`VITA_TEXTURE_MAX_DIM`] and DXT5-compressed at one
/// byte per texel.
pub(crate) fn lightmap_atlas_bytes(pages: usize) -> (usize, usize) {
    let (w, h) = lightmap_atlas_size(pages);
    let mut capped = (w, h);
    while capped.0 > usize::from(VITA_TEXTURE_MAX_DIM) || capped.1 > usize::from(VITA_TEXTURE_MAX_DIM) {
        capped = ((capped.0 / 2).max(1), (capped.1 / 2).max(1));
    }
    (w * h * 4, capped.0 * capped.1)
}

/// Upload the BSP lightmap atlas exactly as authored: retail samples 128 x 128 uncompressed pages
/// (DR-02). It bypasses the Vita size cap and DXT5, either of which would move the half-texel page
/// clamp the world programs apply off the page edge and blur or block the lighting.
pub(crate) fn upload_lightmap_atlas(width: u16, height: u16, pixels: &[u8]) -> Texture2D {
    debug_assert_eq!(pixels.len(), usize::from(width) * usize::from(height) * 4);
    debug_assert!(usize::from(width.max(height)) <= VITA_GPU_MAX_DIM);
    let _r13_memory = crate::allocation_census::Scope::new(2);
    let _timing = crate::startup::WorkTimer::new(crate::startup::Work::TextureUpload);
    let texture = Texture2D::from_rgba8(width, height, pixels);
    #[cfg(feature="vita_renderer")]
    crate::render_fx::corpse_opaque::note_texture(&texture,pixels);
    texture
}

/// Upload RGBA8 pixels. On Vita, images larger than [`VITA_TEXTURE_MAX_DIM`] are
/// halved on the CPU until they fit, then uploaded. The packed game data is not
/// rewritten. Immutable uploads can opt into the exact DXT5 disk cache.
pub(crate) fn upload_dynamic_rgba8(width: u16, height: u16, pixels: &[u8]) -> Texture2D {
    upload_pixels(width, height, pixels, false)
}

fn upload_cap(immutable: bool, requested: Option<u16>, native: bool) -> Option<u16> {
    // Streaming movies update the original-sized texture every frame.
    let cap = requested.filter(|_| immutable);
    if native { Some(cap.unwrap_or(VITA_TEXTURE_MAX_DIM).min(VITA_TEXTURE_MAX_DIM)) } else { cap }
}

fn upload_pixels(width: u16, height: u16, pixels: &[u8], immutable: bool) -> Texture2D {
        let _r13_memory = crate::allocation_census::Scope::new(2);
    // Vita's synchronous Texture2D upload includes backend DXT5 conversion
    // when called through upload_rgba8 (or reads its cached result); this reports
    // that combined cost.
    let _timing = crate::startup::WorkTimer::new(crate::startup::Work::TextureUpload);
    #[cfg(any(target_os = "vita", feature = "vita_renderer"))]
    {
        // Inspired by NextOs-Ports/Looking-Glass-NextOS 0c716a9 (felc18-blip).
        #[cfg(feature = "vita_renderer")]
        let cap = crate::render::vita_renderer::config().max_texture_dimension;
        #[cfg(not(feature = "vita_renderer"))]
        let cap = None;
        let cap = upload_cap(immutable, cap, cfg!(target_os = "vita"));
        let Some(cap) = cap else { return Texture2D::from_rgba8(width, height, pixels); };
        let (dst_w, dst_h, limited) = limit_rgba8(width, height, pixels, cap);
        #[cfg(target_os = "vita")]
        record_reduction(width, height, dst_w, dst_h);
        return Texture2D::from_rgba8(dst_w, dst_h, limited.as_ref());
    }
    #[cfg(all(not(target_os = "vita"), not(feature = "vita_renderer")))]
    {
        let _ = immutable;
        Texture2D::from_rgba8(width, height, pixels)
    }
}

#[cfg(any(test, target_os = "vita", feature = "vita_renderer"))]
fn limit_rgba8<'a>(
    width: u16,
    height: u16,
    pixels: &'a [u8],
    max_dim: u16,
) -> (u16, u16, std::borrow::Cow<'a, [u8]>) {
    use std::borrow::Cow;
    if width == 0 || height == 0 || (width <= max_dim && height <= max_dim) {
        return (width, height, Cow::Borrowed(pixels));
    }
    let need = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if need == 0 || pixels.len() != need {
        return (width, height, Cow::Borrowed(pixels));
    }
    let mut w = width;
    let mut h = height;
    let mut current = Cow::Borrowed(pixels);
    while (w > max_dim || h > max_dim) && (w > 1 || h > 1) {
        let (nw, nh, next) = downsample_2x(w, h, current.as_ref());
        w = nw;
        h = nh;
        current = Cow::Owned(next);
    }
    (w, h, current)
}

/// The size cap `upload_rgba8` applies to an immutable image on this platform.
pub(crate) fn immutable_upload_cap() -> Option<u16> {
    #[cfg(feature = "vita_renderer")]
    let cap = crate::render::vita_renderer::config().max_texture_dimension;
    #[cfg(not(feature = "vita_renderer"))]
    let cap = None;
    upload_cap(true, cap, cfg!(target_os = "vita"))
}

/// The level-0 size `limit_rgba8` stores for a `width` x `height` image under `cap`.
pub(crate) fn stored_size(width: u16, height: u16, cap: Option<u16>) -> (u16, u16) {
    let Some(cap) = cap else { return (width, height) };
    let (mut w, mut h) = (width, height);
    if w == 0 || h == 0 {
        return (w, h);
    }
    while (w > cap || h > cap) && (w > 1 || h > 1) {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    (w, h)
}

/// Average each 2x2 block into one pixel. Edges of odd sizes repeat the last texel.
pub(crate) fn downsample_2x(width: u16, height: u16, rgba: &[u8]) -> (u16, u16, Vec<u8>) {
    let nw = (width / 2).max(1);
    let nh = (height / 2).max(1);
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; nw as usize * nh as usize * 4];
    for y in 0..nh as usize {
        let y0 = (y * 2).min(h - 1);
        let y1 = (y * 2 + 1).min(h - 1);
        for x in 0..nw as usize {
            let x0 = (x * 2).min(w - 1);
            let x1 = (x * 2 + 1).min(w - 1);
            let i00 = (y0 * w + x0) * 4;
            let i10 = (y0 * w + x1) * 4;
            let i01 = (y1 * w + x0) * 4;
            let i11 = (y1 * w + x1) * 4;
            let dst = (y * nw as usize + x) * 4;
            for c in 0..4 {
                out[dst + c] = ((rgba[i00 + c] as u16
                    + rgba[i10 + c] as u16
                    + rgba[i01 + c] as u16
                    + rgba[i11 + c] as u16
                    + 2)
                    >> 2) as u8;
            }
        }
    }
    (nw, nh, out)
}

#[cfg(target_os = "vita")]
fn record_reduction(src_w: u16, src_h: u16, dst_w: u16, dst_h: u16) {
    let before = src_w as u64 * src_h as u64 * 4;
    let after = dst_w as u64 * dst_h as u64 * 4;
    if after >= before {
        return;
    }
    let mut totals = REDUCED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    totals.0 += 1;
    totals.1 += before - after;
    eprintln!(
        "vita texture limit: reduced {} textures, saved {} bytes ({}x{} -> {}x{})",
        totals.0, totals.1, src_w, src_h, dst_w, dst_h
    );
}

#[cfg(target_os = "vita")]
static REDUCED: std::sync::Mutex<(u64, u64)> = std::sync::Mutex::new((0, 0));

pub struct RgbaImage {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
}

pub fn decode_ftx(b: &[u8]) -> Result<RgbaImage> {
    ensure!(b.len() >= 12, "Truncated FTX header");
    let w = u32::from_le_bytes(b[0..4].try_into()?);
    let h = u32::from_le_bytes(b[4..8].try_into()?);
    ensure!(
        w > 0 && h > 0 && w <= 4096 && h <= 4096,
        "Invalid or oversized FTX dimensions: {w}x{h}"
    );
    let bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .context("FTX size overflow")?;
    ensure!(
        b.len() == 12 + bytes,
        "FTX payload size mismatch: {} versus {}",
        b.len(),
        12 + bytes
    );
    Ok(RgbaImage {
        width: w as u16,
        height: h as u16,
        pixels: b[12..].to_vec(),
    })
}

#[derive(Clone, Default, Debug)]
pub struct MaterialSpec {
    pub face_side: crate::materials::FaceSide,
    pub candidates: Vec<String>,
    pub hidden: bool,
    pub unlit: bool,
    pub transparent: bool,
    pub sky: bool,
    pub portal_sky: bool,
    pub camera_portal: bool,
    pub cloud_height: f32,
    pub deforms: Vec<crate::materials::Deform>,
    pub fog: Option<[f32; 4]>,
    pub stages: Vec<crate::materials::Stage>,
    /// `nomipmaps`: the images keep one level and a non-mipmapped sampler.
    pub nomipmaps: bool,
    /// The scripted `sort` value, before the defaults of [`MaterialSpec::sort_key`].
    pub sort: Option<f32>,
    pub fog_only: bool,
    pub polygon_offset: bool,
}

impl MaterialSpec {
    /// The retail sort value: the scripted `sort`, else the `FinishShader` defaults
    /// (`0x486010`, G0.2 4.2): portalsky 2, sky 3, polygonOffset 5, fogonly 8, a blended first
    /// stage 6 when it writes depth and 10 otherwise, else opaque 4. Parsed for the sort work of
    /// a later wave; no draw order reads it yet.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn sort_key(&self) -> f32 {
        use crate::materials::Blend;
        if let Some(sort) = self.sort { return sort; }
        if self.portal_sky { return 2.; }
        if self.sky { return 3.; }
        if self.polygon_offset { return 5.; }
        if self.fog_only { return 8.; }
        match self.stages.first() {
            Some(s) if s.blend != Blend::Opaque => if s.depth_write { 6. } else { 10. },
            _ => 4.,
        }
    }
}

pub fn read_materials(assets: &mut Assets) -> Result<std::rc::Rc<BTreeMap<String, MaterialSpec>>> {
        let _r13_memory = crate::allocation_census::Scope::new(2);
    #[cfg(not(target_os="vita"))]
    let reuse = std::env::var_os("LOOKING_GLASS_MATERIAL_CACHE_OFF").is_none();
    #[cfg(target_os="vita")]
    let reuse = true;
    if reuse { if let Some(specs) = &assets.material_specs { return Ok(specs.clone()); } }
    let _timing = crate::startup::WorkTimer::new(crate::startup::Work::MaterialParse);
    let files = assets
        .names()
        .filter(|n| n.ends_with(".shader"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut result = BTreeMap::new();
    // Retail (`0x487110` loads, `0x487310` indexes, `0x486810` finds) resolves a shader name
    // defined in several files to the first file in list order. All 52 stock files sit in
    // `pak0.pk3` in alphabetical order, so the alphabetically first file wins here. Within one
    // file `materials::parse` keeps the later definition, as retail does.
    for name in files {
        let bytes = assets.read(&name)?;
        let text = String::from_utf8_lossy(&bytes);
        for (key, spec) in crate::materials::parse(&text).with_context(|| format!("Material file {name}"))? {
            result.entry(key).or_insert(spec);
        }
    }
    let result = std::rc::Rc::new(result);
    if reuse { assets.material_specs = Some(result.clone()); }
    Ok(result)
}

pub fn resolve(
    assets: &Assets,
    name: &str,
    specs: &BTreeMap<String, MaterialSpec>,
) -> Option<String> {
    resolve_sampled(assets, name, specs).map(|(path, _)| path)
}

/// Resolve the image and the sampling policy of the material that selected it.
pub(crate) fn resolve_sampled(
    assets: &Assets,
    name: &str,
    specs: &BTreeMap<String, MaterialSpec>,
) -> Option<(String, bool)> {
    let key = name.trim_start_matches('/').to_ascii_lowercase();
    let spec = specs
        .get(&key)
        // Model declarations often name a shader using its image extension.
        .or_else(|| key.rsplit_once('.').and_then(|(stem, _)| specs.get(stem)));
    let candidates = spec.map(|s| s.candidates.as_slice()).unwrap_or_default();
    for candidate in candidates
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(key.as_str()))
    {
        let candidate = candidate.trim_start_matches('/');
        let stem = candidate
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(candidate);
        for ext in ["ftx", "tga", "jpg", "png"] {
            let path = format!("{stem}.{ext}");
            if assets.contains(&path) {
                return Some((path, !spec.is_some_and(|s| s.nomipmaps)));
            }
        }
    }
    None
}

pub(crate) fn read_bytes(assets: &mut Assets, name: &str) -> Result<Vec<u8>> {
    let _timing = crate::startup::WorkTimer::new(crate::startup::Work::TextureRead);
    assets.read(name)
}

pub fn decode(assets: &mut Assets, name: &str) -> Result<RgbaImage> {
    let bytes = read_bytes(assets, name)?;
    let _decode_timing = crate::startup::WorkTimer::new(crate::startup::Work::TextureDecode);
    if name.ends_with(".ftx") {
        return decode_ftx(&bytes).with_context(|| name.to_owned());
    }
    let format = if name.ends_with(".tga") {
        image::ImageFormat::Tga
    } else if name.ends_with(".jpg") {
        image::ImageFormat::Jpeg
    } else {
        image::ImageFormat::Png
    };
    let mut reader = image::io::Reader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?.to_rgba8();
    ensure!(image.width() > 0 && image.height() > 0, "Empty image");
    Ok(RgbaImage {
        width: image.width() as u16,
        height: image.height() as u16,
        pixels: image.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct ShareReset;
    impl Drop for ShareReset {
        fn drop(&mut self) { set_share_for_test(None); }
    }
    /// Cached uploads, which need a GPU to create in a test.
    fn cached_entries() -> usize {
        SHARED.with(|s| s.borrow().uploaded.len())
    }
    #[test]
    fn tiling_and_clamped_paths_never_share_a_key() {
        let p = "models/fx/cap.ftx";
        assert_ne!(Sampler::Clamp.key(p), Sampler::Repeat.key(p));
        assert_eq!(Sampler::Clamp.key(p), p);
        assert_eq!(Sampler::Repeat.key(p), Sampler::Repeat.key(p));
        assert_ne!(Sampler::Repeat.key("a"), Sampler::Repeat.key("b"));
        // One key can only ever hold one sampler, which is what a hit re-checks.
        for path in ["a", "models/fx/cap.ftx", "textures/special/purple.ftx"] {
            assert_ne!(Sampler::Clamp.key(path), Sampler::Repeat.key(path), "{path}");
        }
    }
    #[test]
    fn the_share_cache_retains_only_inside_a_load_window() {
        let _reset = ShareReset;
        set_share_for_test(Some(true));
        assert!(!retains_shared_uploads(), "a boundary keeps no texture owners");
        let load = load_scope();
        assert!(retains_shared_uploads(), "a load's guard opens the window");
        let nested = load_scope();
        drop(nested);
        assert!(retains_shared_uploads(), "an inner scope keeps the outer load open");
        drop(load);
        assert!(!retains_shared_uploads(), "the last guard closes and clears");
        set_share_for_test(None);
        assert!(!retains_shared_uploads(), "the compiled default is off");
    }
    #[test]
    fn a_failed_load_closes_its_window_like_a_successful_one() {
        fn failing() -> Result<()> {
            let _load = load_scope();
            anyhow::bail!("destination build failed")
        }
        fn working() -> Result<()> {
            let _load = load_scope();
            Ok(())
        }
        let _reset = ShareReset;
        set_share_for_test(Some(true));
        assert!(failing().is_err());
        assert!(!retains_shared_uploads(), "the error path dropped the guard");
        assert_eq!(cached_entries(), 0);
        working().unwrap();
        assert!(!retains_shared_uploads());
        // A panic unwinds through the same guard, so a load cannot strand owners.
        let panicked = std::panic::catch_unwind(|| {
            let _load = load_scope();
            panic!("load failed hard");
        });
        assert!(panicked.is_err());
        assert!(!retains_shared_uploads());
        assert_eq!(cached_entries(), 0);
    }
    #[test]
    fn zero_alpha_reads_every_texel() {
        assert!(zero_alpha(&[0, 0, 0, 0, 9, 9, 9, 0]));
        assert!(!zero_alpha(&[0, 0, 0, 0, 9, 9, 9, 1]));
        assert!(!zero_alpha(&[]));
        assert!(color_without_alpha(&[0, 0, 0, 0, 9, 9, 9, 0]));
        assert!(!color_without_alpha(&[0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!color_without_alpha(&[0, 0, 0, 0, 9, 9, 9, 1]));
        assert!(!color_without_alpha(&[]));
    }
    #[test]
    fn ftx_preserves_rgba_and_rejects_bad_sizes() {
        let mut b = Vec::new();
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&[17, 23, 42, 255]);
        let image = decode_ftx(&b).unwrap();
        assert_eq!(image.pixels, [17, 23, 42, 255]);
        b.pop();
        assert!(decode_ftx(&b).is_err());
        b[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_ftx(&b).is_err());
        assert!(decode_ftx(&[]).is_err());
    }

    #[test]
    fn quality_caps_leave_streaming_movie_updates_at_their_original_dimensions() {
        assert_eq!(upload_cap(false, Some(128), false), None);
        assert_eq!(upload_cap(false, Some(128), true), Some(512));
        assert_eq!(upload_cap(true, Some(128), false), Some(128));
        assert_eq!(upload_cap(true, Some(128), true), Some(128));
        assert_eq!(upload_cap(true, None, false), None);
        assert_eq!(upload_cap(true, None, true), Some(512));
    }
    #[test]
    fn lightmap_atlas_keeps_native_pages_within_the_gpu_limit() {
        // Full 128 x 128 pages: the shader's half-texel clamp is 0.5/128 of a page, which is
        // one half texel only at the native page size.
        assert_eq!(lightmap_atlas_size(0), (1024, 128));
        assert_eq!(lightmap_atlas_size(8), (1024, 128));
        assert_eq!(lightmap_atlas_size(9), (1024, 256));
        // The generic Vita path halved a page to 64 x 64 and compressed it.
        let (full, capped) = lightmap_atlas_bytes(9);
        assert_eq!((full, capped), (1024 * 256 * 4, 512 * 128));
        // Every page count the loader accepts fits the Vita's 4096 texel side.
        assert!(lightmap_atlas_size(LIGHTMAP_ATLAS_COLUMNS * 32).1 <= VITA_GPU_MAX_DIM);
    }

    #[test]
    fn stock_lightmap_atlas_budget() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let maps = assets.names().filter(|n| n.starts_with("maps/") && n.ends_with(".bsp"))
            .map(str::to_owned).collect::<Vec<_>>();
        assert!(maps.len() >= 36, "{}", maps.len());
        let mut grounds2 = None;
        let mut largest = (0, String::new());
        for name in maps {
            let map = crate::bsp::Bsp::parse(&assets.read(&name)?)?;
            assert_eq!(map.lightmaps.len() % (LIGHTMAP_PAGE * LIGHTMAP_PAGE * 3), 0, "{name}");
            let pages = map.lightmaps.len() / (LIGHTMAP_PAGE * LIGHTMAP_PAGE * 3);
            let (w, h) = lightmap_atlas_size(pages);
            assert!(w <= VITA_GPU_MAX_DIM && h <= VITA_GPU_MAX_DIM, "{name}: {w}x{h}");
            if pages > largest.0 { largest = (pages, name.clone()); }
            if name == "maps/grounds2.bsp" { grounds2 = Some(lightmap_atlas_bytes(pages)); }
        }
        let (full, capped) = grounds2.expect("grounds2");
        let added = full - capped;
        eprintln!("[lightmap-atlas] grounds2 full={full} capped={capped} added={added} largest={largest:?}");
        // The +2.6 MB figure of the DR-02 budget, within one atlas row (512 KiB).
        assert!((2_100_000..=3_200_000).contains(&added), "{added}");
        Ok(())
    }

    /// A shader name defined in more than one stock `.shader` file resolves to the
    /// alphabetically first file, as retail does (see `read_materials`). The six such names
    /// that stock maps place draw the retail definition.
    #[test]
    fn stock_duplicate_shaders_keep_the_first_file() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let specs = read_materials(&mut assets)?;
        let files = assets.names().filter(|n| n.ends_with(".shader")).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(files.len(), 52);
        // Shader name -> each file that defines it, in load order, with that file's definition.
        let mut defined = BTreeMap::<String, Vec<(String, MaterialSpec)>>::new();
        for file in &files {
            let text = String::from_utf8_lossy(&assets.read(file)?).into_owned();
            for (name, spec) in crate::materials::parse(&text)? {
                defined.entry(name).or_default().push((file.clone(), spec));
            }
        }
        let duplicates = defined.iter().filter(|(_, d)| d.len() > 1).collect::<Vec<_>>();
        for (name, d) in &duplicates {
            assert_eq!(format!("{:?}", specs[*name]), format!("{:?}", d[0].1), "{name} keeps {}", d[0].0);
        }
        eprintln!("[shader-duplicates] {:?}", duplicates.iter().map(|(n, d)| (n, d.iter().map(|(f, _)| f).collect::<Vec<_>>())).collect::<Vec<_>>());
        assert_eq!(duplicates.len(), 15);
        // The twelve whose definitions differ, and the file retail takes each from.
        for (name, file) in [
            ("textures/queen/q_wall1_3", "detail_queen"), ("textures/queen/q_hearts2_1", "chris"),
            ("textures/natural/rock_wall1_6", "detail_natural"), ("textures/chess_red/bw_window", "detail_chess_red"),
            ("textures/chess/bw_rw_clock3_1", "chris"), ("textures/natural/snow_ground2_9", "detail_natural"),
            ("textures/natural/icewall1_1", "chris"), ("textures/natural/icewall1_2", "chris"),
            ("textures/natural/icewall5_2", "chris"), ("textures/floor/ice_ground1_1", "chris"),
            ("textures/enlarged/vines_sideways1_1", "detail_enlarged"), ("textures/natural/cave_03_slide", "darin"),
        ] {
            assert_eq!(defined[name][0].0, format!("scripts/{file}.shader"), "{name}");
        }
        let images = |name: &str| specs[name].stages.iter().map(|s| s.images[0].clone()).collect::<Vec<_>>();
        // `grounds2` and `facade` walls: a static lightmapped wall with a detail, no animated hearts.
        assert_eq!(images("textures/queen/q_wall1_3"),
            ["$lightmap", "textures/queen/q_wall1_3.tga", "textures/detail_shader/detail_metal04.tga"]);
        assert_eq!(specs["textures/queen/q_wall1_3"].face_side, crate::materials::FaceSide::Front);
        // `grounds2` heart patches: the scrolling vein layer and hearts under a late lightmap.
        assert_eq!(images("textures/queen/q_hearts2_1"),
            ["textures/queen/wall_ins_bone-vein1_1.tga", "textures/queen/q_hearts1_5.tga", "$lightmap"]);
        assert_eq!(specs["textures/queen/q_hearts2_1"].face_side, crate::materials::FaceSide::Both);
        assert!(specs["textures/queen/q_hearts2_1"].stages[0].mods.len() >= 2, "the vein layer moves");
        // `utemple` walls, `garden4` snow and `rchess1` windows: lightmap, texture, detail. No
        // environment shimmer and no pulsing glow.
        for name in ["textures/natural/rock_wall1_6", "textures/natural/snow_ground2_9", "textures/chess_red/bw_window"] {
            let stages = &specs[name].stages;
            assert_eq!(stages.len(), 3, "{name}");
            assert_eq!(stages[0].images, ["$lightmap"], "{name}");
            assert!(stages[2].detail && stages.iter().all(|s| !s.environment && s.rgb.is_none()), "{name}");
        }
        // The `wchess1` clock face is fullbright: one stage, no lightmap.
        let clock = &specs["textures/chess/bw_rw_clock3_1"];
        assert!(clock.unlit);
        assert_eq!(images("textures/chess/bw_rw_clock3_1"), ["textures/chess/bw_rw_clock3_1.tga"]);
        Ok(())
    }

    #[test]
    fn vita_cap_is_the_middle_android_profile() {
        assert_eq!(VITA_TEXTURE_MAX_DIM, 512);
    }

    #[test]
    fn images_inside_the_cap_are_not_copied() {
        let pixels = vec![7u8; 8 * 4 * 4];
        let (w, h, out) = limit_rgba8(8, 4, &pixels, VITA_TEXTURE_MAX_DIM);
        assert_eq!((w, h), (8, 4));
        assert_eq!(out.as_ref(), pixels.as_slice());
    }

    #[test]
    fn stored_size_matches_the_pixels_limit_rgba8_returns() {
        for (w, h) in [(8u16, 4u16), (512, 512), (1024, 256), (2048, 8), (638, 479), (1, 4096), (64, 64), (8, 1024)] {
            let pixels = vec![3u8; usize::from(w) * usize::from(h) * 4];
            assert_eq!(stored_size(w, h, None), (w, h));
            for cap in [16u16, 128, 256, 512] {
                let (lw, lh, out) = limit_rgba8(w, h, &pixels, cap);
                assert_eq!(stored_size(w, h, Some(cap)), (lw, lh), "{w}x{h} cap {cap}");
                assert_eq!(out.len(), usize::from(lw) * usize::from(lh) * 4);
            }
        }
    }

    #[test]
    fn repeated_halving_stops_at_the_cap() {
        let pixels = vec![9u8; 8 * 4 * 4];
        let (w, h, out) = limit_rgba8(8, 4, &pixels, 3);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out.len(), 8);
        assert!(out.iter().all(|p| *p == 9));
        let (w, h, _) = limit_rgba8(1024, 256, &vec![0u8; 1024 * 256 * 4], 512);
        assert_eq!((w, h), (512, 128));
        let (w, h, _) = limit_rgba8(638, 479, &vec![0u8; 638 * 479 * 4], 512);
        assert_eq!((w, h), (319, 239));
    }

    #[test]
    fn two_by_two_average_rounds_to_nearest() {
        // R (0+4+0+4+2)>>2 = 2, G (10+2)>>2 = 3, B (20+2)>>2 = 5, A stays 255.
        let pixels = [0, 10, 20, 255, 4, 0, 0, 255, 0, 0, 0, 255, 4, 0, 0, 255];
        let (w, h, out) = limit_rgba8(2, 2, &pixels, 1);
        assert_eq!((w, h), (1, 1));
        assert_eq!(out.as_ref(), &[2, 3, 5, 255]);
    }

    #[test]
    fn a_short_buffer_is_left_unchanged() {
        let pixels = [0, 1, 2, 3];
        let (w, h, out) = limit_rgba8(8, 8, &pixels, 2);
        assert_eq!((w, h), (8, 8));
        assert_eq!(out.as_ref(), &pixels);
    }
}
