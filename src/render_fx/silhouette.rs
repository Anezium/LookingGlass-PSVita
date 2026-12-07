//! Optional planar actor shadows. Reuse the body packet's streams and palette;
//! a single stencil bit records the union after opaque depth, before alpha.
use super::{FRAME, Group};
use crate::{collision::World, npc_shadow::Caster};
use macroquad::{miniquad::{self as mq, gl, RenderingBackend}, prelude::*};
use std::cell::{Cell, RefCell};
use std::ops::Range;

const MAX_CASTERS: usize = 3;
const MAX_DRAWS: usize = 16;
const MAX_TRIANGLES: usize = 12_000;
const DISTANCE: f32 = 650.;
const FADE: f32 = 120.;
const HALF_WIDTH: f32 = 56.;
const TRACE: f32 = 130.;
const BIAS: f32 = 0.25;
// The shadow travels down and a little east. This is not a retail light measurement.
const RAY: Vec3 = vec3(0.55, 0.22, -1.);

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Owner { Alice, Npc(Vec3) }

#[derive(Clone, Copy)]
pub(super) struct Receiver {
    flatten: Mat4,
    pub(super) square: Vec4,
}

fn projection(point: Vec3, normal: Vec3) -> Mat4 {
    // p' = p + ray * dot(n, point - p) / dot(n, ray)
    let along = RAY / normal.dot(RAY);
    Mat4::from_cols(
        (Vec3::X - along * normal.x).extend(0.),
        (Vec3::Y - along * normal.y).extend(0.),
        (Vec3::Z - along * normal.z).extend(0.),
        (along * normal.dot(point)).extend(1.),
    )
}

fn receiver(world: &World, feet: Vec3, distance: f32) -> Option<Receiver> {
    let start = feet + Vec3::Z * 5.;
    let end = start - Vec3::Z * TRACE;
    let trace = world.sweep_geometry(start, end, Vec3::ZERO);
    if trace.start_solid || trace.fraction >= 1. || trace.normal.z < 0.75 { return None; }
    let point = start.lerp(end, trace.fraction);
    // Reject obvious ledges/steps. A narrow continuous patch can still
    // receive a clipped contact silhouette without painting the adjoining step.
    let supported = |width| {
        [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)].into_iter().all(|(x, y)| {
            let mut delta = vec3(x * width, y * width, 0.);
            delta.z = -trace.normal.dot(delta) / trace.normal.z;
            let sample = point + delta;
            let hit = world.sweep_geometry(sample + Vec3::Z * 2., sample - Vec3::Z * 2., Vec3::ZERO);
            !hit.start_solid && (0.25..0.75).contains(&hit.fraction)
                && hit.normal.dot(trace.normal) >= 0.98
        })
    };
    let width = [HALF_WIDTH, 32.].into_iter().find(|&width| supported(width))?;
    let alpha = (1. - trace.fraction) * 0.48 * ((DISTANCE - distance) / FADE).clamp(0., 1.);
    Some(Receiver {
        flatten: projection(point + trace.normal * BIAS, trace.normal),
        square: vec4(feet.x, feet.y, width, alpha),
    })
}

pub(super) struct Draw {
    pub(super) group: usize,
    receiver: Receiver,
}
pub(super) const DRAW_WORDS: usize = 28;
impl Draw {
    pub(super) fn uniforms(&self, camera: Mat4) -> [f32; DRAW_WORDS] {
        let mut data = [0.; DRAW_WORDS];
        // Compose once on the CPU. Two extra rows recover receiver XY for
        // clipping without exceeding the Vita's 128-vector skin limit.
        data[..16].copy_from_slice(&(camera * self.receiver.flatten).to_cols_array());
        data[16..20].copy_from_slice(&self.receiver.flatten.row(0).to_array());
        data[20..24].copy_from_slice(&self.receiver.flatten.row(1).to_array());
        data[24..].copy_from_slice(&self.receiver.square.to_array());
        data
    }
}

struct Candidate { owner: Owner, groups: Range<usize>, distance: f32 }
#[derive(Default)]
pub(super) struct View {
    armed: bool,
    alive: Option<Vec3>,
    candidates: Vec<Candidate>,
    selected: Vec<(Owner, Draw)>,
}
impl View {
    pub(super) fn reset(&mut self) {
        self.armed = false;
        self.alive = None;
        self.candidates.clear();
        self.selected.clear();
    }
}
thread_local! {
    static HAS_STENCIL: Cell<bool> = const { Cell::new(false) };
    // Compiled once, on demand, and bound to the process-lived renderer context.
    static PROGRAMS: RefCell<Option<std::mem::ManuallyDrop<Programs>>> = const { RefCell::new(None) };
}
pub(crate) fn set_stencil_available(value: bool) { HAS_STENCIL.set(value); }

pub(crate) fn arm(alice: Option<Vec3>) -> bool {
    let c = crate::render::vita_renderer::config();
    if !c.actor_silhouette_shadows { return false; }
    if c.actor_single_prepare_active() || !super::retained_active() || !HAS_STENCIL.get()
        || crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals)
        || crate::gpu_timing::masked(crate::gpu_timing::MASK_ACTORS)
    {
        diagnostic(format_args!("view refused retained={} stencil={} single_prepare={}",
            super::retained_active(), HAS_STENCIL.get(), c.actor_single_prepare_active()));
        return false;
    }
    let ok = PROGRAMS.with_borrow_mut(|programs| {
        programs.get_or_insert_with(|| std::mem::ManuallyDrop::new(Programs::new())).cpu.is_some()
    });
    if ok {
        FRAME.with_borrow_mut(|f| {
            f.silhouette.armed = true;
            f.silhouette.alive = alice;
        });
    }
    ok
}

pub(crate) struct Body(Option<(Owner, usize)>);
impl Body {
    pub(crate) fn begin(owner: Owner, eligible: bool) -> Self {
        Self(if eligible && HAS_STENCIL.get() {
            FRAME.with_borrow(|f| (f.silhouette.armed
                && (owner != Owner::Alice || f.silhouette.alive.is_some()))
                .then_some((owner, f.groups.len())))
        } else { None })
    }
}
impl Drop for Body {
    fn drop(&mut self) {
        let Some((owner, start)) = self.0 else { return; };
        FRAME.with_borrow_mut(|f| {
            let end = f.groups.len();
            if end == start || end - start > MAX_DRAWS { return; }
            let feet = match owner { Owner::Alice => f.silhouette.alive.unwrap(), Owner::Npc(feet) => feet };
            let distance = feet.distance(f.camera);
            if !(distance < DISTANCE) || f.silhouette.candidates.iter().any(|c| c.owner == owner) {
                return;
            }
            // Keep a bounded nearest-first shortlist. Allow receiver or material
            // refusals without denying the next nearby actor a chance.
            let items = &mut f.silhouette.candidates;
            let at = items.partition_point(|c| c.distance <= distance);
            if at >= MAX_CASTERS * 4 { return; }
            if items.len() == MAX_CASTERS * 4 { items.pop(); }
            items.insert(at, Candidate { owner, groups: start..end, distance });
        });
    }
}

pub(crate) fn prepare(world: &World, npcs: &[Caster]) {
    FRAME.with_borrow_mut(|f| {
        let view = &mut f.silhouette;
        if !view.armed { return; }
        let gpu = PROGRAMS.with_borrow(|p| p.as_ref().is_some_and(|p| p.skin.is_some()));
        let mut count = 0;
        let mut triangles = 0;
        diagnostic(format_args!("candidates={} eligible_npcs={} alice={}", view.candidates.len(),
            npcs.len(), view.alive.is_some()));
        for c in &view.candidates {
            if count == MAX_CASTERS { break; }
            let feet = match c.owner {
                Owner::Alice => view.alive.unwrap(),
                Owner::Npc(feet) if npcs.iter().any(|n| n.feet == feet) => feet,
                Owner::Npc(_) => continue,
            };
            // Alpha-only materials (hair, effects and translucent pieces)
            // are not solid mask geometry. Opaque body packets are authoritative.
            let groups = c.groups.clone().filter(|&id| body_pass(&f.groups[id], gpu));
            let (surfaces, tri) = groups.clone().fold((0, 0), |(n, tri), id|
                (n + 1, tri + f.groups[id].passes[0].geometry().indices.len() / 3));
            if surfaces == 0 || triangles + tri > MAX_TRIANGLES || view.selected.len() + surfaces > MAX_DRAWS {
                diagnostic(format_args!("caster at {feet:?} refused surfaces={surfaces} triangles={tri}"));
                continue;
            }
            let Some(receiver) = receiver(world, feet, c.distance) else {
                diagnostic(format_args!("caster at {feet:?} refused receiver"));
                continue;
            };
            diagnostic(format_args!("caster at {feet:?} accepted surfaces={surfaces} triangles={tri} half_width={}",
                receiver.square.z));
            view.selected.extend(groups.map(|group| (c.owner, Draw { group, receiver })));
            triangles += tri;
            count += 1;
        }
        if count > 0 {
            super::retained::count("silhouette_casters", count as u64);
            super::retained::count("silhouette_triangles", triangles as u64);
        }
    });
}

#[inline]
fn diagnostic(args: std::fmt::Arguments<'_>) {
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    if crate::sim_maps::probe::draw_query::armed() {
        println!("[lg/silhouette] frame={} {args}", crate::sim_maps::probe::frame());
    }
    #[cfg(not(all(feature = "sim_maps_probe", not(target_os = "vita"))))]
    let _ = args;
}

fn body_pass(g: &Group, gpu: bool) -> bool {
    !g.transparent && g.passes.first().is_some_and(|p|
        !p.effect && !p.appearance.ghost && p.appearance.dissolve == 0.
        && p.geometry.as_ref().map_or_else(|| super::prepared::valid(p.geometry()), |g| g.valid)
        && (p.gpu_skin.is_none() || gpu))
}

pub(crate) fn replaces(owner: Owner) -> bool {
    FRAME.with_borrow(|f| f.silhouette.selected.iter().any(|(o, _)| *o == owner))
}

impl View {
    pub(super) fn take(&mut self) -> Vec<(Owner, Draw)> { std::mem::take(&mut self.selected) }
    pub(super) fn recycle(&mut self, mut draws: Vec<(Owner, Draw)>) {
        draws.clear();
        self.selected = draws;
    }
}

const FRAGMENT: &str = "#version 100
precision mediump float;
uniform highp vec4 ShadowSquare;
varying highp vec2 ground;
void main() {
    highp vec2 delta = abs(ground - ShadowSquare.xy);
    if (max(delta.x, delta.y) > ShadowSquare.z) discard;
    gl_FragColor = vec4(0.0, 0.0, 0.0, ShadowSquare.w);
}";
const CPU_VERTEX: &str = "#version 100
attribute vec3 position;
uniform mat4 Project;
uniform vec4 PlaneX, PlaneY;
varying highp vec2 ground;
void main() {
    vec4 p = vec4(position, 1.0);
    ground = vec2(dot(PlaneX, p), dot(PlaneY, p));
    gl_Position = Project * p;
}";

struct Programs { cpu: Option<mq::Pipeline>, skin: Option<mq::Pipeline> }
impl Programs {
    fn new() -> Self {
        let ctx = unsafe { get_internal_gl() }.quad_context;
        let cpu = pipeline(ctx, CPU_VERTEX, false);
        let skin = cpu.and_then(|_| pipeline(ctx, &super::retained::gpu_skin::shadow_vertex(), true));
        Self { cpu, skin }
    }
}

fn pipeline(ctx: &mut dyn RenderingBackend, vertex: &str, skin: bool) -> Option<mq::Pipeline> {
    use mq::*;
    let _name = crate::shader_cache::Name::new(if skin { "silhouette-skin" } else { "silhouette-body" });
    crate::frame_profile::shader_creation();
    let mut uniforms = vec![
        UniformDesc::new("Project", UniformType::Mat4),
        UniformDesc::new("PlaneX", UniformType::Float4),
        UniformDesc::new("PlaneY", UniformType::Float4),
        UniformDesc::new("ShadowSquare", UniformType::Float4),
    ];
    let attrs = if skin {
        super::retained::gpu_skin::shadow_layout(&mut uniforms)
    } else {
        vec![VertexAttribute::new("position", VertexFormat::Float3)]
    };
    let shader = match ctx.new_shader(ShaderSource::Glsl { vertex, fragment: FRAGMENT },
        ShaderMeta { images: vec![], uniforms: UniformBlockLayout { uniforms } }) {
        Ok(shader) => shader,
        Err(error) => {
            eprintln!("[lg/silhouette] stencil path unavailable (skin={skin}): {error:?}");
            return None;
        }
    };
    let face = StencilFaceState {
        test_func: CompareFunc::Equal, test_ref: 0, test_mask: 1, write_mask: 1,
        fail_op: StencilOp::Keep, depth_fail_op: StencilOp::Keep, pass_op: StencilOp::IncrementClamp,
    };
    let stride = if skin { super::retained::gpu_skin::shadow_stride() } else { std::mem::size_of::<Vertex>() as i32 };
    Some(ctx.new_pipeline(&[BufferLayout { stride, ..Default::default() }], &attrs, shader,
        PipelineParams {
            depth_test: Comparison::LessOrEqual,
            // Miniquad's GL pipeline uses this flag to enable the depth test.
            // Both submission routes apply a read-only depth mask afterwards.
            depth_write: true,
            stencil_test: Some(StencilState { front: face, back: face }),
            color_blend: crate::render::blend(1),
            ..Default::default()
        }))
}

pub(super) fn pipeline_for(skin: bool) -> mq::Pipeline {
    PROGRAMS.with_borrow(|p| {
        let p = p.as_ref().expect("prepared shadow");
        (if skin { p.skin } else { p.cpu }).expect("validated shadow program")
    })
}

pub(super) fn draw_cpu(vertex: mq::BufferId, index: mq::BufferId, indices: i32, uniforms: &[f32; DRAW_WORDS]) {
    let ctx = unsafe { get_internal_gl() }.quad_context;
    ctx.apply_pipeline(&pipeline_for(false));
    unsafe { gl::glDepthMask(0); }
    ctx.apply_bindings_from_slice(&[vertex], index, &[]);
    ctx.apply_uniforms(mq::UniformsSource::table(uniforms));
    mark("silhouette_body");
    ctx.draw(0, indices, 1);
}

pub(super) fn mark(class: &'static str) {
    super::retained::count("silhouette_draws", 1);
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    crate::sim_maps::probe::draw_query::mark("shadow", class, 1, None, 0, None);
    #[cfg(not(all(feature = "sim_maps_probe", not(target_os = "vita"))))]
    let _ = class;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projection_keeps_receiver_points_and_parallel_light_rays_together() {
        let point = vec3(10., 4., 7.);
        for normal in [Vec3::Z, vec3(0.2, -0.3, 1.).normalize()] {
            let matrix = projection(point, normal);
            assert!(matrix.transform_point3(point).abs_diff_eq(point, 1e-5));
            let original = vec3(1., 2., 80.);
            let projected = matrix.transform_point3(original);
            assert!(normal.dot(projected - point).abs() < 1e-5);
            assert!(matrix.transform_point3(original + RAY * 14.).abs_diff_eq(projected, 1e-5));
        }
    }

    #[test]
    fn key_is_strict_and_off_in_both_ship_profiles() {
        use crate::render::vita_renderer::Config;
        assert!(!Config::default().actor_silhouette_shadows);
        assert!(serde_json::from_slice::<Config>(br#"{"actor_silhouette_shadows":1}"#).is_err());
        assert!(serde_json::from_slice::<Config>(br#"{"actor_silhouette_shadows":true}"#).unwrap().actor_silhouette_shadows);
        for bytes in [&include_bytes!("../../configs/PL-v13-ship.json")[..],
                      &include_bytes!("../../configs/PL-v13-ship-cap30.json")[..]] {
            let config = serde_json::from_slice::<Config>(bytes).unwrap();
            assert!(!config.actor_silhouette_shadows);
            assert!(serde_json::to_value(config).unwrap().get("actor_silhouette_shadows").is_none());
        }
    }

    #[test]
    fn receiver_rejects_ledge_and_enforces_trace_distance() {
        let floor = World::fixture(&[(vec3(-100., -100., -20.), vec3(100., 100., 0.))]);
        assert!(receiver(&floor, vec3(0., 0., 1.), 300.).is_some());
        assert_eq!(receiver(&floor, vec3(55., 0., 1.), 300.).unwrap().square.z, 32.);
        assert!(receiver(&floor, vec3(80., 0., 1.), 300.).is_none());
        assert!(receiver(&floor, vec3(0., 0., 140.), 300.).is_none());
        let near = receiver(&floor, vec3(0., 0., 1.), DISTANCE - FADE).unwrap();
        let far = receiver(&floor, vec3(0., 0., 1.), DISTANCE - FADE / 2.).unwrap();
        assert_eq!(near.square.w * 0.5, far.square.w);
    }
}
