//! World batches, animated material layers and inline door models.
use crate::mesh::{Mesh, draw_mesh};
#[cfg(feature = "vita_renderer")]
pub(crate) mod uniform_fields;
#[cfg(feature = "vita_renderer")]
pub(crate) mod submit_gl;
use crate::{
    assets::Assets,
    bsp::Bsp,
    collision::World,
    environment::Atmosphere,
    materials::{Blend, Stage},
    presentation_input::PresentationInput,
    texture,
};
use anyhow::{Context, Result};
use macroquad::{
    miniquad::{
        BlendFactor, BlendState, BlendValue, Comparison, Equation, PipelineParams, ShaderSource,
    },
    prelude::*,
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::{Rc, Weak},
    sync::Arc,
};

mod billboard_check;
mod sky_face_check;
#[cfg(feature = "vita_renderer")]
mod authored_sky;
#[cfg(feature = "vita_renderer")]
pub(crate) mod sky_cube;
#[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
mod sky_stats;
#[cfg(test)]
mod visibility_tests;
#[cfg(test)]
mod late_lightmap_tests;
pub use sky_face_check::check_school_floor;
mod water_check;
pub use water_check::check as check_water;
#[cfg(not(target_os = "vita"))]
mod water_view;
#[cfg(not(target_os = "vita"))]
pub use water_view::capture as capture_water_views;
#[cfg(not(target_os = "vita"))]
mod fog_view;
#[cfg(not(target_os = "vita"))]
pub use fog_view::capture as capture_fog_views;
#[cfg(not(target_os = "vita"))]
pub(crate) mod fidelity_view;
mod camera_portal;
pub(crate) use camera_portal::{MirrorAlice, MirrorCull};
#[cfg(not(target_os = "vita"))]
pub(crate) use camera_portal::check_mirror_alice;
mod texture_prep;
pub(crate) mod mipmap;
mod room_sky;
#[cfg(feature = "vita_renderer")]
pub(crate) mod vita_renderer;
pub use billboard_check::check as check_billboards;

pub(crate) const BLEND_COUNT: usize = 109;

pub(crate) const VERTEX: &str = r#"#version 100
attribute vec3 position; attribute vec2 texcoord; attribute vec4 color0; attribute vec4 normal;
uniform mat4 Model; uniform mat4 Projection;
varying highp vec2 uv; varying highp vec3 lm; varying lowp vec4 color; varying highp vec3 worldPosition;
void main(){worldPosition=(Model*vec4(position,1.0)).xyz; gl_Position=Projection*vec4(worldPosition,1.0);uv=texcoord;lm=normal.xyz;color=color0/255.0;}
"#;
pub(crate) const FRAGMENT: &str = r#"#version 100
precision mediump float;
varying highp vec2 uv; varying highp vec3 lm; varying lowp vec4 color;
uniform sampler2D Texture; uniform sampler2D LightAtlas; uniform vec2 AtlasGrid;
uniform sampler2D SkyBackdrop; uniform vec2 SkySize; uniform float SkyFade;
uniform float Fullbright; uniform float Lit; uniform float ClampUV; uniform float Cutout; uniform vec4 Gain; uniform float FogMode;
uniform float CutoutReference;
uniform float FxModel; uniform vec4 FxAppearance;
// LIGHTS
// FOG
void main(){
 if(FxAppearance.x>0.0 && (mod(floor(gl_FragCoord.x)*3.0+floor(gl_FragCoord.y)*5.0,16.0)+0.5)/16.0<FxAppearance.x)discard;
 if(FxAppearance.y>0.5 && mod(floor(gl_FragCoord.x)+floor(gl_FragCoord.y),4.0)>0.5)discard;
 vec2 coords=mix(uv,clamp(uv,vec2(0.001),vec2(0.999)),ClampUV);vec4 diffuse=texture2D(Texture,coords);
 float alpha=diffuse.a*Gain.a*color.a;
 if((Cutout>0.5&&Cutout<1.5&&alpha<=0.0)||(Cutout>1.5&&Cutout<2.5&&alpha<0.5)||(Cutout>2.5&&Cutout<3.5&&alpha>=0.5)||(Cutout>3.5&&Cutout<4.5&&alpha<0.35))discard;
 if((Cutout>4.5&&Cutout<5.5&&alpha<CutoutReference)||(Cutout>5.5&&Cutout<6.5&&alpha<=CutoutReference)||(Cutout>6.5&&Cutout<7.5&&alpha>=CutoutReference)||(Cutout>7.5&&alpha>CutoutReference))discard;
 vec3 lighting=FxModel>0.5?color.rgb:max(color.rgb,vec3(0.18));
 if(lm.z>0.5&&FxModel<0.5){float index=floor(lm.z-1.0+0.1);vec2 tile=vec2(mod(index,AtlasGrid.x),floor(index/AtlasGrid.x));vec2 sampleUV=(tile+clamp(lm.xy,vec2(0.5/128.0),vec2(127.5/128.0)))/AtlasGrid;lighting=min(vec3(1.0),texture2D(LightAtlas,sampleUV).rgb*2.0);}
 vec3 rgb=diffuse.rgb*mix(vec3(1.0),lighting,Lit*(1.0-Fullbright))*Gain.rgb;
 if(FxModel>0.5&&Lit<0.5)rgb*=color.rgb;
 rgb+=diffuse.rgb*dynamicLight(worldPosition)*Gain.rgb;
 if(FxAppearance.z>1.5)rgb=mix(rgb,rgb*vec3(0.65,1.15,0.7),0.6);else if(FxAppearance.z>0.5)rgb=mix(rgb,rgb*vec3(1.3,0.55,0.4),0.6);
 // Multiplicative actor layers fade toward their neutral blend colour.
 if(FxAppearance.w>0.0)rgb=mix(rgb,vec3(1.0),FxAppearance.w);else if(FxAppearance.w<0.0)rgb=mix(rgb,vec3(0.5),-FxAppearance.w);
 if(FogMode>3.5){
  // Source-alpha/source-colour needs white RGB and zero alpha to leave a
  // fully fogged destination unchanged.
  float visible=fogged(vec3(1.0),1.0).r;
  rgb=mix(vec3(1.0),rgb,visible);alpha*=visible;
 }else if(FogMode>=0.0)rgb=fogged(rgb,FogMode);
 // The remastered Fortress exterior fades its towers into the actual portal
 // sky, preserving the authored fog distances without black rectangular caps.
 if(SkyFade>0.5 && FogMode>=0.0 && FogMode<0.5){
  float a=FogA.w>0.0?clamp(fogLength(FogAMin,FogAMax)/FogA.w,0.0,1.0):0.0;
  float b=FogB.w>0.0?clamp(fogLength(FogBMin,FogBMax)/FogB.w,0.0,1.0):0.0;
  rgb+=texture2D(SkyBackdrop,gl_FragCoord.xy/SkySize).rgb*(1.0-(1.0-a)*(1.0-b));
 }
 gl_FragColor=vec4(rgb,alpha);
}"#;
/// The world programs' 2x-clamped lightmap sample (`legacy_2x`). Retail multiplies the texture by
/// the authored lightmap bytes, `b x L` with overbright bits 0 (`0x491df0`, DR-01); the G0.1 quiet
/// wall measured k = 1.0004 against that prediction.
pub(crate) const LEGACY_LIGHTMAP_SAMPLE: &str = "min(vec3(1.0),texture2D(LightAtlas,sampleUV).rgb*2.0)";
pub(crate) const PC_LIGHTMAP_SAMPLE: &str = "texture2D(LightAtlas,sampleUV).rgb";
/// Whether the world programs keep the legacy 2x lightmap. Only a `vita_renderer` config can ask
/// for it; every other build draws the retail 1x response.
pub(crate) fn legacy_lightmap() -> bool {
    #[cfg(feature = "vita_renderer")]
    { vita_renderer::config().world_lightmap_mode == vita_renderer::WorldLightmapMode::Legacy2x }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}
/// `source` with its lightmap sample in the selected response.
pub(crate) fn host_lightmap_fragment(source: &str, legacy: bool) -> String {
    assert_eq!(source.matches(LEGACY_LIGHTMAP_SAMPLE).count(), 1);
    if legacy { source.into() } else { source.replace(LEGACY_LIGHTMAP_SAMPLE, PC_LIGHTMAP_SAMPLE) }
}
/// PC BSP upload normalization, before atlas filtering. Legacy and PC b=0 both upload
/// authored bytes. On overflow, use the same divisor for all channels, truncating once.
fn normalize_lightmap_rgb(rgb: [u8; 3], overbright: u8) -> [u8; 3] {
    if overbright == 0 { return rgb; }
    debug_assert!(overbright <= 2);
    let shifted = rgb.map(|channel| u32::from(channel) << overbright);
    let max = shifted.into_iter().max().unwrap();
    if max <= 255 { shifted.map(|channel| channel as u8) }
    else { shifted.map(|channel| (channel * 255 / max) as u8) }
}

/// FRAGMENT for an effect pass that is unlit, unclamped and uncut, with no dissolve, ghost,
/// power tint or filter fade (`fx_lite`). For such a pass every removed line is a no-op in
/// FRAGMENT: Lit=0 makes the lighting factor exactly 1, the packed lights are zero so
/// dynamicLight adds 0, ClampUV=0 leaves uv as is, and SkyFade is always 0 in the retained
/// payload. The uniform block is FRAGMENT's; the unused fields have no location.
pub(crate) const FX_LITE_FRAGMENT: &str = r#"#version 100
precision mediump float;
varying highp vec2 uv; varying lowp vec4 color;
uniform sampler2D Texture; uniform vec4 Gain; uniform float FogMode; uniform float FxModel;
// FOG
void main(){
 vec4 diffuse=texture2D(Texture,uv);
 float alpha=diffuse.a*Gain.a*color.a;
 vec3 rgb=diffuse.rgb*Gain.rgb;
 if(FxModel>0.5)rgb*=color.rgb;
 if(FogMode>3.5){
  float visible=fogged(vec3(1.0),1.0).r;
  rgb=mix(vec3(1.0),rgb,visible);alpha*=visible;
 }else if(FogMode>=0.0)rgb=fogged(rgb,FogMode);
 gl_FragColor=vec4(rgb,alpha);
}"#;
struct Layer {
    spec: Stage,
    textures: Vec<Texture2D>,
    material: usize,
    lit: bool,
    /// The shader draws its first `detail` stage before its `$lightmap` stage (base, detail, then
    /// lightmap), so a lit base folding that detail computes `clamp(2 b D) L`, not `clamp(2 b L D)`.
    /// Set on the lit first layer only (R3, DR-03).
    detail_before_lightmap: bool,
}
struct Batch {
    #[cfg(target_os = "vita")]
    static_offset: Option<Vec3>,
    face_side: crate::materials::FaceSide,
    motion: Option<crate::sky_sequence::Motion>,
    full_indices: Vec<u16>,
    parts: Vec<Part>,
    visibility_work: VisibilityWork,
    bounds: (Vec3, Vec3),
    detail: Vec<crate::model_detail::Level>,
    animation: Option<crate::ambient_animation::Frames>,
    mesh: Mesh,
    base: Vec<Vertex>,
    normals: Vec<Vec3>,
    deforms: Vec<crate::materials::Deform>,
    sky: bool,
    portal: bool,
    cloud_height: f32,
    layers: Vec<Layer>,
    center: Vec3,
    model: Option<usize>,
    /// The BSP shader of a brush-model batch, whose `parts` stay empty; world batches name
    /// theirs per part. The retained world matches it against `extra_layer_shaders`.
    #[cfg(feature = "vita_renderer")]
    model_shader: Option<u16>,
}
pub struct Loaded {
    pub scene: Scene,
    pub world: World,
}

#[cfg(feature = "vita_renderer")]
impl Loaded {
    fn into_map_world(self) -> (Arc<Bsp>, World) {
        (self.scene.map, self.world)
    }
}

pub struct Scene {
    /// The actor skinning decision for this visit, selected from the map at load.
    #[cfg(feature = "vita_renderer")]
    pub(crate) gpu_skin_actors: bool,
    #[cfg(feature = "vita_renderer")]
    actor_glow_subset: bool,
    /// Boxed: `draw` trades this field through a take/put-back pair every frame,
    /// and the box keeps those moves one pointer wide.
    #[cfg(feature = "vita_renderer")]
    retained: Option<Box<vita_renderer::Renderer>>,
    /// The map whose per-map render scale (DR-25) this scene binds while it is current.
    #[cfg(feature = "vita_renderer")]
    scale_map: String,
    #[cfg(feature = "vita_renderer")]
    authored_sky: bool,
    #[cfg(feature = "vita_renderer")]
    sky_cube: Option<sky_cube::SkyCube>,
    world_material_keepalive: WorldMaterialKeepalive,
    camera_portals: Vec<camera_portal::Portal>,
    rope_shapes: Vec<crate::rope::Strand>,
    pub optimize: bool,
    pub stats: DrawStats,
    pub map: Arc<Bsp>,
    pub atmosphere: Atmosphere,
    batches: Vec<Batch>,
    face_mask_cache: FaceMaskCache,
    decoration_start: usize,
    materials: Vec<Rc<Material>>,
    bound_materials: Vec<Rc<Material>>,
    atlas: Texture2D,
    atlas_grid: Vec2,
    pub missing: Vec<String>,
    pub triangles: usize,
    sky_origin: Option<Vec3>,
    /// `sky_live`: every point the level may use as its sky camera, read once at load.
    #[cfg(feature = "vita_renderer")]
    sky_candidates: Vec<Vec3>,
    sky_rotation: Quat,
    sky_motion: Option<crate::sky_sequence::Motion>,
    sky_props: Vec<Batch>,
    sky_backdrop: Option<Texture2D>,
}
#[derive(Default, Clone, Copy, serde::Serialize)]
pub struct DrawStats {
    pub batches: usize,
    pub culled: usize,
    pub triangles: usize,
    pub detail_saved: usize,
}
struct Part {
    face: usize,
    indices: std::ops::Range<usize>,
    min: Vec3,
    max: Vec3,
}
#[derive(Default)]
struct VisibilityWork {
    pvs_parts: Vec<usize>,
    visible_parts: Vec<usize>,
    pvs: Option<PvsEntry>,
    parts_cover_full: bool,
}
enum PvsParts {
    All,
    Empty,
    SomeParts(Vec<usize>),
}
enum PvsResult {
    Parts(PvsParts),
    Bounds(bool),
}
struct PvsEntry {
    cluster: Option<usize>,
    result: PvsResult,
    bounds: Option<(Vec3, Vec3)>,
}
impl VisibilityWork {
    fn invalidate(&mut self) {
        if let Some(PvsEntry {
            result: PvsResult::Parts(PvsParts::SomeParts(parts)),
            ..
        }) = self.pvs.take()
        {
            self.pvs_parts = parts;
        }
        self.pvs_parts.clear();
        self.visible_parts.clear();
    }
    fn parts(&mut self, parts: &[Part], cluster: Option<usize>, faces: Option<&[bool]>) {
        if self
            .pvs
            .as_ref()
            .is_some_and(|e| e.cluster == cluster && matches!(e.result, PvsResult::Parts(_)))
        {
            return;
        }
        self.invalidate();
        for (i, p) in parts.iter().enumerate() {
            if !faces.is_some_and(|v| !v[p.face]) {
                self.pvs_parts.push(i);
            }
        }
        let result = if self.pvs_parts.len() == parts.len() {
            PvsParts::All
        } else if self.pvs_parts.is_empty() {
            PvsParts::Empty
        } else {
            PvsParts::SomeParts(std::mem::take(&mut self.pvs_parts))
        };
        self.pvs = Some(PvsEntry {
            cluster,
            result: PvsResult::Parts(result),
            bounds: None,
        });
    }
    fn bounds(
        &mut self,
        visibility: &crate::visibility::Visibility,
        cluster: Option<usize>,
        min: Vec3,
        max: Vec3,
    ) -> bool {
        if let Some(PvsEntry {
            cluster: key,
            result: PvsResult::Bounds(visible),
            bounds,
        }) = &self.pvs
        {
            if *key == cluster && *bounds == Some((min, max)) {
                return *visible;
            }
        }
        self.invalidate();
        let visible = visibility.bounds(cluster, min, max);
        self.pvs = Some(PvsEntry {
            cluster,
            result: PvsResult::Bounds(visible),
            bounds: Some((min, max)),
        });
        visible
    }
}
#[derive(Default)]
struct FaceMaskCache {
    // The outer None is uninitialised; a None cluster is a valid fail-open key.
    entry: Option<(Option<usize>, Option<Rc<[bool]>>)>,
}
impl FaceMaskCache {
    fn faces(
        &mut self,
        visibility: &crate::visibility::Visibility,
        cluster: Option<usize>,
    ) -> Option<Rc<[bool]>> {
        if let Some((key, faces)) = &self.entry {
            if *key == cluster {
                return faces.clone();
            }
        }
        let faces = visibility.faces(cluster).map(Rc::<[bool]>::from);
        self.entry = Some((cluster, faces.clone()));
        faces
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexSelection {
    Full,
    Filtered,
    Detail(usize),
}
// This guard owns the batch borrow until all submissions have finished. A return
// or unwind restores both Vecs, so the immutable source cannot be lost.
struct IndexLease<'a> {
    batch: &'a mut Batch,
    swapped: bool,
}
impl std::ops::Deref for IndexLease<'_> {
    type Target = Batch;
    fn deref(&self) -> &Batch {
        self.batch
    }
}
impl std::ops::DerefMut for IndexLease<'_> {
    fn deref_mut(&mut self) -> &mut Batch {
        self.batch
    }
}
impl Drop for IndexLease<'_> {
    fn drop(&mut self) {
        if self.swapped {
            std::mem::swap(&mut self.batch.mesh.indices, &mut self.batch.full_indices);
        }
    }
}
impl<'a> IndexLease<'a> {
    fn new(batch: &'a mut Batch, selection: IndexSelection, read_only: bool) -> Self {
        let _indices = crate::frame_profile::span("world_visibility_indices");
        let swapped = selection == IndexSelection::Full && read_only;
        if swapped {
            std::mem::swap(&mut batch.mesh.indices, &mut batch.full_indices);
        } else {
            batch.mesh.indices.clear();
            match selection {
                IndexSelection::Full => batch.mesh.indices.extend_from_slice(&batch.full_indices),
                IndexSelection::Filtered => {
                    for &i in &batch.visibility_work.visible_parts {
                        batch
                            .mesh
                            .indices
                            .extend_from_slice(&batch.full_indices[batch.parts[i].indices.clone()]);
                    }
                }
                IndexSelection::Detail(i) => batch
                    .mesh
                    .indices
                    .extend_from_slice(&batch.detail[i].indices),
            }
        }
        Self { batch, swapped }
    }
}
struct DrawContext<'a> {
    enabled: bool,
    required_pvs: bool,
    faces: Option<Rc<[bool]>>,
    cluster: Option<usize>,
    visibility: &'a crate::visibility::Visibility,
    stats: DrawStats,
}
/// Lossy visual cap; collision, navigation, sound and simulation are unchanged.
pub(crate) fn draw_distance_far(original: f32) -> f32 {
    #[cfg(feature="vita_renderer")]
    if let Some(cap) = vita_renderer::config().draw_distance_cap { return original.min(cap); }
    original
}
fn transform_bounds(
    min: Vec3,
    max: Vec3,
    transform: Option<&(usize, Vec3, Quat)>,
    offset: Vec3,
) -> (Vec3, Vec3) {
    #[cfg(feature = "vita_renderer")]
    if vita_renderer::config().fast_frustum && transform.is_none() {
        return (min.min(max) + offset, min.max(max) + offset);
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = -lo;
    for x in [min.x, max.x] {
        for y in [min.y, max.y] {
            for z in [min.z, max.z] {
                let p = vec3(x, y, z);
                let p = transform.map_or(p, |(_, o, r)| *o + *r * p) + offset;
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
    }
    (lo, hi)
}
pub(crate) fn outside_bounds(min: Vec3, max: Vec3) -> bool {
    let Some(m) = crate::render_fx::projection() else {
        return false;
    };
    outside_matrix(m, min, max)
}
pub(crate) fn outside_matrix(m: Mat4, min: Vec3, max: Vec3) -> bool {
    #[cfg(feature = "vita_renderer")]
    if vita_renderer::config().fast_frustum { return aabb_outside_matrix(m, min, max); }
    corner_outside_matrix(m, min, max)
}
fn corner_outside_matrix(m: Mat4, min: Vec3, max: Vec3) -> bool {
    let points = [
        vec3(min.x, min.y, min.z),
        vec3(min.x, min.y, max.z),
        vec3(min.x, max.y, min.z),
        vec3(min.x, max.y, max.z),
        vec3(max.x, min.y, min.z),
        vec3(max.x, min.y, max.z),
        vec3(max.x, max.y, min.z),
        vec3(max.x, max.y, max.z),
    ]
    .map(|p| m * p.extend(1.));
    (0..3).any(|a| points.iter().all(|p| p[a] < -p.w) || points.iter().all(|p| p[a] > p.w))
}
/// The longer side, in pixels of the 960x544 screen, of the screen rectangle around a box seen
/// through `m`. None when a corner is not in front of the eye, so the rectangle is unbounded.
#[cfg(feature = "vita_renderer")]
pub(crate) fn projected_pixels(m: Mat4, min: Vec3, max: Vec3) -> Option<f32> {
    let (mut lo, mut hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
    for i in 0..8 {
        let corner = vec3(if i & 1 == 0 { min.x } else { max.x }, if i & 2 == 0 { min.y } else { max.y },
            if i & 4 == 0 { min.z } else { max.z });
        let clip = m * corner.extend(1.);
        if !clip.is_finite() || clip.w <= 1e-3 { return None; }
        let ndc = clip.truncate().truncate() / clip.w;
        lo = lo.min(ndc);
        hi = hi.max(ndc);
    }
    Some(((hi - lo) * vec2(480., 272.)).max_element())
}
// Adapted from NextOs-Ports/Looking-Glass-NextOS 668de14 (felc18-blip).
fn aabb_outside_matrix(m: Mat4, min: Vec3, max: Vec3) -> bool {
    if !(m.is_finite() && min.is_finite() && max.is_finite()) { return false; }
    let center = min * 0.5 + max * 0.5;
    let extent = (max * 0.5 - min * 0.5).abs();
    let rows = m.transpose();
    for row in [rows.x_axis, rows.y_axis, rows.z_axis] {
        for sign in [-1., 1.] {
            let plane = rows.w_axis + row * sign;
            let distance = plane.truncate().dot(center) + plane.w;
            let radius = plane.truncate().abs().dot(extent);
            // Bound uncancelled corner/plane arithmetic, including oblique views.
            let magnitude = (rows.w_axis.abs() + row.abs()).truncate().dot(center.abs() + extent)
                + rows.w_axis.w.abs() + row.w.abs() + 1.;
            let slack = 32. * f32::EPSILON * magnitude;
            if distance + radius < -slack { return true; }
        }
    }
    false
}

#[cfg(test)]
mod fast_frustum_tests {
    use super::*;
    #[test]
    fn ten_thousand_boxes_never_reject_corner_reference_visibility() {
        let projection = Mat4::perspective_rh_gl(1.1, 16. / 9., 0.1, 10000.);
        let view = Mat4::look_at_rh(vec3(100., 200., 300.), Vec3::ZERO, Vec3::Z);
        let mut seed = 7_u32;
        for i in 0..10000 {
            let mut random = || { seed = seed.wrapping_mul(1664525).wrapping_add(1013904223); (seed >> 8) as f32 / 16777216. };
            let center = vec3(random(), random(), random()) * 20000. - Vec3::splat(10000.);
            let extent = vec3(random(), random(), random()) * 500. + Vec3::ONE;
            let mut m = projection * view;
            // Reflected and oblique clip matrices use the same homogeneous planes.
            if i % 3 == 1 { m = m * Mat4::from_scale(vec3(-1., 1., 1.)); }
            if i % 3 == 2 { m.z_axis += m.x_axis * 0.37; }
            let lo = center - extent; let hi = center + extent;
            assert!(!aabb_outside_matrix(m, lo, hi) || corner_outside_matrix(m, lo, hi), "box {i}");
            assert_eq!(aabb_outside_matrix(m, lo, hi), aabb_outside_matrix(m, hi, lo));
        }
    }
    #[test]
    fn near_plane_camera_crossing_behind_camera_and_ambiguous_edges() {
        let m = Mat4::perspective_rh_gl(1.1, 16. / 9., 0.1, 10000.);
        for (lo, hi, outside) in [
            (vec3(-0.01,-0.01,-0.10001),vec3(0.01,0.01,-0.09999),false),
            (vec3(-1.,-1.,-2.),vec3(1.,1.,2.),false),
            (vec3(-0.01,-0.01,1.),vec3(0.01,0.01,2.),true),
            (vec3(-0.001,-0.001,-0.05),vec3(0.001,0.001,-0.01),true),
            (vec3(-1.,-1.,-100.),vec3(1.,1.,-90.),false),
        ] {
            assert_eq!(aabb_outside_matrix(m,lo,hi),outside);
            assert!(!aabb_outside_matrix(m,lo,hi) || corner_outside_matrix(m,lo,hi));
        }
        assert!(!aabb_outside_matrix(Mat4::IDENTITY,Vec3::splat(-1.),Vec3::ONE));
        assert!(aabb_outside_matrix(Mat4::IDENTITY,Vec3::splat(2.),Vec3::splat(3.)));
        assert!(!aabb_outside_matrix(m,Vec3::splat(f32::NAN),Vec3::ONE));
        assert!(!aabb_outside_matrix(m,Vec3::splat(-f32::MAX),Vec3::splat(f32::MAX)));
    }
    #[test]
    fn identity_bounds_shortcut_matches_corner_arithmetic() {
        let lo = vec3(-17., 12., -3.); let hi = vec3(35., 47., 83.); let offset = vec3(100.,-400.,21.);
        assert_eq!(transform_bounds(lo,hi,None,offset),(lo+offset,hi+offset));
        assert_eq!(transform_bounds(hi,lo,None,offset),(lo+offset,hi+offset));
    }
}
fn selected_mesh(mesh: &Mesh, compact: bool) -> Mesh {
    if !compact {
        return crate::render_fx::copy_mesh(mesh);
    }
    let mut mapping = vec![u16::MAX; mesh.vertices.len()];
    let mut vertices = Vec::new();
    let indices = mesh
        .indices
        .iter()
        .map(|&i| {
            let next = &mut mapping[i as usize];
            if *next == u16::MAX {
                *next = vertices.len() as u16;
                vertices.push(mesh.vertices[i as usize]);
            }
            *next
        })
        .collect();
    Mesh::new(crate::mesh::MeshData { upload_identity: mesh.upload_identity, surface: mesh.surface.clone(),
        vertices,
        indices,
        texture: mesh.texture.clone(),
    })
}
/// The world image sampler. Retail sets `r_textureMode GL_LINEAR_MIPMAP_NEAREST` (`0x46e5ab`,
/// DR-07): linear in a level, the nearest level. A `nomipmaps` shader keeps one level, sampled
/// linearly.
fn world_min_filter(mipmaps: bool) -> macroquad::miniquad::MipmapFilterMode {
    if mipmaps { macroquad::miniquad::MipmapFilterMode::Nearest } else { macroquad::miniquad::MipmapFilterMode::None }
}
/// The texture cache key of a world image: a `nomipmaps` upload is a different texture.
fn world_image_key(path: &str, mipmaps: bool) -> String {
    if mipmaps { path.to_owned() } else { format!("{path}\u{1}nomipmaps") }
}
fn upload(image: texture::RgbaImage) -> Texture2D {
    upload_sampled(image, true)
}

const DEFAULT_ROPE_SKIN: &str = "models/vine/skin01.tga";

fn load_rope_skin(
    assets: &mut Assets,
    skin: &str,
    specs: &BTreeMap<String, texture::MaterialSpec>,
) -> Option<(texture::RgbaImage, bool)> {
    let (path, mipmaps) = texture::resolve_sampled(assets, skin, specs)
        .or_else(|| texture::resolve_sampled(assets, DEFAULT_ROPE_SKIN, specs))?;
    Some((texture::decode(assets, &path).ok()?, mipmaps))
}
fn upload_sampled(image: texture::RgbaImage, mipmaps: bool) -> Texture2D {
    // `world_dxt5_mipmaps`: a POT DXT5 world image gets its explicit mip chain inside the level-0
    // upload, because vitaGL refuses glGenerateMipmap on DXT5. Key off: no request, same path.
    let request = if mipmaps { mipmap::request(image.width, image.height) } else { None };
    let (t, chained) = mipmap::upload(request, || {
        crate::texture::upload_rgba8(image.width, image.height, &image.pixels)
    });
    t.set_filter(FilterMode::Linear);
    // World UVs tile. Use the sampler's wrap instead of fract() in the shader:
    // fract introduces derivative discontinuities and incorrect mip levels.
    unsafe {
        let gl = get_internal_gl();
        gl.quad_context.texture_set_wrap(
            t.raw_miniquad_id(),
            macroquad::miniquad::TextureWrap::Repeat,
            macroquad::miniquad::TextureWrap::Repeat,
        );
        if mipmaps && !chained {
            gl.quad_context.texture_generate_mipmaps(t.raw_miniquad_id());
        }
        gl.quad_context.texture_set_min_filter(
            t.raw_miniquad_id(),
            FilterMode::Linear,
            world_min_filter(mipmaps),
        );
    }
    t
}
pub(crate) fn blend_index(b: Blend) -> usize {
    match b {
        Blend::Opaque => 0,
        Blend::Alpha => 1,
        Blend::Add => 2,
        Blend::Filter => 3,
        Blend::DoubleFilter => 4,
        Blend::AlphaAdd => 5,
        Blend::ColorAdd => 6,
        Blend::Invisible => 7,
        Blend::AlphaColor => 8,
        Blend::Factors(s, d) => 9 + s as usize * 10 + d as usize,
    }
}
pub(crate) fn blend(i: usize) -> Option<BlendState> {
    if i >= 9 {
        let factor = |i| match i {
            0 => BlendFactor::Zero,
            1 => BlendFactor::One,
            2 => BlendFactor::Value(BlendValue::SourceColor),
            3 => BlendFactor::OneMinusValue(BlendValue::SourceColor),
            4 => BlendFactor::Value(BlendValue::DestinationColor),
            5 => BlendFactor::OneMinusValue(BlendValue::DestinationColor),
            6 => BlendFactor::Value(BlendValue::SourceAlpha),
            7 => BlendFactor::OneMinusValue(BlendValue::SourceAlpha),
            8 => BlendFactor::Value(BlendValue::DestinationAlpha),
            _ => BlendFactor::OneMinusValue(BlendValue::DestinationAlpha),
        };
        return Some(BlendState::new(
            Equation::Add,
            factor((i - 9) / 10),
            factor((i - 9) % 10),
        ));
    }
    let (s, d) = match i {
        0 => return None,
        1 => (
            BlendFactor::Value(BlendValue::SourceAlpha),
            BlendFactor::OneMinusValue(BlendValue::SourceAlpha),
        ),
        2 => (BlendFactor::One, BlendFactor::One),
        3 => (
            BlendFactor::Value(BlendValue::DestinationColor),
            BlendFactor::Zero,
        ),
        4 => (
            BlendFactor::Value(BlendValue::DestinationColor),
            BlendFactor::Value(BlendValue::SourceColor),
        ),
        5 => (
            BlendFactor::Value(BlendValue::SourceAlpha),
            BlendFactor::One,
        ),
        7 => (BlendFactor::Zero, BlendFactor::One),
        8 => (
            BlendFactor::Value(BlendValue::SourceAlpha),
            BlendFactor::Value(BlendValue::SourceColor),
        ),
        _ => (
            BlendFactor::Value(BlendValue::DestinationColor),
            BlendFactor::One,
        ),
    };
    Some(BlendState::new(Equation::Add, s, d))
}
pub(crate) type WorldMaterialKeepalive = Rc<RefCell<BTreeMap<usize, Rc<Material>>>>;
pub(crate) fn activate_world_materials(owner:&WorldMaterialKeepalive) {
    ACTIVE_WORLD_MATERIALS.with(|active| *active.borrow_mut()=Rc::downgrade(owner));
}
thread_local! {
    static ACTIVE_WORLD_MATERIALS: RefCell<Weak<RefCell<BTreeMap<usize,Rc<Material>>>>> = RefCell::default();
    // Macroquad has only 32 simultaneous pipeline slots. Save restoration and
    // map transitions keep two scenes alive; share immutable pipeline definitions.
    // Weak sharing avoids permanently consuming Macroquad slots. Each active
    // scene also owns its effect materials: a weak-only cache recompiles passes
    // after the retained renderer releases the old world materials.
    static WORLD_MATERIALS: RefCell<BTreeMap<usize, Weak<Material>>> = RefCell::default();
}
pub(crate) fn world_material(index: usize) -> Result<Rc<Material>> {
    let owner=ACTIVE_WORLD_MATERIALS.with(|active| active.borrow().upgrade());
    if let Some(material)=owner.as_ref().and_then(|o|o.borrow().get(&index).cloned()) { return Ok(material); }
    WORLD_MATERIALS.with(|cache| {
        if let Some(material) = cache.borrow().get(&index).and_then(Weak::upgrade) {
            if let Some(owner)=&owner { owner.borrow_mut().insert(index,material.clone()); }
            return Ok(material);
        }
        let fragment = crate::lighting::fragment(&crate::environment::fragment(
            &host_lightmap_fragment(FRAGMENT, legacy_lightmap())));
        let mut uniforms = vec![
            UniformDesc::new("AtlasGrid", UniformType::Float2),
            UniformDesc::new("Fullbright", UniformType::Float1),
            UniformDesc::new("Lit", UniformType::Float1),
            UniformDesc::new("ClampUV", UniformType::Float1),
            UniformDesc::new("Cutout", UniformType::Float1),
            UniformDesc::new("CutoutReference", UniformType::Float1),
            UniformDesc::new("Gain", UniformType::Float4),
            UniformDesc::new("FogMode", UniformType::Float1),
            UniformDesc::new("SkySize", UniformType::Float2),
            UniformDesc::new("SkyFade", UniformType::Float1),
            UniformDesc::new("FxModel", UniformType::Float1),
            UniformDesc::new("FxAppearance", UniformType::Float4),
        ];
        uniforms.extend(crate::lighting::uniforms());
        uniforms.extend(crate::environment::uniforms());
        let material = Rc::new(
            crate::frame_profile::load_material(
                ShaderSource::Glsl {
                    vertex: VERTEX,
                    fragment: &fragment,
                },
                MaterialParams {
                    pipeline_params: PipelineParams {
                        depth_test: if index >= BLEND_COUNT {
                            Comparison::Equal
                        } else {
                            Comparison::LessOrEqual
                        },
                        ..depth_pipeline(blend(index % BLEND_COUNT))
                    },
                    uniforms,
                    textures: vec!["LightAtlas".into(), "SkyBackdrop".into()],
                },
            )
            .map_err(|e| anyhow::anyhow!("World shader: {e:?}"))?,
        );
        cache.borrow_mut().insert(index, Rc::downgrade(&material));
        if let Some(owner)=&owner { owner.borrow_mut().insert(index,material.clone()); }
        Ok(material)
    })
}
#[allow(clippy::too_many_arguments)]
fn load_layers(
    assets: &mut Assets,
    name: &str,
    spec: Option<&texture::MaterialSpec>,
    specs: &BTreeMap<String, texture::MaterialSpec>,
    cache: &mut BTreeMap<String, Texture2D>,
    fallback: &Texture2D,
    white: &Texture2D,
    missing: &mut Vec<String>,
    prep: Option<&mut texture_prep::Prep>,
) -> Result<Vec<Layer>> {
    let mipmaps = !spec.is_some_and(|s| s.nomipmaps);
    let fog = stage_fog(spec);
    let mut prep = prep;
    let mut layers = Vec::new();
    for (index, (mut stage, lit)) in world_layer_plan(name, spec).into_iter().enumerate() {
        let mut textures = Vec::new();
        for image in &stage.images {
            if image == "$whiteimage" || image == "*white" {
                textures.push(white.clone());
                continue;
            }
            let path = world_layer_path(assets, image, name, specs);
            let tex = if let Some(path) = path {
                if let Some(tex) = cache.get(&world_image_key(&path, mipmaps)) {
                    tex.clone()
                } else {
                    let result = if let Some(prep) = prep.as_deref_mut() {
                        prep.upload(assets, &path, mipmaps)
                    } else {
                        texture::decode(assets, &path).map(|img| {
                            #[cfg(not(target_os = "vita"))]
                            if crate::startup::in_phase() {
                                texture_prep::host_serial_dxt(&path, &img);
                            }
                            upload_sampled(img, mipmaps)
                        })
                    };
                    match result {
                        Ok(tex) => {
                            cache.insert(world_image_key(&path, mipmaps), tex.clone());
                            tex
                        }
                        Err(e) => {
                            eprintln!("Texture {path}: {e:#}");
                            missing.push(path);
                            fallback.clone()
                        }
                    }
                }
            } else {
                missing.push(image.clone());
                fallback.clone()
            };
            textures.push(tex);
        }
        stage.fog = fog(&stage);
        layers.push(Layer {
            detail_before_lightmap: lit && detail_before_lightmap(spec),
            material: blend_index(stage.blend)
                + if stage.depth_equal && index > 0 {
                    BLEND_COUNT
                } else {
                    0
                },
            spec: stage,
            textures,
            lit,
        });
    }
    Ok(layers)
}
/// The far-plane fog of a shader's stages (G0.2 3.3). A shader whose first authored stage is
/// opaque gets the appended fog pass, which the per-blend modes approximate per layer. When the
/// first stage is blended the pass is dropped: `(ONE, ONE)`, `(SRC_ALPHA, ONE)` and
/// `(ZERO, ONE_MINUS_SRC_COLOR)` stages are scaled by `1 - f`, and a multiplicative
/// `(DST_COLOR, ZERO)` stage is not fogged. The remaining blended pairs keep their mode.
fn stage_fog(spec: Option<&texture::MaterialSpec>) -> impl Fn(&Stage) -> crate::materials::StageFog {
    use crate::materials::StageFog;
    let blended_first = spec.and_then(|s| s.stages.first()).is_some_and(|s| {
        !matches!(s.blend, Blend::Opaque | Blend::Invisible) && !s.images.iter().any(|i| i == "$lightmap")
    });
    move |stage: &Stage| match stage.blend {
        _ if !blended_first => StageFog::Blend,
        Blend::Filter => StageFog::None,
        Blend::Add | Blend::AlphaAdd | Blend::Factors(0, 3) => StageFog::Fade,
        _ => StageFog::Blend,
    }
}
/// The world layers of one shader, as `load_layers` draws them, and whether each multiplies
/// its colour by the lightmap.
pub(crate) fn world_layer_plan(name: &str, spec: Option<&texture::MaterialSpec>) -> Vec<(Stage, bool)> {
    let lightmapped = spec.is_some_and(|s| {
        s.stages
            .iter()
            .any(|p| p.images.iter().any(|i| i == "$lightmap"))
    });
    let late_lightmap = late_lightmap_layers(spec);
    world_layer_stages(name, spec).into_iter().enumerate().map(|(index, mut stage)| {
        if index == 0
            && lightmapped
            && !spec.is_some_and(|s| s.transparent)
            && stage.blend == Blend::Filter
        {
            stage.blend = Blend::Opaque;
        }
        let lit = world_layer_lit(spec, index, &stage, lightmapped, late_lightmap);
        (stage, lit)
    }).collect()
}
/// The number of world layers authored before a late `$lightmap` stage: one that is not the first
/// stage and multiplies the destination (`GL_DST_COLOR GL_ZERO`). Retail draws those layers, then
/// multiplies everything they wrote by the lightmap (`flehblobber`, `q_hearts2_1`).
fn late_lightmap_layers(spec: Option<&texture::MaterialSpec>) -> Option<usize> {
    let spec = spec?;
    let at = spec.stages.iter().position(|s| s.images.iter().any(|i| i == "$lightmap"))?;
    (at > 0 && spec.stages[at].blend == Blend::Filter).then(|| {
        spec.stages[..at].iter().filter(|s| !s.unsupported && !s.images.iter().any(|i| i == "$lightmap")).count()
    })
}
/// Whether world layer `index` multiplies its own colour by the lightmap. The first layer of a
/// lightmapped shader always does. Before a late lightmap (see `late_lightmap_layers`) every layer
/// whose blend writes its own colour does too, since the product distributes over them:
/// `(d (1 - a) + s a) L = d L (1 - a) + s L a` and `(d + s) L = d L + s L`. A `Filter` or
/// `DoubleFilter` layer scales a destination that already carries `L`, so it stays unlit; that
/// keeps the base, detail, lightmap order (`detail_before_lightmap`, DR-03) as it was.
fn world_layer_lit(
    spec: Option<&texture::MaterialSpec>, index: usize, stage: &Stage, lightmapped: bool, late_lightmap: Option<usize>,
) -> bool {
    if spec.is_some_and(|s| s.unlit) {
        return false;
    }
    if index == 0 {
        return lightmapped || !stage.identity;
    }
    late_lightmap.is_some_and(|n| index < n)
        && matches!(stage.blend, Blend::Opaque | Blend::Alpha | Blend::Add | Blend::AlphaAdd)
}
/// Whether the authored stage order puts the first `detail` stage before the `$lightmap` stage.
/// 231 of the 145,851 stock detail surfaces do (base, detail, lightmap: `rib_cage01`,
/// `ropebridge01sh`, `bed_headbrd1`, `chess/wall_picture*`); the canonical order is lightmap,
/// base, detail.
pub(crate) fn detail_before_lightmap(spec: Option<&texture::MaterialSpec>) -> bool {
    let Some(spec) = spec else { return false };
    let position = |test: &dyn Fn(&Stage) -> bool| spec.stages.iter().position(|s| !s.unsupported && test(s));
    match (position(&|s| s.detail), position(&|s| s.images.iter().any(|i| i == "$lightmap"))) {
        (Some(detail), Some(lightmap)) => detail < lightmap,
        _ => false,
    }
}
fn world_layer_stages(name: &str, spec: Option<&texture::MaterialSpec>) -> Vec<Stage> {
    let mut stages = world_stages(spec);
    if stages.is_empty() {
        stages.push(Stage { images: vec![name.to_owned()], ..Default::default() });
    }
    stages
}

fn world_layer_path(
    assets: &Assets, image: &str, name: &str, specs: &BTreeMap<String, texture::MaterialSpec>,
) -> Option<String> {
    // Stage names resolve directly, never recursively through their material.
    texture::resolve(assets, image, &BTreeMap::new()).or_else(|| {
        if image == name { texture::resolve(assets, image, specs) } else { None }
    })
}

fn portal_layers(white: &Texture2D) -> Vec<Layer> {
    vec![Layer {
        spec: Stage { blend: Blend::Invisible, ..Default::default() },
        textures: vec![white.clone()], material: 7, lit: false, detail_before_lightmap: false,
    }]
}

fn world_stages(spec: Option<&texture::MaterialSpec>) -> Vec<Stage> {
    let Some(spec) = spec else { return Vec::new() };
    let mut stages: Vec<_> = spec
        .stages
        .iter()
        .filter(|s| !s.images.iter().any(|i| i == "$lightmap") && !s.unsupported)
        .cloned()
        .collect();
    if let Some(base) = spec
        .stages
        .first()
        .filter(|s| s.images.iter().any(|i| i == "$lightmap") && s.blend == Blend::Opaque)
    {
        // Only an immediately following filter can absorb the lightmap into
        // its diffuse draw. Detail/additive stages need the original opaque
        // destination first, or whole floor triangles blend over one another.
        if spec.transparent || stages.first().is_none_or(|s| s.blend != Blend::Filter) {
            let mut base = base.clone();
            base.images = vec!["$whiteimage".into()];
            stages.insert(0, base);
        }
    }
    stages
}
impl Batch {
    /// Retained construction: the legacy draw copy and its detail levels, which nothing reads
    /// once the retained renderer takes over.
    #[cfg(feature = "vita_renderer")]
    fn release_draw_geometry(&mut self) {
        self.mesh.vertices = Vec::new();
        self.mesh.indices = Vec::new();
        self.detail = Vec::new();
    }
    /// Retained construction: the source vertices and indices, after their last reader.
    #[cfg(feature = "vita_renderer")]
    fn release_source_geometry(&mut self) {
        self.base = Vec::new();
        self.normals = Vec::new();
        self.full_indices = Vec::new();
    }
    fn prepare_visibility(&mut self) {
        self.visibility_work.invalidate();
        self.visibility_work.pvs_parts.reserve(self.parts.len());
        self.visibility_work.visible_parts.reserve(self.parts.len());
        let existing_indices = self.mesh.indices.len();
        self.mesh.indices.reserve(
            self.full_indices
                .len()
                .saturating_sub(existing_indices),
        );
        let mut end = 0;
        self.visibility_work.parts_cover_full = self.parts.iter().all(|p| {
            let contiguous = p.indices.start == end;
            end = p.indices.end;
            contiguous
        }) && end == self.full_indices.len();
    }
    fn indices_read_only(&self, queue_active: bool) -> bool {
        self.face_side == crate::materials::FaceSide::Both && (!self.transparent() || queue_active)
    }
    fn room_sky(&self) -> bool {
        self.sky && !self.portal && self.model.is_none()
            && self.layers.iter().any(|layer| layer.spec.blend != Blend::Invisible)
    }

    fn transparent(&self) -> bool {
        let s = &self.layers[0].spec;
        !self.sky && s.blend != Blend::Opaque && !(s.depth_write && s.alpha_test > 0)
    }
}
// Autosprite2 turns around the quad's long axis, preserving its two edge
// midpoints. UVs may be offset/tiled/animated and must never drive geometry.
// The positions math is shared with the retained renderer's `autosprite_live`
// stream, so the two paths cannot drift apart.
fn axial_billboard(quad: &mut [Vertex], camera: Vec3) {
    let corners = [
        quad[0].position,
        quad[1].position,
        quad[2].position,
        quad[3].position,
    ];
    for (v, position) in quad.iter_mut().zip(axial_positions(&corners, camera)) {
        v.position = position;
    }
}
/// Autosprite2 in authored corner order. A degenerate axis leaves the quad as it is.
pub(crate) fn axial_positions(corners: &[Vec3; 4], camera: Vec3) -> [Vec3; 4] {
    let first = if corners[0].distance_squared(corners[1])
        <= corners[1].distance_squared(corners[2])
    {
        0
    } else {
        1
    };
    let ids = [first, (first + 1) % 4, (first + 2) % 4, (first + 3) % 4];
    let [a, b, c, d] = ids.map(|i| corners[i]);
    let lower = (a + b) * 0.5;
    let upper = (c + d) * 0.5;
    let Some(axis) = (upper - lower).try_normalize() else {
        return *corners;
    };
    let authored_right = (b - a).normalize_or_zero();
    let mut right = axis
        .cross(camera - (lower + upper) * 0.5)
        .try_normalize()
        .unwrap_or(authored_right);
    // Both sides are visible. Choose the facing plane's orientation nearest
    // the authored edge, instead of turning the texture over behind the plane.
    // This matters for wide/near-square flames whose locked axis is horizontal
    // (including skool1's 72 x 70 fireplace), and for tilted effects on movers.
    if right.dot(authored_right) < 0. {
        right = -right;
    }
    let low_radius = a.distance(b) * 0.5;
    let high_radius = c.distance(d) * 0.5;
    let mut out = *corners;
    for (i, position) in ids.into_iter().zip([
        lower - right * low_radius,
        lower + right * low_radius,
        upper + right * high_radius,
        upper - right * high_radius,
    ]) {
        out[i] = position;
    }
    out
}
/// The free autosprite: the quad turns to face the camera, its new corners placed by UV
/// from the center the authored corners define. Also shared with `autosprite_live`; UVs
/// may be offset or tiled and never drove geometry.
pub(crate) fn facing_positions(corners: &[Vec3; 4], uvs: &[Vec2; 4], camera: Vec3) -> [Vec3; 4] {
    let center = corners.iter().map(|&p| p).sum::<Vec3>() / 4.;
    let direction = (camera - center).normalize_or_zero();
    let right = Vec3::Z.cross(direction).try_normalize().unwrap_or(Vec3::X);
    let up = direction.cross(right).normalize_or_zero();
    let radius = corners[0].distance(center) * 0.70710677;
    let mut out = [Vec3::ZERO; 4];
    for (position, uv) in out.iter_mut().zip(uvs) {
        *position = center
            + right * ((uv.x - 0.5) * 2. * radius)
            + up * ((0.5 - uv.y) * 2. * radius);
    }
    out
}

// The production callbacks use the current projection. Tests supply the same
// geometry calculations without requiring a window or game archives.
fn select_batch_indices(
    batch: &mut Batch,
    transform: Option<&(usize, Vec3, Quat)>,
    offset: Vec3,
    backdrop: bool,
    context: &mut DrawContext<'_>,
) -> Option<IndexSelection> {
    select_batch_indices_for(
        batch,
        transform,
        offset,
        backdrop,
        context,
        outside_bounds,
        crate::render_fx::projected_error,
    )
}
#[allow(clippy::too_many_arguments)]
fn select_batch_indices_for(
    batch: &mut Batch,
    transform: Option<&(usize, Vec3, Quat)>,
    offset: Vec3,
    backdrop: bool,
    context: &mut DrawContext<'_>,
    outside: impl Fn(Vec3, Vec3) -> bool,
    projected_error: impl Fn(Vec3, f32, f32) -> f32,
) -> Option<IndexSelection> {
    let bounds_profile = crate::frame_profile::span("world_visibility_bounds");
    let (min, max) = transform_bounds(batch.bounds.0, batch.bounds.1, transform, offset);
    let can_cull = (context.enabled || context.required_pvs)
        && !batch
            .deforms
            .iter()
            .any(crate::materials::Deform::moves_vertices)
        && batch.motion.is_none();
    if can_cull && context.enabled && outside(min, max) {
        return None;
    }
    drop(bounds_profile);
    let selection = if can_cull && !batch.parts.is_empty() {
        {
            let _pvs = crate::frame_profile::span("world_visibility_pvs");
            batch
                .visibility_work
                .parts(&batch.parts, context.cluster, context.faces.as_deref());
        }
        let _bounds = crate::frame_profile::span("world_visibility_bounds");
        let work = &mut batch.visibility_work;
        work.visible_parts.clear();
        let mut index_count = 0;
        let mut visit = |i: usize| {
            let p = &batch.parts[i];
            let (lo, hi) = transform_bounds(p.min, p.max, transform, offset);
            if !context.enabled || !outside(lo, hi) {
                work.visible_parts.push(i);
                index_count += p.indices.len();
            }
        };
        match &work.pvs.as_ref().unwrap().result {
            PvsResult::Parts(PvsParts::All) => (0..batch.parts.len()).for_each(&mut visit),
            PvsResult::Parts(PvsParts::SomeParts(parts)) => {
                parts.iter().copied().for_each(&mut visit)
            }
            PvsResult::Parts(PvsParts::Empty) => {}
            PvsResult::Bounds(_) => unreachable!(),
        }
        if index_count == 0 {
            return None;
        }
        if work.visible_parts.len() == batch.parts.len() && work.parts_cover_full {
            IndexSelection::Full
        } else {
            IndexSelection::Filtered
        }
    } else {
        {
            let _pvs = crate::frame_profile::span("world_visibility_pvs");
            // Preserve the original mover, animation, deformation and sky guards.
            if can_cull
                && batch.model.is_none()
                && batch.animation.is_none()
                && batch.parts.is_empty()
                && !backdrop
            {
                // Only the normal fixed pose may reuse bounds membership. A
                // transformed view computes it directly and leaves the cache intact.
                let visible = if transform.is_none() && offset == Vec3::ZERO {
                    batch
                        .visibility_work
                        .bounds(context.visibility, context.cluster, min, max)
                } else {
                    context.visibility.bounds(context.cluster, min, max)
                };
                if !visible {
                    return None;
                }
            }
        }
        if batch.full_indices.is_empty() {
            return None;
        }
        IndexSelection::Full
    };
    let _bounds = crate::frame_profile::span("world_visibility_bounds");
    if can_cull && context.enabled && !backdrop && batch.parts.is_empty() {
        let center = (min + max) * 0.5;
        let radius = (max - min).length() * 0.5;
        if let Some(i) = batch
            .detail
            .iter()
            .rposition(|l| projected_error(center, radius, l.error) <= 0.35)
        {
            context.stats.detail_saved +=
                (batch.full_indices.len() - batch.detail[i].indices.len()) / 3;
            return Some(IndexSelection::Detail(i));
        }
    }
    Some(selection)
}

/// CPU bytes of the legacy geometry arrays kept for the sky, counted as the retained renderer's
/// load record counts `old_scene_geometry_capacity_bytes`. Excludes materials and textures.
#[cfg(feature = "vita_renderer")]
fn legacy_geometry_bytes(batches: &[Batch], props: &[Batch]) -> usize {
    batches.iter().chain(props).map(|b| {
        (b.base.capacity() + b.mesh.vertices.capacity()) * std::mem::size_of::<Vertex>()
            + (b.full_indices.capacity() + b.mesh.indices.capacity()) * 2
            + b.normals.capacity() * std::mem::size_of::<Vec3>()
            + b.detail.iter().map(|d| d.indices.capacity() * 2).sum::<usize>()
            + b.animation.as_ref().map_or(0, |a| a.positions.iter().map(|f| f.capacity() * std::mem::size_of::<Vec3>()).sum::<usize>())
    }).sum()
}
/// `sky_cube`: draw `batch`'s sky shader on a closed cube around `camera` instead of its own
/// faces, so every direction gets the sky projection. The batch's geometry is put back after.
#[cfg(feature = "vita_renderer")]
fn draw_sky_dome(batch: &mut Batch, materials: &[Rc<Material>], camera: Vec3, time: f32, context: &mut DrawContext<'_>) {
    const HALF: f32 = 4096.;
    let (vertices, indices) = sky_cube::dome(camera, HALF, 16);
    let normals = vec![Vec3::Z; vertices.len()];
    let saved_mesh = std::mem::replace(&mut batch.mesh.vertices, vertices.clone());
    let saved_mesh_indices = std::mem::replace(&mut batch.mesh.indices, indices.clone());
    let saved_base = std::mem::replace(&mut batch.base, vertices);
    let saved_indices = std::mem::replace(&mut batch.full_indices, indices);
    let saved_normals = std::mem::replace(&mut batch.normals, normals);
    let saved_parts = std::mem::take(&mut batch.parts);
    let saved_detail = std::mem::take(&mut batch.detail);
    let saved_animation = batch.animation.take();
    let saved_motion = batch.motion.take();
    let saved_model = batch.model.take();
    let saved_side = std::mem::replace(&mut batch.face_side, crate::materials::FaceSide::Both);
    let saved_bounds = std::mem::replace(&mut batch.bounds, (camera - Vec3::splat(HALF), camera + Vec3::splat(HALF)));
    #[cfg(target_os = "vita")]
    let saved_offset = batch.static_offset.take();
    draw_batch(batch, materials, camera, time, None, Vec3::ZERO, false, context);
    batch.mesh.vertices = saved_mesh;
    batch.mesh.indices = saved_mesh_indices;
    batch.base = saved_base;
    batch.full_indices = saved_indices;
    batch.normals = saved_normals;
    batch.parts = saved_parts;
    batch.detail = saved_detail;
    batch.animation = saved_animation;
    batch.motion = saved_motion;
    batch.model = saved_model;
    batch.face_side = saved_side;
    batch.bounds = saved_bounds;
    #[cfg(target_os = "vita")]
    { batch.static_offset = saved_offset; }
}
#[allow(clippy::too_many_arguments)]
fn draw_batch(
    batch: &mut Batch,
    materials: &[Rc<Material>],
    camera: Vec3,
    time: f32,
    transform: Option<&(usize, Vec3, Quat)>,
    offset: Vec3,
    backdrop: bool,
    context: &mut DrawContext<'_>,
) {
    #[cfg(feature="vita_renderer")]
    if (backdrop || batch.sky) && vita_renderer::config().diag_skip_sky { return; }
    #[cfg(feature="vita_renderer")]
    if vita_renderer::config().diag_skip_alpha_world && batch.transparent() && !backdrop { return; }
    let _visibility_profile = crate::frame_profile::span("world_visibility");
    context.stats.batches += 1;
    let Some(selection) = select_batch_indices(batch, transform, offset, backdrop, context) else {
        context.stats.culled += 1;
        #[cfg(target_os = "vita")]
        crate::frame_profile::record_culled();
        return;
    };
    let full_index_count = batch.full_indices.len();
    let read_only = batch.indices_read_only(crate::render_fx::active());
    let mut index_lease = IndexLease::new(batch, selection, read_only);
    let batch = &mut *index_lease;
    drop(_visibility_profile);
    context.stats.triangles += batch.mesh.indices.len() / 3 * batch.layers.len();
    #[cfg(target_os = "vita")]
    let static_batch = batch.animation.is_none()
        && batch.deforms.is_empty()
        && batch.motion.is_none()
        && transform.is_none();
    #[cfg(target_os = "vita")]
    let retransform = !(crate::frame_profile::mode().skip_static_prep()
        && static_batch
        && batch.static_offset == Some(offset));
    #[cfg(not(target_os = "vita"))]
    let retransform = true;
    #[cfg(target_os = "vita")]
    let prep_profile = crate::frame_profile::world_span("world_prep", static_batch);
    #[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
    if sky_stats::enabled() { sky_stats::add_vertices(batch.mesh.vertices.len() * (usize::from(retransform) + batch.layers.len())); }
    if retransform {
        for (j, (v, base)) in batch.mesh.vertices.iter_mut().zip(&batch.base).enumerate() {
            // Billboards use source UV corners to build geometry. Animated layer
            // UVs from the previous frame must not move or rotate those corners.
            v.uv = base.uv;
            let mut p = batch
                .animation
                .as_ref()
                .map_or(base.position, |animation| animation.position(j, time));
            for deform in &batch.deforms {
                p = deform.position(p, batch.normals[j], base.uv, time);
            }
            if let Some(motion) = &batch.motion {
                p = motion.point(p, time);
            }
            v.position = transform.map_or(p, |(_, o, r)| *o + *r * p) + offset;
        }
    }
    #[cfg(target_os = "vita")]
    {
        batch.static_offset = if static_batch { Some(offset) } else { None };
    }
    if let Some(locked) = batch.deforms.iter().find_map(|d| {
        if let crate::materials::Deform::Sprite(lock) = d {
            Some(*lock)
        } else {
            None
        }
    }) {
        for quad in batch.mesh.vertices.chunks_exact_mut(4) {
            if locked {
                axial_billboard(quad, camera);
                continue;
            }
            let corners = [
                quad[0].position,
                quad[1].position,
                quad[2].position,
                quad[3].position,
            ];
            let uvs = [quad[0].uv, quad[1].uv, quad[2].uv, quad[3].uv];
            for (v, position) in quad.iter_mut().zip(facing_positions(&corners, &uvs, camera)) {
                v.position = position;
            }
        }
    }
    // TAN front faces use clockwise winding. Sky models are viewed from
    // inside their miniature set; showing their reverse faces exposes stretched
    // closure polygons beneath the school floor. Test the final animated pose.
    if batch.face_side != crate::materials::FaceSide::Both {
        let mut kept = 0;
        for i in (0..batch.mesh.indices.len()).step_by(3) {
            let ids = [
                batch.mesh.indices[i],
                batch.mesh.indices[i + 1],
                batch.mesh.indices[i + 2],
            ];
            let points = ids.map(|id| batch.mesh.vertices[id as usize].position);
            if batch.face_side.visible(points, camera) {
                batch.mesh.indices[kept..kept + 3].copy_from_slice(&ids);
                kept += 3;
            }
        }
        batch.mesh.indices.truncate(kept);
    }
    if batch.transparent() && !crate::render_fx::active() {
        let mut triangles = batch
            .mesh
            .indices
            .chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]])
            .collect::<Vec<_>>();
        let distance = |t: &[u16; 3]| {
            (t.iter()
                .map(|i| batch.mesh.vertices[*i as usize].position)
                .sum::<Vec3>()
                / 3.)
                .distance_squared(camera)
        };
        triangles.sort_by(|a, b| distance(b).total_cmp(&distance(a)));
        #[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
        if sky_stats::enabled() { sky_stats::add_sorted(triangles.len()); }
        batch.mesh.indices.clear();
        batch.mesh.indices.extend(triangles.into_iter().flatten());
    }
    #[cfg(target_os = "vita")]
    drop(prep_profile);
    #[cfg(target_os = "vita")]
    if batch.mesh.indices.is_empty() {
        crate::frame_profile::record_culled();
    } else {
        crate::frame_profile::record_batch(static_batch, retransform);
    }
    let mut queued = Vec::new();
    for layer in &batch.layers {
        let material = &materials[layer.material];
        #[cfg(target_os = "vita")]
        let layer_prep = crate::frame_profile::world_span("world_prep", static_batch);
        #[cfg(target_os = "vita")]
        crate::frame_profile::counts(&[
            ("world_layer_vertices", batch.mesh.vertices.len() as u64),
            ("world_prep_layers", 1),
        ]);

        for (j, (v, base)) in batch.mesh.vertices.iter_mut().zip(&batch.base).enumerate() {
            let mut n = batch.normals[j];
            for deform in &batch.deforms {
                n = deform.normal(base.position, n, time);
            }
            let n = batch.motion.as_ref().map_or(n, |m| m.normal(n, time));
            let normal = transform.map_or(n, |(_, _, r)| *r * n);
            let uv = if backdrop && batch.sky {
                room_sky::uv(base.position - (camera - offset), base.uv, batch.cloud_height)
            } else if batch.sky && !batch.portal {
                let ray = (v.position - camera).normalize_or_zero();
                // Infinite, curved cloud projection; no translation with player motion.
                ray.truncate() / (ray.z.abs() + 0.25) * 0.25 + Vec2::splat(0.5)
            } else {
                base.uv
            };
            v.uv = layer.spec.view_uv(uv, v.position, normal, camera, time);
            v.color = base.color;
            v.color[3] = (255.
                * layer.spec.opacity(
                    normal,
                    (camera - v.position).normalize_or_zero(),
                    base.color[3],
                )) as u8;
        }
        batch.mesh.texture = Some(layer.textures[layer.spec.frame(time)].clone());
        #[cfg(target_os = "vita")]
        drop(layer_prep);
        #[cfg(target_os = "vita")]
        let _submit = crate::frame_profile::world_span("world_submit", static_batch);
        if crate::render_fx::active() && batch.transparent() && !backdrop && !batch.sky {
            if let Ok(mut pass) = crate::render_fx::pass(
                selected_mesh(&batch.mesh, batch.mesh.indices.len() < full_index_count),
                &layer.spec,
                false,
                layer.lit,
                Default::default(),
            ) {
                #[cfg(target_os = "vita")]
                {
                    pass.world_static = Some(static_batch);
                }
                pass.material = Some(material.clone());
                queued.push(pass);
            }
            continue;
        }
        material.set_uniform("FxModel", 0_f32);
        material.set_uniform("FxAppearance", Vec4::ZERO);
        crate::lighting::apply(
            material,
            false,
            crate::render_fx::active() && layer.lit && !backdrop && !batch.sky,
        );
        material.set_uniform(
            "Lit",
            if layer.lit && !batch.sky && !backdrop {
                1_f32
            } else {
                0.
            },
        );
        material.set_uniform("ClampUV", if layer.spec.clamp { 1_f32 } else { 0. });
        material.set_uniform("Cutout", layer.spec.alpha_test as f32);
        material.set_uniform("CutoutReference", layer.spec.alpha_reference);
        let gain = layer
            .spec
            .rgb
            .as_ref()
            .map(|w| w.sample(time))
            .unwrap_or(1.)
            .clamp(0., 1.);
        let rgb = layer.spec.constant_rgb.unwrap_or(Vec3::ONE) * gain;
        material.set_uniform(
            "Gain",
            rgb.extend(
                layer
                    .spec
                    .alpha
                    .as_ref()
                    .map(|w| w.sample(time))
                    .or(layer.spec.constant_alpha)
                    .unwrap_or(1.)
                    .clamp(0., 1.),
            ),
        );
        material.set_uniform(
            "FogMode",
            if backdrop || batch.sky || layer.spec.fog == crate::materials::StageFog::None {
                -1_f32
            } else if layer.spec.fog == crate::materials::StageFog::Fade {
                1.
            } else {
                match layer.spec.blend {
                    Blend::Add | Blend::AlphaAdd | Blend::ColorAdd => 1.,
                    Blend::Filter => 2.,
                    Blend::DoubleFilter => 3.,
                    Blend::AlphaColor => 4.,
                    _ => 0.,
                }
            },
        );
        gl_use_material(material);
        if batch.mesh.indices.len() < full_index_count {
            let mesh = selected_mesh(&batch.mesh, true);
            #[cfg(target_os = "vita")]
            if !mesh.indices.is_empty() {
                crate::frame_profile::record_layer(
                    mesh.indices.len() / 3,
                    mesh.vertices.len(),
                    static_batch,
                );
            }
            #[cfg(target_os = "vita")]
            crate::frame_profile::record_lg_submission();
            #[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
            if sky_stats::enabled() { sky_stats::add_submission(mesh.vertices.len(), mesh.indices.len()); }
            draw_mesh(&mesh);
        } else {
            #[cfg(target_os = "vita")]
            if !batch.mesh.indices.is_empty() {
                crate::frame_profile::record_layer(
                    batch.mesh.indices.len() / 3,
                    batch.mesh.vertices.len(),
                    static_batch,
                );
            }
            #[cfg(target_os = "vita")]
            crate::frame_profile::record_lg_submission();
            #[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
            if sky_stats::enabled() { sky_stats::add_submission(batch.mesh.vertices.len(), batch.mesh.indices.len()); }
            draw_mesh(&batch.mesh);
        }
    }
    if !queued.is_empty() {
        #[cfg(target_os = "vita")]
        let _submit = crate::frame_profile::world_span("world_submit", static_batch);
        crate::render_fx::submit(queued, true);
    }
}

impl Scene {
    pub(crate) fn map_mut(&mut self) -> &mut Bsp {
        crate::lighting::clear_level_if_same(&self.map);
        Arc::get_mut(&mut self.map).expect("map is not shared while the level loads")
    }

    /// Final loading work on the GL owner, using this visit's GPU-skin selection.
    pub(crate) fn prepare_level_gpu(&mut self) {
        crate::lighting::ensure_level(&self.map);
        #[cfg(feature = "vita_renderer")]
        if vita_renderer::config().eager_level_gpu {
            crate::game_thread::assert_current();
            vita_renderer::prewarm_3d();
            if vita_renderer::config().alpha_interop && !vita_renderer::world_only() {
                if let Some(renderer) = &mut self.retained {
                    renderer.prewarm_fx(self.gpu_skin_actors);
                }
            }
        }
    }

    pub(crate) fn retained_active(&self) -> bool {
        #[cfg(feature = "vita_renderer")]
        { self.retained.is_some() }
        #[cfg(not(feature = "vita_renderer"))]
        { false }
    }

    /// An isolated original prop proves the detail threshold independently of
    /// whether the entrance camera happens to contain a distant decoration.
    pub async fn check_detail(&mut self) -> Result<()> {
        use anyhow::ensure;
        self.bind_atlas();
        let index = self
            .batches
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                !b.detail.is_empty()
                    && b.model.is_none()
                    && b.motion.is_none()
                    && b.deforms.is_empty()
                    && !b.transparent()
            })
            .min_by(|(_, a), (_, b)| {
                let ratio =
                    |b: &Batch| b.detail[0].error / (b.bounds.1 - b.bounds.0).length().max(0.001);
                ratio(a).total_cmp(&ratio(b))
            })
            .map(|(i, _)| i)
            .context("No authored model collapse data in scene")?;
        let b = &self.batches[index];
        let center = (b.bounds.0 + b.bounds.1) * 0.5;
        let radius = (b.bounds.1 - b.bounds.0).length() * 0.5;
        let far = (b.detail[0].error * screen_height() / 0.3 + radius * 2.).max(radius * 6.);
        for (label, distance) in [("near", radius * 3.), ("far", far)] {
            let camera = Camera3D {
                position: center + vec3(0., -distance, distance * 0.25),
                target: center,
                up: Vec3::Z,
                fovy: 75_f32.to_radians(),
                z_near: 0.1,
                z_far: distance * 4. + 100.,
                ..Default::default()
            };
            let mut pixels = Vec::new();
            let mut savings = 0;
            for enabled in [false, true] {
                clear_background(Color::from_hex(0x303038));
                set_camera(&camera);
                crate::render_fx::begin_view(&camera, 0., &Atmosphere::default(), true);
                for m in &self.bound_materials {
                    Atmosphere::default().apply(m, camera.position);
                    m.set_uniform("Fullbright", 1_f32);
                    m.set_uniform("SkyFade", 0_f32);
                }
                let mut context = DrawContext {
                    enabled,
                    required_pvs: false,
                    faces: None,
                    cluster: None,
                    visibility: &self.map.visibility,
                    stats: DrawStats::default(),
                };
                draw_batch(
                    &mut self.batches[index],
                    &self.materials,
                    camera.position,
                    0.,
                    None,
                    Vec3::ZERO,
                    false,
                    &mut context,
                );
                crate::render_fx::finish();
                let image = get_screen_data();
                image.export_png(&format!(
                    "private/sky-performance/detail-{label}-{enabled}.png"
                ));
                pixels.push(image.bytes);
                savings = context.stats.detail_saved;
                set_default_camera();
                next_frame().await;
            }
            let changed = pixels[0]
                .chunks_exact(4)
                .zip(pixels[1].chunks_exact(4))
                .filter(|(a, b)| a[..3] != b[..3])
                .count();
            if label == "near" {
                ensure!(savings == 0 && changed == 0, "Near prop detail changed");
            } else {
                ensure!(
                    savings > 0 && changed < 8160,
                    "Distant prop detail failed: savings {savings}, changed {changed}"
                );
            }
            println!("PASS original prop {label}: {savings} triangles saved, {changed} changed pixels, distance {distance:.2}");
        }
        Ok(())
    }
    pub fn set_sky_origin(&mut self, origin: Vec3) {
        self.sky_origin = Some(origin);
    }
    pub(crate) fn apply_presentation(&mut self, input: &PresentationInput) {
        input.apply_atmosphere(&mut self.atmosphere);
        if let Some(origin) = input.script_sky_origin {
            self.set_sky_origin(origin);
        }
        if let Some(origin) = input.controller_sky_origin {
            self.set_sky_origin(origin);
        }
        let (extra, hide) = &input.reflection;
        self.set_reflection_lists(extra, hide);
        self.set_reflection_actor(input.reflection_actor);
    }
    pub async fn fortress_check(assets: &mut Assets) -> Result<()> {
        camera_portal::check(assets).await?;
        let Loaded { mut scene, world } = Self::load(assets, "fortress1")?;
        check_layers(&scene).await?;
        let mut interactions = crate::interaction::Interactions::load(&scene.map)?;
        interactions.set_entry(assets, &scene.map, "fortress1", None)?;
        let mut views = vec![
            (
                "sky-room",
                vec3(5240., -3872., -1296.),
                vec3(5240., -3300., -1336.),
            ),
            (
                "sky-outside",
                vec3(-3264., 2136., 48.),
                vec3(-2800., 2000., 400.),
            ),
            (
                "sky-school",
                vec3(-3060., 2700., 450.),
                vec3(-4060., 3088., 850.),
            ),
            (
                "sky-return",
                vec3(-3840., 3788., 510.),
                vec3(-3872., 3598., 570.),
            ),
            ("room", vec3(80., -2660., -144.), vec3(-250., -2050., 30.)),
            (
                "room-sky",
                vec3(80., -2660., -144.),
                vec3(80., -2100., 750.),
            ),
        ];
        let (eye, yaw) = crate::interaction::spawn(&scene.map, None);
        views.push(("entry", eye, eye + vec3(yaw.cos(), yaw.sin(), 0.)));
        let f = interactions.fortress.as_mut().unwrap();
        f.state.cinema.beat = Some(crate::fortress::cinema::Beat::Arrival);
        for (label, time) in [
            ("arrival", 4.),
            ("arrival-cave", 23.),
            ("arrival-exterior", 38.),
            ("arrival-landing", 83.2),
        ] {
            f.state.cinema.time = time;
            let c = f.cinema.camera(&f.state.cinema).unwrap();
            views.push((label, c.eye, c.target));
        }
        for (name, eye, target) in views {
            let mut reference = Vec::new();
            for optimized in [false, true] {
                scene.optimize = optimized;
                for frame in 0..3 {
                    clear_background(BLACK);
                    let camera = Camera3D {
                        position: eye,
                        target,
                        up: Vec3::Z,
                        fovy: 75_f32.to_radians(),
                        z_near: 2.,
                        z_far: 30000.,
                        ..Default::default()
                    };
                    set_camera(&camera);
                    crate::lighting::select(vec![], eye, &world);
                    crate::render_fx::begin_view(&camera, 1., &scene.atmosphere, false);
                    let poses = interactions.transforms();
                    scene.draw(eye, 1., false, false, &poses);
                    depth_read_only(|| scene.draw(eye, 1., false, true, &poses));
                    crate::render_fx::finish();
                    set_default_camera();
                    if frame == 2 {
                        crate::viewer::save_capture(std::path::Path::new(&format!(
                            "private/fortress-{name}-{optimized}.png"
                        )))?;
                        let pixels = get_screen_data().bytes;
                        if matches!(name, "arrival" | "entry") {
                            let image = get_screen_data();
                            let p = image.get_pixel(20, image.height as u32 / 2);
                            anyhow::ensure!(
                                p.b > 0.03 && p.g > 0.03 && p.b > p.r,
                                "Missing Fortress sky in {name}: {p:?}"
                            );
                        }
                        if !optimized {
                            reference = pixels;
                        } else {
                            let changed = reference
                                .iter()
                                .zip(&pixels)
                                .filter(|(a, b)| a != b)
                                .count();
                            println!("Fortress {name} optimized difference: {changed} channels");
                            anyhow::ensure!(
                                reference
                                    .iter()
                                    .zip(&pixels)
                                    .all(|(&a, &b)| a.abs_diff(b) <= 1),
                                "Fortress visibility regression in {name}"
                            );
                        }
                    }
                    next_frame().await;
                }
            }
        }
        Ok(())
    }
    fn bind_atlas(&self) {
        // Extra sampler bindings are read when Macroquad flushes, unlike copied
        // per-draw uniforms. Finish an older scene before changing shared samplers.
        unsafe {
            {
                #[cfg(target_os = "vita")]
                crate::frame_profile::flush_boundary("flush_atlas");
                #[cfg(target_os = "vita")]
                let _flush_profile = crate::frame_profile::span("gl_flush");
                #[cfg(target_os = "vita")]
                let _flush_site_profile = crate::frame_profile::span("flush_atlas");

                get_internal_gl().flush();
            }
        }
        for material in &self.bound_materials {
            material.set_texture("LightAtlas", self.atlas.clone());
            material.set_uniform("AtlasGrid", self.atlas_grid);
            material.set_texture(
                "SkyBackdrop",
                self.sky_backdrop.as_ref().unwrap_or(&self.atlas).clone(),
            );
            material.set_uniform(
                "SkySize",
                self.sky_backdrop
                    .as_ref()
                    .map_or(Vec2::ONE, |t| vec2(t.width(), t.height())),
            );
            material.set_uniform(
                "SkyFade",
                if self.sky_backdrop.is_some() {
                    1_f32
                } else {
                    0_f32
                },
            );
        }
    }
    pub fn draw_with_particles(
        &mut self,
        camera: Vec3,
        direction: Vec3,
        time: f32,
        fullbright: bool,
        transforms: &[(usize, Vec3, Quat)],
        particles: &crate::particles::Steam,
    ) {
        self.draw_particle_frame(camera, direction, time, fullbright, transforms, particles.live_draw());
    }

    pub(crate) fn draw_particle_frame(
        &mut self,
        camera: Vec3,
        direction: Vec3,
        time: f32,
        fullbright: bool,
        transforms: &[(usize, Vec3, Quat)],
        particles: crate::particles::SteamDraw<'_>,
    ) {
        #[cfg(target_os = "vita")]
        if crate::frame_profile::mode().no_world() {
            return;
        }
        #[cfg(feature = "vita_renderer")]
        {
            if self.retained.is_some() {
                self.draw(camera, time, fullbright, true, transforms);
                if !vita_renderer::world_only() {
                    let _producer = crate::light_profile::fx_timer(crate::light_profile::FxMetric::Producer);
                    let _render_timer = crate::light_profile::render_timer(crate::light_profile::RenderPhase::Fx);
                    let _world_particles=crate::phase_census::span(crate::phase_census::Region::FxWorld);
                    crate::phase_census::count_under(crate::phase_census::Region::Fx,crate::phase_census::Counter::WorldSets,1);
                    crate::phase_census::path_count(crate::phase_census::Counter::WorldLive,particles.live_puffs());
                    particles.prepare_draw(camera, &self.atmosphere);
                    particles.prepare_quads(camera, Some(direction));
                    let _registration=crate::phase_census::span(crate::phase_census::Region::FxRegistration);
                    crate::phase_census::count_under(crate::phase_census::Region::Fx,crate::phase_census::Counter::Registrations,1);
                    for (i, _) in particles.depths(camera, direction) { particles.draw_one(i, camera, direction); }
                }
                return;
            }
            if vita_renderer::world_only() {
                self.draw(camera, time, fullbright, true, transforms);
                return;
            }
        }
        #[cfg(target_os = "vita")]
        let _profile = crate::frame_profile::span("world_draw");
        self.bind_atlas();
        let cluster = self.map.visibility.cluster(camera, &self.map.planes);
        let mut context = DrawContext {
            enabled: self.optimize,
            required_pvs: self.sky_backdrop.is_some(),
            faces: self.face_mask_cache.faces(&self.map.visibility, cluster),
            cluster,
            visibility: &self.map.visibility,
            stats: DrawStats::default(),
        };
        for m in &self.bound_materials {
            self.atmosphere.apply(m, camera);
            m.set_uniform("Fullbright", if fullbright { 1_f32 } else { 0. });
        }
        particles.prepare_draw(camera, &self.atmosphere);
        let mut order = Vec::new();
        for (i, b) in self
            .batches
            .iter()
            .enumerate()
            .filter(|(_, b)| b.transparent())
        {
            let transform = b.model.and_then(|i| transforms.iter().find(|t| t.0 == i));
            if b.model.is_some() && transform.is_none() {
                continue;
            }
            let center = transform.map_or(b.center, |(_, p, r)| *p + *r * b.center);
            order.push(((center - camera).dot(direction), false, i));
        }
        order.extend(
            particles
                .depths(camera, direction)
                .map(|(i, d)| (d, true, i)),
        );
        if !crate::render_fx::active() {
            order.sort_by(|a, b| b.0.total_cmp(&a.0));
        }
        for (_, particle, i) in order {
            if particle {
                particles.draw_one(i, camera, direction);
            } else {
                let b = &mut self.batches[i];
                let transform = b.model.and_then(|i| transforms.iter().find(|t| t.0 == i));
                draw_batch(
                    b,
                    &self.materials,
                    camera,
                    time,
                    transform,
                    Vec3::ZERO,
                    false,
                    &mut context,
                );
            }
        }
        gl_use_default_material();
        self.stats.batches += context.stats.batches;
        self.stats.culled += context.stats.culled;
        self.stats.triangles += context.stats.triangles;
        self.stats.detail_saved += context.stats.detail_saved;
    }
    pub fn load(assets: &mut Assets, name: &str) -> Result<Loaded> {
        Self::load_for(assets, name, Default::default())
    }
    pub fn load_for(
        assets: &mut Assets,
        name: &str,
        difficulty: crate::powerups::Difficulty,
    ) -> Result<Loaded> {
        Self::load_retry(assets, name, difficulty, None)
    }

    pub(crate) fn load_retry(
        assets: &mut Assets,
        name: &str,
        difficulty: crate::powerups::Difficulty,
        collision: Option<crate::collision::RetryCollision>,
    ) -> Result<Loaded> {
        let mut timing = crate::startup::Phase::new("map_load");
        let _r13_memory = crate::allocation_census::Scope::new(0);
        let (map, world) = Self::load_retry_map(assets, name, difficulty, collision, &mut timing)?;
        Self::from_parts_selected(assets, name, map, world, true)
    }
    /// The BSP and collision stage, before scene construction needs the graphics context.
    pub(crate) fn load_retry_map(
        assets: &mut Assets,
        name: &str,
        difficulty: crate::powerups::Difficulty,
        collision: Option<crate::collision::RetryCollision>,
        timing: &mut crate::startup::Phase,
    ) -> Result<(Arc<Bsp>, World)> {
        eprintln!("[lg/startup] map_load map={name}");
        let bytes = assets.read(&format!("maps/{name}.bsp"))?;
        timing.mark("bsp_read");
        let mut map = Bsp::parse(&bytes)
            .with_context(|| format!("Loading {name}"))?;
        drop(bytes);
        timing.mark("bsp_parse");
        map.difficulty = difficulty;
        let map = Arc::new(map);
        let world = World::from_bsp_retry(&map, collision)?;
        timing.mark("collision_world");
        Ok((map, world))
    }
    /// The window half of loading a scene, for a map and collision that `campaign::load_visit`
    /// already built (with the difficulty applied) so that the viewer and a headless route share
    /// one copy of them.
    pub fn from_parts(assets: &mut Assets, name: &str, map: Bsp, world: World) -> Result<Loaded> {
        Self::from_parts_selected(assets, name, Arc::new(map), world, true)
    }
    fn from_parts_selected(assets: &mut Assets, name: &str, map: Arc<Bsp>, world: World, allow_retained: bool) -> Result<Loaded> {
        #[cfg(target_os = "vita")]
        let _mipmap_report = mipmap::enabled().then(mipmap::LoadReport::begin);
        let _r13_memory = crate::allocation_census::Scope::new(1);
        #[cfg(not(feature = "vita_renderer"))]
        let _ = allow_retained;
        #[cfg(feature="vita_renderer")]
        crate::character::skinning::overlap::reset_publications();
        let mut timing = crate::startup::Phase::new("scene_build");
        crate::lighting::load_art(assets)?;
        crate::world_marks::load_art(assets)?;
        crate::bursts::load_art(assets)?;
        // The retail actor samplers read the map's light grid, sphere lights and
        // leaf lists for this visit (DR-08).
        crate::lighting::install_level(&map);
        let specs = texture::read_materials(assets)?;
        let atmosphere = Atmosphere::load(assets, name, &map, &specs)?;
        timing.mark("lighting_material_specs_atmosphere");
        #[cfg(feature = "vita_renderer")]
        let (retained_world, selection_rule) = if allow_retained {
            vita_renderer::config().selection(name)
        } else { (false, "construction-fallback") };
        #[cfg(not(feature = "vita_renderer"))]
        let (retained_world, overbright) = (false, 0);
        #[cfg(feature = "vita_renderer")]
        let overbright = if retained_world { vita_renderer::config().atlas_overbright() } else { 0 };
        let page = texture::LIGHTMAP_PAGE;
        let count = map.lightmaps.len() / (page * page * 3);
        let (width, height) = texture::lightmap_atlas_size(count);
        let (cols, rows) = (width / page, height / page);
        anyhow::ensure!(height <= texture::VITA_GPU_MAX_DIM, "Lightmap atlas too large");
        let mut atlas = vec![255u8; cols * 128 * rows * 128 * 4];
        for i in 0..count {
            for y in 0..128 {
                for x in 0..128 {
                    let src = i * 49152 + (y * 128 + x) * 3;
                    let dst = ((i / cols * 128 + y) * cols * 128 + i % cols * 128 + x) * 4;
                    let rgb = map.lightmaps[src..src + 3].try_into().unwrap();
                    atlas[dst..dst + 3].copy_from_slice(&normalize_lightmap_rgb(rgb, overbright));
                }
            }
        }
        let atlas = crate::texture::upload_lightmap_atlas((cols * 128) as u16, (rows * 128) as u16, &atlas);
        atlas.set_filter(FilterMode::Linear);
        let fallback = crate::texture::upload_rgba8(
            2,
            2,
            &[
                120, 80, 135, 255, 65, 48, 80, 255, 65, 48, 80, 255, 120, 80, 135, 255,
            ],
        );
        let white = crate::texture::upload_rgba8(1, 1, &[255; 4]);
        timing.mark("lightmap_textures");
        let mut models = vec![0usize];
        for e in &map.entities {
            if e.get("classname")
                .is_some_and(|c| c == "func_rotatingdoor" || c == "func_door" || c == "func_rope")
                || (name == "skool1"
                    && (crate::interaction::school_platform(e).is_some()
                        || crate::school::supported_inline(e)
                        || crate::school::theatre_picture(e)))
                || (name == "skool2" && (crate::gym::supported(e) || crate::school2::supported(e)))
                || (name == "gvillage" && crate::village::supported(e))
                || (name == "fortress1" && crate::fortress::supported(e))
                || (name == "fortress2" && crate::beyond::supported(e))
                || (name == "potears1" && crate::pool::supported(e))
                || (name == "pandemonium" && crate::pandemonium::supported(e))
                || (name == "potears3" && crate::duchess::supported(e))
                || crate::levels::owns_submodel(name, e)
            {
                if let Some(i) = e
                    .get("model")
                    .and_then(|s| s.strip_prefix('*'))
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|&i| i < map.models.len())
                {
                    models.push(i);
                }
            }
        }
        models.sort();
        models.dedup();
        let mut cache = BTreeMap::<String, Texture2D>::new();
        let mut missing = Vec::new();
        let mut batches = Vec::<Batch>::new();
        #[cfg(feature = "vita_renderer")]
        println!("[lg/vita-renderer] selected map={name} renderer={} reason={}",
            if retained_world { "vita" } else { "legacy" },
            selection_rule);
        // DR-18: the retained world loads its apertures only with `vita_camera_portals`;
        // otherwise their surfaces stay ordinary world surfaces.
        #[cfg(feature = "vita_renderer")]
        let retained_portals = retained_world && vita_renderer::config().vita_camera_portals;
        #[cfg(not(feature = "vita_renderer"))]
        let retained_portals = false;
        let camera_portals = if retained_world && !retained_portals { Vec::new() }
            else { camera_portal::load(assets, name, &map, &world, &specs, retained_portals)? };
        let mut groups = BTreeMap::<(usize, usize), usize>::new();
        let sky_origin = crate::sky::origin(assets, name, &map)?;
        #[cfg(feature = "vita_renderer")]
        let sky_candidates = if retained_world && vita_renderer::config().sky_live {
            crate::sky::candidates(assets, name, &map)?
        } else { Vec::new() };
        let mut sky_motions = crate::sky_sequence::motions(assets, &map, name)?;
        timing.mark("inline_models_portals_sky");
        let mut prep = texture_prep::Prep::begin();
        let mut pending_layers = Vec::new();
        let mut planned_shaders = std::collections::BTreeSet::new();
        for model in models {
            if world.traversal.ropes.iter().any(|r| r.model == model) {
                continue;
            }
            for si in map.models[model].surfaces.clone() {
                if camera_portals.iter().any(|p| p.surface == si) {
                    continue;
                }
                let surface = &map.surfaces[si];
                let shader = &map.shaders[surface.shader];
                let spec = specs.get(&shader.name.to_ascii_lowercase());
                if ![1, 2, 3].contains(&surface.kind)
                    || shader.flags & 0x80 != 0
                    || spec.is_some_and(|s| s.hidden)
                {
                    continue;
                }
                let (vertices, indices) = map.triangulate(surface);
                if indices.is_empty() {
                    continue;
                }
                let min = vertices
                    .iter()
                    .fold(Vec3::splat(f32::INFINITY), |p, v| p.min(v.position));
                let max = vertices
                    .iter()
                    .fold(Vec3::splat(f32::NEG_INFINITY), |p, v| p.max(v.position));
                let exterior = crate::sky::fortress_exterior(name, model, &shader.name, min, max);
                let portal = exterior || spec.is_some_and(|s| s.portal_sky);
                let sky = exterior || shader.flags & 4 != 0 || spec.is_some_and(|s| s.sky);
                let separate = sky
                    || spec.is_some_and(|s| {
                        s.transparent
                            || s.deforms
                                .iter()
                                .any(crate::materials::Deform::moves_vertices)
                            || s.stages.first().is_some_and(|s| s.blend != Blend::Opaque)
                    });
                let existing = groups
                    .get(&(model, surface.shader))
                    .copied()
                    .filter(|_| !separate)
                    .filter(|&i| {
                        batches[i].mesh.vertices.len() + vertices.len() < 60000
                            && batches[i].mesh.indices.len() + indices.len() < 180000
                    });
                let bi = if let Some(i) = existing {
                    i
                } else {
                    let i = batches.len();
                    let hide_portal = sky && portal && sky_origin.is_some();
                    let layers = if let Some(prep) = &mut prep {
                        if planned_shaders.insert(surface.shader) {
                            for stage in world_layer_stages(&shader.name, spec) {
                                for image in stage.images {
                                    if image == "$whiteimage" || image == "*white" { continue; }
                                    if let Some(path) = world_layer_path(assets, &image, &shader.name, &specs) {
                                        prep.add(assets, path);
                                    }
                                }
                            }
                            prep.prime(assets);
                        }
                        pending_layers.push((i, &shader.name, spec, hide_portal));
                        Vec::new()
                    } else {
                        let layers = load_layers(assets, &shader.name, spec, &specs,
                            &mut cache, &fallback, &white, &mut missing, None)?;
                        if hide_portal { portal_layers(&white) } else { layers }
                    };
                    batches.push(Batch {
                        #[cfg(target_os = "vita")]
                        static_offset: None,
                        face_side: crate::materials::FaceSide::Both,
                        motion: None,
                        full_indices: Vec::new(),
                        parts: Vec::new(),
                        visibility_work: VisibilityWork::default(),
                        bounds: (Vec3::ZERO, Vec3::ZERO),
                        detail: Vec::new(),
                        animation: None,
                        mesh: Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                            vertices: Vec::new(),
                            indices: Vec::new(),
                            texture: None,
                        }),
                        base: Vec::new(),
                        normals: Vec::new(),
                        deforms: spec.map(|s| s.deforms.clone()).unwrap_or_default(),
                        sky,
                        portal,
                        cloud_height: spec.map_or(0., |s| s.cloud_height),
                        layers,
                        center: Vec3::ZERO,
                        model: if model == 0 { None } else { Some(model) },
                        #[cfg(feature = "vita_renderer")]
                        model_shader: u16::try_from(surface.shader).ok().filter(|_| model != 0),
                    });
                    // Per-face sky overrides must never absorb later opaque
                    // faces that happen to use the same black material.
                    if !separate {
                        groups.insert((model, surface.shader), i);
                    }
                    i
                };
                let batch = &mut batches[bi];
                if model == 0 {
                    batch.parts.push(Part {
                        face: si,
                        indices: batch.mesh.indices.len()..batch.mesh.indices.len() + indices.len(),
                        min,
                        max,
                    });
                }
                let offset = batch.mesh.vertices.len() as u16;
                batch.normals.extend(vertices.iter().map(|v| v.normal));
                batch.mesh.vertices.extend(vertices.iter().map(|v| Vertex {
                    position: v.position,
                    uv: v.uv,
                    color: v.color,
                    normal: vec4(
                        v.light_uv.x,
                        v.light_uv.y,
                        (surface.lightmap + 1).max(0) as f32,
                        0.,
                    ),
                }));
                batch
                    .mesh
                    .indices
                    .extend(indices.iter().map(|i| i + offset));
            }
        }
        for (i, shader, spec, hide_portal) in pending_layers {
            let layers = load_layers(assets, shader, spec, &specs, &mut cache,
                &fallback, &white, &mut missing, prep.as_mut())?;
            batches[i].layers = if hide_portal { portal_layers(&white) } else { layers };
        }
        drop(prep);
        // The brush supplies the climbing bounds, never the rope's visible width.
        let rope_shapes: Vec<_> = world
            .traversal
            .ropes
            .iter()
            .map(crate::rope::Strand::new)
            .collect();
        for (rope, shape) in world.traversal.ropes.iter().zip(&rope_shapes) {
            let m = &map.models[rope.model];
            let skin = m
                .surfaces
                .clone()
                .next()
                .map(|i| map.shaders[map.surfaces[i].shader].name.as_str())
                .unwrap_or(DEFAULT_ROPE_SKIN);
            let image = load_rope_skin(assets, skin, &specs)
                .map(|(image, mipmaps)| upload_sampled(image, mipmaps))
                .unwrap_or_else(|| white.clone());
            let vertices = shape.vertices(rope.origin, Quat::IDENTITY);
            let count = vertices.len();
            batches.push(Batch {
                #[cfg(target_os = "vita")]
                static_offset: None,
                face_side: crate::materials::FaceSide::Both,
                motion: None,
                full_indices: Vec::new(),
                parts: Vec::new(),
                visibility_work: VisibilityWork::default(),
                bounds: (Vec3::ZERO, Vec3::ZERO),
                detail: Vec::new(),
                animation: None,
                mesh: Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                    vertices,
                    indices: shape.indices(),
                    texture: None,
                }),
                base: Vec::new(),
                normals: vec![Vec3::Z; count],
                deforms: Vec::new(),
                sky: false,
                portal: false,
                cloud_height: 0.,
                layers: vec![Layer {
                    spec: Stage::default(),
                    textures: vec![image],
                    material: 0,
                    lit: true,
                    detail_before_lightmap: false,
                }],
                center: Vec3::ZERO,
                model: Some(rope.model),
                #[cfg(feature = "vita_renderer")]
                model_shader: None,
            });
        }
        let mut sky_props = Vec::new();
        let decoration_start = batches.len();
        let decorations = crate::decorations::Catalog::load(assets, &map, name)?;
        timing.mark("world_meshes_textures_decoration_models");
        println!("Decorations {name}: {} placements, {} baked duplicates avoided, {} scripted props deferred", decorations.placements.len(), decorations.baked, decorations.deferred.len());
        for placement in &decorations.placements {
            let def = &placement.model.def;
            for surface in &placement.model.surfaces {
                let skin = def
                    .skins
                    .get(&surface.name)
                    .or_else(|| def.skins.get("all"))
                    .context("Environmental model surface skin missing")?
                    .to_ascii_lowercase();
                let name = if specs.contains_key(&skin) {
                    skin
                } else {
                    format!("{}/{skin}", def.path)
                };
                let spec = specs
                    .get(&name.to_lowercase())
                    .or_else(|| specs.get(name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s)));
                let layers = load_layers(
                    assets,
                    &name,
                    spec,
                    &specs,
                    &mut cache,
                    &fallback,
                    &white,
                    &mut missing,
                    None,
                )?;
                let vertices = surface.frames[0]
                    .iter()
                    .zip(&surface.uv)
                    .map(|(p, uv)| Vertex {
                        position: placement.point(*p),
                        uv: *uv,
                        color: [255; 4],
                        normal: Vec4::ZERO,
                    })
                    .collect::<Vec<_>>();
                let mut normals = vec![Vec3::ZERO; vertices.len()];
                for tri in surface.indices.chunks_exact(3) {
                    let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
                    let n = (vertices[b].position - vertices[a].position)
                        .cross(vertices[c].position - vertices[a].position);
                    for i in [a, b, c] {
                        normals[i] += n;
                    }
                }
                for n in &mut normals {
                    *n = n.normalize_or_zero();
                }
                let batch = Batch {
                    #[cfg(target_os = "vita")]
                    static_offset: None,
                    face_side: if placement.sky {
                        spec.map_or(crate::materials::FaceSide::Front, |s| s.face_side)
                    } else {
                        crate::materials::FaceSide::Both
                    },
                    motion: map.entities[placement.entity]
                        .get("targetname")
                        .and_then(|n| sky_motions.get(n))
                        .cloned(),
                    full_indices: surface.indices.clone(),
                    parts: Vec::new(),
                    visibility_work: VisibilityWork::default(),
                    bounds: surface
                        .frames
                        .iter()
                        .flatten()
                        .map(|p| placement.point(*p))
                        .fold(
                            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                            |(a, b), p| (a.min(p), b.max(p)),
                        ),
                    detail: surface
                        .detail
                        .iter()
                        .map(|l| crate::model_detail::Level {
                            indices: l.indices.clone(),
                            error: l.error * placement.scale,
                        })
                        .collect(),
                    animation: (surface.frames.len() > 1).then(|| {
                        crate::ambient_animation::Frames {
                            positions: surface.frames.clone(),
                            frame_time: placement.model.frame_time,
                            transform: placement.pose,
                            scale: placement.scale,
                        }
                    }),
                    center: placement.pose.translation,
                    base: vertices.clone(),
                    normals,
                    mesh: Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                        vertices,
                        indices: surface.indices.clone(),
                        texture: None,
                    }),
                    layers,
                    deforms: spec.map(|s| s.deforms.clone()).unwrap_or_default(),
                    sky: false,
                    portal: false,
                    cloud_height: 0.,
                    model: placement.parent,
                    #[cfg(feature = "vita_renderer")]
                    model_shader: None,
                };
                if placement.sky && sky_origin.is_some() {
                    sky_props.push(batch);
                } else {
                    batches.push(batch);
                }
            }
        }
        for batch in &mut batches {
            batch.full_indices = batch.mesh.indices.clone();
            if batch.animation.is_none() {
                batch.bounds = batch.mesh.vertices.iter().map(|v| v.position).fold(
                    (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                    |(a, b), p| (a.min(p), b.max(p)),
                );
            }
            batch.base = batch.mesh.vertices.clone();
            batch.center =
                batch.base.iter().map(|v| v.position).sum::<Vec3>() / batch.base.len() as f32;
        }
        for batch in batches.iter_mut().chain(&mut sky_props) {
            batch.prepare_visibility();
        }
        missing.sort();
        missing.dedup();
        let triangles = batches.iter().map(|b| b.mesh.indices.len() / 3).sum();
        let animated = batches
            .iter()
            .filter(|b| {
                b.layers
                    .iter()
                    .any(|l| l.spec.images.len() > 1 || !l.spec.mods.is_empty())
            })
            .count();
        timing.mark("decoration_meshes_visibility");
        let mut materials = (0..BLEND_COUNT)
            .map(|i| {
                world_material(
                    if i < 9
                        || batches
                            .iter()
                            .chain(&sky_props)
                            .any(|b| b.layers.iter().any(|l| l.material % BLEND_COUNT == i))
                    {
                        i
                    } else {
                        0
                    },
                )
            })
            .collect::<Result<Vec<_>>>()?;
        for i in BLEND_COUNT..BLEND_COUNT * 2 {
            // Equal-depth variants only consume slots if an actual layer uses one.
            materials.push(
                if batches
                    .iter()
                    .chain(&sky_props)
                    .any(|b| b.layers.iter().any(|l| l.material == i))
                {
                    world_material(i)?
                } else {
                    materials[i % BLEND_COUNT].clone()
                },
            );
        }
        let mut bound_materials = Vec::new();
        timing.mark("world_shaders");
        for material in &materials {
            if !bound_materials.iter().any(|m| Rc::ptr_eq(m, material)) {
                bound_materials.push(material.clone());
            }
        }
        println!("Loaded {name}: {triangles} triangles, {} batches, {animated} animated batches, {} fog volumes, distance fog {}, {} fallback images",batches.len(),atmosphere.volumes.len(),atmosphere.distance.w,missing.len());
        let mut scene = Self {
            #[cfg(feature = "vita_renderer")]
            gpu_skin_actors: vita_renderer::config().gpu_skin_actors_for_map(name),
    #[cfg(feature = "vita_renderer")]
            actor_glow_subset: vita_renderer::config().actor_glow_subset_for_map(name),
            #[cfg(feature = "vita_renderer")]
            retained: None,
            #[cfg(feature = "vita_renderer")]
            scale_map: name.to_owned(),
            #[cfg(feature = "vita_renderer")]
            authored_sky: false,
            #[cfg(feature = "vita_renderer")]
            sky_cube: None,
            world_material_keepalive: Default::default(),
            camera_portals,
            face_mask_cache: FaceMaskCache::default(),
            rope_shapes,
            optimize: true,
            stats: DrawStats::default(),
            map,
            atmosphere,
            batches,
            decoration_start,
            materials,
            bound_materials,
            atlas,
            atlas_grid: vec2(cols as f32, rows as f32),
            missing,
            triangles,
            sky_origin,
            #[cfg(feature = "vita_renderer")]
            sky_candidates,
            sky_rotation: crate::sky::rotation(name),
            sky_motion: sky_motions.remove("skycamera01"),
            sky_props,
            sky_backdrop: (name == "fortress1")
                .then(|| crate::texture::upload_rgba8(1, 1, &[0, 0, 0, 255])),
        };
        // DR-25: size the 3D target for this map before the renderer prewarms it.
        #[cfg(feature = "vita_renderer")]
        scene.bind_render_scale();
        #[cfg(feature = "vita_renderer")]
        if retained_world {
            let c = vita_renderer::config();
            // `sky_cube` keeps the same legacy sky geometry until its first capture.
            let cube = c.sky_cube && !c.authored_sky;
            let has_origin = scene.sky_origin.is_some();
            // The batches `retain_geometry` drops below: the renderer frees their CPU geometry
            // as soon as it has read it, so it is not held through the whole construction.
            let release = authored_sky::kept(c.authored_sky || cube, c.sky, has_origin,
                &scene.batches, &scene.sky_props, |b| (b.sky, b.model.is_none()))
                .into_iter().map(|kept| !kept).collect::<Vec<_>>();
            // R4: the retail projected dynamic-light lobe, read from the game data at load.
            let lobe = (c.world_dlight && c.world_dlight_retail).then(|| vita_renderer::dlight_lobe(assets)).flatten();
            let retained = assets.fingerprint().and_then(|corpus| vita_renderer::Renderer::new(&mut scene, name, &corpus, &release, lobe));
            match retained {
                Ok(renderer) => scene.retained = Some(Box::new(renderer)),
                Err(error) => {
                    vita_renderer::construction_failed(name, &error);
                    // Rebuild with portals enabled and their aperture surfaces excluded.
                    // Consuming the failed scene drops its old art before legacy rebuild.
                    let (map, world) = Loaded { scene, world }.into_map_world();
                    return Self::from_parts_selected(assets, name, map, world, false);
                }
            }
            // The retained path owns its immutable buffers and material recipes.
            // Release the old CPU geometry and unused Macroquad world materials.
            let legacy = authored_sky::retain_geometry(
                c.authored_sky || cube, c.sky,
                has_origin, &mut scene.batches, &mut scene.sky_props,
                |b| (b.sky, b.model.is_none()));
            scene.authored_sky = legacy && !cube;
            if legacy && cube {
                let keep = c.sky_cube_retain || sky_cube::keeps_geometry(name, c.sky_cube_refresh);
                // The sky shader drawn on the dome: the one on the most sky triangles, told apart by
                // first texture. Entries: (first texture, first batch, triangles).
                let mut shaders: Vec<(Option<macroquad::miniquad::TextureId>, usize, usize)> = Vec::new();
                for (i, b) in scene.batches.iter().enumerate() {
                    if !b.sky || b.layers.iter().all(|l| l.spec.blend == Blend::Invisible) { continue; }
                    let key = b.layers.first().and_then(|l| l.textures.first()).map(|t| t.raw_miniquad_id());
                    match shaders.iter_mut().find(|e| e.0 == key) {
                        Some(e) => e.2 += b.full_indices.len() / 3,
                        None => shaders.push((key, i, b.full_indices.len() / 3)),
                    }
                }
                let layer_batch = shaders.iter().max_by_key(|e| e.2).map(|e| e.1);
                let mut sky = sky_cube::SkyCube::new(name, c.sky_cube_size, keep, scene.sky_origin.is_some(), layer_batch.is_some());
                sky.layer_batch = layer_batch;
                println!("[lg/sky-cube] map={name} legacy_batches={} sky_props={} legacy_geometry_bytes={} portal={} layer_shaders={} face={} target={}x{} keep_geometry={keep} refresh={}",
                    scene.batches.len(), scene.sky_props.len(), legacy_geometry_bytes(&scene.batches, &scene.sky_props),
                    scene.sky_origin.is_some(), shaders.len(), c.sky_cube_size,
                    3 * c.sky_cube_size, sky.rows() * c.sky_cube_size, c.sky_cube_refresh);
                scene.sky_cube = Some(sky);
            } else if !scene.authored_sky {
                scene.bound_materials.clear();
                scene.materials.clear();
            } else {
                println!("[lg/authored-sky] map={name} legacy_batches={} sky_props={} legacy_geometry_bytes={} portal={} stage_policy=legacy-unlimited correction_unqualified=true",
                    scene.batches.len(), scene.sky_props.len(), legacy_geometry_bytes(&scene.batches, &scene.sky_props), scene.sky_origin.is_some());
            }
        }
        timing.mark("retained_renderer");
        Ok(Loaded { scene, world })
    }
    /// Submit the existing legacy sky into the currently selected scaled camera.
    /// Miniature scenery first, clear only its depth, then authored aperture faces
    /// BEFORE retained opaque geometry. A depth-only aperture submitted afterwards
    /// could not remove already visible distant geometry.
    #[cfg(feature = "vita_renderer")]
    fn draw_retained_authored_sky(&mut self, camera: Vec3, time: f32,
        transforms: &[(usize, Vec3, Quat)]) -> DrawStats {
        self.draw_legacy_sky(camera, time, transforms, None, &|| clear_view_depth())
    }
    /// Submit the portal's sky stages before the room, with depth at the far plane.
    fn draw_room_sky(
        batches: &mut [Batch],
        materials: &[Rc<Material>],
        camera: Vec3,
        time: f32,
        transform: &(usize, Vec3, Quat),
        offset: Vec3,
        context: &mut DrawContext<'_>,
    ) {
        if !room_sky::enabled() {
            return;
        }
        let faces = context.faces.clone();
        let visible = |b: &&mut Batch| b.room_sky() && b.parts.iter().any(|p| {
            faces.as_ref().is_none_or(|faces| faces.get(p.face).copied().unwrap_or(true))
        });
        let mut batches = batches.iter_mut().filter(visible).peekable();
        if batches.peek().is_none() {
            return;
        }
        unsafe { get_internal_gl().flush(); }
        // Selection reads the regular view frustum. The far-plane projection
        // applies only when Macroquad submits these queued sky draws.
        for b in batches {
            draw_batch(b, materials, camera, time, Some(transform), offset, true, context);
        }
        unsafe {
            let gl = get_internal_gl();
            let projection = room_sky::far_projection(gl.quad_gl.get_projection_matrix());
            gl.quad_gl.draw(gl.quad_context, projection);
        }
    }

    /// The legacy sky as `authored_sky` draws it. `capture` (`sky_cube`): no sky rotation, so the
    /// picture is in the sky room's own frame; then for `Set::Room` nothing more, for
    /// `Set::Layers` the dome in the map's sky shader instead of the sky faces. `clear_depth`
    /// clears the depth of the target being drawn between the sky room and the sky faces.
    #[cfg(feature = "vita_renderer")]
    fn draw_legacy_sky(&mut self, camera: Vec3, time: f32, transforms: &[(usize, Vec3, Quat)],
        set: Option<sky_cube::Set>, clear_depth: &dyn Fn()) -> DrawStats {
        let capture = set.is_some();
        crate::render_tail::end();
        self.bind_atlas();
        let cluster = self.map.visibility.cluster(camera, &self.map.planes);
        let mut context = DrawContext {
            enabled: self.optimize, required_pvs: self.sky_backdrop.is_some(),
            faces: self.face_mask_cache.faces(&self.map.visibility, cluster), cluster,
            visibility: &self.map.visibility, stats: DrawStats::default(),
        };
        #[cfg(not(target_os = "vita"))]
        let mut phases = sky_stats::Phases::new();
        if let Some(origin) = self.sky_origin {
            context.enabled = true;
            context.cluster = self.map.visibility.cluster(origin, &self.map.planes);
            context.faces = self.face_mask_cache.faces(&self.map.visibility, context.cluster);
            let (rotation, motion) = if capture { (Quat::IDENTITY, Quat::IDENTITY) } else {
                (self.sky_rotation, self.sky_motion.as_ref().map_or(Quat::IDENTITY, |m| m.transform(time).1))
            };
            let (offset, sky_transform) = authored_sky::portal_pose(camera, origin, rotation, motion);
            let plain = Atmosphere::default();
            for m in &self.bound_materials {
                plain.apply(m, camera);m.set_uniform("Fullbright", 1_f32);m.set_uniform("SkyFade", 0_f32);
            }
            Self::draw_room_sky(&mut self.batches, &self.materials, camera, time, &sky_transform, offset, &mut context);
            for b in self.batches.iter_mut().filter(|b| !b.sky && b.model.is_none() && !b.transparent()) {
                draw_batch(b, &self.materials, camera, time, Some(&sky_transform), offset, true, &mut context);
            }
            for b in self.sky_props.iter_mut().filter(|b| !b.transparent()) {
                draw_batch(b, &self.materials, camera, time, Some(&sky_transform), offset, true, &mut context);
            }
            #[cfg(not(target_os = "vita"))]
            if let Some(p) = &mut phases { p.mark("room_opaque", &context.stats); }
            // These are immediate Macroquad sky draws, never deferred FX packets.
            // Do not use the retained_depth_scope marker, which only affects packets.
            immediate_depth_read_only(|| {
                for b in self.batches.iter_mut().filter(|b| !b.sky && b.model.is_none() && b.transparent()) {
                    draw_batch(b, &self.materials, camera, time, Some(&sky_transform), offset, true, &mut context);
                }
                for b in self.sky_props.iter_mut().filter(|b| b.transparent()) {
                    draw_batch(b, &self.materials, camera, time, Some(&sky_transform), offset, true, &mut context);
                }
            });
            #[cfg(not(target_os = "vita"))]
            if let Some(p) = &mut phases { p.mark("room_alpha", &context.stats); }
            clear_depth();
            #[cfg(not(target_os = "vita"))]
            if let Some(p) = &mut phases { p.mark("depth_clear", &context.stats); }
        }
        for m in &self.bound_materials {
            self.atmosphere.apply(m, camera);m.set_uniform("Fullbright", 1_f32);
        }
        context.enabled = self.optimize && !capture;context.cluster = cluster;
        context.required_pvs &= !capture;
        context.faces = self.face_mask_cache.faces(&self.map.visibility, cluster);
        if set == Some(sky_cube::Set::Layers) {
            if let Some(batch) = self.sky_cube.as_ref().and_then(|c| c.layer_batch).and_then(|i| self.batches.get_mut(i)) {
                draw_sky_dome(batch, &self.materials, camera, time, &mut context);
            }
        } else if set.is_none() {
            for batch in self.batches.iter_mut().filter(|b| b.sky) {
                let transform = batch.model.and_then(|i| transforms.iter().find(|t| t.0 == i));
                if batch.model.is_some() && transform.is_none() { continue; }
                draw_batch(batch, &self.materials, camera, time, transform, Vec3::ZERO, false, &mut context);
            }
        }
        #[cfg(not(target_os = "vita"))]
        if let Some(p) = &mut phases { p.mark("sky_faces", &context.stats); }
        gl_use_default_material();
        // Flush into the existing ScaledCamera pass before the raw retained pass.
        // No new render target, viewport, resolve, or screen copy is introduced.
        unsafe { get_internal_gl().flush(); }
        #[cfg(not(target_os = "vita"))]
        if let Some(p) = &mut phases { p.mark("flush", &context.stats); }
        context.stats
    }
    /// `sky_cube`: draw the planned faces of the capture target with the legacy sky, then restore
    /// the world camera, viewport and frustum. A full capture of a map whose sky camera never moves
    /// releases the legacy sky geometry and materials, which nothing else draws.
    #[cfg(feature = "vita_renderer")]
    fn capture_sky_cube(&mut self, camera: Vec3, time: f32, transforms: &[(usize, Vec3, Quat)], plan: sky_cube::Plan) {
        let faces: Vec<usize> = match plan {
            sky_cube::Plan::Nothing => return,
            sky_cube::Plan::All => (0..6).collect(),
            sky_cube::Plan::Face(face) => vec![face],
        };
        let started = std::time::Instant::now();
        let config = vita_renderer::config();
        crate::render_tail::end();
        unsafe { get_internal_gl().flush(); }
        let saved = crate::render_fx::projection();
        push_camera_state();
        let cube = self.sky_cube.as_ref().unwrap();
        let pass = cube.target.render_pass.raw_miniquad_id();
        let clear = move |color: Option<(f32, f32, f32, f32)>| unsafe {
            let mut gl = get_internal_gl();
            gl.flush();
            macroquad::miniquad::gl::glDepthMask(1);
            gl.quad_context.begin_pass(Some(pass), macroquad::miniquad::PassAction::Clear { color, depth: Some(1.), stencil: None });
            gl.quad_context.end_render_pass();
        };
        if plan == sky_cube::Plan::All || config.sky_cube_clear_only {
            let bg = self.atmosphere.background();
            clear(Some((bg.r, bg.g, bg.b, 1.)));
        }
        let cameras = cube.sets().flat_map(|set| faces.iter().map(move |&f| (set, f)))
            .map(|(set, f)| (set, cube.camera(camera, set, f, draw_distance_far(30000.)))).collect::<Vec<_>>();
        let mut stats = DrawStats::default();
        for (set, view) in &cameras {
            if config.sky_cube_clear_only { break; }
            set_camera(view);
            crate::render_fx::set_projection(view.matrix());
            // Faces never overlap, so clearing the whole depth between a face's two parts is safe.
            let s = self.draw_legacy_sky(camera, time, transforms, Some(*set), &|| clear(None));
            stats.batches += s.batches; stats.culled += s.culled; stats.triangles += s.triangles;
        }
        pop_camera_state();
        unsafe { get_internal_gl().quad_gl.viewport(vita_renderer::world_viewport()); }
        crate::render_fx::restore_projection(saved);
        // pop_camera_state submits the last face, but miniquad end_render_pass only changes the
        // GL binding. vitaGL still has that GXM scene open until the next draw/clear or glFinish.
        // Deleting a legacy material here calls glDeleteProgram -> sceGxmFinish without first
        // closing that scene. Close and complete it before its shaders/textures can be retired.
        // Keeping this explicit also isolates a capture-to-sampler dependency from retirement.
        let finish_ms = if config.sky_cube_finish {
            let start = std::time::Instant::now();
            unsafe {
                get_internal_gl().flush();
                macroquad::miniquad::gl::glFinish();
            }
            start.elapsed().as_secs_f64() * 1000.
        } else { 0. };
        let cube = self.sky_cube.as_mut().unwrap();
        let release = plan == sky_cube::Plan::All && !cube.keep_geometry;
        println!("[lg/sky-cube] capture faces={} ms={:.3} batches={} culled={} triangles={} captures={} face_draws={} release_geometry={release} finish={} finish_ms={finish_ms:.3} capture_only={} clear_only={}",
            faces.len(), started.elapsed().as_secs_f64() * 1000., stats.batches, stats.culled, stats.triangles,
            cube.captures, cube.face_draws, config.sky_cube_finish, config.sky_cube_capture_only, config.sky_cube_clear_only);
        #[cfg(not(target_os = "vita"))]
        if plan == sky_cube::Plan::All { sky_stats::dump_cube(&cube.target.texture, &cube.map, cube.captures); }
        if release {
            self.batches = Vec::new();
            self.sky_props = Vec::new();
            self.bound_materials = Vec::new();
            self.materials = Vec::new();
        }
    }

    /// Bind this scene's map for the per-map render scale (DR-25). Loading binds it; a
    /// transition that keeps the outgoing scene binds it again when it takes the scene back.
    #[cfg(feature = "vita_renderer")]
    pub(crate) fn bind_render_scale(&self) {
        vita_renderer::bind_render_scale_map(Some(&self.scale_map));
    }
    pub fn update_ropes(
        &mut self,
        world: &World,
        dt: f32,
        hand: Option<(usize, Vec3)>,
        transforms: &[(usize, Vec3, Quat)],
    ) {
        #[cfg(feature = "vita_renderer")]
        if let Some(renderer) = self.retained.as_mut() {
            renderer.update_rope(&mut self.rope_shapes, world, dt, hand, transforms);
            return;
        }
        for shape in &mut self.rope_shapes {
            shape.update(
                dt,
                hand.filter(|h| h.0 == shape.model).map(|h| h.1),
                world,
            );
            let Some((_, origin, rotation)) = transforms.iter().find(|t| t.0 == shape.model) else {
                continue;
            };
            if let Some(batch) = self
                .batches
                .iter_mut()
                .find(|b| b.model == Some(shape.model))
            {
                batch.base = shape.vertices(*origin, *rotation);
                batch.bounds = batch.base.iter().fold(
                    (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                    |(lo, hi), v| (lo.min(v.position), hi.max(v.position)),
                );
                batch.visibility_work.invalidate();
                batch.center = (batch.bounds.0 + batch.bounds.1) * 0.5;
            }
        }
    }
    /// The retained scheduler owns all actor/world alpha; other scenes keep the legacy queue.
    pub(crate) fn begin_fx_view(
        &mut self,
        camera: &Camera3D,
        time: f32,
        fullbright: bool,
        flush: bool,
    ) {
        #[cfg(target_os="vita")]
        activate_world_materials(&self.world_material_keepalive);
        #[cfg(not(target_os="vita"))]
        if std::env::var_os("LOOKING_GLASS_REPRO_M2_LEAK").is_none() { activate_world_materials(&self.world_material_keepalive); }
        #[cfg(not(feature = "vita_renderer"))]
        let _ = flush;
        #[cfg(feature = "vita_renderer")]
        if vita_renderer::config().alpha_interop
            && self.retained.is_some()
            && !vita_renderer::world_only()
        {
            self.retained.as_mut().unwrap().begin_fx();
            crate::render_fx::retained::begin_scene_view(
                camera,
                time,
                &self.atmosphere,
                fullbright,
                flush,
                self.gpu_skin_actors,
                self.actor_glow_subset,
            );
            return;
        }
        crate::render_fx::begin_view(camera, time, &self.atmosphere, fullbright);
    }
    pub(crate) fn finish_fx(&mut self, flush: bool) {
        #[cfg(not(feature = "vita_renderer"))]
        let _ = flush;
        #[cfg(feature = "vita_renderer")]
        if crate::render_fx::retained_active() {
            self.finish_retained_fx(flush, None);
            return;
        }
        crate::render_fx::finish();
    }
    #[cfg(feature = "vita_renderer")]
    pub(crate) fn finish_retained_fx(&mut self, flush: bool, fallback: crate::render_fx::silhouette::Fallback<'_>) {
        if let Some(renderer) = self.retained.as_mut() {
            renderer.finish_fx(flush, fallback);
        } else {
            debug_assert!(fallback.is_none());
            crate::render_fx::finish();
        }
    }
    /// Macroquad submits the aperture quads at the flush, and each of its draws ends the pass it
    /// drew in. When the retained world left the scaled pass open for its effects, open it again
    /// with no clear, so the effects find the same target bound as they would without apertures.
    #[cfg(feature = "vita_renderer")]
    fn draw_retained_portals(portals: &mut [camera_portal::Portal], camera: Vec3, transforms: &[(usize, Vec3, Quat)]) {
        let reopen = vita_renderer::world_pass_stays_open();
        for portal in portals {
            portal.draw(camera, transforms);
        }
        gl_use_default_material();
        unsafe { get_internal_gl().flush(); }
        if reopen {
            vita_renderer::begin_3d_pass(macroquad::miniquad::PassAction::Nothing);
        }
    }
    pub fn draw(
        &mut self,
        camera: Vec3,
        time: f32,
        fullbright: bool,
        transparent: bool,
        transforms: &[(usize, Vec3, Quat)],
    ) {
        crate::lighting::ensure_level(&self.map);
        #[cfg(target_os = "vita")]
        if crate::frame_profile::mode().no_world() {
            self.stats = DrawStats::default();
            return;
        }
        let _profile = crate::frame_profile::span("world_draw");
        #[cfg(feature = "vita_renderer")]
        if let Some(mut renderer) = self.retained.take() {
            if !transparent && !vita_renderer::config().diag_skip_sky {
                let refresh = vita_renderer::config().sky_cube_refresh;
                if let Some(plan) = self.sky_cube.as_mut().map(|c| c.plan(self.sky_origin, refresh)) {
                    self.capture_sky_cube(camera, time, transforms, plan);
                }
            }
            let sky_stats = if !transparent && self.authored_sky && !vita_renderer::config().diag_skip_sky {
                #[cfg(not(target_os = "vita"))]
                let probe = sky_stats::begin(true);
                let stats = self.draw_retained_authored_sky(camera, time, transforms);
                #[cfg(not(target_os = "vita"))]
                sky_stats::end(probe, "legacy", &format!("batches={} culled={} layer_triangles={}{}", stats.batches, stats.culled, stats.triangles, sky_stats::phases()));
                stats
            } else { DrawStats::default() };
            let stats = renderer.draw(self, camera, time, fullbright, transparent, transforms);
            // DR-18 (D41): the apertures go in after the sky and the opaque world, as on the
            // legacy path. The sky gradient covers the whole target with depth test Always and
            // the sky room copies over it or clears depth, so an aperture drawn earlier was lost.
            // Apertures test and write depth: nearer world still covers them, and they still
            // cover the alpha world and effects behind them.
            if !transparent && !self.camera_portals.is_empty() {
                Self::draw_retained_portals(&mut self.camera_portals, camera, transforms);
            }
            self.retained = Some(renderer);
            if !transparent { self.stats = DrawStats::default(); }
            self.stats.batches += stats.batches;
            self.stats.culled += stats.culled;
            self.stats.triangles += stats.triangles;
            self.stats.batches += sky_stats.batches;
            self.stats.culled += sky_stats.culled;
            self.stats.triangles += sky_stats.triangles;
            return;
        }
        self.bind_atlas();
        if !transparent {
            self.stats = DrawStats::default();
        }
        let cluster = self.map.visibility.cluster(camera, &self.map.planes);
        let mut context = DrawContext {
            enabled: self.optimize,
            // Fortress's expanded sky shell no longer occludes disconnected
            // rooms. Their authored PVS is required even in the uncapped
            // diagnostic baseline; only optional frustum/LOD work is toggled.
            required_pvs: self.sky_backdrop.is_some(),
            faces: self.face_mask_cache.faces(&self.map.visibility, cluster),
            cluster,
            visibility: &self.map.visibility,
            stats: DrawStats::default(),
        };
        if !transparent {
            if let Some(origin) = self.sky_origin {
                // A portal must stay in its own visibility set, even in the
                // profiling baseline: otherwise unrelated offstage rooms leak
                // through the sky. The world pass remains independently toggled.
                context.enabled = true;
                let cluster = self.map.visibility.cluster(origin, &self.map.planes);
                context.cluster = cluster;
                context.faces = self.face_mask_cache.faces(&self.map.visibility, cluster);
                // Portal scene uses the view rotation but its authored fixed origin.
                // Translating geometry is equivalent and preserves the caller's projection.
                let offset = camera - origin;
                let r = (self.sky_rotation
                    * self
                        .sky_motion
                        .as_ref()
                        .map_or(Quat::IDENTITY, |m| m.transform(time).1))
                .inverse();
                let sky_transform = (0, origin - r * origin, r);
                let plain = Atmosphere::default();
                for m in &self.bound_materials {
                    plain.apply(m, camera);
                    m.set_uniform("Fullbright", 1_f32);
                    m.set_uniform("SkyFade", 0_f32);
                }
                Self::draw_room_sky(&mut self.batches, &self.materials, camera, time, &sky_transform, offset, &mut context);
                for b in self
                    .batches
                    .iter_mut()
                    .filter(|b| !b.sky && b.model.is_none() && !b.transparent())
                {
                    draw_batch(
                        b,
                        &self.materials,
                        camera,
                        time,
                        Some(&sky_transform),
                        offset,
                        true,
                        &mut context,
                    );
                }
                for b in self.sky_props.iter_mut().filter(|b| !b.transparent()) {
                    draw_batch(
                        b,
                        &self.materials,
                        camera,
                        time,
                        Some(&sky_transform),
                        offset,
                        true,
                        &mut context,
                    );
                }
                depth_read_only(|| {
                    for b in self
                        .batches
                        .iter_mut()
                        .filter(|b| !b.sky && b.model.is_none() && b.transparent())
                    {
                        draw_batch(
                            b,
                            &self.materials,
                            camera,
                            time,
                            Some(&sky_transform),
                            offset,
                            true,
                            &mut context,
                        );
                    }
                    for b in self.sky_props.iter_mut().filter(|b| b.transparent()) {
                        draw_batch(
                            b,
                            &self.materials,
                            camera,
                            time,
                            Some(&sky_transform),
                            offset,
                            true,
                            &mut context,
                        );
                    }
                });
                clear_view_depth();
                if let Some(texture) = &mut self.sky_backdrop {
                    let (width, height) = macroquad::miniquad::window::screen_size();
                    if texture.width() != width || texture.height() != height {
                        *texture = Texture2D::from_image(&Image::gen_image_color(
                            width as u16,
                            height as u16,
                            BLACK,
                        ));
                    }
                    // GPU-to-GPU copy of the flushed sky colour. No frame readback.
                    texture.grab_screen();
                    self.bind_atlas();
                }
            }
        }
        for m in &self.bound_materials {
            self.atmosphere.apply(m, camera);
            m.set_uniform("Fullbright", if fullbright { 1_f32 } else { 0. });
        }
        context.cluster = cluster;
        context.enabled = self.optimize;
        context.faces = self.face_mask_cache.faces(&self.map.visibility, cluster);
        let transform = |b: &Batch| b.model.and_then(|i| transforms.iter().find(|t| t.0 == i));
        let center = |b: &Batch| transform(b).map_or(b.center, |(_, p, r)| *p + *r * b.center);
        let mut order = (0..self.batches.len())
            .filter(|&i| self.batches[i].transparent() == transparent)
            .collect::<Vec<_>>();
        if transparent {
            order.sort_by(|&a, &b| {
                center(&self.batches[b])
                    .distance_squared(camera)
                    .total_cmp(&center(&self.batches[a]).distance_squared(camera))
            });
        }
        for i in order {
            let batch = &mut self.batches[i];
            let t = transform(batch);
            if batch.model.is_some() && t.is_none() {
                continue;
            }
            draw_batch(
                batch,
                &self.materials,
                camera,
                time,
                t,
                Vec3::ZERO,
                false,
                &mut context,
            );
        }
        if !transparent {
            for portal in &mut self.camera_portals {
                portal.draw(camera, transforms);
            }
        }
        gl_use_default_material();
        self.stats.batches += context.stats.batches;
        self.stats.culled += context.stats.culled;
        self.stats.triangles += context.stats.triangles;
        self.stats.detail_saved += context.stats.detail_saved;
    }
}

/// Miniquad 0.4.8's GL backend conflates `depth_write` with GL_DEPTH_TEST and
/// never changes glDepthMask. Keep pipeline depth_write=true for all 3-D draws,
/// then bracket a flushed transparent pass with the actual write mask disabled.
/// This is specific to our OpenGL renderer; do not replace with a Metal backend
/// without supplying an equivalent read-only depth attachment.
pub fn depth_read_only(draw: impl FnOnce()) {
    #[cfg(feature = "vita_renderer")]
    if crate::render_fx::retained_active() {
        crate::render_fx::retained_depth_scope(draw);
        return;
    }
    immediate_depth_read_only(draw);
}

// This helper is only entered at the legacy immediate boundary. The opaque
// sky phase starts with writable depth and restores it before retained world.
fn immediate_depth_read_only(draw: impl FnOnce()) {
    unsafe {
        {
            #[cfg(target_os = "vita")]
            crate::frame_profile::flush_boundary("flush_depth_begin");
            #[cfg(target_os = "vita")]
            let _flush_profile = crate::frame_profile::span("gl_flush");
            #[cfg(target_os = "vita")]
            let _flush_site_profile = crate::frame_profile::span("flush_depth_begin");

            get_internal_gl().flush();
        }
        macroquad::miniquad::gl::glDepthMask(0);
    }
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe {
                macroquad::miniquad::gl::glDepthMask(1);
            }
        }
    }
    let _restore = Restore;
    draw();
    unsafe {
        {
            #[cfg(target_os = "vita")]
            crate::frame_profile::flush_boundary("flush_depth_end");
            #[cfg(target_os = "vita")]
            let _flush_profile = crate::frame_profile::span("gl_flush");
            #[cfg(target_os = "vita")]
            let _flush_site_profile = crate::frame_profile::span("flush_depth_end");

            get_internal_gl().flush();
        }
    }
}

pub fn depth_pipeline(color_blend: Option<BlendState>) -> PipelineParams {
    PipelineParams {
        depth_test: Comparison::LessOrEqual,
        depth_write: true,
        color_blend,
        ..Default::default()
    }
}

/// Direct 3-D has already submitted its packets. Bind the intended target even
/// after a readback, clear depth without colour, and leave the Macroquad queue alone.
pub(crate) fn clear_direct_view_depth() {
    unsafe {
        macroquad::miniquad::gl::glDepthMask(1);
        #[cfg(feature="vita_renderer")]
        vita_renderer::begin_3d_pass(macroquad::miniquad::PassAction::Clear {color:None,depth:Some(1.),stencil:None});
        #[cfg(not(feature="vita_renderer"))]
        get_internal_gl().quad_context.begin_default_pass(macroquad::miniquad::PassAction::Clear {color:None,depth:Some(1.),stencil:None});
        get_internal_gl().quad_context.end_render_pass();
    }
}

/// Run only after every world draw/effect has flushed. Keep colour, give the local
/// first-person toy its own depth layer, then draw only the 2-D HUD afterwards.
pub fn clear_view_depth() {
    unsafe {
        {
            #[cfg(target_os = "vita")]
            crate::frame_profile::flush_boundary("flush_clear_depth");
            #[cfg(target_os = "vita")]
            let _flush_profile = crate::frame_profile::span("gl_flush");
            #[cfg(target_os = "vita")]
            let _flush_site_profile = crate::frame_profile::span("flush_clear_depth");

            get_internal_gl().flush();
        }
        macroquad::miniquad::gl::glDepthMask(1);
        #[cfg(feature="vita_renderer")]
        { vita_renderer::begin_3d_pass(macroquad::miniquad::PassAction::Clear{color:None,depth:Some(1.),stencil:None});get_internal_gl().quad_context.end_render_pass(); }
        #[cfg(not(feature="vita_renderer"))]
        macroquad::miniquad::gl::glClear(macroquad::miniquad::gl::GL_DEPTH_BUFFER_BIT);
    }
}

/// Use the actual world layer shader, not a substitute, for cutout/sky/fog regressions.
pub async fn check_layers(scene: &Scene) -> Result<()> {
    use anyhow::ensure;
    scene.bind_atlas();
    for m in &scene.materials {
        m.set_uniform("SkyFade", 0_f32);
    }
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
    let draw = |rgba: [u8; 4], test: u8, blend_mode: Blend, z: f32, sky: bool| {
        let vertices = [
            vec3(-1., -1., z),
            vec3(1., -1., z),
            vec3(1., 1., z),
            vec3(-1., 1., z),
        ]
        .into_iter()
        .map(|position| Vertex {
            position,
            uv: Vec2::splat(0.5),
            normal: Vec4::ZERO,
            color: [255; 4],
        })
        .collect::<Vec<_>>();
        let mut b = Batch {
            #[cfg(target_os = "vita")]
            static_offset: None,
            face_side: crate::materials::FaceSide::Both,
            motion: None,
            full_indices: vec![0, 1, 2, 0, 2, 3],
            parts: vec![],
            visibility_work: VisibilityWork::default(),
            bounds: (Vec3::ZERO, Vec3::ZERO),
            detail: vec![],
            animation: None,
            base: vertices.clone(),
            normals: vec![Vec3::Z; 4],
            deforms: Vec::new(),
            sky,
            portal: sky,
            cloud_height: 0.,
            center: Vec3::ZERO,
            model: None,
            #[cfg(feature = "vita_renderer")]
            model_shader: None,
            mesh: Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                vertices,
                indices: vec![0, 1, 2, 0, 2, 3],
                texture: None,
            }),
            layers: vec![Layer {
                textures: vec![crate::texture::upload_rgba8(1, 1, &rgba)],
                spec: Stage {
                    blend: blend_mode,
                    alpha_test: test,
                    ..Default::default()
                },
                lit: false,
                detail_before_lightmap: false,
                material: blend_index(blend_mode),
            }],
        };
        draw_batch(
            &mut b,
            &scene.materials,
            camera.position,
            0.,
            None,
            Vec3::ZERO,
            false,
            &mut DrawContext {
                enabled: false,
                required_pvs: false,
                faces: None,
                cluster: None,
                visibility: &scene.map.visibility,
                stats: DrawStats::default(),
            },
        );
    };
    let center = || {
        let f = get_screen_data();
        f.get_pixel(f.width as u32 / 2, f.height as u32 / 2)
    };
    for (cutout, alpha, visible) in [
        (1, 0, false),
        (1, 1, true),
        (2, 127, false),
        (2, 128, true),
        (3, 127, true),
        (3, 128, false),
    ] {
        clear_background(Color::new(0., 0., 1., 1.));
        set_camera(&camera);
        for m in &scene.materials {
            Atmosphere::default().apply(m, camera.position);
            m.set_uniform("Fullbright", 1_f32);
        }
        draw([255, 0, 0, alpha], cutout, Blend::Opaque, 0., false);
        let c = center();
        ensure!(
            if visible {
                c.r > 0.98 && c.b < 0.02
            } else {
                c.b > 0.98 && c.r < 0.02
            },
            "World alpha test {cutout}/{alpha}: {c:?}"
        );
        gl_use_default_material();
        set_default_camera();
        next_frame().await;
    }
    println!("PASS actual world shader GT0/GE128/LT128 cutout boundaries");
    // This exact two-stage operation is used by Pandemonium's green slime.
    for background in [Vec3::ZERO, vec3(0.2, 0.4, 0.6)] {
        for alpha in [0, 64, 255] {
            clear_background(Color::new(background.x, background.y, background.z, 1.));
            set_camera(&camera);
            for m in &scene.materials {
                Atmosphere::default().apply(m, camera.position);
            }
            depth_read_only(|| {
                draw([64, 128, 32, alpha], 0, Blend::AlphaColor, 0., false);
                draw([16, 64, 32, 255], 0, Blend::ColorAdd, 0., false);
            });
            let expected = vec3(64., 128., 32.) / 255.
                * (background + Vec3::splat(alpha as f32 / 255.))
                * (Vec3::ONE + vec3(16., 64., 32.) / 255.);
            let actual = center();
            ensure!(
                (vec3(actual.r, actual.g, actual.b) - expected)
                    .abs()
                    .max_element()
                    < 0.018,
                "Slime blend differs from authored factors: {actual:?} vs {expected:?}"
            );
            gl_use_default_material();
            set_default_camera();
            next_frame().await;
        }
    }
    println!("PASS two-stage slime blend on black/coloured backgrounds at three alpha levels");
    for b in [
        Blend::Filter,
        Blend::DoubleFilter,
        Blend::Add,
        Blend::AlphaColor,
    ] {
        clear_background(Color::new(0.2, 0.4, 0.6, 1.));
        set_camera(&camera);
        for m in &scene.materials {
            Atmosphere {
                distance: vec4(0.8, 0.1, 0.2, 5.),
                ..Default::default()
            }
            .apply(m, camera.position);
        }
        depth_read_only(|| draw([40, 80, 120, 255], 0, b, 0., false));
        let c = center();
        ensure!(
            (c.r - 0.2).abs() < 0.015 && (c.g - 0.4).abs() < 0.015 && (c.b - 0.6).abs() < 0.015,
            "Fogged {b:?} was not blend-neutral: {c:?}"
        );
        gl_use_default_material();
        set_default_camera();
        next_frame().await;
    }
    println!("PASS additive/filter/double-filter layers fade to their neutral blend under fog");
    clear_background(Color::new(0., 0., 1., 1.));
    set_camera(&camera);
    for m in &scene.materials {
        Atmosphere::default().apply(m, camera.position);
    }
    draw([255; 4], 0, Blend::Invisible, 1., true);
    draw([255, 0, 0, 255], 0, Blend::Opaque, 0., false);
    let c = center();
    ensure!(
        c.b > 0.98 && c.r < 0.02,
        "Sky aperture did not occlude geometry beyond it: {c:?}"
    );
    draw([0, 255, 0, 255], 0, Blend::Opaque, 2., false);
    let c = center();
    ensure!(
        c.g > 0.98 && c.b < 0.02,
        "Sky aperture covered foreground geometry: {c:?}"
    );
    println!(
        "PASS sky aperture preserves sky colour, occludes far geometry and admits foreground walls"
    );
    // The ordinary fog regression above must stay unchanged in other maps.
    // Fortress alone substitutes the sky at the fully fogged end of the ramp.
    clear_background(BLACK);
    let sky = crate::texture::upload_rgba8(1, 1, &[32, 96, 160, 255]);
    for m in &scene.materials {
        m.set_texture("SkyBackdrop", sky.clone());
        m.set_uniform("SkySize", Vec2::ONE);
        m.set_uniform("SkyFade", 1_f32);
        m.set_uniform("FogAMin", vec3(-100., -100., -100.));
        m.set_uniform("FogAMax", vec3(100., 100., 100.));
        m.set_uniform("FogA", vec4(0., 0., 0., 1.));
    }
    draw([255, 0, 0, 255], 0, Blend::Opaque, 0., false);
    let c = center();
    ensure!(
        (vec3(c.r, c.g, c.b) - vec3(32., 96., 160.) / 255.)
            .abs()
            .max_element()
            < 0.02,
        "Fortress fog failed to match sky: {c:?}"
    );
    println!("PASS Fortress fog fade matches the captured sky colour");
    scene.bind_atlas();
    gl_use_default_material();
    set_default_camera();
    next_frame().await;
    Ok(())
}

/// GPU/readback regression for the shared world/effect depth configuration.
/// Staged before/after comparisons through the same scene used by normal play.
pub async fn check_decorations(assets: &mut Assets) -> Result<()> {
    for (name, entity) in [
        ("skool1", 93),
        ("skool2", 98),
        ("garden1", 159),
        ("hatter1", 661),
        ("fortress1", 142),
    ] {
        let Loaded { mut scene, mut world } = Scene::load(assets, name)?;
        let catalog = crate::decorations::Catalog::load(assets, &scene.map, name)?;
        let prop = catalog
            .placements
            .iter()
            .find(|p| p.entity == entity)
            .context("Missing staged decoration")?;
        let mut interactions = crate::interaction::Interactions::load(&scene.map)?;
        interactions.set_entry(assets, &scene.map, name, None)?;
        interactions.sync(&mut world);
        let poses = interactions.transforms();
        let parent = prop
            .parent
            .map(|id| {
                poses
                    .iter()
                    .find(|p| p.0 == id)
                    .context("Missing decoration mover transform")
            })
            .transpose()?;
        let world_point = |p| {
            let p = prop.point(p);
            parent.map_or(p, |(_, o, r)| *o + *r * p)
        };
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for p in prop.model.surfaces.iter().flat_map(|s| &s.frames[0]) {
            let p = world_point(*p);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        let target = (lo + hi) * 0.5;
        let distance = ((hi - lo).length() * 1.2).clamp(100., 800.);
        let eye = (0..16)
            .find_map(|i| {
                let a = i as f32 * std::f32::consts::TAU / 16.;
                let eye = target + vec3(a.cos(), a.sin(), 0.22) * distance;
                // Several missing furnishings already have authored clip brushes.
                // Inspect from outside them; their centre need not be walkable.
                let hit = world.sweep(eye, target, Vec3::splat(2.));
                (!hit.start_solid && hit.fraction > 0.65).then_some(eye)
            })
            .with_context(|| format!("No clear decoration camera {name}/{entity}"))?;
        println!("Decoration camera {name}/{entity}: {eye:?} -> {target:?}");
        let mut props = scene.batches.split_off(scene.decoration_start);
        let mut sky_props = std::mem::take(&mut scene.sky_props);
        let mut before = Vec::new();
        for restored in [false, true] {
            if restored {
                scene.batches.append(&mut props);
                scene.sky_props.append(&mut sky_props);
            }
            clear_background(scene.atmosphere.background());
            set_camera(&Camera3D {
                position: eye,
                target,
                up: Vec3::Z,
                fovy: 65_f32.to_radians(),
                z_near: 2.,
                z_far: 30000.,
                ..Default::default()
            });
            scene.draw(eye, 1., false, false, &poses);
            depth_read_only(|| scene.draw(eye, 1., false, true, &poses));
            let pixels = get_screen_data().bytes;
            if restored {
                let changed = pixels
                    .chunks_exact(4)
                    .zip(before.chunks_exact(4))
                    .filter(|(a, b)| a != b)
                    .count();
                anyhow::ensure!(
                    changed > 1000,
                    "Decoration is not visible: {name}/{entity}, {changed} pixels"
                );
                println!(
                    "PASS visible restored decoration {name}/{entity}: {changed} changed pixels"
                );
            } else {
                before = pixels;
            }
            let suffix = if restored { "restored" } else { "without" };
            crate::viewer::save_capture(std::path::Path::new(&format!(
                "private/decorations-{name}-{suffix}.png"
            )))?;
            gl_use_default_material();
            set_default_camera();
            next_frame().await;
        }
    }
    println!(
        "PASS staged decorations through normal scene placement, layers and parent transforms"
    );
    Ok(())
}

pub async fn check_depth() -> Result<()> {
    use anyhow::ensure;
    let source = crate::environment::fragment("#version 100\nprecision mediump float;\nvarying lowp vec4 color;\n// FOG\nvoid main(){gl_FragColor=vec4(fogged(color.rgb,0.0),color.a);}");
    let mut materials = Vec::new();
    for i in 0..7 {
        materials.push(
            crate::frame_profile::load_material(
                ShaderSource::Glsl {
                    vertex: crate::character::VERTEX,
                    fragment: &source,
                },
                MaterialParams {
                    pipeline_params: depth_pipeline(blend(i)),
                    uniforms: crate::environment::uniforms(),
                    ..Default::default()
                },
            )
            .map_err(|e| anyhow::anyhow!("Depth test shader: {e:?}"))?,
        );
    }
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
    let quad = |z: f32, color: Color| Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
        vertices: [
            vec3(-1., -1., z),
            vec3(1., -1., z),
            vec3(1., 1., z),
            vec3(-1., 1., z),
        ]
        .into_iter()
        .map(|position| Vertex {
            position,
            uv: Vec2::ZERO,
            color: color.into(),
            normal: Vec4::ZERO,
        })
        .collect(),
        indices: vec![0, 1, 2, 0, 2, 3],
        texture: None,
    });
    let plain = Atmosphere::default();
    let fog = Atmosphere {
        distance: vec4(0.7, 0.3, 0.4, 15.),
        ..Default::default()
    };
    for i in 1..7 {
        clear_background(BLACK);
        set_camera(&camera);
        plain.apply(&materials[0], camera.position);
        gl_use_material(&materials[0]);
        draw_mesh(&quad(2., Color::new(0.2, 0.2, 0.2, 1.)));
        depth_read_only(|| {
            fog.apply(&materials[i], camera.position);
            gl_use_material(&materials[i]);
            draw_mesh(&quad(0., Color::new(1., 0.8, 0.1, 0.8)));
        });
        let frame = get_screen_data();
        let c = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
        ensure!(
            (c.r - 0.2).abs() < 0.015 && (c.g - 0.2).abs() < 0.015 && (c.b - 0.2).abs() < 0.015,
            "Blend {i}: fogged effect leaked through wall: {c:?}"
        );
        println!("PASS blend {i}: wall occludes fogged effect");
        gl_use_default_material();
        set_default_camera();
        next_frame().await;
    }
    clear_background(BLACK);
    set_camera(&camera);
    plain.apply(&materials[0], camera.position);
    gl_use_material(&materials[0]);
    draw_mesh(&quad(0., Color::new(0.2, 0.2, 0.2, 1.)));
    depth_read_only(|| {
        plain.apply(&materials[1], camera.position);
        gl_use_material(&materials[1]);
        draw_mesh(&quad(4., Color::new(0., 1., 0., 0.5)));
        draw_mesh(&quad(3., Color::new(1., 0., 0., 0.5)));
    });
    let frame = get_screen_data();
    let c = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
    ensure!(
        (c.r - 0.55).abs() < 0.02 && (c.g - 0.3).abs() < 0.02 && (c.b - 0.05).abs() < 0.02,
        "Transparent pass unexpectedly wrote depth: {c:?}"
    );
    println!("PASS transparent layers test depth without writing it; subsequent frames retain working opaque depth");
    clear_view_depth();
    // The local weapon may cover world colour, but still needs its own self-occlusion.
    let mut small = quad(-2., BLUE);
    for vertex in &mut small.vertices {
        vertex.position.x *= 0.25;
        vertex.position.y *= 0.25;
    }
    gl_use_material(&materials[0]);
    draw_mesh(&small);
    for vertex in &mut small.vertices {
        vertex.position.z = -3.;
        vertex.color = RED.into();
    }
    draw_mesh(&small);
    let frame = get_screen_data();
    let c = frame.get_pixel(frame.width as u32 / 2, frame.height as u32 / 2);
    let outside = frame.get_pixel(
        frame.width as u32 / 2,
        frame.height as u32 / 2 + frame.height as u32 / 8,
    );
    ensure!(
        (c.b - BLUE.b).abs() < 0.015 && (c.g - BLUE.g).abs() < 0.015 && c.r < 0.02,
        "Weapon depth layer did not clear or self-occlude: {c:?}"
    );
    ensure!(
        (outside.r - 0.55).abs() < 0.02 && (outside.g - 0.3).abs() < 0.02,
        "Weapon depth clear damaged world colour: {outside:?}"
    );
    println!("PASS first-person depth layer preserves world colour and weapon self-occlusion");
    gl_use_default_material();
    set_default_camera();
    next_frame().await;
    Ok(())
}

#[cfg(test)]
mod billboard_tests {
    use super::*;

    #[test]
    fn pc_lightmap_upload_preserves_authored_bytes_and_normalizes_shared_ratios() {
        for byte in 0..=255 {
            let rgb = [byte, 255 - byte, byte / 3];
            assert_eq!(normalize_lightmap_rgb(rgb, 0), rgb);
        }
        assert_eq!(normalize_lightmap_rgb([64, 32, 0], 1), [128, 64, 0]);
        assert_eq!(normalize_lightmap_rgb([0, 0, 0], 2), [0, 0, 0]);
        assert_eq!(normalize_lightmap_rgb([180, 90, 45], 1), [255, 127, 63]);
        assert_eq!(normalize_lightmap_rgb([45, 180, 90], 2), [63, 255, 127]);
        assert_eq!(normalize_lightmap_rgb([255, 254, 253], 2), [255, 254, 253]);
        assert_eq!(normalize_lightmap_rgb([127, 128, 0], 1), [253, 255, 0]);
    }

    #[test]
    fn world_lightmap_is_retail_1x_unless_legacy_is_selected() {
        let pc = host_lightmap_fragment(FRAGMENT, false);
        assert!(pc.contains("lighting=texture2D(LightAtlas,sampleUV).rgb;") && !pc.contains("*2.0"));
        assert_eq!(host_lightmap_fragment(FRAGMENT, true), FRAGMENT);
        #[cfg(not(feature = "vita_renderer"))]
        assert!(!legacy_lightmap());
    }
    #[test]
    fn world_images_use_the_retail_mip_filter_and_keep_nomipmaps_single_level() {
        use macroquad::miniquad::MipmapFilterMode;
        assert_eq!(world_min_filter(true), MipmapFilterMode::Nearest, "GL_LINEAR_MIPMAP_NEAREST");
        assert_eq!(world_min_filter(false), MipmapFilterMode::None);
        assert_ne!(world_image_key("a.tga", true), world_image_key("a.tga", false));
        assert_eq!(world_image_key("a.tga", true), "a.tga");
    }
    #[test]
    fn pot_rope_skin_and_fallback_keep_authored_nomipmaps() -> Result<()> {
        use std::{fs, io::Write};
        let dir = std::env::temp_dir().join(format!("lg-rope-skin-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let mut pack = zip::ZipWriter::new(fs::File::create(dir.join("pak0.pk3"))?);
        for (path, texel) in [("textures/direct.ftx", 17), ("textures/fallback.ftx", 31)] {
            pack.start_file(path, zip::write::FileOptions::default())?;
            pack.write_all(&[16u32, 16, 1].map(u32::to_le_bytes).concat())?;
            pack.write_all(&[texel; 16 * 16 * 4])?;
        }
        pack.finish()?;
        let specs = crate::materials::parse(
            "models/rope/skin\n{\nnomipmaps\n{\nmap textures/direct\n}\n}\n\
             models/rope/missing\n{\n{\nmap textures/not_present\n}\n}\n\
             models/vine/skin01\n{\nnomipmaps\n{\nmap textures/fallback\n}\n}\n",
        )?;
        let mut assets = Assets::open(&dir)?;
        for (skin, texel) in [("/MODELS/ROPE/SKIN.TGA", 17), ("models/rope/missing", 31)] {
            let (image, mipmaps) = load_rope_skin(&mut assets, skin, &specs).unwrap();
            assert_eq!(image.pixels[0], texel);
            assert!(mipmap::request_for(image.width, image.height, Some(512)).is_some());
            assert!(!mipmaps, "the selected material disables both mip generation paths");
            assert_eq!(world_min_filter(mipmaps), macroquad::miniquad::MipmapFilterMode::None);
        }
        drop(assets);
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn blended_first_shaders_take_the_retail_fog_adjust() {
        use crate::materials::StageFog;
        let specs = crate::materials::parse("shadow\n{\n{\nmap s\nblendfunc filter\n}\n{\nmap g\nblendfunc add\n}\n{\nmap b\nblendfunc blend\n}\n}\n\
            glow\n{\n{\nmap g\nblendfunc GL_SRC_ALPHA GL_ONE\n}\n{\nmap n\nblendfunc GL_ZERO GL_ONE_MINUS_SRC_COLOR\n}\n}\n\
            wall\n{\n{\nmap w\n}\n{\nmap $lightmap\nblendfunc filter\n}\n{\nmap d\nblendfunc filter\n}\n{\nmap g\nblendfunc add\n}\n}\n\
            lit\n{\n{\nmap $lightmap\n}\n{\nmap w\nblendfunc filter\n}\n}").unwrap();
        let fog = |name: &str| { let f = stage_fog(specs.get(name)); specs[name].stages.iter().map(|s| f(s)).collect::<Vec<_>>() };
        assert_eq!(fog("shadow"), [StageFog::None, StageFog::Fade, StageFog::Blend]);
        assert_eq!(fog("glow"), [StageFog::Fade, StageFog::Fade]);
        assert!(fog("wall").iter().all(|f| *f == StageFog::Blend), "an opaque first stage takes the appended pass");
        assert!(fog("lit").iter().all(|f| *f == StageFog::Blend), "a leading lightmap is opaque");
        assert_eq!(stage_fog(None)(&Stage::default()), StageFog::Blend);
    }
    #[test]
    fn leading_lightmap_keeps_opaque_destination_before_clock_detail_and_glow() {
        let specs = crate::materials::parse("clock\n{\nsurfaceparm nolightmap\n{\nmap $lightmap\nrgbGen identity\n}\n{\nmap detail\nblendfunc GL_DST_COLOR GL_SRC_COLOR\n}\n{\nmap face\nblendfunc filter\n}\n{\nmap face\nblendfunc add\n}\n}\nstone\n{\n{\nmap $lightmap\n}\n{\nmap stone\nblendfunc filter\n}\n}").unwrap();
        let clock = world_stages(Some(&specs["clock"]));
        assert_eq!(
            clock.iter().map(|s| s.blend).collect::<Vec<_>>(),
            [
                Blend::Opaque,
                Blend::DoubleFilter,
                Blend::Filter,
                Blend::Add
            ]
        );
        assert_eq!(clock[0].images, ["$whiteimage"]);
        // Ordinary lightmapped walls retain their single-draw fast path.
        assert_eq!(world_stages(Some(&specs["stone"])).len(), 1);
    }

    #[test]
    fn flame_keeps_its_mount_height_width_and_uvs_while_camera_orbits() {
        let positions = [
            vec3(-6., 0., 14.),
            vec3(6., 0., 14.),
            vec3(6., 0., 46.),
            vec3(-6., 0., 46.),
        ];
        // Include a tilted authored axis, alternate vertex order, extreme UVs,
        // and a camera directly along the axis (degenerate facing direction).
        for rotation in [Quat::IDENTITY, Quat::from_rotation_x(0.7)] {
            for shift in 0..4 {
                for camera in [vec3(100., 100., 50.), vec3(-100., 2., 4.), Vec3::Z * 100.] {
                    let mut quad = (0..4)
                        .map(|i| Vertex {
                            position: rotation * positions[(i + shift) % 4],
                            uv: vec2(i as f32 + 17.3, -4.8),
                            color: [255; 4],
                            normal: Vec4::ZERO,
                        })
                        .collect::<Vec<_>>();
                    let uvs = quad.iter().map(|v| v.uv).collect::<Vec<_>>();
                    axial_billboard(&mut quad, rotation * camera);
                    let center = quad.iter().map(|v| v.position).sum::<Vec3>() * 0.25;
                    assert!(center.distance(rotation * Vec3::Z * 30.) < 0.001);
                    for (i, v) in quad.iter().enumerate() {
                        let local = rotation.conjugate() * v.position;
                        assert!(local.is_finite());
                        assert!((local.z - positions[(i + shift) % 4].z).abs() < 0.001);
                        assert!((local.truncate().length() - 6.).abs() < 0.001);
                        assert_eq!(v.uv, uvs[i]);
                    }
                }
            }
        }
    }
}

#[cfg(all(test, feature = "vita_renderer"))]
mod retained_portal_order_tests {
    /// D41: on the retained path the sky and the opaque world are submitted by
    /// `renderer.draw`. Apertures drawn before it were painted over by the sky gradient or
    /// lost to the sky room's depth clear, so they must follow it.
    #[test]
    fn retained_world_draws_sky_and_opaque_world_before_camera_portals() {
        let source = include_str!("render.rs");
        let start = source.find("if let Some(mut renderer) = self.retained.take()").expect("retained world block");
        let block = &source[start..];
        let block = &block[..block.find("\n            return;\n").expect("retained block end")];
        let world = block.find("renderer.draw(self, camera").expect("retained sky and opaque world draw");
        let portals = block.find("Self::draw_retained_portals(").expect("retained aperture draw");
        assert!(world < portals, "camera apertures must be drawn after the retained sky and opaque world");
        assert_eq!(block.matches("portal.draw(").count(), 0, "apertures are drawn only through draw_retained_portals");
        let helper = &source[source.find("fn draw_retained_portals(").unwrap()..];
        let helper = &helper[..helper.find("\n    }\n").unwrap()];
        let flush = helper.find("get_internal_gl().flush()").expect("aperture flush");
        let reopen = helper.find("begin_3d_pass(macroquad::miniquad::PassAction::Nothing)").expect("pass reopened after the flush");
        assert!(helper.find("world_pass_stays_open()").unwrap() < flush && flush < reopen);
    }
}
