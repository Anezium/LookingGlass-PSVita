//! One transparent queue for world, skin, pickup and effect geometry.
//! Packets own their uniforms: shared pipeline state never leaks across actors.
use crate::mesh::{Mesh, draw_mesh};
#[cfg(feature="vita_renderer")]
pub(crate) mod corpse_triangles;
#[cfg(feature="vita_renderer")]
pub(crate) mod corpse_opaque;
use crate::{
    assets::Assets,
    environment::Atmosphere,
    materials::{Blend, Stage},
    texture,
};
use anyhow::Result;
#[cfg(feature = "vita_renderer")]
pub(crate) mod retained;
#[cfg(feature="vita_renderer")]
mod actor_cache;
#[cfg(feature = "vita_renderer")]
pub(crate) mod silhouette;
#[cfg(feature="vita_renderer")]
pub(crate) mod actor_publication;
pub(crate) mod actor_vertices;
#[cfg(feature="vita_renderer")]
pub(crate) mod prepared;
use macroquad::prelude::*;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
};

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Appearance {
    pub dissolve: f32,
    pub ghost: bool,
    pub power: f32,
}
pub struct Pass {
    #[cfg(feature="vita_renderer")]
    gpu_skin: Option<retained::gpu_skin::Skin>,
    _game_thread: crate::game_thread::GameThread,
    #[cfg(feature="vita_renderer")]
    geometry:Option<Rc<prepared::Geometry>>,
    #[cfg(feature="vita_renderer")]
    effect:bool,
    #[cfg(feature="vita_renderer")]
    blunderbuss: bool,
    #[cfg(feature="vita_renderer")]
    blood: bool,
    #[cfg(feature = "vita_renderer")]
    blend_index: usize,
    #[cfg(feature = "vita_renderer")]
    depth_equal: bool,
    #[cfg(target_os = "vita")]
    pub world_static: Option<bool>,
    #[cfg(target_os = "vita")]
    world_geometry_counted: bool,
    pub mesh: Mesh,
    pub material: Option<Rc<Material>>,
    pub lit: bool,
    pub clamp: bool,
    pub cutout: f32,
    pub cutout_reference: f32,
    pub gain: Vec4,
    pub fog: f32,
    pub model: bool,
    pub appearance: Appearance,
    pub filter_fade: f32,
    /// A model layer drawn without the actor light in its vertex colour (`Stage::model_unlit`):
    /// its payload words (`lighting_words`) make the programs skip the vertex light.
    pub unlit_white: bool,
}
#[cfg(feature="vita_renderer")]
impl Pass {
    fn geometry(&self)->&Mesh { self.geometry.as_ref().map_or(&self.mesh, |g| &g.mesh) }
    fn own_geometry(&mut self) {
        if let Some(geometry)=self.geometry.take() {
            let texture=self.mesh.texture.take();
            let surface=self.mesh.surface.take();
            let upload_identity=self.mesh.upload_identity;
            self.mesh=Rc::try_unwrap(geometry).map(|g|g.mesh).unwrap_or_else(|m|copy_mesh(&m));
            self.mesh.texture=texture;
            self.mesh.surface=surface;
            self.mesh.upload_identity=upload_identity;
        }
    }
}
struct Group {
    #[cfg(feature="vita_renderer")]
    ant_dead: Option<bool>,
    #[cfg(feature="vita_renderer")]
    glow_cpu_bounded: bool,
    #[cfg(feature = "vita_renderer")]
    transparent: bool,
    passes: Vec<Pass>,
}
#[derive(Default)]
pub(crate) struct MirrorAliceSubmissions {
    pub draws: usize,
    pub vertices: usize,
    pub skin_jobs: usize,
    pub skin_vertices: usize,
    pub prop_updates: usize,
    pub uniform_writes: usize,
    pub upload_bytes: usize,
}

// The legacy recipe material is shared by many skin surfaces. Fog is fixed
// for a reflected view, while lighting depends only on these two pass flags.
struct MirrorUniforms {
    material: Rc<Material>,
    lighting: (bool, bool),
    words: [f32; 3],
    style: (bool, f32, f32, Vec4, f32),
    appearance: Vec4,
}

#[derive(Default)]
struct Frame {
    active: bool,
    #[cfg(feature = "vita_renderer")]
    direct: bool,
    #[cfg(feature = "vita_renderer")]
    depth_read_only: bool,
    #[cfg(feature = "vita_renderer")]
    gpu_skin_actors: bool,
    #[cfg(feature = "vita_renderer")]
    actor_glow_subset: bool,
    camera: Vec3,
    direction: Vec3,
    time: f32,
    atmosphere: Atmosphere,
    fullbright: bool,
    appearance: Appearance,
    groups: Vec<Group>,
    #[cfg(feature="vita_renderer")]
    group_pool: Vec<Vec<Pass>>,
    #[cfg(feature="vita_renderer")]
    world_puffs: Vec<retained::world_puffs::Puff>,
    #[cfg(feature = "vita_renderer")]
    silhouette: silhouette::View,
    #[cfg(feature = "vita_renderer")]
    shadow_fallback_vertices: usize,
    vertices: usize,
    dropped: usize,
    retained: Vec<(Rc<Material>, Option<Texture2D>)>,
    projection: Option<Mat4>,
    drawing_mirror_alice: bool,
    measure_mirror_alice: bool,
    mirror_alice_atmosphere: Option<Atmosphere>,
    mirror_alice_groups: std::ops::Range<usize>,
    mirror_alice_submissions: MirrorAliceSubmissions,
    mirror_alice_opaque: Vec<Pass>,
    mirror_alice_uniforms: Vec<MirrorUniforms>,
}
thread_local! {
    static FRAME: RefCell<Frame> = RefCell::default();
    static SKIN_OPACITY: std::cell::Cell<f32> = const { std::cell::Cell::new(1.) };
    /// Tests can supply a recipe without creating a GL context.
    #[cfg(all(test, feature="vita_renderer"))]
    static TEST_SURFACE:RefCell<Option<Rc<Surface>>>=const { RefCell::new(None) };
}
/// Supplies a test recipe. Everything after recipe selection,
/// in actor_publication::prepare and in the serial skin consumer, is the real body.
#[cfg(all(test, feature="vita_renderer"))]
fn test_surface() -> Option<Rc<Surface>> { TEST_SURFACE.with(|s| s.borrow().clone()) }
/// Called between fully presented frames, before any scene is destroyed.
pub(crate) fn release_scene() {
    #[cfg(feature="vita_renderer")]
    {
        crate::character::skinning::overlap::reset_publications();
        actor_cache::release_storage();
    }
    FRAME.with(|f| *f.borrow_mut() = Frame::default());
    crate::lighting::clear_level();
    // The retiring map no longer sizes the 3D target; the next load binds its own.
    #[cfg(feature="vita_renderer")]
    crate::render::vita_renderer::bind_render_scale_map(None);

}
const MAX_VERTICES: usize = 1_000_000;
/// Actor layer cap. Tests can scope another value; builds always read the config.
#[cfg(feature = "vita_renderer")]
fn actor_max_layers(c: &crate::render::vita_renderer::Config) -> usize {
    #[cfg(test)]
    if let Some(limit) = test_support::ACTOR_MAX_LAYERS.with(std::cell::Cell::get) { return limit; }
    c.actor_max_layers
}
/// DR-24 scoped exception to the actor layer cap. The Magma Man's cooling shaders draw their
/// crust as the third stage (`alphaGen fromEntity` over the molten core and lava), so under the
/// ship cap of 2 the body never fades to rock and pops between forms. The listed shaders keep
/// one layer over the cap; every other actor surface keeps the configured cap.
#[cfg(any(feature = "vita_renderer", test))]
pub(crate) const EXTRA_ACTOR_LAYER_SHADERS: [&str; 7] = [
    "models/characters/magmamen/skin01",
    "models/characters/magmamen/skin01a",
    "models/characters/magmamen/magmaskin03",
    "models/characters/magmamen/skin03a",
    // The Torch Gnome lantern glass (`ball.tga`) and the Centipede boss glow spots are the
    // third stage too: one surface per actor, at most four gnomes or one boss on screen.
    "torchgnome_ball",
    "models/characters/centipede/skin02",
    // The Rage Box pickup draws its box and cage art (`skin01.tga`) over two glow stages.
    // Without it the world pickup and the scripted `beyond` pickup are a bare glow block.
    "models/weapons/ragebox/skin01",
];
/// The actor layer cap for one surface: the configured cap, plus one for the DR-24 shaders.
#[cfg(feature = "vita_renderer")]
fn actor_layer_cap(c: &crate::render::vita_renderer::Config, surface: &Surface) -> usize {
    actor_max_layers(c) + usize::from(surface.extra_actor_layer)
}
/// The `Fullbright`, `Lit` and `FxModel` words of pass `p` when the frame's fullbright flag is
/// `fullbright`. A model layer that ignores the vertex light (`unlit_white`) sends `Lit = 1` and
/// `Fullbright = 1`: the lighting factor `Lit*(1.0-Fullbright)` is then exactly zero, as it is
/// for `Lit = 0`, and `FxModel>0.5&&Lit<0.5` skips the vertex colour product. The programs keep
/// the rc5 guard text: a third `FxModel` comparison in every actor program cost the jlair2
/// Jabberwock about 2 ms of draw time on the console (D39). Its lights stay off because `lit`
/// is false, so `dynamicLight` adds zero.
pub(crate) fn lighting_words(p: &Pass, fullbright: bool) -> [f32; 3] {
    if p.model && p.unlit_white { [1., 1., 1.] }
    else { [f32::from(fullbright), f32::from(p.lit), f32::from(p.model)] }
}
pub fn copy_mesh(m: &Mesh) -> Mesh {
    Mesh::new(crate::mesh::MeshData { upload_identity: m.upload_identity, surface: m.surface.clone(),
        vertices: m.vertices.clone(),
        indices: m.indices.clone(),
        texture: m.texture.clone(),
    })
}
pub fn active() -> bool {
    FRAME.with(|f| f.borrow().active)
}
pub(crate) fn retained_active() -> bool {
    #[cfg(feature = "vita_renderer")]
    {
        FRAME.with(|f| {
            let f = f.borrow();
            f.active && f.direct
        })
    }
    #[cfg(not(feature = "vita_renderer"))]
    {
        false
    }
}
#[cfg(feature = "vita_renderer")]
pub(crate) fn group_depth(center: Vec3) -> f32 {
    FRAME.with(|f| {
        let f = f.borrow();
        (center - f.camera).dot(f.direction)
    })
}
#[cfg(feature = "vita_renderer")]
pub(crate) fn depth_view_bits() -> [u32; 6] {
    FRAME.with(|f| {
        let f = f.borrow();
        let [x,y,z] = f.camera.to_array().map(f32::to_bits);
        let [dx,dy,dz] = f.direction.to_array().map(f32::to_bits);
        [x,y,z,dx,dy,dz]
    })
}
/// Deferred packets carry depth policy; no GL state change surrounds the closure.
#[cfg(feature = "vita_renderer")]
pub(crate) fn retained_depth_scope(draw: impl FnOnce()) {
    let old = FRAME.with(|f| {
        let mut f = f.borrow_mut();
        let old = f.depth_read_only;
        f.depth_read_only = true;
        old
    });
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FRAME.with(|f| f.borrow_mut().depth_read_only = self.0);
        }
    }
    let _restore = Restore(old);
    draw();
}
pub fn time() -> f32 {
    FRAME.with(|f| f.borrow().time)
}
pub fn projection() -> Option<Mat4> {
    FRAME.with(|f| f.borrow().projection)
}
/// Use the actual view matrix for conservative geometry and effect rejection,
/// including reflected cameras with an oblique aperture plane.
pub(crate) fn set_projection(matrix: Mat4) {
    FRAME.with(|f| f.borrow_mut().projection = Some(matrix));
}
/// Put back a projection read with `projection()`, including none, after a temporary view.
pub(crate) fn restore_projection(matrix: Option<Mat4>) {
    FRAME.with(|f| f.borrow_mut().projection = matrix);
}
pub fn projected_error(center: Vec3, radius: f32, error: f32) -> f32 {
    FRAME.with(|f| {
        let f = f.borrow();
        let Some(m) = f.projection else {
            return f32::INFINITY;
        };
        projected_error_for(m, screen_height(), center, radius, error)
    })
}
pub(crate) fn projected_error_for(
    m: Mat4,
    height: f32,
    center: Vec3,
    radius: f32,
    error: f32,
) -> f32 {
    let clip = m * center.extend(1.);
    let distance = (clip.w - radius).max(0.001);
    // Projection row magnitude also handles rolled cameras without knowing FOV.
    let row = vec3(m.x_axis.y, m.y_axis.y, m.z_axis.y).length();
    error * row * height * 0.5 / distance
}
pub fn appearance(a: Appearance) {
    FRAME.with(|f| f.borrow_mut().appearance = a);
}
pub fn begin(camera: Vec3, direction: Vec3, time: f32, atmosphere: &Atmosphere, fullbright: bool) {
    unsafe {
        {
            #[cfg(target_os = "vita")]
            crate::frame_profile::flush_boundary("flush_fx_begin");
            #[cfg(target_os = "vita")]
            let _flush_profile = crate::frame_profile::span("gl_flush");
            #[cfg(target_os = "vita")]
            let _flush_site_profile = crate::frame_profile::span("flush_fx_begin");

            get_internal_gl().flush();
        }
    }
    FRAME.with(|f| {
        *f.borrow_mut() = Frame {
            active: true,
            camera,
            direction: direction.normalize_or_zero(),
            time,
            atmosphere: atmosphere.clone(),
            fullbright,
            ..Default::default()
        }
    });
}
#[cfg(feature = "vita_renderer")]
pub(crate) fn actor_glow_subset_active() -> bool {
    FRAME.with(|f| f.borrow().actor_glow_subset)
}

pub fn begin_view(camera: &Camera3D, time: f32, atmosphere: &Atmosphere, fullbright: bool) {
    crate::game_thread::assert_current();
    use macroquad::camera::Camera;
    begin(
        camera.position,
        camera.target - camera.position,
        time,
        atmosphere,
        fullbright,
    );
    set_projection(camera.matrix());
}
fn same_style(a: &Pass, b: &Pass) -> bool {
    a.mesh.upload_identity == b.mesh.upload_identity && same_raster_style(a, b)
}
fn same_raster_style(a: &Pass, b: &Pass) -> bool {
    a.material.as_ref().zip(b.material.as_ref()).is_some_and(|(a,b)| Rc::ptr_eq(a,b))
        && a.mesh.texture.as_ref().map(Texture2D::raw_miniquad_id)
            == b.mesh.texture.as_ref().map(Texture2D::raw_miniquad_id)
        && a.lit == b.lit
        && a.clamp == b.clamp
        && a.cutout == b.cutout
        && a.cutout_reference == b.cutout_reference
        && a.gain == b.gain
        && a.fog == b.fog
        && a.model == b.model
        && a.unlit_white == b.unlit_white
        && a.appearance == b.appearance
        && a.filter_fade == b.filter_fade
}
fn outside(points: [Vec4; 3]) -> bool {
    (0..3).any(|axis| points.iter().all(|p| p[axis] < -p.w) || points.iter().all(|p| p[axis] > p.w))
}
/// Remember the actor's view atmosphere until its alpha layers are emitted by
/// the normal transparent sort. The rest of the aperture is unchanged.
pub(crate) fn draw_mirror_alice(atmosphere: &Atmosphere, measure: bool, draw: impl FnOnce()) {
    let start = FRAME.with(|f| {
        let mut f = f.borrow_mut();
        f.drawing_mirror_alice = true;
        f.measure_mirror_alice = measure;
        f.mirror_alice_atmosphere = Some(atmosphere.clone());
        f.groups.len()
    });
    draw();
    let opaque = FRAME.with(|f| {
        let mut f = f.borrow_mut();
        f.drawing_mirror_alice = false;
        f.mirror_alice_groups = start..f.groups.len();
        std::mem::take(&mut f.mirror_alice_opaque)
    });
    // Only reflected model recipes use this scope. It has no direct draws,
    // camera, or depth-state transitions. Keep original packet order and only
    // join adjacent identical raster state, before the existing alpha sort.
    for p in &opaque { draw_pass(p, None, true); }
    FRAME.with(|f| f.borrow_mut().retained.extend(opaque.into_iter()
        .map(|p| (p.material.expect("legacy pass material"), p.mesh.into_data().texture))));
}

fn queue_mirror_opaque(passes: Vec<Pass>) {
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        for p in passes {
            if p.mesh.indices.is_empty() { continue; }
            // Below both the default and viewer macroquad batch capacities.
            if let Some(last) = f.mirror_alice_opaque.last_mut().filter(|last| {
                last.mesh.vertices.len() + p.mesh.vertices.len() < 10_000
                    && last.mesh.indices.len() + p.mesh.indices.len() < 5_000
                    && same_raster_style(last, &p)
            }) {
                let offset = last.mesh.vertices.len() as u16;
                last.mesh.vertices.extend_from_slice(&p.mesh.vertices);
                last.mesh.indices.extend(p.mesh.indices.iter().map(|&i| i + offset));
            } else {
                f.mirror_alice_opaque.push(p);
            }
        }
    });
}

pub(crate) fn mirror_skin_work(vertices: usize) {
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        if f.drawing_mirror_alice && f.measure_mirror_alice {
            f.mirror_alice_submissions.skin_jobs += 1;
            f.mirror_alice_submissions.skin_vertices += vertices;
        }
    });
}

pub(crate) fn mirror_prop_update() {
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        if f.drawing_mirror_alice && f.measure_mirror_alice { f.mirror_alice_submissions.prop_updates += 1; }
    });
}

pub(crate) fn take_mirror_alice_submissions() -> MirrorAliceSubmissions {
    FRAME.with(|f| std::mem::take(&mut f.borrow_mut().mirror_alice_submissions))
}

fn draw_pass(p: &Pass, indices: Option<&[u16]>, mirror_alice: bool) {
    #[cfg(target_os = "vita")]
    let _world_submit = p.world_static.map(|static_batch| crate::frame_profile::world_span("world_submit", static_batch));
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        let m = p.material.as_ref().expect("legacy pass material");
        let words = lighting_words(p, f.fullbright);
        let appearance = vec4(p.appearance.dissolve, f32::from(p.appearance.ghost), p.appearance.power, p.filter_fade);
        let style = (p.clamp, p.cutout, p.cutout_reference, p.gain, p.fog);
        let lighting = (p.model, !f.fullbright && p.lit);
        let (fog_dirty, light_dirty, words_dirty, style_dirty, appearance_dirty) = if mirror_alice {
            let new = MirrorUniforms { material: m.clone(), lighting, words, style, appearance };
            if let Some(slot) = f.mirror_alice_uniforms.iter_mut().find(|state| Rc::ptr_eq(&state.material, m)) {
                let old = std::mem::replace(slot, new);
                (false, old.lighting != lighting, old.words != words, old.style != style, old.appearance != appearance)
            } else {
                f.mirror_alice_uniforms.push(new);
                (true, true, true, true, true)
            }
        } else {
            // Non-Alice passes in the global alpha sort can use the same material.
            f.mirror_alice_uniforms.retain(|state| !Rc::ptr_eq(&state.material, m));
            (true, true, true, true, true)
        };
        if fog_dirty {
            let atmosphere = if mirror_alice { f.mirror_alice_atmosphere.as_ref() } else { None };
            atmosphere.unwrap_or(&f.atmosphere).apply(m, f.camera);
            m.set_uniform("SkyFade", 0_f32);
        }
        if words_dirty {
            let [fullbright, lit, fx_model] = words;
            m.set_uniform("Fullbright", fullbright);
            m.set_uniform("Lit", lit);
            m.set_uniform("FxModel", fx_model);
        }
        if style_dirty {
            m.set_uniform("ClampUV", f32::from(p.clamp));
            m.set_uniform("Cutout", p.cutout);
            m.set_uniform("CutoutReference", p.cutout_reference);
            m.set_uniform("Gain", p.gain);
            m.set_uniform("FogMode", p.fog);
        }
        if appearance_dirty { m.set_uniform("FxAppearance", appearance); }
        if light_dirty { crate::lighting::apply(m, lighting.0, lighting.1); }
        if mirror_alice && f.measure_mirror_alice {
            let (draws, vertices, indices) = match indices {
                Some(indices) => (indices.len().div_ceil(65532), indices.len(), indices.len()),
                None => (usize::from(!p.mesh.indices.is_empty()), p.mesh.vertices.len(), p.mesh.indices.len()),
            };
            let cost = &mut f.mirror_alice_submissions;
            cost.draws += draws;
            if draws != 0 {
                cost.vertices += vertices;
                cost.upload_bytes += vertices * std::mem::size_of::<Vertex>() + indices * std::mem::size_of::<u16>();
            }
            cost.uniform_writes += 10 * usize::from(fog_dirty) + 16 * usize::from(light_dirty)
                + 3 * usize::from(words_dirty) + 5 * usize::from(style_dirty) + usize::from(appearance_dirty);
        }
        gl_use_material(m);
        if let Some(indices) = indices {
            // Interleaved surfaces can contribute just one triangle per run.
            // Uploading the whole source mesh for each run is quadratic in mesh
            // size; compact this span and stay within the u16 index range.
            let gl = unsafe { get_internal_gl() };
            gl.quad_gl.texture(p.mesh.texture.as_ref());
            gl.quad_gl.draw_mode(DrawMode::Triangles);
            for chunk in indices.chunks(65532) {
                #[cfg(target_os = "vita")]
                let _compact_profile = crate::frame_profile::span("transparent_compact");
                let vertices: Vec<_> = chunk.iter().map(|&i| p.mesh.vertices[i as usize]).collect();
                let compact: Vec<u16> = (0..vertices.len() as u16).collect();
                #[cfg(target_os = "vita")]
                if let Some(static_batch) = p.world_static {
                    crate::frame_profile::record_layer(
                        compact.len() / 3,
                        vertices.len(),
                        static_batch,
                    );
                }
                #[cfg(target_os = "vita")]
                drop(_compact_profile);
                #[cfg(target_os = "vita")]
                crate::frame_profile::counts(&[
                    ("transparent_vertices_copied", vertices.len() as u64),
                    ("lg_fx_submissions", 1),
                ]);
                #[cfg(target_os = "vita")]
                crate::frame_profile::record_lg_submission();
                gl.quad_gl.geometry(&vertices, &compact);
            }
        } else {
            #[cfg(target_os = "vita")]
            if !p.world_geometry_counted && !p.mesh.indices.is_empty() {
                if let Some(static_batch) = p.world_static {
                    crate::frame_profile::record_layer(
                        p.mesh.indices.len() / 3,
                        p.mesh.vertices.len(),
                        static_batch,
                    );
                }
            }
            #[cfg(target_os = "vita")]
            crate::frame_profile::counts(&[("lg_fx_submissions", 1)]);
            #[cfg(target_os = "vita")]
            crate::frame_profile::record_lg_submission();
            crate::sim_maps::count("imm_fx_pass", 1);
            draw_mesh(&p.mesh);
        }
    });
}
pub fn submit(passes: Vec<Pass>, transparent: bool) {
    if crate::character::skinning::overlap::gather_only() { return; }
    crate::game_thread::assert_current();
    if passes.is_empty() {
        return;
    }
    #[cfg(feature = "vita_renderer")]
    if retained_active() {
        let c=crate::render::vita_renderer::config();
        let limit=if passes.iter().all(|p|p.effect){c.fx_max_layers}else{
            passes.first().and_then(|p|p.mesh.surface.as_deref()).map_or(actor_max_layers(c),|s|actor_layer_cap(c,s))};
        let mut passes = passes;
        if passes.len() > limit {
            retained::count("vita_fx_dropped_layers", (passes.len() - limit) as u64);
            passes.truncate(limit);
        }
        FRAME.with(|f| {
            let mut f = f.borrow_mut();
            let count = passes.iter().map(|p| p.geometry().vertices.len()).sum::<usize>();
            if f.vertices.saturating_add(count) > MAX_VERTICES {
                f.dropped += 1;
                return;
            }
            f.vertices += count;
            let transparent = transparent || f.depth_read_only;
            let glow_cpu_bounded = f.actor_glow_subset && retained::zero_glow::cpu_bounded();
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            crate::character::skinning::census::register(f.groups.len());
            f.groups.push(Group {
                ant_dead: corpse_triangles::active(),
                glow_cpu_bounded,
                passes,
                transparent,
            });
        });
        return;
    }
    if !transparent {
        if FRAME.with(|f| f.borrow().drawing_mirror_alice) {
            queue_mirror_opaque(passes);
            return;
        }
        for p in &passes { draw_pass(p, None, false); }
        FRAME.with(|f| {
            f.borrow_mut()
                .retained
                .extend(passes.into_iter().map(|p| (p.material.expect("legacy pass material"), p.mesh.into_data().texture)))
        });
        return;
    }
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        let count = passes.iter().map(|p| p.mesh.vertices.len()).sum::<usize>();
        if f.vertices.saturating_add(count) > MAX_VERTICES {
            f.dropped += 1;
            return;
        }
        f.vertices += count;
        f.groups.push(Group {
            #[cfg(feature="vita_renderer")]
            ant_dead: corpse_triangles::active(),
            #[cfg(feature="vita_renderer")]
            glow_cpu_bounded: false,
            passes,
            #[cfg(feature = "vita_renderer")]
            transparent: true,
        });
    });
}
pub fn finish() -> (usize, usize) {
    let (groups, camera, direction, dropped, projection, mirror_alice_groups) = FRAME.with(|f| {
        let mut f = f.borrow_mut();
        (
            std::mem::take(&mut f.groups),
            f.camera,
            f.direction,
            f.dropped,
            f.projection,
            std::mem::take(&mut f.mirror_alice_groups),
        )
    });
    // Sorting triangles rather than whole objects fixes effects on opposite sides
    // of one water surface. All layers of a triangle stay in authored order.
    #[cfg(target_os = "vita")]
    let transparent_profile = crate::frame_profile::span("transparent_sort");
    #[cfg(target_os = "vita")]
    let _keys_profile = crate::frame_profile::span("transparent_keys");
    #[cfg(target_os = "vita")]
    let mut candidates = 0u64;
    let mut order = Vec::new();
    for (g, group) in groups.iter().enumerate() {
        let mesh = &group.passes[0].mesh;
        for (t, triangle) in mesh.indices.chunks_exact(3).enumerate() {
            #[cfg(target_os = "vita")]
            {
                candidates += 1;
            }
            if projection.is_some_and(|m| {
                outside([
                    m * mesh.vertices[triangle[0] as usize].position.extend(1.),
                    m * mesh.vertices[triangle[1] as usize].position.extend(1.),
                    m * mesh.vertices[triangle[2] as usize].position.extend(1.),
                ])
            }) {
                continue;
            }
            let center = triangle
                .iter()
                .map(|&i| mesh.vertices[i as usize].position)
                .sum::<Vec3>()
                / 3.;
            order.push(((center - camera).dot(direction), g, t));
        }
    }
    #[cfg(target_os = "vita")]
    drop(_keys_profile);
    #[cfg(target_os = "vita")]
    crate::frame_profile::counts(&[
        ("transparent_candidates", candidates),
        ("transparent_triangles", order.len() as u64),
        ("transparent_rejected", candidates - order.len() as u64),
        ("transparent_groups", groups.len() as u64),
    ]);
    #[cfg(target_os = "vita")]
    let _order_profile = crate::frame_profile::span("transparent_order");
    order.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    #[cfg(target_os = "vita")]
    drop(_order_profile);
    crate::render::depth_read_only(|| {
        let mut start = 0;
        while start < order.len() {
            #[cfg(target_os = "vita")]
            let _pack_profile = crate::frame_profile::span("transparent_pack");
            #[cfg(target_os = "vita")]
            crate::frame_profile::counts(&[("transparent_segments", 1)]);

            let group = order[start].1;
            let mirror_alice = mirror_alice_groups.contains(&group);
            let mut end = start + 1;
            let passes = &groups[group].passes;
            if passes.len() == 1 {
                let p = &passes[0];
                while end < order.len()
                    && end - start < 20000
                    && groups[order[end].1].passes.len() == 1
                    && mirror_alice_groups.contains(&order[end].1) == mirror_alice
                    && if mirror_alice { same_raster_style(p, &groups[order[end].1].passes[0]) }
                       else { same_style(p, &groups[order[end].1].passes[0]) }
                {
                    end += 1;
                }
                let mut vertices = Vec::with_capacity((end - start) * 3);
                #[cfg(target_os = "vita")]
                let mut world_triangles = [0_usize; 2];
                for &(_, g, t) in &order[start..end] {
                    #[cfg(target_os = "vita")]
                    if let Some(static_batch) = groups[g].passes[0].world_static {
                        world_triangles[usize::from(!static_batch)] += 1;
                    }
                    let mesh = &groups[g].passes[0].mesh;
                    vertices.extend(
                        mesh.indices[t * 3..t * 3 + 3]
                            .iter()
                            .map(|&i| mesh.vertices[i as usize]),
                    );
                }
                #[cfg(target_os = "vita")]
                crate::frame_profile::counts(&[(
                    "transparent_vertices_copied",
                    vertices.len() as u64,
                )]);
                let indices = (0..vertices.len() as u16).collect();
                #[cfg(target_os = "vita")]
                let has_world = world_triangles.iter().sum::<usize>() > 0;
                #[cfg(target_os = "vita")]
                if has_world {
                    for (kind, triangles) in world_triangles.into_iter().enumerate() {
                        crate::frame_profile::record_geometry(triangles, triangles*3, kind == 0);
                    }
                    crate::frame_profile::record_world_submission();
                }
                #[cfg(target_os = "vita")]
                drop(_pack_profile);
                #[cfg(target_os = "vita")]
                let _submit_profile = crate::frame_profile::span("transparent_submit");
                draw_pass(
                    &Pass {
                        #[cfg(feature="vita_renderer")] gpu_skin: None, _game_thread: crate::game_thread::GameThread::default(),
                        #[cfg(feature="vita_renderer")]
                        geometry:None,
                        #[cfg(feature="vita_renderer")]
                        effect:p.effect,
                        #[cfg(feature="vita_renderer")]
                        blunderbuss:p.blunderbuss,
                        #[cfg(feature="vita_renderer")]
                        blood:p.blood,
                        #[cfg(feature = "vita_renderer")]
                        blend_index: p.blend_index,
                        #[cfg(feature = "vita_renderer")]
                        depth_equal: p.depth_equal,
                        #[cfg(target_os = "vita")]
                        world_static: has_world.then_some(world_triangles[1] == 0),
                        #[cfg(target_os = "vita")]
                        world_geometry_counted: true,
                        cutout_reference: p.cutout_reference,
                        mesh: Mesh::new(crate::mesh::MeshData { upload_identity: p.mesh.upload_identity, surface: p.mesh.surface.clone(),
                            vertices,
                            indices,
                            texture: p.mesh.texture.clone(),
                        }),
                        material: p.material.clone(),
                        lit: p.lit,
                        clamp: p.clamp,
                        cutout: p.cutout,
                        gain: p.gain,
                        fog: p.fog,
                        model: p.model,
                        appearance: p.appearance,
                        filter_fade: p.filter_fade,
                        unlit_white: p.unlit_white,
                    },
                    None,
                    mirror_alice,
                );
                start = end;
                continue;
            }
            while end < order.len() && order[end].1 == group {
                end += 1;
            }
            let mut indices = Vec::with_capacity((end - start) * 3);
            for &(_, _, t) in &order[start..end] {
                indices.extend_from_slice(&passes[0].mesh.indices[t * 3..t * 3 + 3]);
            }
            #[cfg(target_os = "vita")]
            drop(_pack_profile);
            {
                #[cfg(target_os = "vita")]
                let _submit_profile = crate::frame_profile::span("transparent_submit");
                for p in passes {
                    draw_pass(p, Some(&indices), mirror_alice);
                }
            }
            start = end;
        }
    });
    #[cfg(target_os = "vita")]
    drop(transparent_profile);
    unsafe {
        {
            #[cfg(target_os = "vita")]
            crate::frame_profile::flush_boundary("flush_fx_finish");
            #[cfg(target_os = "vita")]
            let _flush_profile = crate::frame_profile::span("gl_flush");
            #[cfg(target_os = "vita")]
            let _flush_site_profile = crate::frame_profile::span("flush_fx_finish");

            get_internal_gl().flush();
        }
    }
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        f.active = false;
        f.retained.clear();
    });
    gl_use_default_material();
    (order.len(), dropped)
}
/// Fog mode of an effect stage. Mode 1 fades the source toward black with fog, which is
/// right for additive stages and for `GL_ZERO GL_ONE_MINUS_SRC_COLOR` (`Factors(0, 3)`),
/// where the source colour is the darkening amount: mixing it toward the fog colour (mode 0)
/// would darken the whole quad, corners included. The world path classes the same blend
/// as `StageFog::Fade` (`render.rs`).
pub fn fog(blend: Blend) -> f32 {
    match blend {
        Blend::Add | Blend::AlphaAdd | Blend::ColorAdd | Blend::Factors(0, 3) | COLOR_ADD => 1.,
        Blend::Filter => 2.,
        Blend::DoubleFilter => 3.,
        Blend::AlphaColor => 4.,
        _ => 0.,
    }
}
pub fn pass(
    mesh: Mesh,
    stage: &Stage,
    model: bool,
    lit: bool,
    appearance: Appearance,
) -> Result<Pass> {
    pass_at(mesh, stage, model, lit, appearance, time())
}
fn pass_at(
    mesh: Mesh,
    stage: &Stage,
    model: bool,
    lit: bool,
    appearance: Appearance,
    clock: f32,
) -> Result<Pass> {
    let rgb = stage.constant_rgb.unwrap_or(Vec3::ONE)
        * stage
            .rgb
            .as_ref()
            .map_or(1., |w| w.sample(clock))
            .clamp(0., 2.);
    Ok(Pass {
        #[cfg(feature="vita_renderer")] gpu_skin: None, _game_thread: crate::game_thread::GameThread::default(),
        #[cfg(feature="vita_renderer")]
        geometry:None,
        #[cfg(feature="vita_renderer")]
        effect:false,
        #[cfg(feature="vita_renderer")]
        blunderbuss:blunderbuss_active(),
        #[cfg(feature="vita_renderer")]
        blood:blood_active(),
        #[cfg(feature = "vita_renderer")]
        blend_index: crate::render::blend_index(stage.blend),
        #[cfg(feature = "vita_renderer")]
        depth_equal: stage.depth_equal,
        #[cfg(target_os = "vita")]
        world_static: None,
        #[cfg(target_os = "vita")]
        world_geometry_counted: false,
        mesh,
        material: if retained_active() { None } else { Some(crate::render::world_material(
            crate::render::blend_index(stage.blend)
                + if stage.depth_equal {
                    crate::render::BLEND_COUNT
                } else {
                    0
                },
        )?) },
        lit,
        clamp: stage.clamp,
        cutout: stage.alpha_test as f32,
        cutout_reference: stage.alpha_reference,
        gain: rgb.extend(
            stage
                .alpha
                .as_ref()
                .map(|w| w.sample(clock))
                .or(stage.constant_alpha)
                .unwrap_or(1.)
                .clamp(0., 1.),
        ),
        fog: fog(stage.blend),
        model,
        appearance,
        filter_fade: 0.,
        unlit_white: false,
    })
}
/// Literal `GL_ONE GL_ONE` for an effect. Effects otherwise draw `Blend::Add`
/// as source-alpha additive, which carries the vertex fade and the texture
/// alpha. A sprite whose texture has colour but no alpha (`roguespray`,
/// `models/fx/wfall/water1`) would add nothing that way, so particles select
/// this blend for it and fold the fade into the vertex colour instead.
pub(crate) const COLOR_ADD: Blend = Blend::Factors(1, 1);

pub fn effect(mesh: &Mesh, blend: Blend) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    if crate::character::skinning::overlap::gather_only() { return; }
    if !active() {
        #[cfg(target_os = "vita")]
        crate::frame_profile::record_lg_submission();
        crate::sim_maps::count("imm_effect", 1);
        draw_mesh(mesh);
        return;
    }
    let mesh = copy_mesh(mesh);
    // Source-alpha/additive is equivalent to the former shader's premultiply,
    // including the texture alpha (not only the vertex fade).
    let blend = if blend == Blend::Add {
        Blend::AlphaAdd
    } else {
        blend
    };
    if let Ok(mut p) = pass(
        mesh,
        &Stage {
            blend,
            ..Default::default()
        },
        true,
        false,
        Appearance::default(),
    ) {
        #[cfg(feature="vita_renderer")] {p.effect=true;}
        submit(vec![p], true);
    }
}
/// A producer publication already owns its persistent CPU arrays.
#[cfg(feature="vita_renderer")]
pub(crate) fn effect_geometry(geometry: Rc<prepared::Geometry>, texture: Option<Texture2D>, blend: Blend) {
    effect_geometry_identified(geometry, texture, None, blend);
}
#[cfg(feature="vita_renderer")]
pub(crate) fn effect_geometry_identified(geometry: Rc<prepared::Geometry>, texture: Option<Texture2D>, upload_identity: Option<u64>, blend: Blend) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    debug_assert!(retained_active());
    let blend = if blend == Blend::Add { Blend::AlphaAdd } else { blend };
    if let Ok(mut p) = pass(Mesh::new(crate::mesh::MeshData { upload_identity, surface: None, vertices: Vec::new(), indices: Vec::new(), texture }),
        &Stage { blend, ..Default::default() }, true, false, Appearance::default()) {
        p.effect = true; p.geometry = Some(geometry);
        let mut passes = FRAME.with(|f| f.borrow_mut().group_pool.pop().unwrap_or_default());
        passes.push(p);
        submit(passes, true);
    }
}
#[cfg(feature="vita_renderer")]
pub(crate) fn world_puff_batches_active() -> bool {
    let c = crate::render::vita_renderer::config();
    retained_active() && c.world_puff_batches && c.particle_producer_reuse
        && c.merge_fx && c.fx_batching != "none" && c.fx_max_layers > 0
}
// Weapon producers tag only during registration. Stored packets and raw puffs
// carry the tag through material batching to the retained consumer.
#[cfg(feature="vita_renderer")]
thread_local! { static BLUNDERBUSS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(feature="vita_renderer")]
pub(crate) fn blunderbuss_active() -> bool { BLUNDERBUSS.with(std::cell::Cell::get) }
#[cfg(feature="vita_renderer")]
pub(crate) fn blunderbuss_full_density_active() -> bool {
    blunderbuss_active() && crate::render::vita_renderer::config().blunderbuss_full_density
}
#[cfg(feature="vita_renderer")]
pub(crate) fn blunderbuss_scope(full: bool) -> impl Drop {
    let tagged = full || crate::render::vita_renderer::config().blunderbuss_packed_stream;
    struct Reset(bool);
    impl Drop for Reset { fn drop(&mut self) { BLUNDERBUSS.with(|b| b.set(self.0)); } }
    Reset(BLUNDERBUSS.with(|b| b.replace(tagged)))
}
// Blood ownership affects submission only, never the material key or order.
#[cfg(feature="vita_renderer")]
thread_local! { static BLOOD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(feature="vita_renderer")]
fn blood_active() -> bool { BLOOD.with(std::cell::Cell::get) }
#[cfg(feature="vita_renderer")]
pub(crate) fn blood_scope() -> impl Drop {
    struct Reset(bool);
    impl Drop for Reset { fn drop(&mut self) { BLOOD.with(|b| b.set(self.0)); } }
    Reset(BLOOD.with(|b| b.replace(true)))
}
/// Registration position preserves ties with packets submitted later in the view.
#[cfg(feature="vita_renderer")]
pub(crate) fn world_puff_quad(vertices: [Vertex; 4], texture: Option<Texture2D>, blend: Blend) {
    world_puff_quad_identified(vertices, texture, None, blend);
}
#[cfg(feature="vita_renderer")]
pub(crate) fn world_puff_quad_identified(vertices: [Vertex; 4], texture: Option<Texture2D>, upload_identity: Option<u64>, blend: Blend) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    if crate::character::skinning::overlap::gather_only() { return; }
    debug_assert!(world_puff_batches_active());
    let blunderbuss = blunderbuss_active();
    let blood = blood_active();
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        if f.vertices.saturating_add(4) > MAX_VERTICES { f.dropped += 1; return; }
        f.vertices += 4;
        let before_group = f.groups.len();
        f.world_puffs.push(retained::world_puffs::Puff { vertices, texture, upload_identity, blend, before_group, blunderbuss, blood });
    });
}
/// `world_puff_quad` for a whole set, in order, under one borrow of the frame.
#[cfg(feature="vita_renderer")]
pub(crate) fn world_puff_quads<'a>(quads: impl ExactSizeIterator<Item = (&'a [Vertex; 4], Option<Texture2D>, Option<u64>, Blend)>) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    if crate::character::skinning::overlap::gather_only() { return; }
    debug_assert!(world_puff_batches_active());
    let blunderbuss = blunderbuss_active();
    let blood = blood_active();
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        let f = &mut *f;
        f.world_puffs.reserve(quads.len());
        let before_group = f.groups.len();
        for (vertices, texture, upload_identity, blend) in quads {
            if f.vertices.saturating_add(4) > MAX_VERTICES { f.dropped += 1; continue; }
            f.vertices += 4;
            f.world_puffs.push(retained::world_puffs::Puff { vertices: *vertices, texture, upload_identity, blend, before_group, blunderbuss, blood });
        }
    });
}
/// Keep the original immediate path unless the diagnostic mitigation is enabled
/// in an actual retained FX frame. The queue helpers change line/sphere geometry;
/// this remains default off pending explicit picture/depth qualification.
fn defer_legacy_immediate_fx() -> bool {
    #[cfg(all(test, feature = "vita_renderer"))]
    { routing_controls::enabled() && retained_active() }
    #[cfg(all(not(test), feature = "vita_renderer"))]
    { crate::render::vita_renderer::config().defer_immediate_fx && retained_active() }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}
pub fn legacy_line(a: Vec3, b: Vec3, color: Color) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    if defer_legacy_immediate_fx() { line(a, b, color); }
    else {
        #[cfg(test)] routing_controls::immediate_line(a, b, color);
        #[cfg(not(test))] { crate::sim_maps::count("imm_legacy_line", 1); draw_line_3d(a, b, color); }
    }
}
pub fn legacy_sphere(center: Vec3, radius: f32, texture: Option<&Texture2D>, color: Color) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    if defer_legacy_immediate_fx() { sphere(center, radius, texture, color); }
    else {
        #[cfg(test)] routing_controls::immediate_sphere(center, radius, texture, color);
        #[cfg(not(test))] { crate::sim_maps::count("imm_legacy_sphere", 1); draw_sphere(center, radius, texture, color); }
    }
}

pub fn line(a: Vec3, b: Vec3, color: Color) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    if crate::character::skinning::overlap::gather_only() { return; }
    if !active() {
        draw_line_3d(a, b, color);
        return;
    }
    let eye = FRAME.with(|f| f.borrow().camera);
    let side = (eye - (a + b) * 0.5).cross(b - a).normalize_or_zero() * 0.5;
    let vertices = [a - side, b - side, b + side, a + side]
        .into_iter()
        .map(|position| Vertex {
            position,
            uv: Vec2::ZERO,
            normal: Vec4::ZERO,
            color: color.into(),
        })
        .collect();
    effect(
        &Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
            vertices,
            indices: vec![0, 1, 2, 0, 2, 3],
            texture: None,
        }),
        Blend::Alpha,
    );
}
pub fn sphere(center: Vec3, radius: f32, texture: Option<&Texture2D>, color: Color) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    if crate::character::skinning::overlap::gather_only() { return; }
    if !active() {
        draw_sphere(center, radius, texture, color);
        return;
    }
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for y in 0..=8 {
        let a = std::f32::consts::PI * y as f32 / 8.;
        for x in 0..=12 {
            let b = std::f32::consts::TAU * x as f32 / 12.;
            vertices.push(Vertex {
                position: center + vec3(a.sin() * b.cos(), a.sin() * b.sin(), a.cos()) * radius,
                uv: vec2(x as f32 / 12., y as f32 / 8.),
                normal: Vec4::ZERO,
                color: color.into(),
            });
        }
    }
    for y in 0..8 {
        for x in 0..12 {
            let i = y * 13 + x;
            indices.extend([i, i + 1, i + 13, i + 1, i + 14, i + 13]);
        }
    }
    effect(
        &Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
            vertices,
            indices,
            texture: texture.cloned(),
        }),
        Blend::Alpha,
    );
}
struct Layer {
    stage: Stage,
    textures: Vec<Texture2D>,
    upload_identities: Vec<Option<u64>>,
}
pub struct Surface {
    #[cfg(feature="vita_renderer")]
    glow_subset: Option<retained::zero_glow::Subset>,
    layers: Vec<Layer>,
    transparent: bool,
    preserve_skin: bool,
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    label: (bool, Option<String>),
    #[cfg(feature="vita_renderer")]
    actors:RefCell<std::collections::HashMap<usize,actor_cache::State>>,
    /// The shader is one of `EXTRA_ACTOR_LAYER_SHADERS` (DR-24).
    #[cfg(feature="vita_renderer")]
    extra_actor_layer: bool,
}
impl Surface {
    pub(crate) fn reset_actor_cache(&self) {
        #[cfg(feature = "vita_renderer")]
        { *self.actors.borrow_mut() = Default::default(); }
    }
}
pub fn register(
    assets: &mut Assets,
    base: &Texture2D,
    names: &[String],
    specs: &BTreeMap<String, texture::MaterialSpec>,
) -> Result<Rc<Surface>> {
    register_identified(assets, base, None, names, specs)
}
pub(crate) fn register_identified(
    assets: &mut Assets, base: &Texture2D, base_identity: Option<u64>,
    names: &[String], specs: &BTreeMap<String, texture::MaterialSpec>,
) -> Result<Rc<Surface>> {
    let (spec_name, spec) = surface_spec(names, specs).unzip();
    #[cfg(not(feature = "vita_renderer"))]
    let _ = spec_name;
    let (stages, transparent) = surface_stages(spec);
    let mut layers = Vec::new();
    for (layer_index, stage) in stages.into_iter().enumerate() {
        let mut textures = Vec::new();
        let mut upload_identities = Vec::new();
        for (frame_index, name) in stage.images.iter().enumerate() {
            if name == "$whiteimage" || name == "*white" {
                textures.push(crate::texture::upload_rgba8(1, 1, &[255; 4]));
                upload_identities.push(None);
                continue;
            }
            let Some(path) = texture::resolve(assets, name, &BTreeMap::new()) else {
                continue;
            };
            let uploaded = texture::material_image(assets, base, base_identity, layer_index, frame_index, &path,
                if stage.clamp { texture::Sampler::Clamp } else { texture::Sampler::Repeat })?;
            upload_identities.push(Some(uploaded.upload_identity));
            textures.push(uploaded.texture);
        }
        if textures.len() == stage.images.len() {
            layers.push(Layer { stage, textures, upload_identities });
        }
    }
    if layers.is_empty() {
        layers.push(Layer {
            stage: fallback_stage(),
            textures: vec![base.clone()],
            upload_identities: vec![base_identity],
        });
    }
    let surface = Rc::new(Surface {
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        label: (crate::sim_maps::probe::draw_query::is_prop(), names.first().cloned()),
        preserve_skin: layers.iter().any(|l| skin_stage_needs_normals(&l.stage)),
        layers,
        transparent,
        #[cfg(feature="vita_renderer")]
        actors:RefCell::default(),
        #[cfg(feature="vita_renderer")]
        glow_subset: None,
        #[cfg(feature="vita_renderer")]
        extra_actor_layer: spec_name.is_some_and(|n| extra_actor_layer(n)),
    });
    Ok(surface)
}
/// The shader a model surface draws with: the first of `names` with a script, matched whole or
/// without its file extension.
pub(crate) fn surface_spec<'a>(
    names: &[String], specs: &'a BTreeMap<String, texture::MaterialSpec>,
) -> Option<(&'a String, &'a texture::MaterialSpec)> {
    names.iter().find_map(|n| {
        let key = n.to_lowercase();
        specs
            .get_key_value(&key)
            .or_else(|| key.rsplit_once('.').and_then(|(s, _)| specs.get_key_value(s)))
    })
}
/// The stages a model surface keeps as layers, and whether the surface is transparent. Layers
/// whose images all resolve are drawn in this order.
pub(crate) fn surface_stages(spec: Option<&texture::MaterialSpec>) -> (Vec<Stage>, bool) {
    let stages = spec.map(|s| s.stages.clone()).unwrap_or_default();
    let transparent = spec.is_some_and(|s| s.transparent)
        || stages
            .first()
            .is_some_and(|s| s.blend != Blend::Opaque && s.alpha_test == 0 && !s.depth_write);
    // A world-style model shader (`king_ball/skin01`, `heartstaff/skin01`): an opaque `$lightmap`
    // base, then the skin as `blendfunc filter`. With the lightmap gone the skin is the first
    // layer, and drawn as authored it would multiply the frame. It covers it, as the world
    // loader's first-layer rule does; its `rgbGen identity` keeps it unlit.
    let lightmap_base = !transparent && stages.first().is_some_and(|s| {
        s.blend == Blend::Opaque && s.images.iter().any(|n| n == "$lightmap")
    });
    let mut kept: Vec<Stage> = stages.into_iter().filter(|s| {
        !s.unsupported && !s.images.is_empty() && !s.images.iter().any(|n| n == "$lightmap")
    }).collect();
    if let Some(first) = kept.first_mut().filter(|s| lightmap_base && s.blend == Blend::Filter) {
        first.blend = Blend::Opaque;
    }
    (kept, transparent)
}
/// The one lit layer of a surface whose shader keeps no stage, or that has no shader script.
pub(crate) fn fallback_stage() -> Stage {
    Stage { alpha_test: 4, ..Default::default() }
}
/// Whether shader `name` is one of `EXTRA_ACTOR_LAYER_SHADERS` (DR-24).
#[cfg(any(feature = "vita_renderer", test))]
pub(crate) fn extra_actor_layer(name: &str) -> bool {
    EXTRA_ACTOR_LAYER_SHADERS.contains(&name)
}
/// The Puppet loader gives each mesh its own material recipe. Skinning changes
/// positions, normals and lighting on this mesh while preserving its UVs and
/// topology. Replacing the mesh or material also replaces the certificate.
#[cfg(feature="vita_renderer")]
pub(crate) fn certify_actor_glow_subset(surface: &mut Rc<Surface>, source: &crate::skeletal::Surface) -> bool {
    let surface = Rc::get_mut(surface).expect("new actor material");
    surface.glow_subset = retained::zero_glow::Subset::load(surface, source);
    surface.glow_subset.is_some()
}

fn skin_stage_needs_normals(stage: &Stage) -> bool {
    stage.environment || stage.dot_alpha.is_some()
}
#[cfg(test)]
mod actor_stage_tests;
#[cfg(test)]
mod skin_preservation_tests {
    use super::*;
    #[test]
    fn normal_driven_layers_require_skin_preservation() {
        assert!(!skin_stage_needs_normals(&Stage::default()));
        assert!(skin_stage_needs_normals(&Stage { environment: true, ..Default::default() }));
        assert!(skin_stage_needs_normals(&Stage { dot_alpha: Some(Vec2::ONE), ..Default::default() }));
    }
    /// Wrap is GPU state, not texels: the shared readback cannot see it, so a
    /// tiling stage's sampler is set by its keyed upload and never after it.
    #[test]
    fn stage_samplers_are_set_at_upload_not_after() {
        let source = include_str!("render_fx.rs");
        assert!(
            !source.contains(concat!("texture_set", "_wrap")),
            "a shared upload must not be rewrapped after upload"
        );
    }
}
/// The registered layers consume rebuilt normals after the base skin is prepared.
pub(crate) fn skin_requires_preservation(mesh: &Mesh) -> bool {
    mesh.surface.as_ref().is_some_and(|s| s.preserve_skin)
}
pub(crate) fn skin_produced(mesh: &Mesh, publication: actor_vertices::Publication<'_>) {
    crate::game_thread::assert_current();
    SKIN_OPACITY.with(|a| skin_timed_produced(mesh, None, a.get(), Some(publication), false));
}
/// skin() for a mesh whose vertices and indices have not changed since its last skin()
/// call on this same Mesh. The layer cache returns its geometry without comparing it.
pub(crate) fn skin_unchanged(mesh: &Mesh) {
    crate::game_thread::assert_current();
    SKIN_OPACITY.with(|a| skin_timed_produced(mesh, None, a.get(), None, true));
}
pub fn skin(mesh: &Mesh) {
    crate::game_thread::assert_current();
    SKIN_OPACITY.with(|a| skin_timed(mesh, None, a.get()));
}
/// False inside with_skin_opacity below 1. Such a skin() goes to layer_passes and never
/// reaches the actor layer cache, so it must not start a skin_unchanged() run.
#[cfg(feature="vita_renderer")]
pub(crate) fn skin_fully_opaque() -> bool { SKIN_OPACITY.with(std::cell::Cell::get) == 1. }

/// Scope entity translucency to one actor, including its attachment meshes.
pub fn with_skin_opacity(alpha: f32, draw: impl FnOnce()) {
    struct Restore(f32);
    impl Drop for Restore {
        fn drop(&mut self) {
            SKIN_OPACITY.with(|a| a.set(self.0));
        }
    }
    let _restore = Restore(SKIN_OPACITY.with(|a| a.replace(alpha.clamp(0., 1.))));
    draw();
}

/// Spawned TAN effects animate from their birth clock and carry entity alpha.
pub(crate) fn skin_decal(mesh: &Mesh, age: f32, alpha: f32) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) { return; }
    skin_timed(mesh,Some(age),alpha.clamp(0.,1.));
}
pub(crate) fn skin_effect(mesh: &Mesh, age: f32, alpha: f32) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    skin_timed(mesh, Some(age), alpha.clamp(0., 1.));
}

fn skin_timed(mesh: &Mesh, clock: Option<f32>, alpha: f32) {
    skin_timed_produced(mesh, clock, alpha, None, false);
}
fn skin_timed_produced(mesh: &Mesh, clock: Option<f32>, alpha: f32,
    publication: Option<actor_vertices::Publication<'_>>, unchanged: bool) {
    #[cfg(not(feature="vita_renderer"))]
    let _ = unchanged;
    #[cfg(not(feature="vita_renderer"))]
    let _ = &publication;
    if crate::character::skinning::overlap::gather_only() { return; }
    let layers_profile = crate::frame_profile::characters_span("characters_layers");
    if !active() {
        drop(layers_profile);
        let _submit_profile = crate::frame_profile::characters_span("characters_submit");
        #[cfg(target_os = "vita")]
        crate::frame_profile::record_lg_submission();
        crate::sim_maps::count("imm_skin", 1);
        draw_mesh(mesh);
        return;
    }
    #[cfg(feature="vita_renderer")]
    let fast=retained_active()&&crate::render::vita_renderer::config().actor_fast_path;
    #[cfg(not(feature="vita_renderer"))]
    let fast=false;
    let surface = mesh.surface.clone();
    #[cfg(test)]
    let surface = surface.or_else(|| mesh.texture.as_ref().and_then(test_support::surface));
    #[cfg(all(test, feature="vita_renderer"))]
    let surface = surface.or_else(|| if fast { test_surface() } else { None });
    let (camera, time, appearance) = FRAME.with(|f| {
        let f = f.borrow();
        (f.camera, f.time, f.appearance)
    });
    let time = clock.unwrap_or(time);
    let Some(surface) = surface else {
        let mut copy = copy_mesh(mesh);
        for v in &mut copy.vertices {
            v.color[3] = (v.color[3] as f32 * alpha) as u8;
        }
        if let Ok(p) = pass(
            copy,
            &Stage {
                alpha_test: if alpha < 1. { 0 } else { 4 },
                blend: if alpha < 1. {
                    Blend::Alpha
                } else {
                    Blend::Opaque
                },
                ..Default::default()
            },
            true,
            true,
            appearance,
        ) {
            drop(layers_profile);
            let _submit_profile = crate::frame_profile::characters_span("characters_submit");
            submit(vec![p], alpha < 1.);
        }
        return;
    };
    #[cfg(feature="vita_renderer")]
    if fast && clock.is_none() && alpha==1. && crate::render::vita_renderer::config().actor_layer_cache {
        if let Some(passes)=actor_cache::prepare(&surface,mesh,time,appearance,publication.as_ref(),unchanged) {
            drop(layers_profile);
            let _submit_profile=crate::frame_profile::characters_span("characters_submit");
            submit(passes,surface.transparent);
            return;
        }
    }
    #[cfg(feature = "vita_renderer")]
    let limit = if retained_active() {
        {let c=crate::render::vita_renderer::config();if clock.is_some(){c.fx_max_layers}else{actor_layer_cap(c,&surface)}}
    } else {
        usize::MAX
    };
    #[cfg(not(feature = "vita_renderer"))]
    let limit = usize::MAX;
    #[cfg(feature = "vita_renderer")]
    if surface.layers.len() > limit {
        retained::count(
            "vita_fx_dropped_layers",
            (surface.layers.len() - limit) as u64,
        );
    }
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    crate::sim_maps::count("actor_layer_copy_bytes",layer_copy_bytes(mesh.vertices.len(),mesh.indices.len(),surface.layers.len().min(limit)));
    let passes = layer_passes(&mesh.vertices, &mesh.indices, &surface, camera, time, alpha, appearance, fast, clock, limit);
    drop(layers_profile);
    let _submit_profile = crate::frame_profile::characters_span("characters_submit");
    submit(
        passes,
        surface.transparent || (clock.is_none() && alpha < 1.),
    );
}

/// The serial fallback's per-layer passes for one skinned surface. Each pass owns its own
/// copy of `vertices` and `indices`, exactly as before. It never submits, never borrows
/// FRAME mutably and never touches actor publication state; deferred actor layers call it
/// after collect with the worker's raw bytes and the values captured at their draw.
#[allow(clippy::too_many_arguments)]
fn layer_passes(vertices: &[Vertex], indices: &[u16], surface: &Rc<Surface>, camera: Vec3, time: f32,
    alpha: f32, appearance: Appearance, fast: bool, clock: Option<f32>, limit: usize) -> Vec<Pass> {
    let mut passes = Vec::new();
    for layer in surface.layers.iter().take(limit) {
        let mut copy = Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: Some(surface.clone()), vertices: vertices.to_vec(), indices: indices.to_vec(), texture: None });
        let frame = if layer.stage.images.is_empty() { 0 } else { layer.stage.frame(time) };
        copy.texture = Some(layer.textures[frame].clone());
        copy.upload_identity = layer.upload_identities.get(frame).copied().flatten();
        for v in &mut copy.vertices {
            if fast && !layer.stage.environment && layer.stage.dot_alpha.is_none() {
                if !layer.stage.mods.is_empty() || layer.stage.vector_uv.is_some(){
                    v.uv=layer.stage.view_uv(v.uv,v.position,Vec3::ZERO,camera,time);
                }
                let opacity=if layer.stage.vertex_alpha{v.color[3] as f32/255.}else{1.};
                v.color[3]=(255.*alpha*opacity.clamp(0.,1.)) as u8;
            }else{
                let n=v.normal.truncate().normalize_or_zero();
                v.uv=layer.stage.view_uv(v.uv,v.position,n,camera,time);
                v.color[3]=(255.*alpha*layer.stage.opacity(n,(camera-v.position).normalize_or_zero(),v.color[3])) as u8;
            }
        }
        let fade=clock.is_none()&&alpha<1.;
        let stage=if fast {std::borrow::Cow::Borrowed(&layer.stage)}else{
            let mut s=layer.stage.clone();
            if fade {if s.blend==Blend::Opaque{s.blend=Blend::Alpha;}s.alpha_test=0;s.depth_write=false;s.depth_equal=false;}
            std::borrow::Cow::Owned(s)
        };
        if let Ok(mut p) = pass_at(copy, &stage, true, !stage.model_unlit(), appearance, time) {
            p.unlit_white = stage.model_unlit();
            #[cfg(feature="vita_renderer")]
            if fast&&fade {if stage.blend==Blend::Opaque{p.blend_index=crate::render::blend_index(Blend::Alpha);}p.cutout=0.;p.depth_equal=false;}
            // Multiplicative layers ignore source alpha. Fade their colour to
            // the blend's neutral value so a hidden ghost leaves no silhouette.
            p.filter_fade = match stage.blend {
                Blend::Filter | Blend::Factors(0, 2) | Blend::Factors(4, 0) => 1. - alpha,
                Blend::DoubleFilter | Blend::Factors(4, 2) => alpha - 1.,
                _ => 0.,
            };
            #[cfg(feature="vita_renderer")] {p.effect=clock.is_some();}
            passes.push(p);
        }
    }
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    {
        let mut capacity = 0u64;
        let mut allocs = 0u64;
        for pass in &passes {
            capacity += (pass.mesh.vertices.capacity() * std::mem::size_of::<Vertex>()
                + pass.mesh.indices.capacity() * std::mem::size_of::<u16>()) as u64;
            allocs += u64::from(pass.mesh.vertices.capacity() > 0) + u64::from(pass.mesh.indices.capacity() > 0);
        }
        crate::sim_maps::count("actor_layer_copy_capacity_bytes", capacity);
        crate::sim_maps::count("actor_layer_copy_allocs", allocs);
    }
    passes
}
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
fn layer_copy_bytes(vertices: usize, indices: usize, layers: usize) -> u64 {
    ((vertices * std::mem::size_of::<Vertex>() + indices * std::mem::size_of::<u16>()) * layers) as u64
}

/// Test-only scaffolding: unmanaged textures need no GL context, so surfaces registered
/// here are found by texture identity instead of `raw_miniquad_id`. Builds never see this.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::rc::Weak;
    thread_local! {
        pub(super) static ACTOR_MAX_LAYERS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
        static SURFACES: RefCell<Vec<(Texture2D, Weak<Surface>)>> = RefCell::default();
    }
    pub(crate) fn with_actor_max_layers<T>(limit: usize, run: impl FnOnce() -> T) -> T {
        struct Reset(Option<usize>);
        impl Drop for Reset { fn drop(&mut self) { ACTOR_MAX_LAYERS.with(|s| s.set(self.0)); } }
        let _reset = Reset(ACTOR_MAX_LAYERS.with(|s| s.replace(Some(limit))));
        run()
    }
    pub(crate) fn surface(texture: &Texture2D) -> Option<Rc<Surface>> {
        SURFACES.with(|s| s.borrow().iter().find(|(t, _)| t == texture).and_then(|(_, s)| s.upgrade()))
    }
    pub(crate) fn texture(id: u32) -> Texture2D {
        use macroquad::miniquad::{RawId, TextureId};
        Texture2D::from_miniquad_texture(TextureId::from_raw_id(RawId::OpenGl(id)))
    }
    pub(crate) fn register(base: &Texture2D, layers: Vec<(Stage, Vec<Texture2D>)>, transparent: bool) -> Rc<Surface> {
        let layers: Vec<_> = layers.into_iter().map(|(stage, textures)| Layer { stage, upload_identities: vec![None; textures.len()], textures }).collect();
        let surface = Rc::new(Surface {
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            label: (false, None),
            preserve_skin: layers.iter().any(|l| skin_stage_needs_normals(&l.stage)),
            layers, transparent,
            #[cfg(feature="vita_renderer")]
            actors: RefCell::default(),
            #[cfg(feature="vita_renderer")]
            glow_subset: None,
            #[cfg(feature="vita_renderer")]
            extra_actor_layer: false,
        });
        SURFACES.with(|s| s.borrow_mut().push((base.clone(), Rc::downgrade(&surface))));
        surface
    }
    pub(crate) fn clear() { SURFACES.with(|s| s.borrow_mut().clear()); }
    /// What `retained::begin_view` sets, without GL: direct, active, empty queues.
    pub(crate) fn begin_direct(camera: Vec3, direction: Vec3, time: f32, appearance: Appearance) {
        FRAME.with(|f| *f.borrow_mut() = Frame { active: true,
            #[cfg(feature="vita_renderer")] direct: true,
            camera, direction: direction.normalize_or_zero(), time, appearance, ..Default::default() });
    }
    pub(crate) const MAX: usize = MAX_VERTICES;
    pub(crate) fn set_frame_vertices(vertices: usize) { FRAME.with(|f| f.borrow_mut().vertices = vertices); }
    pub(crate) fn set_actor_max_layers(limit: Option<usize>) { ACTOR_MAX_LAYERS.with(|s| s.set(limit)); }
    pub(crate) fn frame_vertices() -> usize { FRAME.with(|f| f.borrow().vertices) }
    pub(crate) fn end_frame() { FRAME.with(|f| f.borrow_mut().active = false); }
    #[derive(Debug, PartialEq)]
    pub(crate) struct PassSnapshot {
        pub texture: Option<Texture2D>, pub material: bool, pub geometry: bool,
        pub lit: bool, pub clamp: bool, pub cutout: u32, pub cutout_reference: u32, pub gain: [u32; 4],
        pub fog: u32, pub model: bool, pub appearance: (u32, bool, u32), pub filter_fade: u32,
        #[cfg(feature="vita_renderer")] pub effect: bool,
        #[cfg(feature="vita_renderer")] pub blend_index: usize,
        #[cfg(feature="vita_renderer")] pub depth_equal: bool,
        pub vertices: Vec<([u32; 3], [u32; 2], [u32; 4], [u8; 4])>, pub indices: Vec<u16>,
    }
    #[derive(Debug, PartialEq)]
    pub(crate) struct FrameSnapshot {
        pub groups: Vec<(bool, Vec<PassSnapshot>)>,
        pub puffs: Vec<(usize, Vec<[u32; 3]>, Option<Texture2D>)>,
        pub vertices: usize, pub dropped: usize, pub dropped_layers: u64,
    }
    pub(crate) fn snapshot() -> FrameSnapshot {
        FRAME.with(|f| { let f = f.borrow();
            FrameSnapshot {
                groups: f.groups.iter().map(|g| (
                    { #[cfg(feature="vita_renderer")] { g.transparent } #[cfg(not(feature="vita_renderer"))] { true } },
                    g.passes.iter().map(|p| {
                        #[cfg(feature="vita_renderer")] let mesh = p.geometry();
                        #[cfg(not(feature="vita_renderer"))] let mesh = &p.mesh;
                        PassSnapshot {
                            texture: p.mesh.texture.clone(), material: p.material.is_some(),
                            geometry: { #[cfg(feature="vita_renderer")] { p.geometry.is_some() } #[cfg(not(feature="vita_renderer"))] { false } },
                            lit: p.lit, clamp: p.clamp, cutout: p.cutout.to_bits(), cutout_reference: p.cutout_reference.to_bits(),
                            gain: p.gain.to_array().map(f32::to_bits), fog: p.fog.to_bits(), model: p.model,
                            appearance: (p.appearance.dissolve.to_bits(), p.appearance.ghost, p.appearance.power.to_bits()),
                            filter_fade: p.filter_fade.to_bits(),
                            #[cfg(feature="vita_renderer")] effect: p.effect,
                            #[cfg(feature="vita_renderer")] blend_index: p.blend_index,
                            #[cfg(feature="vita_renderer")] depth_equal: p.depth_equal,
                            vertices: mesh.vertices.iter().map(|v| (v.position.to_array().map(f32::to_bits), v.uv.to_array().map(f32::to_bits),
                                v.normal.to_array().map(f32::to_bits), v.color)).collect(),
                            indices: mesh.indices.clone(),
                        }
                    }).collect())).collect(),
                puffs: {
                    #[cfg(feature="vita_renderer")]
                    { f.world_puffs.iter().map(|p| (p.before_group, p.vertices.iter().map(|v| v.position.to_array().map(f32::to_bits)).collect(), p.texture.clone())).collect() }
                    #[cfg(not(feature="vita_renderer"))] { Vec::new() }
                },
                vertices: f.vertices, dropped: f.dropped,
                dropped_layers: {
                    #[cfg(all(feature="vita_renderer",not(target_os="vita")))]
                    { retained::host_report().get("vita_fx_dropped_layers").and_then(|v| v.as_u64()).unwrap_or(0) }
                    #[cfg(not(all(feature="vita_renderer",not(target_os="vita"))))] { 0 }
                },
            }
        })
    }
}

pub async fn check(assets: &mut Assets) -> Result<()> {
    use anyhow::ensure;
    std::fs::create_dir_all("private/render-fx")?;
    let crate::render::Loaded { mut scene, mut world } = crate::render::Scene::load(assets, "skool1")?;
    let white = crate::texture::upload_rgba8(1, 1, &[255; 4]);
    let quad = |z: f32, color: Color| Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
        vertices: [
            vec3(-1., -1., z),
            vec3(1., -1., z),
            vec3(1., 1., z),
            vec3(-1., 1., z),
        ]
        .into_iter()
        .zip([vec2(0., 1.), vec2(1., 1.), vec2(1., 0.), vec2(0., 0.)])
        .map(|(position, uv)| Vertex {
            position,
            uv,
            color: color.into(),
            normal: Vec4::ZERO,
        })
        .collect(),
        indices: vec![0, 1, 2, 0, 2, 3],
        texture: Some(white.clone()),
    });
    let camera = Camera3D {
        position: vec3(0., 0., 10.),
        target: Vec3::ZERO,
        up: Vec3::Y,
        projection: Projection::Orthographics,
        fovy: 4.,
        z_near: 0.1,
        z_far: 50.,
        ..Default::default()
    };
    crate::lighting::select(vec![], camera.position, &world);
    for order in [[0, 1, 2], [2, 0, 1], [1, 2, 0]] {
        clear_background(BLACK);
        set_camera(&camera);
        begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), false);
        submit(
            vec![pass(
                quad(0., WHITE),
                &Stage::default(),
                true,
                false,
                Default::default(),
            )?],
            false,
        );
        for i in order {
            let color = [
                Color::new(0., 0., 1., 0.5),
                Color::new(1., 0., 0., 0.5),
                Color::new(0., 1., 0., 0.5),
            ][i];
            effect(&quad(i as f32 + 1., color), Blend::Alpha);
        }
        let (_, dropped) = finish();
        ensure!(dropped == 0, "Transparent queue dropped geometry");
        let frame = get_screen_data();
        let pixel = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
        ensure!(
            (pixel.r - 0.375).abs() < 0.025
                && (pixel.g - 0.625).abs() < 0.025
                && (pixel.b - 0.25).abs() < 0.025,
            "Cross-category order changed compositing: {order:?} {pixel:?}"
        );
        next_frame().await;
    }
    println!("PASS triangle-sorted water/actor/pickup/effect alpha ordering across three submission permutations");
    let mut blue = quad(0., WHITE);
    blue.texture = Some(crate::texture::upload_rgba8(1, 1, &[0, 0, 255, 255]));
    let mut red = quad(1., WHITE);
    red.texture = Some(crate::texture::upload_rgba8(1, 1, &[255, 0, 0, 255]));
    for alpha in [0_f32, 0.12, 0.75, 1.] {
        clear_background(BLACK);
        set_camera(&camera);
        begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), true);
        skin(&blue);
        with_skin_opacity(alpha, || skin(&red));
        finish();
        let frame = get_screen_data();
        let p = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
        ensure!(
            (p.r - alpha).abs() < 0.025 && (p.b - (1. - alpha)).abs() < 0.025,
            "Entity alpha was discarded or ignored: {alpha}/{p:?}"
        );
        next_frame().await;
        clear_background(BLACK);
        set_camera(&camera);
        begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), true);
        skin(&blue);
        finish();
        let frame = get_screen_data();
        let p = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
        ensure!(p.b > 0.98, "Entity opacity leaked into another draw");
        next_frame().await;
    }
    let layers = crate::materials::parse("ghost_fixture\n{\nsurfaceparm trans\n{\nmap $whiteimage\nblendfunc blend\nrgbgen const 1 0 0\n}\n{\nmap $whiteimage\nblendfunc filter\nrgbgen const .5 .5 .5\n}\n}")?;
    let ghost_texture = crate::texture::upload_rgba8(1, 1, &[255; 4]);
    let owner = register(assets, &ghost_texture, &["ghost_fixture".into()], &layers)?;
    let mut ghost = quad(1., WHITE);
    ghost.texture = Some(ghost_texture);
    for alpha in [0_f32, 0.12, 0.75, 1.] {
        clear_background(BLACK);
        set_camera(&camera);
        begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), true);
        skin(&blue);
        with_skin_opacity(alpha, || skin(&ghost));
        finish();
        let frame = get_screen_data();
        let p = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
        let filter = 1. - 0.5 * alpha;
        ensure!(
            (p.r - alpha * filter).abs() < 0.025 && (p.b - (1. - alpha) * filter).abs() < 0.025,
            "Multiplicative ghost layer ignored entity fade: {alpha}/{p:?}"
        );
        next_frame().await;
    }
    drop(owner);
    println!("PASS Phantasmagoria opacity, low-alpha visibility and independent actor state");
    clear_background(BLACK);
    set_camera(&camera);
    begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), false);
    submit(
        vec![pass(
            quad(4., Color::new(1., 0., 0., 1.)),
            &Stage::default(),
            true,
            false,
            Default::default(),
        )?],
        false,
    );
    effect(&quad(1., BLUE), Blend::Alpha);
    finish();
    let frame = get_screen_data();
    let pixel = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
    ensure!(
        pixel.r > 0.98 && pixel.b < 0.02,
        "Transparent geometry bypassed opaque depth: {pixel:?}"
    );
    next_frame().await;
    println!("PASS queued transparency respects solid depth");
    let layered = crate::materials::parse("fixture\n{\nsurfaceparm trans\n{\nmap $whiteimage\nblendfunc add\nrgbgen const .2 0 0\n}\n{\nmap $whiteimage\nblendfunc filter\nrgbgen const .5 1 1\n}\n{\nmap $whiteimage\nblendfunc add\nrgbgen const 0 0 .3\n}\n}")?;
    let owner = register(assets, &white, &["fixture".into()], &layered)?;
    clear_background(Color::new(0.2, 0.2, 0.2, 1.));
    set_camera(&camera);
    begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), false);
    skin(&quad(1., WHITE));
    finish();
    let frame = get_screen_data();
    let pixel = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
    ensure!(
        (pixel.r - 0.2).abs() < 0.025
            && (pixel.g - 0.2).abs() < 0.025
            && (pixel.b - 0.5).abs() < 0.025,
        "Skin/pickup layer order changed: {pixel:?}"
    );
    drop(owner);
    next_frame().await;
    let mut translucent = quad(1., WHITE);
    translucent.texture = Some(crate::texture::upload_rgba8(1, 1, &[255, 0, 0, 64]));
    clear_background(BLACK);
    set_camera(&camera);
    begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), false);
    effect(&translucent, Blend::Add);
    finish();
    let frame = get_screen_data();
    let pixel = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
    ensure!(
        (pixel.r - 0.25).abs() < 0.025 && pixel.g < 0.02,
        "Additive sprite lost texture alpha: {pixel:?}"
    );
    next_frame().await;
    println!("PASS registered model layers and additive sprite texture alpha");
    // Real light declarations and GPU contribution, including the models-only mask.
    let lights = vec![crate::lighting::Light {
        position: vec3(0., 0., 2.),
        color: vec3(0.4, 0., 0.),
        radius: 10.,
        only_models: false,
        flare: false, additive: false,
    }];
    crate::lighting::fixture_lights(lights);
    clear_background(BLACK);
    set_camera(&camera);
    begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), false);
    submit(
        vec![pass(
            quad(0., Color::new(0.2, 0.2, 0.2, 1.)),
            &Stage::default(),
            true,
            true,
            Default::default(),
        )?],
        false,
    );
    finish();
    let image = get_screen_data();
    let pixel = image.get_pixel(image.width as u32 / 2, image.height as u32 / 2);
    ensure!(
        pixel.r > pixel.g + 0.25 && pixel.g > 0.15,
        "Dynamic light did not reach GPU: {pixel:?}"
    );
    crate::viewer::save_capture(std::path::Path::new(
        "private/render-fx/light-regression.png",
    ))?;
    next_frame().await;
    println!("PASS dynamic-light colour/radius reaches actual world shader");
    let authored = crate::particles::declared_lights(assets, "croquetball")?;
    ensure!(
        !authored.is_empty(),
        "Missing supplied croquet light declaration"
    );
    for model in [false, true] {
        crate::lighting::fixture_lights(vec![crate::lighting::Light {
            position: vec3(0., 0., 2.),
            color: vec3(0.4, 0., 0.),
            radius: 10.,
            only_models: true,
            flare: false, additive: false,
        }]);
        clear_background(BLACK);
        set_camera(&camera);
        begin(camera.position, -Vec3::Z, 0., &Atmosphere::default(), false);
        submit(
            vec![pass(
                quad(0., Color::new(0.2, 0.2, 0.2, 1.)),
                &Stage::default(),
                model,
                true,
                Default::default(),
            )?],
            false,
        );
        finish();
        let f = get_screen_data();
        let p = f.get_pixel(f.width as u32 / 2, f.height as u32 / 2);
        ensure!(
            if model {
                p.r > p.g + 0.25
            } else {
                (p.r - p.g).abs() < 0.025
            },
            "models-only light mask: {model} {p:?}"
        );
        next_frame().await;
    }
    let floor =
        crate::collision::World::fixture(&[(vec3(-200., -200., -10.), vec3(200., 200., 0.))]);
    let shadow_camera = Camera3D {
        position: Vec3::Z * 100.,
        target: Vec3::ZERO,
        up: Vec3::Y,
        projection: Projection::Orthographics,
        fovy: 80.,
        z_near: 0.1,
        z_far: 200.,
        ..Default::default()
    };
    crate::lighting::fixture_lights(vec![]);
    for height in [2., 200.] {
        clear_background(WHITE);
        set_camera(&shadow_camera);
        begin(
            shadow_camera.position,
            -Vec3::Z,
            0.,
            &Atmosphere::default(),
            false,
        );
        crate::lighting::shadow(&floor, Vec3::Z * height, 22.);
        finish();
        let f = get_screen_data();
        let p = f.get_pixel(f.width as u32 / 2, f.height as u32 / 2);
        ensure!(
            if height < 10. { p.r < 0.8 } else { p.r > 0.98 },
            "Projected source shadow height: {height} {p:?}"
        );
        next_frame().await;
    }
    let flare = crate::particles::declared_lights(assets, "fx_emitter_lensflare")?;
    ensure!(
        flare.len() == 1 && flare[0].flare,
        "Supplied lens flare declaration missing"
    );
    for occluded in [false, true] {
        let wall =
            crate::collision::World::fixture(&[(vec3(-20., -20., 20.), vec3(20., 20., 21.))]);
        crate::lighting::select(
            flare.clone(),
            shadow_camera.position,
            if occluded { &wall } else { &floor },
        );
        clear_background(BLACK);
        set_camera(&shadow_camera);
        begin(
            shadow_camera.position,
            -Vec3::Z,
            0.,
            &Atmosphere::default(),
            false,
        );
        crate::lighting::flares(shadow_camera.position, -Vec3::Z);
        finish();
        let f = get_screen_data();
        let p = f.get_pixel(f.width as u32 / 2, f.height as u32 / 2);
        ensure!(
            if occluded { p.b < 0.02 } else { p.b > 0.1 },
            "Source flare occlusion: {occluded} {p:?}"
        );
        next_frame().await;
    }
    println!("PASS supplied light declarations, models-only mask, projected shadow height and flare wall occlusion");
    let mut timings = Vec::new();
    for name in ["skool1", "potears1", "pandemonium"] {
        crate::render::Loaded { scene, world } = crate::render::Scene::load(assets, name)?;
        let mut interactions = crate::interaction::Interactions::load(&scene.map)?;
        interactions.set_entry(assets, &scene.map, name, None)?;
        let mut steam = crate::particles::Steam::load(assets, &scene.map)?;
        steam.animate(1.);
        steam.sync(&interactions.event_world);
        let eye = scene.map.spawn().0 + vec3(0., 0., 50.);
        for _ in 0..60 {
            steam.update(1. / 60., eye, &world);
        }
        let direction = Vec3::Y;
        for mode in ["legacy", "queue", "queue_and_light"] {
            let enabled = mode == "queue_and_light";
            let mut total = 0.;
            let mut samples = Vec::new();
            let mut visible_lights = 0;
            for i in 0..8 {
                clear_background(scene.atmosphere.background());
                let view = Camera3D {
                    position: eye,
                    target: eye + direction,
                    up: Vec3::Z,
                    z_near: 2.,
                    z_far: 30000.,
                    fovy: 75f32.to_radians(),
                    ..Default::default()
                };
                set_camera(&view);
                let start = std::time::Instant::now();
                let mut lights = steam.lights();
                // A named fixture adds an actual authored projectile light ahead of
                // this fixed camera, so the on/off cost is measured even in unlit maps.
                lights.extend(crate::lighting::croquet(eye + direction * 32.));
                crate::lighting::select(if enabled { lights } else { vec![] }, eye, &world);
                visible_lights = crate::lighting::count();
                if mode != "legacy" {
                    begin_view(&view, 1., &scene.atmosphere, false);
                }
                let transforms = interactions.transforms();
                scene.draw(eye, 1., false, false, &transforms);
                scene.draw_with_particles(eye, direction, 1., false, &transforms, &steam);
                let (_, dropped) = if mode != "legacy" { finish() } else { (0, 0) };
                ensure!(dropped == 0, "Queue budget exceeded in {name}");
                unsafe {
                    {
                        #[cfg(target_os = "vita")]
                        crate::frame_profile::flush_boundary("flush_fx_check");
                        #[cfg(target_os = "vita")]
                        let _flush_profile = crate::frame_profile::span("gl_flush");
                        #[cfg(target_os = "vita")]
                        let _flush_site_profile = crate::frame_profile::span("flush_fx_check");

                        get_internal_gl().flush();
                    }
                    macroquad::miniquad::gl::glFinish();
                }
                if i > 1 {
                    let ms = start.elapsed().as_secs_f64() * 1000.;
                    total += ms;
                    samples.push(ms);
                }
                if enabled && i == 7 {
                    crate::viewer::save_capture(std::path::Path::new(&format!(
                        "private/render-fx/{name}.png"
                    )))?;
                }
                next_frame().await;
            }
            timings.push(
                serde_json::json!({"map":name,"mode":mode,"authored_projectile_fixture":enabled,"visible_lights":visible_lights,"mean_cpu_gpu_ms":total/6.,"samples_ms":samples}),
            );
        }
    }
    std::fs::write(
        "private/render-fx/performance.json",
        serde_json::to_vec_pretty(&timings)?,
    )?;
    println!("PASS three real-map particle/transparency fixtures; synchronized CPU+GPU timings: {timings:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fog_table_fades_subtractive_marks_like_additive_stages() {
        // `markShadow` draws `GL_ZERO GL_ONE_MINUS_SRC_COLOR`: fog must fade its darkening
        // to nothing, as the world path does, never mix it toward the fog colour.
        assert_eq!(fog(Blend::Factors(0, 3)), 1.);
        assert_eq!(fog(COLOR_ADD), 1.);
        for blend in [Blend::Add, Blend::AlphaAdd, Blend::ColorAdd] { assert_eq!(fog(blend), 1.); }
        assert_eq!(fog(Blend::Filter), 2.);
        assert_eq!(fog(Blend::DoubleFilter), 3.);
        assert_eq!(fog(Blend::AlphaColor), 4.);
        assert_eq!(fog(Blend::Alpha), 0.);
        // Other factor pairs keep the default mode.
        assert_eq!(fog(Blend::Factors(4, 0)), 0.);
    }
    #[test]
    fn clip_rejection_preserves_crossing_triangles() {
        assert!(outside([
            vec4(2., 0., 0., 1.),
            vec4(3., 0., 0., 1.),
            vec4(2., 1., 0., 1.)
        ]));
        assert!(!outside([
            vec4(-2., 0., 0., 1.),
            vec4(2., 0., 0., 1.),
            vec4(0., 2., 0., 1.)
        ]));
        assert!(!outside([
            vec4(0., 0., -2., 1.),
            vec4(0., 0., 0., 1.),
            vec4(1., 0., 0., 1.)
        ]));
    }

    /// Q1 F1. Each draw runs the real actor_publication::prepare and, when it
    /// refuses, the real serial consumer `skin`, as capture_single does. A direct
    /// draw gets the worker's normalized output written at its published address,
    /// then hold/complete publish it. Both arms must produce the same groups,
    /// geometry bytes, vertex budget, FRAME.dropped and capped-layer counts.
    #[cfg(feature = "vita_renderer")]
    #[test]
    fn prepare_refusals_and_serial_fallback_charge_each_draw_once_in_both_arms() {
        use crate::character::skinning::identity::ActorId;
        use sha2::{Digest, Sha256};
        use std::sync::Arc;
        let source = crate::skeletal::Surface::new("body".into(), [Vec3::ZERO, Vec3::X, Vec3::Y].into_iter().map(|offset|
            crate::skeletal::SkinVertex { uv: Vec2::ONE, weights: vec![crate::skeletal::Weight { bone: 0, amount: 1., offset }] }).collect(), vec![0, 1, 2]);
        let cpu = source.cpu();
        // Raw alpha 128: the serial cache and the worker both publish it normalized.
        let mesh = Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None, vertices: (0..3).map(|i| Vertex::new(i as f32, 2. * i as f32, 1., 0.25 * i as f32, 0.5, Color::from_rgba(10, 20, 30, 128))).collect(),
            indices: cpu.indices.clone(), texture: None });
        // Three layers over actor_max_layers=2: one capped layer per kept draw.
        let surface = Rc::new(Surface {
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            label: (false, None),
            layers: (0..3).map(|_| Layer { stage: Stage::default(), textures: Vec::new(), upload_identities: Vec::new() }).collect(),
            transparent: false, preserve_skin: false, actors: RefCell::default(),
            glow_subset: None, extra_actor_layer: false,
        });
        assert_eq!(crate::render::vita_renderer::config().actor_max_layers, 2);
        let per_draw = mesh.vertices.len() * 2;
        let actor = ActorId::default();
        let key = actor_publication::Key { actor, surface: Arc::as_ptr(&cpu) as usize, occurrence: 0 };
        #[derive(Debug, PartialEq)]
        struct Observed { direct: Vec<bool>, vertices: usize, dropped: usize, capped: u64, groups: Vec<(bool, Vec<(usize, bool, bool, u32, [u32; 4], String)>)> }
        // Frame spec: draws, budget already used, and whether this frame's publications stay referenced.
        let run = |on: bool, frames: &[(usize, usize, bool)]| -> Vec<Observed> {
            actor_publication::reset();
            TEST_SURFACE.with(|s| s.replace(Some(surface.clone())));
            let mut holders: Vec<Vec<Group>> = Vec::new();
            let mut out = Vec::new();
            actor_publication::with_publication_occurrences(on, || {
                for &(draws, used, hold) in frames {
                    retained::host_reset();
                    FRAME.with(|f| *f.borrow_mut() = Frame { active: true, direct: true, vertices: used, ..Frame::default() });
                    actor_publication::begin();
                    assert!(actor_publication::active());
                    let mut direct = Vec::new();
                    let mut outputs = Vec::new();
                    for _ in 0..draws {
                        match actor_publication::prepare(&mesh, cpu.clone(), false, 7, key) {
                            Some(published) => { direct.push(true); outputs.push(published); }
                            None => { direct.push(false); skin(&mesh); }
                        }
                    }
                    // Worker stand-in: the normalized vertices the real kernel publishes.
                    for (address, alpha) in outputs {
                        for (k, v) in mesh.vertices.iter().enumerate() {
                            unsafe { (address as *mut Vertex).add(k).write(actor_vertices::normalize(*v, alpha == actor_vertices::PublicationMode::VertexAlpha)); }
                        }
                    }
                    actor_publication::hold();
                    actor_publication::complete();
                    actor_publication::end();
                    let (vertices, dropped, groups) = FRAME.with(|f| {
                        let mut f = f.borrow_mut();
                        (f.vertices, f.dropped, std::mem::take(&mut f.groups))
                    });
                    let shape = groups.iter().map(|g| (g.transparent, g.passes.iter().map(|p| {
                        let g = p.geometry();
                        let mut h = Sha256::new();
                        for v in &g.vertices {
                            for x in v.position.to_array().into_iter().chain(v.uv.to_array()).chain(v.normal.to_array()) { h.update(x.to_bits().to_le_bytes()); }
                            h.update(v.color);
                        }
                        for i in &g.indices { h.update(i.to_le_bytes()); }
                        (p.blend_index, p.lit, p.clamp, p.cutout.to_bits(), p.gain.to_array().map(f32::to_bits), format!("{:x}", h.finalize()))
                    }).collect())).collect();
                    let capped = retained::host_report().get("vita_fx_dropped_layers").and_then(|v| v.as_u64()).unwrap_or(0);
                    out.push(Observed { direct, vertices, dropped, capped, groups: shape });
                    if hold { holders.push(groups); }
                }
            });
            drop(holders);
            TEST_SURFACE.with(|s| s.replace(None));
            FRAME.with(|f| *f.borrow_mut() = Frame::default());
            actor_publication::reset();
            out
        };
        let full = MAX_VERTICES;
        let two_fit = MAX_VERTICES - 2 * per_draw;
        let cases: [(&str, Vec<(usize, usize, bool)>, [Vec<bool>; 2]); 6] = [
            ("successful direct, third, fourth and fifth draws", vec![(5, 0, false); 3],
                [vec![true, true, false, false, false], vec![true, true, true, true, false]]),
            ("full budget refuses every draw", vec![(3, full, false)],
                [vec![false; 3], vec![false; 3]]),
            ("budget fits two: refused direct third draw", vec![(3, two_fit, false)],
                [vec![true, true, false], vec![true, true, false]]),
            ("budget fits two of five", vec![(5, two_fit, false)],
                [vec![true, true, false, false, false], vec![true, true, false, false, false]]),
            ("held slots: frame 1 and 2 stay referenced", vec![(3, 0, true), (3, 0, true), (3, 0, false)],
                [vec![false; 3], vec![false; 3]]),
            ("held slots under a full budget", vec![(3, 0, true), (3, 0, true), (3, full, false)],
                [vec![false; 3], vec![false; 3]]),
        ];
        for (name, frames, [off_last, on_last]) in cases {
            let (off, on) = (run(false, &frames), run(true, &frames));
            assert_eq!((off.len(), on.len()), (frames.len(), frames.len()), "{name}");
            assert_eq!(off.last().unwrap().direct, off_last, "{name}: off arm path");
            assert_eq!(on.last().unwrap().direct, on_last, "{name}: on arm path");
            for (n, ((a, b), &(draws, used, _))) in off.iter().zip(&on).zip(&frames).enumerate() {
                let kept = (MAX_VERTICES - used) / per_draw;
                let kept = kept.min(draws);
                assert_eq!(a.dropped, draws - kept, "{name} frame {n}: off FRAME.dropped is one per refused draw");
                assert_eq!(b.dropped, draws - kept, "{name} frame {n}: on FRAME.dropped is one per refused draw");
                // The serial cache charges a capped layer whether or not submit then
                // drops the draw; a kept direct draw takes the same charge.
                assert_eq!((a.capped, b.capped), (draws as u64, draws as u64), "{name} frame {n}: capped layers");
                assert_eq!((a.vertices, b.vertices), (used + kept * per_draw, used + kept * per_draw), "{name} frame {n}: vertex budget");
                assert_eq!(a.groups.len(), kept, "{name} frame {n}");
                assert_eq!(a.groups, b.groups, "{name} frame {n}: group order, recipes and geometry bytes");
            }
        }
        // The held case is not vacuous: frame 2 still publishes in the on arm.
        let held = run(true, &[(3, 0, true), (3, 0, true)]);
        assert_eq!(held[1].direct, vec![true; 3], "each occurrence moves to its alternate slot");
        let held = run(false, &[(3, 0, true), (3, 0, true)]);
        assert_eq!(held[1].direct, vec![false; 3], "the single off bank has both slots referenced");
    }
}

#[cfg(test)]
#[path = "render_fx_routing_controls.rs"]
mod routing_controls;

#[cfg(all(test, feature="vita_renderer"))]
mod material_identity_tests {
    use super::*;
    use super::test_support as ts;

    #[test]
    fn shared_image_keeps_distinct_blend_stages_and_normal_requirements() {
        crate::game_thread::assert_current();
        ts::clear();
        let base = ts::texture(902);
        let opaque = ts::register(&base, vec![(Stage::default(), vec![base.clone()])], false);
        let alpha = ts::register(&base, vec![(Stage { blend: Blend::Alpha, environment: true,
            ..Default::default() }, vec![base.clone()])], true);
        let mesh = |surface| Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: Some(surface), texture: Some(base.clone()),
            vertices: vec![Vertex::new(0., 0., 0., 0., 0., WHITE); 3], indices: vec![0, 1, 2] });
        let a = mesh(opaque.clone());
        let b = mesh(alpha.clone());
        assert!(!skin_requires_preservation(&a));
        assert!(skin_requires_preservation(&b));
        assert!(Rc::ptr_eq(copy_mesh(&b).surface.as_ref().unwrap(), &alpha));
        ts::begin_direct(Vec3::ZERO, Vec3::Z, 0., Appearance::default());
        // Resolve through the real skin entry point, with the deliberately ambiguous
        // legacy test registry still containing both materials for this same image.
        skin(&a);
        skin(&b);
        let submitted = ts::snapshot();
        assert_eq!(submitted.groups.len(), 2);
        assert!(!submitted.groups[0].0);
        assert!(submitted.groups[1].0);
        assert_eq!(submitted.groups[0].1[0].blend_index, crate::render::blend_index(Blend::Opaque));
        assert_eq!(submitted.groups[1].1[0].blend_index, crate::render::blend_index(Blend::Alpha));
        ts::begin_direct(Vec3::ZERO, Vec3::Z, 0., Appearance::default());
        let a_pass = layer_passes(&a.vertices, &a.indices, a.surface.as_ref().unwrap(), Vec3::Z,
            0., 1., Appearance::default(), true, None, 8);
        let b_pass = layer_passes(&b.vertices, &b.indices, b.surface.as_ref().unwrap(), Vec3::Z,
            0., 1., Appearance::default(), true, None, 8);
        assert_eq!(a_pass[0].blend_index, crate::render::blend_index(Blend::Opaque));
        assert_eq!(b_pass[0].blend_index, crate::render::blend_index(Blend::Alpha));
        assert!(Rc::ptr_eq(a_pass[0].mesh.surface.as_ref().unwrap(), &opaque));
        assert!(Rc::ptr_eq(b_pass[0].mesh.surface.as_ref().unwrap(), &alpha));
        // The fast actor recipe reads the same material identity as the serial layers.
        let direct = actor_cache::recipe(a.surface.as_ref().unwrap(), 0., Appearance::default()).unwrap();
        assert_eq!(direct.0[0].blend_index, crate::render::blend_index(Blend::Opaque));
        assert!(actor_cache::recipe(b.surface.as_ref().unwrap(), 0., Appearance::default()).is_none());
        // Geometry caches must not create Surface -> cache -> Surface ownership cycles.
        let weak = Rc::downgrade(&alpha);
        let geometry = prepared::Geometry::new(copy_mesh(&b));
        assert!(geometry.mesh.surface.is_none());
        drop((b_pass, b, alpha));
        assert!(weak.upgrade().is_none());
        ts::end_frame(); ts::clear();
    }

    /// DR-24 and R1: a three-layer actor surface keeps its third layer through `skin` (the
    /// world pickup) and through a direct `submit` (the scripted `beyond` pickup) only when its
    /// shader is in `EXTRA_ACTOR_LAYER_SHADERS`. The exception is one layer over the cap.
    #[test]
    fn extra_actor_layer_surface_submits_one_layer_over_the_cap() {
        crate::game_thread::assert_current();
        assert_eq!(crate::render::vita_renderer::config().actor_max_layers, 2);
        let textures = [ts::texture(903), ts::texture(904), ts::texture(905)];
        let stages = [Stage::default(), Stage { blend: Blend::Add, ..Default::default() },
            Stage { blend: Blend::Alpha, ..Default::default() }];
        let surface = |extra_actor_layer| Rc::new(Surface {
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            label: (false, None),
            layers: stages.iter().cloned().zip(&textures)
                .map(|(stage, t)| Layer { stage, textures: vec![t.clone()], upload_identities: vec![None] }).collect(),
            transparent: false, preserve_skin: false, actors: RefCell::default(), glow_subset: None, extra_actor_layer,
        });
        let mesh = |surface| Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: Some(surface),
            texture: Some(textures[0].clone()), vertices: vec![Vertex::new(0., 0., 0., 0., 0., WHITE); 3], indices: vec![0, 1, 2] });
        // One frame: the textures of each submitted group and the layers the cap dropped.
        let frame = |draw: &dyn Fn()| {
            ts::begin_direct(Vec3::ZERO, Vec3::Z, 0., Appearance::default());
            retained::host_reset();
            draw();
            let s = ts::snapshot();
            (s.groups.into_iter().map(|(_, passes)| passes.into_iter().map(|p| p.texture.unwrap()).collect::<Vec<_>>()).collect::<Vec<_>>(),
                s.dropped_layers)
        };
        let listed = mesh(surface(true));
        let other = mesh(surface(false));
        for (m, kept) in [(&listed, 3), (&other, 2)] {
            assert_eq!(actor_layer_cap(crate::render::vita_renderer::config(), m.surface.as_ref().unwrap()), kept);
            let expected = (vec![textures[..kept].to_vec()], (3 - kept) as u64);
            assert_eq!(frame(&|| skin(m)), expected, "skin, {kept} layers");
            assert_eq!(frame(&|| {
                let passes = layer_passes(&m.vertices, &m.indices, m.surface.as_ref().unwrap(), Vec3::Z,
                    0., 1., Appearance::default(), true, None, usize::MAX);
                assert_eq!(passes.len(), 3);
                submit(passes, false);
            }), expected, "submit, {kept} layers");
        }
        // Fresh surfaces: the actor layer cache keeps the layer count it first saw, and the
        // configured cap never changes in a build.
        ts::with_actor_max_layers(1, || {
            assert_eq!(frame(&|| skin(&mesh(surface(true)))), (vec![textures[..2].to_vec()], 1));
            assert_eq!(frame(&|| skin(&mesh(surface(false)))), (vec![textures[..1].to_vec()], 2));
        });
        ts::end_frame(); ts::clear();
    }
}

/// One actor draw's GPU skin palette, shared by its surfaces: create one per skeleton
/// draw (one pose) and pass it to every `gpu_skin_ant` call of that draw.
#[cfg(feature="vita_renderer")]
pub(crate) type GpuSkinShare = retained::gpu_skin::Share;
/// Opaque skinned surfaces whose layers are plain textures or environment reflections
/// can leave the CPU mesh unpublished: their vertices are skinned in the vertex program.
/// `gpu_skin_ants` admits the army-ant pair; a visit can admit every skinned model.
#[cfg(feature="vita_renderer")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn gpu_skin_ant(source:&crate::skeletal::Surface,mesh:&Mesh,share:&mut GpuSkinShare,pose:&[crate::skeletal::Transform],scales:&[f32],transform:crate::skeletal::Transform,scale:f32,fullbright:bool,alpha:f32,light:crate::lighting::CubeLight)->bool {
    let c=crate::render::vita_renderer::config();
    if !(c.gpu_skin_ants && source.gpu_ant || FRAME.with(|f| f.borrow().gpu_skin_actors)) {return false;}
    let verdict=gpu_skin_payload(c,source,mesh,share,pose,scales,transform,scale,fullbright,alpha,light);
    retained::gpu_skin::census::note(verdict.as_ref().err().copied().unwrap_or(retained::gpu_skin::Reason::Gpu),mesh.vertices.len());
    let Ok((surface,payload))=verdict else {return false;};
    let (time,appearance)=FRAME.with(|f|{let f=f.borrow();(f.time,f.appearance)});
    // Layers over the cap are charged as the CPU layer paths charge them.
    let cap=actor_layer_cap(c,&surface);
    if surface.layers.len()>cap {retained::count("vita_fx_dropped_layers",(surface.layers.len()-cap) as u64);}
    let mut passes=Vec::with_capacity(cap.min(surface.layers.len()));
    for layer in surface.layers.iter().take(cap) {
        let frame=if layer.stage.images.is_empty() {0} else {layer.stage.frame(time)};
        let mesh=Mesh::new(crate::mesh::MeshData {upload_identity:layer.upload_identities.get(frame).copied().flatten(),surface:Some(surface.clone()),vertices:Vec::new(),indices:Vec::new(),texture:Some(layer.textures[frame].clone())});
        let Ok(mut pass)=pass_at(mesh,&layer.stage,true,!layer.stage.model_unlit(),appearance,time) else {return false;};
        pass.unlit_white=layer.stage.model_unlit();
        pass.geometry=Some(payload.placeholder());
        pass.gpu_skin=Some(retained::gpu_skin::Skin {occurrence:payload.clone(),environment:layer.stage.environment});
        passes.push(pass);
    }
    submit(passes,false);true
}
#[cfg(feature="vita_renderer")]
#[allow(clippy::too_many_arguments)]
fn gpu_skin_payload(c:&crate::render::vita_renderer::Config,source:&crate::skeletal::Surface,mesh:&Mesh,share:&mut GpuSkinShare,pose:&[crate::skeletal::Transform],scales:&[f32],transform:crate::skeletal::Transform,scale:f32,fullbright:bool,alpha:f32,light:crate::lighting::CubeLight)
    ->Result<(Rc<Surface>,Rc<retained::gpu_skin::Occurrence>),retained::gpu_skin::Reason> {
    use retained::gpu_skin::Reason;
    if c.actor_opaque_shader || c.flat_actor_light || c.packet_min_pixels>0. || !retained_active() || !c.actor_fast_path
        || !retained::gpu_skin::available() {return Err(Reason::Program);}
    if corpse_triangles::active()==Some(true) {return Err(Reason::Corpse);}
    if alpha!=1. || !skin_fully_opaque() {return Err(Reason::Translucent);}
    if crate::character::skinning::mutable_required() {return Err(Reason::Mutable);}
    if crate::character::skinning::overlap::ready() || crate::character::skinning::overlap::gather_only() {return Err(Reason::Phase);}
    let Some(surface)=&mesh.surface else {return Err(Reason::Material);};
    // Plain layers, or an environment reflection with no other coordinate or alpha source.
    let layer_ok=|s:&Stage| actor_cache::simple(s) || s.environment && s.vector_uv.is_none() && s.dot_alpha.is_none() && s.mods.is_empty();
    if surface.transparent || surface.layers.iter().take(actor_layer_cap(c,surface)).any(|l|!layer_ok(&l.stage)) {return Err(Reason::Material);}
    let input=retained::gpu_skin::input(source.cpu())?;
    gpu_skin_topology(source, mesh, c.actor_cpu_fast)?;
    let eye=FRAME.with(|f|f.borrow().camera);
    let payload=retained::gpu_skin::occurrence(input,share,pose,scales,transform,scale,fullbright,alpha,eye,light)?;
    Ok((surface.clone(),payload))
}

#[cfg(feature = "vita_renderer")]
fn gpu_skin_topology(source: &crate::skeletal::Surface, mesh: &Mesh, fast: bool)
    -> Result<(), retained::gpu_skin::Reason> {
    if fast && mesh.has_skin_topology(source) { return Ok(()); }
    if source.vertices.len() != mesh.vertices.len() || source.indices != mesh.indices
        || source.vertices.iter().zip(&mesh.vertices)
            .any(|(a, b)| a.uv.to_array().map(f32::to_bits) != b.uv.to_array().map(f32::to_bits)) {
        return Err(retained::gpu_skin::Reason::Topology);
    }
    Ok(())
}

#[cfg(all(test, feature = "vita_renderer"))]
#[test]
fn actor_cpu_topology_proof_invalidates_before_geometry_mutation() {
    use crate::skeletal::{SkinVertex, Surface};
    use retained::gpu_skin::Reason;
    crate::render::vita_renderer::with_config(|c| c.actor_cpu_fast = true, || {
        let source = Surface::new("triangle".into(), (0..3).map(|_| SkinVertex {
            uv: Vec2::new(0.25, -0.0), weights: Vec::new() }).collect(), vec![0, 1, 2]);
        let make = || Mesh::from_skin(&source, None, None, None);
        let mut mesh = make();
        assert!(mesh.has_skin_topology(&source));
        assert_eq!(gpu_skin_topology(&source, &mesh, true), Ok(()));
        assert_eq!(gpu_skin_topology(&source, &mesh, false), Ok(()));
        mesh.vertices[0].uv.x = f32::from_bits(0.25_f32.to_bits() ^ 1);
        assert!(!mesh.has_skin_topology(&source));
        assert_eq!(gpu_skin_topology(&source, &mesh, true), Err(Reason::Topology));

        let mut mesh = make();
        mesh.indices[0] ^= 1;
        assert!(!mesh.has_skin_topology(&source));
        assert_eq!(gpu_skin_topology(&source, &mesh, true), Err(Reason::Topology));

        let mut mesh = make();
        mesh.vertices.pop();
        assert_eq!(gpu_skin_topology(&source, &mesh, true), Err(Reason::Topology));
        let mut mesh = make();
        mesh.vertices[0].position.x = 2.;
        assert!(!mesh.has_skin_topology(&source));
        assert_eq!(gpu_skin_topology(&source, &mesh, true), Ok(()));
    });
}
