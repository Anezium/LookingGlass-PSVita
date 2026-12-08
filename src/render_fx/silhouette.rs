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
pub(crate) enum Owner { Alice, Npc(crate::character::skinning::identity::ActorId) }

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
    arm_frame(alice)
}

const FALLBACK_VERTICES: usize = crate::npc_shadow::MAX_BATCH_VERTICES + crate::lighting::ShadowInput::VERTICES;

fn arm_frame(alice: Option<Vec3>) -> bool {
    FRAME.with_borrow_mut(|f| {
        // Charge the maximum two blob batches up front. Every producer, including
        // prepared actors and packed puffs, already uses this same vertex ledger.
        debug_assert_eq!(f.shadow_fallback_vertices, 0);
        if f.vertices.saturating_add(FALLBACK_VERTICES) > super::MAX_VERTICES { return false; }
        f.vertices += FALLBACK_VERTICES;
        f.shadow_fallback_vertices = FALLBACK_VERTICES;
        f.silhouette.armed = true;
        f.silhouette.alive = alice;
        true
    })
}

pub(crate) struct Body(Option<(Owner, Vec3, usize)>);
impl Body {
    pub(crate) fn alice(eligible: bool) -> Self {
        if !eligible || !HAS_STENCIL.get() { return Self(None); }
        Self(FRAME.with_borrow(|f| {
            let feet = f.silhouette.alive?;
            f.silhouette.armed.then_some((Owner::Alice, feet, f.groups.len()))
        }))
    }

    pub(crate) fn npc(feet: Vec3, eligible: bool) -> Self {
        if !eligible || !HAS_STENCIL.get() { return Self(None); }
        Self(FRAME.with_borrow(|f| {
            let owner = Owner::Npc(crate::character::skinning::identity::current()?);
            f.silhouette.armed.then_some((owner, feet, f.groups.len()))
        }))
    }
}
impl Drop for Body {
    fn drop(&mut self) {
        let Some((owner, feet, start)) = self.0 else { return; };
        FRAME.with_borrow_mut(|f| {
            let end = f.groups.len();
            if end == start || end - start > MAX_DRAWS { return; }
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
            let Some(feet) = eligible_feet(c.owner, view.alive, npcs) else { continue; };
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

fn eligible_feet(owner: Owner, alice: Option<Vec3>, npcs: &[Caster]) -> Option<Vec3> {
    match owner {
        Owner::Alice => alice,
        Owner::Npc(id) => npcs.iter().find(|npc| npc.owner == id).map(|npc| npc.feet),
    }
}

/// The selected silhouette is only a proposal. Commit replacement for a caster
/// atomically once every selected base packet has a usable stream in this view.
#[derive(Default)]
pub(crate) struct Admitted([Option<Owner>; MAX_CASTERS]);
impl Admitted {
    pub(crate) fn replaces(&self, owner: Owner) -> bool { self.0.contains(&Some(owner)) }
}

pub(super) fn admit(draws: &mut Vec<(Owner, Draw)>, mut uploaded: impl FnMut(usize) -> bool) -> Admitted {
    let mut admitted = Admitted::default();
    let mut count = 0;
    for caster in draws.chunk_by(|a, b| a.0 == b.0) {
        if caster.iter().all(|(_, draw)| uploaded(draw.group)) {
            admitted.0[count] = Some(caster[0].0);
            count += 1;
        }
    }
    draws.retain(|(owner, _)| admitted.replaces(*owner));
    if count > 0 { super::retained::count("silhouette_casters", count as u64); }
    admitted
}

/// Publish at most two legacy batches after silhouette upload is known. The
/// borrowed world stays in the viewer, never in the thread-local frame.
pub(crate) type Fallback<'a> = Option<&'a mut dyn FnMut(&Admitted)>;

pub(super) fn publish_fallback(publish: &mut dyn FnMut(&Admitted), admitted: &Admitted) {
    FRAME.with_borrow_mut(|f| f.vertices -= std::mem::take(&mut f.shadow_fallback_vertices));
    // Only the two blob producers can use the released room here. Their regular
    // submit calls account for the actual vertices; admitted casters cost none.
    publish(admitted);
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

#[derive(Clone, Copy)]
struct CpuPrograms { project: mq::Pipeline, reset_faces: mq::Pipeline, probe_base: mq::Pipeline }
#[derive(Default)]
struct Programs { cpu: Option<CpuPrograms>, skin: Option<mq::Pipeline>, skin_attempted: bool }

fn programs(vertex: &str, skin: bool) -> Option<CpuPrograms> {
    let ctx = unsafe { get_internal_gl() }.quad_context;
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
    let mut make = |params| {
        crate::frame_profile::pipeline_creation();
        ctx.new_pipeline(&[BufferLayout { stride, ..Default::default() }], &attrs, shader, params)
    };
    let project = make(PipelineParams {
        depth_test: Comparison::LessOrEqual,
        // Miniquad enables testing from this flag; the draw makes depth read-only.
        depth_write: true,
        stencil_test: Some(StencilState { front: face, back: face }),
        color_blend: crate::render::blend(1),
        ..Default::default()
    });
    let neutral = StencilFaceState {
        test_func: CompareFunc::Always, test_ref: 0, test_mask: !0, write_mask: !0,
        fail_op: StencilOp::Keep, depth_fail_op: StencilOp::Keep, pass_op: StencilOp::Keep,
    };
    // The port has no other stencil user. Restore the GL defaults for both
    // faces *through* Miniquad, then reapply the previous non-stencil pipeline.
    let reset_faces = if skin { project } else { make(PipelineParams {
        stencil_test: Some(StencilState { front: neutral, back: neutral }),
        ..Default::default()
    }) };
    let probe_base = if skin { project } else { make(PipelineParams::default()) };
    Some(CpuPrograms { project, reset_faces, probe_base })
}

pub(super) fn pipeline_for(skin: bool) -> mq::Pipeline {
    PROGRAMS.with_borrow(|p| {
        let p = p.as_ref().expect("prepared shadow");
        (if skin { p.skin } else { p.cpu.map(|cpu| cpu.project) }).expect("validated shadow program")
    })
}

/// Last opaque command. Uniform payloads are per program, so replaying the
/// pipeline, depth mask and bindings restores it without touching its uniforms.
#[derive(Clone, Copy)]
pub(super) struct Resume {
    pub pipeline: mq::Pipeline,
    pub vertex: mq::BufferId,
    pub index: mq::BufferId,
    pub images: [mq::TextureId; 3],
    pub depth_write: bool,
}

fn restore(ctx: &mut dyn RenderingBackend, cpu: CpuPrograms, resume: Resume, image_count: usize) {
    ctx.apply_pipeline(&cpu.reset_faces);
    ctx.apply_pipeline(&resume.pipeline);
    unsafe { gl::glDepthMask(u8::from(resume.depth_write)); }
    ctx.apply_bindings_from_slice(&[resume.vertex], resume.index, &resume.images[..image_count]);
}

pub(super) struct PassState(Resume);
impl PassState {
    pub(super) fn begin(resume: Resume) -> Self { Self(resume) }
}
impl Drop for PassState {
    fn drop(&mut self) {
        let cpu = PROGRAMS.with_borrow(|p| p.as_ref().and_then(|p| p.cpu)).expect("probed stencil program");
        restore(unsafe { get_internal_gl() }.quad_context, cpu, self.0, self.0.images.len());
    }
}

pub(super) fn draw_cpu(vertex: mq::BufferId, index: mq::BufferId, indices: i32, uniforms: &[f32; DRAW_WORDS]) {
    draw_cpu_with(pipeline_for(false), vertex, index, indices, uniforms, true);
}

fn draw_cpu_with(pipeline: mq::Pipeline, vertex: mq::BufferId, index: mq::BufferId, indices: i32,
    uniforms: &[f32; DRAW_WORDS], census: bool) {
    let ctx = unsafe { get_internal_gl() }.quad_context;
    ctx.apply_pipeline(&pipeline);
    unsafe { gl::glDepthMask(0); }
    ctx.apply_bindings_from_slice(&[vertex], index, &[]);
    ctx.apply_uniforms(mq::UniformsSource::table(uniforms));
    if census { mark("silhouette_body"); }
    ctx.draw(0, indices, 1);
}

/// Test the actual bound framebuffer once at initialization. VitaGL's stencil
/// bit query is global, and framebuffer completeness only describes color.
/// Two half-alpha black draws on white must produce one darkening, not two.
/// A non-functional attachment (including a failed clear) fails closed.
pub(crate) fn probe_stencil(width: u32, height: u32) -> bool {
    let cpu = PROGRAMS.with_borrow_mut(|p| {
        p.get_or_insert_with(|| std::mem::ManuallyDrop::new(Programs::default())).cpu
    }).or_else(|| {
        let cpu = programs(CPU_VERTEX, false)?;
        PROGRAMS.with_borrow_mut(|p| p.as_mut().unwrap().cpu = Some(cpu));
        Some(cpu)
    });
    let Some(cpu) = cpu else { return false; };
    use mq::*;
    let ctx = unsafe { get_internal_gl() }.quad_context;
    let vertices = [vec3(-1., -1., 0.), vec3(3., -1., 0.), vec3(-1., 3., 0.)].map(|p|
        Vertex { position: p, uv: Vec2::ZERO, normal: Vec4::ZERO, color: [255; 4] });
    let vertex = ctx.new_buffer(BufferType::VertexBuffer, BufferUsage::Immutable, BufferSource::slice(&vertices));
    let index = ctx.new_buffer(BufferType::IndexBuffer, BufferUsage::Immutable, BufferSource::slice(&[0u16, 1, 2]));
    let resume = Resume { pipeline: cpu.probe_base, vertex, index, images: [TextureId::from_raw_id(RawId::OpenGl(0)); 3], depth_write: true };
    // Both clears and raster use the current target (including VitaGL's lazy
    // attachment allocation), before any real scene content has been drawn.
    restore(ctx, cpu, resume, 0);
    unsafe {
        gl::glClearColor(1., 1., 1., 1.);
        gl::glClearDepthf(1.);
        gl::glClearStencil(0);
        gl::glClear(gl::GL_COLOR_BUFFER_BIT | gl::GL_DEPTH_BUFFER_BIT | gl::GL_STENCIL_BUFFER_BIT);
    }
    let draw = Draw { group: 0, receiver: Receiver { flatten: Mat4::IDENTITY, square: vec4(0., 0., 4., 0.5) } };
    let data = draw.uniforms(Mat4::IDENTITY);
    for _ in 0..2 { draw_cpu_with(cpu.project, vertex, index, 3, &data, false); }
    let ctx = unsafe { get_internal_gl() }.quad_context;
    restore(ctx, cpu, resume, 0);
    let mut rgba = [0u8; 4];
    let good = unsafe {
        gl::glReadPixels(width as i32 / 2, height as i32 / 2, 1, 1,
            gl::GL_RGBA, gl::GL_UNSIGNED_BYTE, rgba.as_mut_ptr().cast());
        gl::glGetError() == 0 && rgba[..3].iter().all(|v| (124..=131).contains(v))
    };
    ctx.delete_buffer(vertex);
    ctx.delete_buffer(index);
    good
}

pub(crate) fn prewarm_skin() {
    if PROGRAMS.with_borrow_mut(|p| {
        std::mem::replace(&mut p.as_mut().expect("probed stencil").skin_attempted, true)
    }) { return; }
    let skin = programs(&super::retained::gpu_skin::shadow_vertex(), true).map(|p| p.project);
    PROGRAMS.with_borrow_mut(|p| p.as_mut().expect("probed stencil").skin = skin);
}

pub(super) fn mark(class: &'static str) {
    super::retained::count("silhouette_draws", 1);
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    crate::sim_maps::probe::draw_query::mark("shadow", class, 1, None, 0, None);
    #[cfg(not(all(feature = "sim_maps_probe", not(target_os = "vita"))))]
    let _ = class;
}

/// Headless OpenGL regression: inspect state immediately after the production
/// guard, before the next alpha, HUD, or portal command can hide any leak.
#[cfg(not(target_os = "vita"))]
pub(crate) fn check_pass_restore() -> anyhow::Result<()> {
    use mq::*;
    fn snapshot() -> Vec<i32> {
        // Both faces, enable flags, depth compare/mask, raster and blend
        // factors, program and the index binding. Named by their GL enums.
        let fields = [0x0B90, 0x0B92, 0x0B93, 0x0B94, 0x0B95, 0x0B96, 0x0B97, 0x0B98,
            0x8800, 0x8801, 0x8802, 0x8803, 0x8CA3, 0x8CA4, 0x8CA5,
            0x0B71, 0x0B72, 0x0B74, 0x0B44, 0x0B46, 0x0C11, 0x0BE2, 0x80C8, 0x80C9,
            0x80CA, 0x80CB, 0x8009, 0x883D, 0x8B8D, 0x8895, 0x8894];
        let mut state = Vec::new();
        for field in fields {
            let mut value = 0;
            unsafe { gl::glGetIntegerv(field, &mut value); }
            state.push(value);
        }
        let mut mask = [0i32; 4];
        unsafe { gl::glGetIntegerv(0x0C23, mask.as_mut_ptr()); }
        state.extend(mask);
        unsafe {
            let mut active = 0;
            gl::glGetIntegerv(0x84E0, &mut active); // GL_ACTIVE_TEXTURE
            for unit in 0..3 {
                gl::glActiveTexture(gl::GL_TEXTURE0 + unit);
                let mut texture = 0;
                gl::glGetIntegerv(0x8069, &mut texture); // GL_TEXTURE_BINDING_2D
                state.push(texture);
            }
            gl::glActiveTexture(active as u32);
        }
        state
    }
    let cpu = PROGRAMS.with_borrow(|p| p.as_ref().and_then(|p| p.cpu)).expect("probed stencil program");
    let ctx = unsafe { get_internal_gl() }.quad_context;
    let vertices = [vec3(-1., -1., 0.), vec3(3., -1., 0.), vec3(-1., 3., 0.)].map(|p|
        Vertex { position: p, uv: Vec2::ZERO, normal: Vec4::ZERO, color: [255; 4] });
    let vertex = ctx.new_buffer(BufferType::VertexBuffer, BufferUsage::Immutable, BufferSource::slice(&vertices));
    let other_vertex = ctx.new_buffer(BufferType::VertexBuffer, BufferUsage::Immutable, BufferSource::slice(&vertices));
    let index = ctx.new_buffer(BufferType::IndexBuffer, BufferUsage::Immutable, BufferSource::slice(&[0u16, 1, 2]));
    let other_index = ctx.new_buffer(BufferType::IndexBuffer, BufferUsage::Immutable, BufferSource::slice(&[2u16, 0, 1]));
    let images = [255, 170, 85].map(|v| ctx.new_texture_from_rgba8(1, 1, &[v, v, v, 255]));
    let other_images = [17, 34, 51].map(|v| ctx.new_texture_from_rgba8(1, 1, &[v, v, v, 255]));
    let incoming = ctx.new_shader(ShaderSource::Glsl {
        vertex: "#version 100\nattribute vec3 position; void main() { gl_Position = vec4(position, 1.0); }",
        fragment: "#version 100\nprecision mediump float; uniform sampler2D base_image, mask_image, detail_image; void main() { gl_FragColor = (texture2D(base_image, vec2(0.5)) + texture2D(mask_image, vec2(0.5)) + texture2D(detail_image, vec2(0.5))) / 3.0; }",
    }, ShaderMeta { images: ["base_image", "mask_image", "detail_image"].map(str::to_owned).to_vec(), uniforms: UniformBlockLayout { uniforms: vec![] } })?;
    let pipeline = ctx.new_pipeline(&[BufferLayout { stride: std::mem::size_of::<Vertex>() as i32, ..Default::default() }],
        &[VertexAttribute::new("position", VertexFormat::Float3)], incoming, PipelineParams {
            depth_write: true, depth_test: Comparison::Greater, cull_face: CullFace::Back,
            color_write: (true, false, true, false), ..Default::default()
        });
    let resume = Resume { pipeline, vertex, index, images, depth_write: true };
    restore(ctx, cpu, resume, 3);
    let expected = snapshot();
    anyhow::ensure!(expected[0] == 0 && expected[16] == 1, "invalid stencil/depth control");
    let draw = Draw { group: 0, receiver: Receiver { flatten: Mat4::IDENTITY, square: vec4(0., 0., 4., 0.5) } };
    for _ in 0..2 {
        let result = {
            let _guard = PassState::begin(resume);
            // A projection uses no samplers today. Deliberately change all
            // three through Miniquad to independently check their restoration.
            let ctx = unsafe { get_internal_gl() }.quad_context;
            ctx.apply_bindings_from_slice(&[other_vertex], other_index, &other_images);
            draw_cpu(other_vertex, other_index, 3, &draw.uniforms(Mat4::IDENTITY));
            snapshot()
        };
        anyhow::ensure!(result[0] == 1 && result[16] == 0, "stencil or read-only depth missing inside pass");
        let bindings = result.len() - 3;
        anyhow::ensure!(result[29..31].iter().zip(&expected[29..31]).all(|(a, b)| a != b)
            && result[bindings..].iter().zip(&expected[bindings..]).all(|(a, b)| a != b),
            "state fixture must replace both buffers and all three sampler bindings");
        anyhow::ensure!(snapshot() == expected, "silhouette leaked pipeline/buffer/depth/stencil state");
        anyhow::ensure!(unsafe { gl::glGetError() } == 0, "GL error in silhouette state check");
    }
    let ctx = unsafe { get_internal_gl() }.quad_context;
    for id in [vertex, other_vertex, index, other_index] { ctx.delete_buffer(id); }
    for id in images.into_iter().chain(other_images) { ctx.delete_texture(id); }
    ctx.delete_pipeline(pipeline);
    ctx.delete_shader(incoming);
    Ok(())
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

    fn draw_for(group: usize) -> Draw {
        Draw { group, receiver: Receiver { flatten: Mat4::IDENTITY, square: Vec4::ZERO } }
    }

    #[test]
    #[cfg(not(target_os = "vita"))]
    fn refused_silhouettes_publish_both_blob_batches_at_the_vertex_cap() {
        use super::super::{test_support, MAX_VERTICES};
        use crate::npc_shadow::{NpcShadows, MAX_BATCH_VERTICES};
        let world = World::fixture(&[(vec3(-512., -512., -10.), vec3(512., 512., 0.))]);
        let casters: Vec<_> = (0..crate::npc_shadow::MAX).map(|i| Caster {
            owner: Default::default(), feet: vec3(i as f32 * 8., 10., 0.), radius: 8.,
        }).collect();
        let mut npcs = NpcShadows::new();
        test_support::begin_direct(Vec3::ZERO, Vec3::Z, 0., Default::default());
        test_support::set_frame_vertices(MAX_VERTICES - FALLBACK_VERTICES - 4);
        assert!(arm_frame(Some(Vec3::ZERO)));
        let mesh = crate::mesh::Mesh::new(crate::mesh::MeshData {
            upload_identity: None, surface: None, texture: None,
            vertices: vec![Vertex::new(0., 0., 0., 0., 0., WHITE); 4], indices: vec![0, 1, 2, 0, 2, 3],
        });
        super::super::effect(&mesh, crate::materials::Blend::Alpha);
        let mut overflow = super::super::copy_mesh(&mesh);
        overflow.vertices.resize(FALLBACK_VERTICES, mesh.vertices[0]);
        super::super::effect(&overflow, crate::materials::Blend::Alpha);
        assert_eq!(test_support::frame_vertices(), MAX_VERTICES);
        let mut draws = vec![(Owner::Alice, draw_for(0)), (Owner::Npc(casters[0].owner), draw_for(1))];
        let refused = admit(&mut draws, |_| false);
        crate::lighting::with_fixture_shadow_texture(test_support::texture(7), || {
            publish_fallback(&mut |admitted| {
                assert!(!admitted.replaces(Owner::Npc(casters[0].owner)));
                npcs.draw(&world, Vec3::ZERO, &casters);
                if !admitted.replaces(Owner::Alice) { crate::lighting::shadow(&world, Vec3::ZERO, 22.); }
            }, &refused);
        });
        let result = test_support::snapshot();
        assert_eq!(result.vertices, MAX_VERTICES, "fallback consumes only the room reserved for it");
        assert_eq!(result.dropped, 1, "only the overflowing ordinary packet is dropped");
        assert_eq!(result.groups.len(), 3, "ordinary packet plus both fallback batches");
        for ((transparent, passes), count) in result.groups[1..].iter().zip([MAX_BATCH_VERTICES, crate::lighting::ShadowInput::VERTICES]) {
            assert!(*transparent);
            assert_eq!(passes.len(), 1);
            assert_eq!(passes[0].vertices.len(), count);
            assert_eq!(passes[0].indices.len(), count / crate::lighting::ShadowInput::VERTICES * 24 * 3);
        }
        test_support::end_frame();
    }

    #[test]
    fn culled_or_rejected_base_packets_do_not_replace_a_blob() {
        use super::super::retained::{BufferRange, shadow_stream};
        // Group 0 was culled. Group 1 lost its base upload, group 2 has a
        // dedicated base stream at slot 0, and group 3 has an effect offset.
        let ranges = [0..0, 0..1, 1..2, 2..3];
        let packets = [
            (1, 1, BufferRange { slot: 7, first: 0 }, (), false),
            (2, 0, BufferRange { slot: 0, first: 0 }, (), false),
            (3, 0, BufferRange { slot: 7, first: 9 }, (), false),
        ];
        let streams = |id| shadow_stream(&ranges, &packets, id).is_some();
        assert!(!streams(3), "an offset stream must not read indices from zero");
        let npc = Owner::Npc(Default::default());
        let mut draws = vec![(Owner::Alice, draw_for(0)), (npc, draw_for(1)), (npc, draw_for(2))];
        let missing = admit(&mut draws, streams);
        assert!(!missing.replaces(Owner::Alice), "body-space cull must leave a blob");
        assert!(!missing.replaces(npc), "only a complete base silhouette can replace a blob");
        assert!(draws.is_empty());
        draws.push((npc, draw_for(2)));
        let uploaded = admit(&mut draws, streams);
        assert!(uploaded.replaces(npc));
        assert_eq!(draws.len(), 1);
        draws.clear();
        assert!(!admit(&mut draws, streams).replaces(npc), "no previous-frame suppression");
    }

    #[test]
    fn co_located_entities_cannot_claim_each_others_blob() {
        let origin = vec3(5., 8., 13.);
        let a = Caster { owner: Default::default(), feet: origin, radius: 16. };
        let b = Caster { owner: Default::default(), ..a };
        let a_id = Owner::Npc(a.owner);
        let b_id = Owner::Npc(b.owner);
        let other_id = Owner::Npc(Default::default());
        assert_eq!(eligible_feet(a_id, None, &[a,b]), Some(origin));
        assert_eq!(eligible_feet(b_id, None, &[a,b]), Some(origin));
        assert_eq!(eligible_feet(b_id, None, &[a]), None);
        assert_eq!(eligible_feet(other_id, None, &[a,b]), None);
        let mut draws = vec![(a_id, draw_for(0)), (b_id, draw_for(1))];
        let admitted = admit(&mut draws, |group| group == 0);
        assert!(admitted.replaces(a_id));
        assert!(!admitted.replaces(b_id));
        assert!(!admitted.replaces(other_id));
        assert_eq!(draws.len(), 1);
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
