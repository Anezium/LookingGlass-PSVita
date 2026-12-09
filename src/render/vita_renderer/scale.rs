//! One reusable single-sample 3D target, composited before the native-resolution HUD.
use super::*;
use macroquad::camera::Camera;
use std::cell::RefCell;
use std::mem::ManuallyDrop;
mod gamma;
#[cfg(any(vitagl_scaled_stencil_abi, test))]
mod vita_stencil;

/// The map whose 3D target is currently sized. The retained renderer binds this
/// at map selection; until then the target stays on the config scale.
static MAP: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);
/// Cached effective scale for the bound map (f32 bits, 0 = unset), avoiding a
/// per-frame lock and `String` clone inside `prepare`.
static EFFECTIVE_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Bind the current map for per-map render-scale resolution (DR-25). The scene
/// binds its map when it is built and unbinds it when it is released.
pub(super) fn set_map(map: Option<&str>) {
    let clean = map.filter(|name| !name.is_empty());
    let mut bound = MAP.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    *bound = clean.map(str::to_owned);
    EFFECTIVE_SCALE.store(resolve(clean).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

fn current_map() -> Option<String> {
    MAP.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// The per-map tier list (DR-25): raise the render scale above the shipped
/// 0.75 floor only where the R0 device budget holds the 30 FPS cap. hatter2 and
/// wchess1 fit 0.80 at p50. grounds2 measured 0.85 at p50 with p95 on the line, but
/// that sample stopped before the end fight, so it takes 0.80 for fill margin (owner
/// decision, v1.4). The centipede1 tail and the jlair2 breath close-ups stay on the
/// floor. Unlisted maps stay on the config floor.
fn tier(map: &str) -> Option<f32> {
    match map {
        "grounds2" | "hatter2" | "wchess1" => Some(0.80),
        "centipede1" | "jlair2" => Some(0.75),
        _ => None,
    }
}

/// An explicit `render_scale` key in the operator's runtime config file pins
/// every map: the A/B device sweep channel (0.75 / 0.80 / 0.85 / 1.0 without a
/// recompile). Only a present, parseable operator file counts as a decision;
/// the compiled release fallback and a missing file do not.
fn pinned_from(bytes: &[u8]) -> Option<f32> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value.get("render_scale")?;
    // A profile that turns the tier list on names `render_scale` as its floor, not a pin.
    if value.get("per_map_render_scale").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    let (config, _) = super::parse_runtime_config(bytes).ok()?;
    Some(config.render_scale)
}

fn pinned_scale() -> Option<f32> {
    static PINNED: OnceLock<Option<f32>> = OnceLock::new();
    *PINNED.get_or_init(|| {
        std::fs::read(super::CONFIG_PATH)
            .ok()
            .and_then(|bytes| pinned_from(&bytes))
    })
}

/// Resolve the 3D-target scale for one map (DR-25). Precedence: an explicit
/// config pin, then the per-map tier list, then the shipped config floor.
pub(super) fn resolve_with(map: Option<&str>, pinned: Option<f32>) -> f32 {
    resolve_keyed(config().per_map_render_scale, map, pinned)
}

/// `resolve_with` for an explicit `per_map_render_scale` value. Off keeps the
/// config scale on every map, the behavior before DR-25.
fn resolve_keyed(per_map: bool, map: Option<&str>, pinned: Option<f32>) -> f32 {
    if !per_map {
        return config().render_scale;
    }
    if let Some(pinned) = pinned {
        return pinned;
    }
    if let Some(scale) = map.and_then(tier) {
        return scale;
    }
    config().render_scale
}

fn resolve(map: Option<&str>) -> f32 {
    resolve_with(map, pinned_scale())
}

/// The effective scale driving the scaled 3D target this frame.
pub(super) fn effective() -> f32 {
    let bits = EFFECTIVE_SCALE.load(std::sync::atomic::Ordering::Relaxed);
    if bits != 0 {
        f32::from_bits(bits)
    } else {
        resolve(None)
    }
}

/// The scaled target dimensions for one panel size: the scaled axis rounded,
/// then aligned up to 4 texels, clamped to the native panel so 1.0 stays
/// exactly 960x544 on Vita.
pub(super) fn aligned_target(scale: f32, width: f32, height: f32) -> (u32, u32) {
    let axis = |size: f32| -> u32 {
        let native = size.max(1.) as u32;
        let scaled = (size * scale).round() as u32;
        (((scaled + 3) & !3).min(native)).max(1)
    };
    (axis(width), axis(height))
}

struct Target {
    surface: Surface,
    requested_stencil: bool,
    width: u32,
    height: u32,
    upscale: Material,
}
// Macroquad's context is process-lived. Miniquad's host GL library/context is
// already gone when main-thread TLS destructors run, so the final target must
// share that process lifetime. Replacing **slot below still drops an old target
// during a live frame (including its separately owned host depth attachment).
thread_local! {
    static TARGET: RefCell<ManuallyDrop<Option<Target>>> = const { RefCell::new(ManuallyDrop::new(None)) };
    static NATIVE_STENCIL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static SCALED_STENCIL_REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
// DR-18: while a camera aperture renders its remote view through the retained
// world renderer, the 3D pass binds the aperture's target instead of this one.
thread_local! {static REDIRECT:std::cell::Cell<Option<macroquad::miniquad::RenderPass>>=const{std::cell::Cell::new(None)};}
/// Point the retained 3D pass at an offscreen aperture target, or back with None.
pub(super) fn redirect(pass: Option<macroquad::miniquad::RenderPass>) {
    REDIRECT.with(|r| r.set(pass));
}
pub(super) fn redirected() -> bool {
    REDIRECT.with(|r| r.get().is_some())
}
struct Surface {
    // Drop the owned stencil storage while its framebuffer handle is still live.
    stencil: Option<StencilAttachment>,
    rt: RenderTarget,
    #[cfg(not(target_os = "vita"))]
    depth: Option<TextureId>,
}

#[cfg(not(target_os = "vita"))]
impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(depth) = self.depth {
            unsafe { get_internal_gl() }
                .quad_context
                .delete_texture(depth);
        }
    }
}

struct StencilAttachment {
    name: u32,
    #[cfg(vitagl_scaled_stencil_abi)]
    native: vita_stencil::NativeStencil,
}

impl Drop for StencilAttachment {
    fn drop(&mut self) {
        #[cfg(vitagl_scaled_stencil_abi)]
        self.native.retire();
        unsafe { macroquad::miniquad::gl::glDeleteRenderbuffers(1, &self.name); }
    }
}
pub(super) fn pass() -> Option<macroquad::miniquad::RenderPass> {
    if let Some(pass) = REDIRECT.with(std::cell::Cell::get) {
        return Some(pass);
    }
    TARGET.with(|t| {
        t.borrow()
            .as_ref()
            .map(|t| t.surface.rt.render_pass.raw_miniquad_id())
    })
}
pub(super) fn prepare(bg: Color) {
    crate::render_tail::configure();
    crate::render_tail::end();
    log_framebuffer();
    let native = effective() == 1.;
    prewarm();
    let want_stencil = config().actor_silhouette_shadows && !config().actor_single_prepare_active();
    let mut have_stencil = false;
    let mut initialized_native = false;
    if want_stencil {
        if native {
            have_stencil = NATIVE_STENCIL.with(|cached| {
                if let Some(good) = cached.get() { return good; }
                initialized_native = true;
                let ctx = unsafe { get_internal_gl() }.quad_context;
                ctx.begin_default_pass(PassAction::Nothing);
                let good = crate::render_fx::silhouette::probe_stencil(screen_width() as u32, screen_height() as u32);
                unsafe { get_internal_gl().quad_context.end_render_pass(); }
                cached.set(Some(good));
                stencil_result("native", good);
                good
            });
        } else {
            have_stencil = TARGET.with_borrow(|t| t.as_ref().is_some_and(|t| t.surface.stencil.is_some()));
        }
    }
    crate::render_fx::silhouette::set_stencil_available(have_stencil);
    // Miniquad's clear obeys the previous HUD's depth write mask.
    begin(PassAction::Clear {
        color: (!native || initialized_native).then_some((bg.r, bg.g, bg.b, 1.)),
        depth: Some(1.),
        stencil: have_stencil.then_some(0),
    });
    unsafe { get_internal_gl().quad_context.end_render_pass(); }
}

fn stencil_result(target: &str, good: bool) {
    if good {
        println!("[lg/silhouette] {target} stencil verified");
        crate::render_fx::silhouette::prewarm_skin();
    } else {
        eprintln!("[lg/silhouette] {target} stencil unavailable; keeping contact blobs");
    }
}

fn attach_stencil(
    pass: macroquad::miniquad::RenderPass,
    width: u32,
    height: u32,
    probe: impl FnOnce(u32, u32) -> bool,
) -> (StencilAttachment, bool) {
    use macroquad::miniquad::gl::*;
    const RENDERBUFFER: u32 = 0x8D41;
    const FRAMEBUFFER: u32 = 0x8D40;
    const DEPTH_STENCIL: u32 = 0x821A;
    // Desktop GL keeps its 32-bit floating depth. VitaGL maps this request to
    // a DF32M_S8 GXM surface with separate stencil storage.
    #[cfg(not(target_os = "vita"))]
    const DEPTH_STENCIL_FORMAT: u32 = 0x8CAD; // GL_DEPTH32F_STENCIL8
    #[cfg(target_os = "vita")]
    const DEPTH_STENCIL_FORMAT: u32 = 0x88F0; // GL_DEPTH24_STENCIL8
    unsafe {
        let ctx = get_internal_gl().quad_context;
        ctx.begin_pass(Some(pass), PassAction::Nothing);
        let mut buffer = 0;
        glGenRenderbuffers(1, &mut buffer);
        if buffer != 0 {
            glBindRenderbuffer(RENDERBUFFER, buffer);
            glRenderbufferStorage(RENDERBUFFER, DEPTH_STENCIL_FORMAT, width as i32, height as i32);
            glFramebufferRenderbuffer(FRAMEBUFFER, DEPTH_STENCIL, RENDERBUFFER, buffer);
        }
        let error = glGetError();
        let valid = buffer != 0 && glCheckFramebufferStatus(FRAMEBUFFER) == 0x8CD5 && error == 0 && probe(width, height);
        #[cfg(vitagl_scaled_stencil_abi)]
        let native = vita_stencil::NativeStencil::capture();
        #[cfg(vitagl_scaled_stencil_abi)]
        let valid = valid && native.allocated();
        glBindRenderbuffer(RENDERBUFFER, 0);
        get_internal_gl().quad_context.end_render_pass();
        (StencilAttachment { name: buffer, #[cfg(vitagl_scaled_stencil_abi)] native }, valid)
    }
}

fn make_surface(w: u32, h: u32, direct: bool, want_stencil: bool, probe: impl FnOnce(u32, u32) -> bool) -> Surface {
    let make_color = || render_target_ex(w, h, RenderTargetParams {
        sample_count: if direct { 0 } else { 1 }, depth: false,
    });
    let mut surface = Surface { stencil: None, rt: make_color(), #[cfg(not(target_os = "vita"))] depth: None };
    if want_stencil && cfg!(any(not(target_os = "vita"), vitagl_scaled_stencil_abi)) {
        let (stencil, accepted) = attach_stencil(surface.rt.render_pass.raw_miniquad_id(), w, h, probe);
        surface.stencil = Some(stencil);
        if accepted { return surface; }
        // A probe draw/read can leave VitaGL's GXM scene using the rejected
        // surfaces. Allocate the fresh FBO before retiring the candidate so
        // the backend cannot even recycle its framebuffer name for fallback.
        surface = Surface { stencil: None, rt: make_color(), #[cfg(not(target_os = "vita"))] depth: None };
    }
    #[cfg(not(target_os = "vita"))]
    {
        let ctx = unsafe { get_internal_gl() }.quad_context;
        let depth = ctx.new_texture(TextureAccess::RenderTarget, TextureSource::Empty, TextureParams {
            width: w, height: h, format: TextureFormat::Depth32, sample_count: 1, ..Default::default()
        });
        // Camera's public wrapper has no raw constructor. Keep the separately
        // owned Depth32 image attached and visible to Macroquad's camera.
        ctx.begin_pass(Some(surface.rt.render_pass.raw_miniquad_id()), PassAction::Nothing);
        let raw = unsafe { ctx.texture_raw_id(depth) };
        if let RawId::OpenGl(id) = raw {
            unsafe {
                use macroquad::miniquad::gl::*;
                glFramebufferTexture2D(0x8D40, 0x8D00, 0x0DE1, id, 0);
                assert_eq!(glCheckFramebufferStatus(0x8D40), 0x8CD5, "incomplete scaled depth target");
            }
        } else {
            panic!("scaled renderer requires OpenGL");
        }
        ctx.end_render_pass();
        surface.rt.render_pass.depth_texture = Some(Texture2D::from_miniquad_texture(depth));
        surface.depth = Some(depth);
    }
    surface
}

#[cfg(not(target_os = "vita"))]
pub(super) fn check_silhouette_stencil(mut draw_fallback: impl FnMut() -> anyhow::Result<()>) -> anyhow::Result<()> {
    use crate::render_fx::silhouette;
    use macroquad::miniquad::gl::*;
    fn bound_fbo() -> i32 {
        let mut id = 0;
        unsafe { glGetIntegerv(0x8CA6, &mut id); }
        id
    }
    const SIZE: u32 = 64;
    for direct in [true, false] {
        // A perfectly complete color FBO is not evidence that S8 exists.
        let color = render_target_ex(SIZE, SIZE, RenderTargetParams { sample_count: 0, depth: false });
        unsafe { get_internal_gl().quad_context.begin_pass(Some(color.render_pass.raw_miniquad_id()), PassAction::Nothing); }
        let missing = !silhouette::probe_stencil(SIZE, SIZE);
        unsafe { get_internal_gl().quad_context.end_render_pass(); }
        anyhow::ensure!(missing, "color-only framebuffer passed the stencil probe");
        let mut rejected = 0;
        let mut functional = false;
        let fallback = make_surface(SIZE, SIZE, direct, true, |w, h| {
            rejected = bound_fbo();
            // Draw and read the actual S8 target before forcing refusal, so this
            // exercises the path that already ran the backend's lazy allocation.
            functional = silhouette::probe_stencil(w, h);
            false
        });
        anyhow::ensure!(functional && rejected != 0, "refusal must follow the actual stencil draw/read");
        let pass = fallback.rt.render_pass.raw_miniquad_id();
        unsafe { get_internal_gl().quad_context.begin_pass(Some(pass), PassAction::Nothing); }
        let reused = bound_fbo() == rejected;
        unsafe { get_internal_gl().quad_context.end_render_pass(); }
        anyhow::ensure!(!reused && fallback.stencil.is_none(), "refusal kept the rejected S8 framebuffer");
        if direct {
            struct ResetRedirect;
            impl Drop for ResetRedirect { fn drop(&mut self) { redirect(None); } }
            redirect(Some(pass));
            let _reset = ResetRedirect;
            draw_fallback()?;
        }
    }
    println!("PASS complete color-only framebuffer refuses silhouette stencil");
    println!("PASS allocated S8 refusal replaces the framebuffer in direct and resolve modes");

    let packed = make_surface(SIZE, SIZE, true, true, silhouette::probe_stencil);
    anyhow::ensure!(packed.stencil.is_some(), "packed framebuffer failed actual stencil probe");
    unsafe { get_internal_gl().quad_context.begin_pass(Some(packed.rt.render_pass.raw_miniquad_id()), PassAction::Nothing); }
    let repeated = silhouette::probe_stencil(SIZE, SIZE);
    let state = silhouette::check_pass_restore();
    unsafe { get_internal_gl().quad_context.end_render_pass(); }
    anyhow::ensure!(repeated, "packed stencil failed repeated clear and draw");
    state?;
    println!("PASS projected pass restores depth mask, both stencil faces, pipeline and bindings before the next draw");
    Ok(())
}

// A Vita resolve target already owns an auxiliary FBO that the pinned
// backend cannot retire. Do not allocate an extra resolve pair for a stencil
// trial. Native scale and direct scaled targets still probe normally.
fn scaled_stencil_allowed(direct: bool, vita: bool) -> bool {
    direct || !vita
}

/// Allocate the reusable target and upscale material before rendering a scene.
pub(super) fn prewarm() {
    let scale = effective();
    if scale == 1. {
        // A map tier can return to native scale. Retire the old scaled target
        // instead of letting pass()/present() continue to select it.
        TARGET.with_borrow_mut(|slot| **slot = None);
        return;
    }
    let (w, h) = aligned_target(scale, screen_width(), screen_height());
    let requested_stencil = config().actor_silhouette_shadows && !config().actor_single_prepare_active();
    TARGET.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_none_or(|t| t.width != w || t.height != h || t.requested_stencil != requested_stencil) {
            // `resolve` keeps the historical one-sample target and its resolve copy.
            // Sample count 0 builds no resolve target, so ending a pass never blits.
            let direct = config().scaled_target != "resolve";
            let stencil_allowed = scaled_stencil_allowed(direct, cfg!(target_os = "vita"));
            if requested_stencil && !stencil_allowed {
                eprintln!("[lg/silhouette] scaled resolve stencil unsupported; keeping contact blobs");
            }
            let probe = requested_stencil && stencil_allowed && !SCALED_STENCIL_REFUSED.get();
            let surface = make_surface(w, h, direct, probe, crate::render_fx::silhouette::probe_stencil);
            surface.rt.texture.set_filter(macroquad::texture::FilterMode::Linear);
            if probe {
                let accepted = surface.stencil.is_some();
                SCALED_STENCIL_REFUSED.set(!accepted);
                stencil_result("scaled", accepted);
            }
            // The Vita copy inverts V; `direct_flip` inverts that choice.
            let invert = invert_copy_v();
            let upscale = crate::frame_profile::load_material(
                ShaderSource::Glsl {
                    vertex: UPSCALE_VERTEX,
                    fragment: if invert { UPSCALE_FRAGMENT_INVERT_V } else { UPSCALE_FRAGMENT },
                },
                MaterialParams {
                    pipeline_params: PipelineParams {
                        color_blend: None,
                        alpha_blend: None,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .expect("opaque upscale shader");
            **slot = Some(Target {
                surface,
                requested_stencil,
                width: w,
                height: h,
                upscale,
            });
            println!(
                "[lg/vita-renderer] 3d target {w}x{h} RGBA8/depth32 samples={} scale={scale} map={} copy_v_inverted={invert} scaled_target={} resolve_blit={}",
                if direct { 0 } else { 1 }, current_map().as_deref().unwrap_or("unbound"), config().scaled_target, !direct
            );
        }
    });
}
#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
pub(crate) fn probe_depth() -> anyhow::Result<()> {
    use macroquad::miniquad::gl;
    use sha2::{Digest, Sha256};

    unsafe { get_internal_gl().flush(); }
    let [w, h] = diagnostic_size().unwrap_or([screen_width() as u32, screen_height() as u32]);
    let mut depth = vec![0u8; w as usize * h as usize * 4];
    begin(PassAction::Nothing);
    let error = unsafe {
        gl::glReadPixels(0, 0, w as i32, h as i32, 0x1902, 0x1406, depth.as_mut_ptr().cast());
        let error = gl::glGetError();
        get_internal_gl().quad_context.end_render_pass();
        error
    };
    anyhow::ensure!(error == 0, "depth readback failed: {error:#x}");
    let varied = depth.chunks_exact(4).any(|sample| sample != &depth[..4]);
    println!("FIRST_FRAME_DEPTH {w}x{h} varied={varied} sha256={:x}", Sha256::digest(depth));
    Ok(())
}

/// The 3D target's rectangle: what the world pass draws into, for a readback.
#[cfg(target_os = "vita")]
pub(super) fn target_rect() -> (i32, i32, i32, i32) {
    TARGET.with(|t| t.borrow().as_ref().map_or((0, 0, screen_width() as i32, screen_height() as i32), |t| (0, 0, t.width as i32, t.height as i32)))
}
pub(super) fn begin(action: PassAction) {
    unsafe {
        if matches!(action, PassAction::Clear { depth: Some(_), .. }) {
            macroquad::miniquad::gl::glDepthMask(1);
        }
        get_internal_gl().quad_context.begin_pass(pass(), action);
    }
}
struct ScaledCamera<'a>(&'a Camera3D);
impl Camera for ScaledCamera<'_> {
    fn matrix(&self) -> Mat4 {
        self.0.matrix()
    }
    fn depth_enabled(&self) -> bool {
        true
    }
    fn render_pass(&self) -> Option<macroquad::texture::RenderPass> {
        TARGET.with(|t| t.borrow().as_ref().map(|t| t.surface.rt.render_pass.clone()))
    }
    fn viewport(&self) -> Option<(i32, i32, i32, i32)> {
        self.0.viewport
    }
}
pub(super) fn camera(camera: &Camera3D) {
    if pass().is_some() {
        set_camera(&ScaledCamera(camera));
    } else {
        set_camera(camera);
    }
}
pub(super) fn present(gamma: f32) {
    let _census = crate::phase_census::span(crate::phase_census::Region::Present);
    crate::render_tail::begin();
    let _timer = crate::light_profile::render_timer(crate::light_profile::RenderPhase::Present);
    TARGET.with(|t| {
        let t = t.borrow();
        if let Some(target) = t.as_ref() {
            let texture = &target.surface.rt.texture;
            // The bridge has finished all 3D packets; queue a single upscale before HUD.
            set_default_camera();
            gamma::with_material(gamma, |material| {
                gl_use_material(material.unwrap_or(&target.upscale));
            });
            draw_texture_ex(
                texture,
                0.,
                0.,
                WHITE,
                DrawTextureParams {
                    dest_size: Some(vec2(screen_width(), screen_height())),
                    flip_y: true,
                    ..Default::default()
                },
            );
            count("vita_upscale_draws", 1);
            gl_use_default_material();
        }
    });
}
/// Save-preview thumbnail: the exact `present` draw (same material, gamma, V choice and quad),
/// into `thumb` instead of the panel. Runs before `present`, after every 3D packet, so the
/// panel's own scene is not split. Returns false when there is no scaled target to sample (the
/// 3D scene is then on the panel, and the caller keeps the full-frame copy).
///
/// Orientation: the quad puts the picture top at NDC y=+1 in `thumb`, as on the panel. A colour
/// readback of a framebuffer object returns the NDC y=-1 row first on both platforms (desktop
/// GL stores NDC +1 at the last texture row and reads row 0 first; vitaGL's
/// HAVE_UNFLIPPED_FBOS stores NDC +1 at memory row 0 and its glReadPixels walks memory
/// rows backwards). The readback is therefore bottom-up and always needs one flip.
pub(super) fn draw_thumbnail<'a>(gamma: f32, thumb: impl FnOnce() -> &'a RenderTarget) -> bool {
    TARGET.with(|t| {
        let t = t.borrow();
        let Some(target) = t.as_ref() else { return false };
        let thumb = thumb();
        #[cfg(target_os = "vita")]
        let _hotspot = crate::frame_profile::span("save_thumb_draw");
        let (w, h) = (thumb.texture.width(), thumb.texture.height());
        set_camera(&ThumbCamera { pass: thumb.render_pass.clone(), width: w, height: h });
        gamma::with_material(gamma, |material| {
            gl_use_material(material.unwrap_or(&target.upscale));
        });
        draw_texture_ex(
            &target.surface.rt.texture,
            0.,
            0.,
            WHITE,
            DrawTextureParams {
                dest_size: Some(vec2(w, h)),
                flip_y: true,
                ..Default::default()
            },
        );
        gl_use_default_material();
        // Flushes the quad into the thumbnail pass and returns to the panel.
        set_default_camera();
        count("vita_save_thumb_draws", 1);
        true
    })
}
/// The default 2D camera's projection (`orthographic_rh_gl(0, w, h, 0)`) at the thumbnail size.
struct ThumbCamera { pass: macroquad::texture::RenderPass, width: f32, height: f32 }
impl Camera for ThumbCamera {
    fn matrix(&self) -> Mat4 { Mat4::orthographic_rh_gl(0., self.width, self.height, 0., -1., 1.) }
    fn depth_enabled(&self) -> bool { false }
    fn render_pass(&self) -> Option<macroquad::texture::RenderPass> { Some(self.pass.clone()) }
    fn viewport(&self) -> Option<(i32, i32, i32, i32)> { None }
}
fn invert_copy_v() -> bool {
    cfg!(target_os = "vita") != (config().scaled_target == "direct_flip")
}

pub(super) fn prepare_gamma(value: f32) {
    if value != 1. && gamma_available() {
        gamma::prepare(invert_copy_v());
    }
}

fn log_framebuffer() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(||{
        let values=unsafe{let mut result=Vec::new();for (label,param) in [("red_bits",0x0D52),("green_bits",0x0D53),("blue_bits",0x0D54),("alpha_bits",0x0D55),("depth_bits",0x0D56),("stencil_bits",0x0D57)]{
            let mut value=0;macroquad::miniquad::gl::glGetIntegerv(param,&mut value);let error=macroquad::miniquad::gl::glGetError();result.push(serde_json::json!({"name":label,"value":value,"gl_error":error}));}result};
        crate::spike_log::play_line(crate::spike_log::Stream::Out, format_args!("[lg/vita-renderer] framebuffer sample_count={} gxm_msaa={} default_queries={} extra_fullscreen_pass={}",config().msaa_samples,match config().msaa_samples{1=>"NONE",2=>"2X",_=>"4X"},serde_json::to_string(&values).unwrap(),if effective()<1.{"one upscale"}else{"none"}));
    });
}

macro_rules! upscale_vertex {
    ($suffix:literal) => {
        concat!(r#"#version 100
attribute vec3 position; attribute vec2 texcoord; attribute vec4 color0; attribute vec4 normal;
varying mediump vec2 uv; uniform mat4 Model; uniform mat4 Projection;
void main(){gl_Position=Projection*Model*vec4(position,1.);uv=texcoord;}"#, $suffix)
    };
}
#[cfg(target_os = "vita")]
use upscale_vertex;

const UPSCALE_VERTEX: &str = upscale_vertex!("");
const UPSCALE_FRAGMENT: &str = r#"#version 100
varying mediump vec2 uv; uniform sampler2D Texture;
void main(){gl_FragColor=vec4(texture2D(Texture,uv).rgb,1.);}"#;

// The pinned VitaGL build uses HAVE_UNFLIPPED_FBOS. Invert sampled V once
// relative to the existing Macroquad copy quad; the desktop FBO convention
// differs. This shader exists only for scaled targets, before the native HUD.
const UPSCALE_FRAGMENT_INVERT_V: &str = r#"#version 100
varying mediump vec2 uv; uniform sampler2D Texture;
void main(){gl_FragColor=vec4(texture2D(Texture,vec2(uv.x,1.-uv.y)).rgb,1.);}"#;

pub(super) fn log_depth(opaque: bool) {
    static OPAQUE: OnceLock<()> = OnceLock::new();
    static ALPHA: OnceLock<()> = OnceLock::new();
    let once = if opaque { &OPAQUE } else { &ALPHA };
    once.get_or_init(||{
        let (enabled,write,func)=unsafe{
            #[cfg(target_os="vita")]
            {extern "C"{fn glIsEnabled(cap:u32)->u8;fn glGetBooleanv(p:u32,v:*mut u8);}
                let mut write=0;let mut func=0;glGetBooleanv(0x0B72,&mut write);macroquad::miniquad::gl::glGetIntegerv(0x0B74,&mut func);(glIsEnabled(0x0B71) as i32,write as i32,func)}
            #[cfg(not(target_os="vita"))]
            {let mut enabled=0;let mut write=0;let mut func=0;macroquad::miniquad::gl::glGetIntegerv(0x0B71,&mut enabled);macroquad::miniquad::gl::glGetIntegerv(0x0B72,&mut write);macroquad::miniquad::gl::glGetIntegerv(0x0B74,&mut func);(enabled,write,func)}
        };
        crate::spike_log::play_line(crate::spike_log::Stream::Out, format_args!("[lg/vita-renderer] effective depth opaque={opaque} enabled={enabled} write={write} func={func} order={} early_z=hardware-unverified",config().opaque_order));
    });
}

pub(super) fn diagnostic_size() -> Option<[u32; 2]> {
    TARGET.with(|t| t.borrow().as_ref().map(|t| [t.width, t.height]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_map_tier_keeps_the_floor_where_r0_found_no_headroom() {
        assert_eq!(tier("grounds2"), Some(0.80));
        assert_eq!(tier("hatter2"), Some(0.80));
        assert_eq!(tier("wchess1"), Some(0.80));
        assert_eq!(tier("centipede1"), Some(0.75));
        assert_eq!(tier("jlair2"), Some(0.75));
        assert_eq!(tier("fortress1"), None);
        assert_eq!(tier(""), None);
    }

    #[test]
    fn explicit_override_pins_every_map() {
        // The tier list is the DR-25 path, behind `per_map_render_scale`.
        super::super::with_config(|c| c.per_map_render_scale = true, || {
            // The A/B sweep pin beats the tier list, including pinning the floor
            // back onto a raised map.
            assert_eq!(resolve_with(Some("grounds2"), Some(0.75)), 0.75);
            assert_eq!(resolve_with(Some("grounds2"), Some(0.80)), 0.80);
            assert_eq!(resolve_with(Some("grounds2"), Some(0.85)), 0.85);
            assert_eq!(resolve_with(Some("grounds2"), Some(1.0)), 1.0);
            assert_eq!(resolve_with(Some("jlair2"), Some(0.85)), 0.85);
            // Without a pin the tier list applies, and unlisted maps (and no map
            // at all) fall back to the shipped config floor.
            assert_eq!(resolve_with(Some("grounds2"), None), 0.80);
            assert_eq!(resolve_with(Some("jlair2"), None), 0.75);
            assert_eq!(resolve_with(None, None), config().render_scale);
            assert_eq!(config().render_scale, 0.75);
        });
    }

    #[test]
    fn explicit_pin_requires_an_operator_config_key() {
        // A config file without the key leaves the tier list in charge.
        assert_eq!(pinned_from(b"{\"retained_maps\":[\"*\"]}"), None);
        assert_eq!(pinned_from(b"{\"render_scale\":0.85}"), Some(0.85));
        assert_eq!(pinned_from(b"{\"render_scale\":0.75}"), Some(0.75));
        // An unparseable file is not a decision.
        assert_eq!(pinned_from(b"{"), None);
    }

    #[test]
    fn bound_map_drives_the_resolved_scale() {
        // The tier list is the DR-25 path, behind `per_map_render_scale`.
        super::super::with_config(|c| c.per_map_render_scale = true, || {
            set_map(Some("grounds2"));
            assert_eq!(current_map().as_deref(), Some("grounds2"));
            assert_eq!(resolve_with(current_map().as_deref(), None), 0.80);
            assert_eq!(
                aligned_target(resolve_with(current_map().as_deref(), None), 960., 544.),
                (768, 436)
            );
            set_map(Some("hatter2"));
            assert_eq!(
                aligned_target(resolve_with(current_map().as_deref(), None), 960., 544.),
                (768, 436)
            );
            set_map(None);
            assert_eq!(current_map(), None);
            assert_eq!(
                resolve_with(current_map().as_deref(), None),
                config().render_scale
            );
        });
    }

    #[test]
    fn tiers_apply_only_with_the_per_map_key() {
        let floor = config().render_scale;
        assert_eq!(resolve_keyed(false, Some("grounds2"), None), floor);
        assert_eq!(resolve_keyed(false, Some("grounds2"), Some(0.85)), floor);
        assert_eq!(resolve_keyed(true, Some("grounds2"), None), 0.80);
        assert_eq!(resolve_keyed(true, Some("hatter2"), None), 0.80);
        assert_eq!(resolve_keyed(true, Some("fortress1"), None), floor);
        assert_eq!(resolve_keyed(true, Some("grounds2"), Some(0.75)), 0.75);
    }

    #[test]
    fn ship_profiles_use_render_scale_as_the_tier_floor() {
        for bytes in [
            &include_bytes!("../../../configs/PL-v13-ship.json")[..],
            &include_bytes!("../../../configs/PL-v13-ship-cap30.json")[..],
        ] {
            let (config, rejected) = super::super::parse_runtime_config(bytes).unwrap();
            assert!(rejected.is_none());
            assert!(config.per_map_render_scale);
            assert_eq!(config.render_scale, 0.75);
            // Installed as the operator file, a ship profile does not pin every map.
            assert_eq!(pinned_from(bytes), None);
        }
        assert_eq!(pinned_from(b"{\"render_scale\":0.8,\"per_map_render_scale\":false}"), Some(0.8));
    }

    #[test]
    fn vita_target_dimensions_are_aligned() {
        assert_eq!(aligned_target(0.75, 960., 544.), (720, 408));
        assert_eq!(aligned_target(0.80, 960., 544.), (768, 436));
        assert_eq!(aligned_target(0.85, 960., 544.), (816, 464));
        assert_eq!(aligned_target(0.90, 960., 544.), (864, 492));
        assert_eq!(aligned_target(1.0, 960., 544.), (960, 544));
        // Alignment never exceeds the native panel.
        assert_eq!(aligned_target(1.0, 1920., 1080.), (1920, 1080));
    }
}

#[cfg(test)]
#[test]
fn vita_resolve_does_not_allocate_an_extra_stencil_trial() {
    assert!(!scaled_stencil_allowed(false, true));
    assert!(scaled_stencil_allowed(true, true));
    assert!(scaled_stencil_allowed(false, false));
    assert!(scaled_stencil_allowed(true, false));
}

#[cfg(test)]
#[test]
fn no_scaled_source_never_requests_a_thumbnail_destination() {
    assert!(!draw_thumbnail(1., || panic!("a native-scale capture must not allocate a thumbnail")));
}
