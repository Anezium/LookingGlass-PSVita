//! Linked camera apertures, with an independent PVS and a clipped remote view.
//! Original brush transforms own visibility; no gameplay or saved cast is added.
use crate::mesh::{Mesh, draw_mesh};
use super::*;
use crate::{
    interaction::vector,
    skeletal::{Animation, Definition, Skeleton, Transform},
    weapons::Prop,
};
use anyhow::ensure;
use macroquad::camera::Camera;

#[cfg(test)]
mod presentation_tests;
pub(crate) mod plan;

pub(crate) struct MirrorAlice<'a> {
    pub actor: &'a mut crate::character::Character,
    pub frame: &'a mut Option<crate::character::MirrorAliceFrame>,
    pub feet: Vec3,
    pub ghost: bool,
}

fn mirror_settings() -> (bool, bool) {
    #[cfg(feature = "vita_renderer")]
    let c = vita_renderer::config();
    #[cfg(not(feature = "vita_renderer"))]
    let c = crate::config_input::runtime_settings();
    (c.mirror_alice, c.render_draw_timing)
}

fn reflect_alice(enabled: bool, mirror: bool) -> bool {
    enabled && mirror
}

pub(super) struct Portal {
    pub surface: usize,
    model: usize,
    center: Vec3,
    normal: Vec3,
    destination: Vec3,
    forward: Vec3,
    mesh: Mesh,
    local: Vec<Vec3>,
    target: Option<RenderTarget>,
    #[cfg(not(test))]
    material: Material,
    #[cfg(test)]
    material: Option<Material>,
    ready: bool,
    /// Frames this aperture was planned without a refreshed remote view (DR-18 budget).
    age: u32,
    /// The target holds a remote view drawn since load.
    shown: bool,
    pupil: Option<Pupil>,
    mirror: bool,
    /// DR-18: the retained path draws a mirror with an ordinary projection and reads its
    /// target with `u = 1 - u`; the host path flips the projection instead.
    flip_u: bool,
    /// Remote views drawn into this aperture's target since load, and at the last log line.
    drawn: u32,
    logged: u32,
    logged_at: Option<std::time::Instant>,
    cat: Option<crate::npc::Puppet>,
    actor: Option<crate::level::ReflectionActor>,
    extra: Vec<(usize, Vec3, Quat)>,
    hide: Vec<usize>,
}
struct Pupil {
    art: Prop,
    path: Vec<Vec3>,
    speed: f32,
    scale: f32,
}
impl Pupil {
    fn load(
        assets: &mut Assets,
        map: &Bsp,
        world: &World,
        specs: &BTreeMap<String, texture::MaterialSpec>,
    ) -> Result<Self> {
        let actor = map
            .entities
            .iter()
            .find(|e| {
                e.get("classname")
                    .is_some_and(|s| s == "Characters_InsaneChild_Muzzle")
                    && e.get("target").is_some_and(|s| s == "t171")
            })
            .context("Missing school portal pupil")?;
        let mut path = Vec::new();
        let first = actor["target"].as_str();
        let mut name = first;
        loop {
            ensure!(path.len() < 16, "Portal pupil path does not close");
            let node = map
                .entities
                .iter()
                .find(|e| e.get("targetname").is_some_and(|s| s == name))
                .context("Missing portal pupil waypoint")?;
            let point = node
                .get("origin")
                .and_then(|s| vector(s))
                .context("Invalid pupil waypoint")?;
            path.push(
                world
                    .actor_footing(
                        point + Vec3::Z * 8.,
                        Vec3::Z * 30.,
                        vec3(16., 16., 30.),
                        64.,
                    )
                    .context("Portal pupil has no floor")?,
            );
            name = node.get("target").context("Broken portal pupil path")?;
            if name == first {
                break;
            }
        }
        let model = "c_insanechild_muzzle";
        let def = Definition::load(assets, &format!("models/{model}.tik"))?;
        let bones = Skeleton::parse(&assets.read(&format!("{}/{}", def.path, def.model))?)?
            .bones
            .len();
        let clip = Animation::parse(
            &assets.read(&format!("{}/{}", def.path, def.animations["walk"]))?,
            bones,
        )?;
        let scale = actor
            .get("scale")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1.);
        Ok(Self {
            art: Prop::load_animation(assets, model, "walk", specs)?,
            path,
            speed: clip.distance * def.scale * scale / clip.duration(),
            scale,
        })
    }
    fn pose(&self, time: f32) -> Transform {
        let segments = self
            .path
            .iter()
            .copied()
            .zip(self.path.iter().copied().cycle().skip(1))
            .map(|(a, b)| (a, b, a.distance(b)))
            .collect::<Vec<_>>();
        let total: f32 = segments.iter().map(|s| s.2).sum();
        let mut distance = (time.max(0.) * self.speed).rem_euclid(total.max(0.001));
        for (a, b, length) in segments {
            if distance <= length {
                let direction = b - a;
                return Transform {
                    translation: a.lerp(b, distance / length.max(0.001)),
                    rotation: Quat::from_rotation_z(direction.y.atan2(direction.x)),
                };
            }
            distance -= length;
        }
        Transform {
            translation: self.path[0],
            rotation: Quat::IDENTITY,
        }
    }
}

fn frame(forward: Vec3) -> Quat {
    let right = forward.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
    let up = right.cross(forward).normalize();
    Quat::from_mat3(&Mat3::from_cols(right, forward, up))
}

/// Replace the near plane by the destination aperture. This prevents the back
/// of the remote room from covering the view when the virtual eye is outside it.
fn clipped_projection(projection: Mat4, view: Mat4, plane: Vec4) -> Mat4 {
    let plane = view.inverse().transpose() * plane;
    let inverse = projection.inverse();
    // Choose the far corner in clip space. A mirror reverses the projection's
    // horizontal axis, so view-space signs select the opposite corner and can
    // invert the clipping volume at grazing angles.
    let clip_plane = inverse.transpose() * plane;
    let corner = inverse * vec4(clip_plane.x.signum(), clip_plane.y.signum(), 1., 1.);
    let scale = 2. / plane.dot(corner);
    let clip = plane * scale;
    let mut p = projection;
    p.x_axis.z = clip.x - p.x_axis.w;
    p.y_axis.z = clip.y - p.y_axis.w;
    p.z_axis.z = clip.z - p.z_axis.w;
    p.w_axis.z = clip.w - p.w_axis.w;
    p
}
/// Narrow the culling frustum to the projected aperture. Its rectangular
/// bound is conservative even for a non-rectangular aperture. When part of
/// the aperture crosses the virtual eye, retain the full clipped frustum.
fn aperture_culling_matrix(matrix: Mat4, points: impl Iterator<Item = Vec3>, guard: Vec2) -> Mat4 {
    let mut lo = Vec2::ONE;
    let mut hi = -Vec2::ONE;
    for point in points {
        let clip = matrix * point.extend(1.);
        if !clip.is_finite() || clip.w <= 0. { return matrix; }
        let p = (clip.truncate() / clip.w).truncate().clamp(-Vec2::ONE, Vec2::ONE);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    // The target is linearly sampled. Include an entire texel on either side
    // before clipping to the render target, including grazing pixel centers.
    lo = (lo - guard).max(-Vec2::ONE);
    hi = (hi + guard).min(Vec2::ONE);
    let span = hi - lo;
    if span.min_element() <= 0.0001 { return matrix; }
    let center = (hi + lo) * 0.5;
    Mat4::from_scale((Vec2::splat(2.) / span).extend(1.))
        * Mat4::from_translation((-center).extend(0.)) * matrix
}
const MIRROR_EDGE_LIMIT: usize = 12;

pub(crate) struct MirrorCull {
    matrix: Mat4,
    plane: Vec4,
    edges: [Vec4; MIRROR_EDGE_LIMIT],
    edge_count: usize,
}

/// Test only actual aperture edges with every vertex on their interior side.
/// Concave/disconnected meshes therefore retain a conservative convex bound.
/// If any vertex crosses the virtual eye, skip these optional side planes.
fn mirror_cull(matrix: Mat4, plane: Vec4, local: &[Vec3], indices: &[u16], origin: Vec3, rotation: Quat, guard: Vec2) -> MirrorCull {
    let mut cull = MirrorCull {
        matrix: aperture_culling_matrix(matrix, local.iter().map(|p| origin + rotation * *p), guard),
        plane, edges: [Vec4::ZERO; MIRROR_EDGE_LIMIT], edge_count: 0,
    };
    if local.len() > MIRROR_EDGE_LIMIT { return cull; }
    let mut points = [Vec2::ZERO; MIRROR_EDGE_LIMIT];
    let points = &mut points[..local.len()];
    for (out, &p) in points.iter_mut().zip(local) {
        let clip = matrix * (origin + rotation * p).extend(1.);
        if !clip.is_finite() || clip.w <= 0. { return cull; }
        *out = clip.truncate().truncate() / clip.w;
        if !out.is_finite() { return cull; }
    }
    let rows = matrix.transpose();
    for tri in indices.chunks_exact(3) {
        for (u, v) in [(0, 1), (1, 2), (2, 0)] {
            let a = points[tri[u] as usize];
            let b = points[tri[v] as usize];
            let edge = b - a;
            if edge.length_squared() < 1e-8 { continue; }
            let mut n = vec2(-edge.y, edge.x).normalize();
            let (mut lo, mut hi) = (0_f32, 0_f32);
            for &p in points.iter() {
                let d = n.dot(p - a);
                lo = lo.min(d);
                hi = hi.max(d);
            }
            if lo < -1e-5 && hi > 1e-5 { continue; }
            let remainder = if hi > -lo { -lo } else { n = -n; hi };
            let w = -n.dot(a) + remainder + n.abs().dot(guard) + 1e-5;
            cull.edges[cull.edge_count] = n.x * rows.x_axis + n.y * rows.y_axis + w * rows.w_axis;
            cull.edge_count += 1;
            if cull.edge_count == cull.edges.len() { return cull; }
        }
    }
    cull
}

impl MirrorCull {
    pub(crate) fn excludes(&self, lo: Vec3, hi: Vec3) -> bool {
        if !lo.is_finite() || !hi.is_finite() || !lo.cmple(hi).all() { return false; }
        // Explicit physical half-space, independent of the oblique projection
        // and of the retained path's horizontal flip at read-back.
        let excludes = |plane: Vec4| {
            let n = plane.truncate();
            let support = Vec3::select(n.cmpge(Vec3::ZERO), hi, lo);
            let distance = n.dot(support) + plane.w;
            let slack = 128. * f32::EPSILON * (n.abs().dot(support.abs()) + plane.w.abs() + 1.);
            distance < -slack
        };
        excludes(self.plane) || super::aabb_outside_matrix(self.matrix, lo, hi)
            || self.edges[..self.edge_count].iter().copied().any(excludes)
    }
}

struct View {
    matrix: Mat4,
    target: RenderTarget,
}
impl Camera for View {
    fn matrix(&self) -> Mat4 {
        self.matrix
    }
    fn depth_enabled(&self) -> bool {
        true
    }
    fn render_pass(&self) -> Option<RenderPass> {
        Some(self.target.render_pass.clone())
    }
    fn viewport(&self) -> Option<(i32, i32, i32, i32)> {
        None
    }
}

/// The remote projection's near plane. The oblique aperture plane replaces it in the final
/// matrix, so this only keeps the unclipped projection well conditioned (DR-18).
const REMOTE_NEAR: f32 = 4.;

/// True when a target read must invert V: the pinned vitaGL stores framebuffer rows top
/// first. Same rule as the upscale, the sky cube and the sky-room copy.
fn invert_target_v() -> bool {
    #[cfg(feature = "vita_renderer")]
    {
        target_inverts_v(cfg!(target_os = "vita"), &vita_renderer::config().scaled_target)
    }
    #[cfg(not(feature = "vita_renderer"))]
    {
        cfg!(target_os = "vita")
    }
}
#[cfg_attr(not(feature = "vita_renderer"), allow(dead_code))]
fn target_inverts_v(vita: bool, scaled_target: &str) -> bool {
    vita != (scaled_target == "direct_flip")
}
/// The aperture shader's `Flip` uniform: x mirrors U, y inverts V.
fn aperture_flip(flip_u: bool, invert_v: bool) -> Vec2 {
    vec2(f32::from(u8::from(flip_u)), f32::from(u8::from(invert_v)))
}

/// Aperture target parameters. On Vita the target matches the sky cube and sky room:
/// `sample_count: 0` gives one colour texture and no resolve framebuffer, so miniquad's
/// `delete_render_pass` frees everything on map unload and no blit runs at each pass end.
/// The Vita main 3D target takes vitaGL's own depth buffer (`scale.rs`); the aperture does
/// the same instead of a 16-bit depth texture.
fn target_params(vita: bool) -> RenderTargetParams {
    if vita {
        RenderTargetParams { sample_count: 0, depth: false }
    } else {
        RenderTargetParams { depth: true, ..Default::default() }
    }
}

/// Allocate one offscreen aperture target and check that its framebuffer is complete
/// (DR-18). An incomplete target is dropped, so the aperture stays undrawn.
fn allocate(width: u32, height: u32) -> Option<RenderTarget> {
    let target = render_target_ex(width, height, target_params(cfg!(target_os = "vita")));
    let status = unsafe {
        let mut gl = get_internal_gl();
        gl.flush();
        gl.quad_context
            .begin_pass(Some(target.render_pass.raw_miniquad_id()), macroquad::miniquad::PassAction::Nothing);
        let status = macroquad::miniquad::gl::glCheckFramebufferStatus(0x8D40);
        gl.quad_context.end_render_pass();
        status
    };
    if status != 0x8CD5 {
        eprintln!(
            "[lg/camera-portal] warning: {width}x{height} offscreen target incomplete status={status:#x}; skipping this view"
        );
        return None;
    }
    println!("[lg/portal] target {width}x{height} status={status:#x} complete");
    target.texture.set_filter(FilterMode::Linear);
    Some(target)
}

/// Load the map's camera apertures. `retained` is the Vita retained world (DR-18): each
/// aperture gets its budget target here, at load. Its world pipelines fix their face
/// culling, so a mirror is drawn with an ordinary projection and read back with U flipped.
pub(super) fn load(
    assets: &mut Assets,
    name: &str,
    map: &Bsp,
    world: &World,
    specs: &BTreeMap<String, texture::MaterialSpec>,
    retained: bool,
) -> Result<Vec<Portal>> {
    let mut portals = Vec::new();
    for aperture in plan::discover(name, map, specs)? {
        let material = crate::frame_profile::load_material(
            ShaderSource::Glsl {
                vertex: VERTEX,
                fragment: FRAGMENT,
            },
            MaterialParams {
                pipeline_params: PipelineParams {
                    depth_test: Comparison::LessOrEqual,
                    depth_write: true,
                    ..Default::default()
                },
                uniforms: vec![UniformDesc::new("Flip", UniformType::Float2)],
                ..Default::default()
            },
        )?;
        let pupil = if aperture.pupil {
            Some(Pupil::load(assets, map, world, specs)?)
        } else {
            None
        };
        let cat = if aperture.cat { Some(crate::npc::Puppet::load(assets,"c_cheshire", &["sit_talk1"],specs)?) } else {None};
        portals.push(Portal {
            cat, actor: None,
            surface: aperture.surface,
            model: aperture.model,
            center: aperture.center,
            normal: aperture.normal,
            destination: aperture.destination,
            forward: aperture.forward,
            local: aperture.local.clone(),
            mesh: Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                vertices: aperture
                    .local
                    .iter()
                    .map(|v| Vertex::new(v.x, v.y, v.z, 0., 0., WHITE))
                    .collect(),
                indices: aperture.indices,
                texture: None,
            }),
            target: if retained {
                let (width, height) = plan::budget_target(screen_width() / screen_height());
                allocate(width, height)
            } else {
                None
            },
            #[cfg(not(test))]
            material,
            #[cfg(test)]
            material: Some(material),
            ready: false,
            age: 0,
            shown: false,
            pupil, mirror: aperture.mirror, flip_u: plan::retained_flip_u(aperture.mirror, retained),
            drawn: 0, logged: 0, logged_at: None, extra: vec![], hide: vec![],
        });
    }
    if retained {
        let (width, height) = plan::budget_target(screen_width() / screen_height());
        println!(
            "[lg/portal] loaded map={name} apertures={} remote={} mirrors={} targets={} size={width}x{height} depth={} invert_v={}",
            portals.len(),
            portals.iter().filter(|p| !p.mirror).count(),
            portals.iter().filter(|p| p.mirror).count(),
            portals.iter().filter(|p| p.target.is_some()).count(),
            if cfg!(target_os = "vita") { "vitagl" } else { "texture" },
            invert_target_v(),
        );
    }
    Ok(portals)
}

impl Portal {
    fn transform(&self, transforms: &[(usize, Vec3, Quat)]) -> Option<(Vec3, Quat)> {
        plan::transform(self.model, transforms)
    }
    pub(super) fn view(&self) -> plan::ApertureView<'_> {
        plan::ApertureView {
            surface: self.surface,
            model: self.model,
            center: self.center,
            normal: self.normal,
            destination: self.destination,
            forward: self.forward,
            mirror: self.mirror,
            local: &self.local,
        }
    }
    pub(super) fn draw(&mut self, camera: Vec3, transforms: &[(usize, Vec3, Quat)]) {
        if !self.ready {
            return;
        }
        let Some((origin, rotation)) = self.transform(transforms) else {
            return;
        };
        if (camera - origin - rotation * self.center).dot(rotation * self.normal) <= 0. {
            return;
        }
        for (v, p) in self.mesh.vertices.iter_mut().zip(&self.local) {
            v.position = origin + rotation * *p;
        }
        self.mesh.texture = self.target.as_ref().map(|t| t.texture.clone());
        let material = &self.material;
        #[cfg(test)]
        let material = material.as_ref().expect("portal fixture cannot draw");
        material.set_uniform("Flip", aperture_flip(self.flip_u, invert_target_v()));
        gl_use_material(material);
        crate::sim_maps::count("imm_camera_portal", 1);
        draw_mesh(&self.mesh);
        gl_use_default_material();
    }
}

impl Scene {
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) async fn show_transition_portal(&mut self, world: &World, capture: &std::path::Path) -> Result<()> {
        let portal = self.camera_portals.iter().find(|p| p.model == 0)
            .or_else(|| self.camera_portals.first()).context("Host transition fixture needs a portal")?;
        let transforms: Vec<_> = self.map.models.iter().enumerate().skip(1).map(|(model,_)| {
            let origin = self.map.entities.iter().find(|e| e.get("model").is_some_and(|s| s==&format!("*{model}")))
                .and_then(|e|e.get("origin")).and_then(|s|vector(s)).unwrap_or(Vec3::ZERO);
            (model,origin,Quat::IDENTITY)
        }).collect();
        let (origin,rotation)=portal.transform(&transforms).context("Portal brush transform")?;
        let center = origin + rotation * portal.center;
        let normal = portal.normal;
        let camera = Camera3D {
            position: center + normal * 200., target: center,
            up: if normal.dot(Vec3::Z).abs() > 0.95 { Vec3::Y } else { Vec3::Z },
            fovy: 60_f32.to_radians(), z_near: 0.1, z_far: 30000., ..Default::default()
        };
        set_camera(&camera);
        clear_background(BLACK);
        self.prepare_camera_portals(world, &camera, 0., true, &transforms);
        let ready = self.camera_portals.iter().filter(|p| p.ready && p.target.is_some()).count();
        ensure!(ready > 0, "Host portal was not rendered");
        crate::render_fx::begin_view(&camera, 0., &self.atmosphere, true);
        self.draw(camera.position, 0., true, false, &transforms);
        self.draw(camera.position, 0., true, true, &transforms);
        crate::render_fx::finish();
        set_default_camera();
        crate::viewer::save_capture(capture)?;
        next_frame().await;
        println!("TRANSITION_PORTAL_ON_SCREEN ready={ready}");
        Ok(())
    }
    pub(crate) fn check_reflection_culled(&self) -> Result<()> {
        ensure!(self.camera_portals.iter().all(|p| !p.mirror || !p.ready),
            "Hidden mirror still prepared a reflection");
        println!("PASS hidden mirror skipped");
        Ok(())
    }
    pub(crate) fn check_reflection_pixels(&self) -> Result<()> {
        unsafe { {
                #[cfg(target_os = "vita")]
                let _flush_profile = crate::frame_profile::span("gl_flush");
                get_internal_gl().flush();
            } }
        let mirrors: Vec<_> = self.camera_portals.iter().filter(|p| p.mirror && p.ready).collect();
        ensure!(!mirrors.is_empty(), "Visible mirror was not prepared");
        for p in mirrors {
            let frame = p.target.as_ref().unwrap().texture.get_texture_data();
            let lit = frame.bytes.chunks_exact(4).filter(|p| p[..3].iter().any(|&v| v > 8)).count();
            ensure!(lit > 3000, "Reflected room disappeared: {lit} lit pixels");
            println!("PASS mirror reflected room: {lit} lit pixels");
        }
        Ok(())
    }
    pub fn set_reflection_actor(&mut self, actor: Option<crate::level::ReflectionActor>) {
        for p in &mut self.camera_portals { p.actor = actor; }
    }
    pub fn set_reflection(&mut self, extra: Vec<(usize, Vec3, Quat)>, hide: Vec<usize>) {
        self.set_reflection_lists(&extra, &hide);
    }
    pub(super) fn set_reflection_lists(&mut self, extra: &[(usize, Vec3, Quat)], hide: &[usize]) {
        for portal in self.camera_portals.iter_mut().filter(|p| p.mirror) {
            portal.extra = extra.to_vec();
            portal.hide = hide.to_vec();
        }
    }
    /// Prepare visible, one-level portal views before beginning the main frame's
    /// transparency queue. No main-view sky, lights or camera state is inherited.
    /// Portal lighting still queries collision World during its offscreen view.
    /// Until those selections are captured, even an invisible portal is fenced.
    pub(crate) fn snapshot_portals_fenced(&self) -> bool { !self.camera_portals.is_empty() }
    pub fn prepare_camera_portals(
        &mut self,
        world: &World,
        camera: &Camera3D,
        time: f32,
        fullbright: bool,
        transforms: &[(usize, Vec3, Quat)],
    ) {
        self.prepare_camera_portals_with_alice(world, camera, time, fullbright, transforms, None, None);
    }

    pub(crate) fn prepare_camera_portals_with_alice(
        &mut self,
        world: &World,
        camera: &Camera3D,
        time: f32,
        fullbright: bool,
        transforms: &[(usize, Vec3, Quat)],
        frame_id: Option<u64>,
        mut alice: Option<MirrorAlice<'_>>,
    ) {
        if self.camera_portals.is_empty() {
            return;
        }
        let (mirror_alice, measure) = mirror_settings();
        let cluster = self.map.visibility.cluster(camera.position, &self.map.planes);
        let faces = self.face_mask_cache.faces(&self.map.visibility, cluster);
        let aspect = camera.aspect.unwrap_or(screen_width() / screen_height());
        // The Vita budget target (DR-18) holds one low-resolution remote view;
        // the host path keeps its historical screen-sized view.
        let target = if cfg!(target_os = "vita") {
            plan::budget_target(aspect)
        } else {
            let width = screen_width().min(1024.) as u32;
            (width, (width as f32 / aspect).round().max(1.) as u32)
        };
        let mut portals = std::mem::take(&mut self.camera_portals);
        let plans = {
            let views: Vec<_> = portals.iter().map(Portal::view).collect();
            plan::plan(&views, camera, transforms, faces.as_deref(), aspect, target, 0)
        };
        for portal in &mut portals {
            portal.ready = false;
        }
        // On the retained world the remote view goes through the retained renderer, which
        // binds its 3D pass to the aperture target while the redirect is set.
        #[cfg(feature = "vita_renderer")]
        let mut retained = self.retained.take();
        #[cfg(feature = "vita_renderer")]
        let budget = retained.is_some();
        #[cfg(not(feature = "vita_renderer"))]
        let budget = false;
        // DR-18 per-frame budget: one remote view a frame, the oldest first. The other
        // visible apertures keep showing the last view their target holds.
        let chosen = if budget {
            for planned in &plans {
                let portal = &mut portals[planned.aperture];
                portal.age = portal.age.saturating_add(1);
                portal.ready = portal.shown && portal.target.is_some();
            }
            plans
                .iter()
                .filter(|p| portals[p.aperture].target.is_some())
                .max_by_key(|p| portals[p.aperture].age)
                .map(|p| p.aperture)
        } else {
            None
        };
        for planned in plans {
            if budget && Some(planned.aperture) != chosen {
                if measure && planned.mirror {
                    if let Some(frame) = frame_id {
                        let surface = portals[planned.aperture].surface;
                        println!("[lg/portal] mirror_alice frame={frame} surface={surface} refreshed=false draws=0 vertices=0");
                    }
                }
                continue;
            }
            let portal = &mut portals[planned.aperture];
            let (width, height) = planned.target;
            // The retained path keeps the target it allocated at load, whatever its size.
            if !budget && portal.target.as_ref().is_none_or(|t| {
                t.texture.width() as u32 != width || t.texture.height() as u32 != height
            }) {
                // A refused offscreen allocation leaves this aperture undrawn instead of
                // ending the frame; the remaining set continues.
                portal.target = allocate(width, height);
                if portal.target.is_none() {
                    continue;
                }
            }
            let eye = planned.eye;
            let direction = planned.direction;
            let view = Mat4::look_at_rh(eye, eye + direction, planned.up);
            let near = if budget { camera.z_near.max(REMOTE_NEAR) } else { 0.1 };
            let mut projection = Mat4::perspective_rh_gl(camera.fovy, aspect, near, super::draw_distance_far(camera.z_far));
            if planned.mirror && !portal.flip_u { projection.x_axis.x = -projection.x_axis.x; }
            let view = View {
                matrix: clipped_projection(projection, view, planned.plane) * view,
                target: portal.target.as_ref().unwrap().clone(),
            };
            set_camera(&view);
            clear_background(BLACK);
            let add_alice = reflect_alice(mirror_alice, planned.mirror) && alice.is_some();
            // Legacy apertures keep their historical atmosphere. Retained
            // mirrors already draw world geometry with this room's atmosphere.
            let default_atmosphere = Atmosphere::default();
            crate::lighting::select(Vec::new(), eye, world);
            crate::render_fx::begin(eye, direction, time, &default_atmosphere, fullbright);
            crate::render_fx::set_projection(view.matrix);
            let reflected:Vec<_> = transforms.iter().filter(|t| !planned.mirror || !portal.hide.contains(&t.0)).cloned().chain(portal.extra.iter().cloned()).collect();
            #[cfg(feature = "vita_renderer")]
            if let Some(renderer) = retained.as_mut() {
                crate::sim_maps::count("vita_camera_portal_views", 1);
                vita_renderer::redirect_3d_pass(Some(view.target.render_pass.raw_miniquad_id()));
                let remote = vita_renderer::RemoteView { pvs: planned.pvs, own_atmosphere: planned.mirror };
                renderer.draw_remote(self, eye, remote, time, fullbright, &reflected);
                vita_renderer::redirect_3d_pass(None);
            }
            if !budget {
                self.bind_atlas();
                for m in &self.bound_materials {
                    default_atmosphere.apply(m, eye);
                    m.set_uniform("Fullbright", if fullbright { 1_f32 } else { 0. });
                    m.set_uniform("SkyFade", 0_f32);
                }
                let cluster = self
                    .map
                    .visibility
                    .cluster(planned.pvs, &self.map.planes);
                let mut context = DrawContext {
                    enabled: self.optimize,
                    required_pvs: true,
                    faces: self.face_mask_cache.faces(&self.map.visibility, cluster),
                    cluster,
                    visibility: &self.map.visibility,
                    stats: DrawStats::default(),
                };
                for b in self.batches.iter_mut().filter(|b| !b.sky) {
                    let t = b.model.and_then(|model| reflected.iter().find(|t| t.0 == model));
                    if b.model.is_some() && t.is_none() {
                        continue;
                    }
                    draw_batch(
                        b,
                        &self.materials,
                        eye,
                        time,
                        t,
                        Vec3::ZERO,
                        false,
                        &mut context,
                    );
                }
            }
            if let Some(pupil) = &mut portal.pupil {
                pupil
                    .art
                    .draw_frame(pupil.pose(time), pupil.scale, fullbright, time, true);
            }
            if let (Some(cat), Some(actor)) = (&mut portal.cat, portal.actor) {
                cat.atmosphere(&default_atmosphere,eye);
                cat.draw_dissolving("sit_talk1",actor.time,true,actor.pose,1.,fullbright,1.-actor.alpha);
            }
            let mut admitted = false;
            if let Some(alice) = alice.as_mut().filter(|_| add_alice) {
                let atmosphere = if budget { &self.atmosphere } else { &default_atmosphere };
                let (origin, rotation) = portal.transform(transforms).expect("planned aperture transform");
                let size = view.target.texture.size();
                let culling = mirror_cull(view.matrix, planned.plane, &portal.local, &portal.mesh.indices,
                    origin, rotation, Vec2::splat(2.) / size);
                admitted = alice.actor.admit_mirror(alice.feet, alice.frame, &culling);
                if admitted {
                    crate::render_fx::set_projection(culling.matrix);
                    // The legacy model pipelines are double sided. The retained
                    // target keeps ordinary winding and reflects U at read-back.
                    crate::render_fx::draw_mirror_alice(atmosphere, measure && frame_id.is_some(), || {
                        crate::weapons::with_mirror_cull(culling, || {
                            alice.actor.draw_mirror(alice.feet, fullbright, alice.ghost,
                                alice.frame.as_mut().expect("admitted mirror actor"), eye);
                        });
                    });
                    crate::render_fx::set_projection(view.matrix);
                }
            }
            crate::render_fx::finish();
            if measure && planned.mirror {
                if let Some(frame) = frame_id {
                    let cost = crate::render_fx::take_mirror_alice_submissions();
                    println!("[lg/portal] mirror_alice frame={frame} surface={} refreshed=true admitted={admitted} draws={} vertices={} skin_jobs={} skin_vertices={} prop_updates={} uniforms={} upload_bytes={}",
                        portal.surface, cost.draws, cost.vertices, cost.skin_jobs, cost.skin_vertices,
                        cost.prop_updates, cost.uniform_writes, cost.upload_bytes);
                }
            }
            gl_use_default_material();
            portal.ready = true;
            portal.age = 0;
            portal.shown = true;
            portal.drawn = portal.drawn.saturating_add(1);
        }
        if budget {
            log_views(&mut portals);
        }
        // The main view draws into the scaled 3D target again, as the frame set it up.
        #[cfg(feature = "vita_renderer")]
        {
            self.retained = retained;
            vita_renderer::set_3d_camera(camera);
        }
        #[cfg(not(feature = "vita_renderer"))]
        set_camera(camera);
        self.camera_portals = portals;
    }
}

const VERTEX: &str = r#"#version 100
attribute vec3 position;
uniform mat4 Model;
uniform mat4 Projection;
varying highp vec4 screenPosition;
void main() { gl_Position=Projection*Model*vec4(position,1.0); screenPosition=gl_Position; }
"#;
// `Flip.x` mirrors U (retained mirror), `Flip.y` inverts V (Vita target rows top first).
// Plain arithmetic instead of `mix` with a vector weight, which has no device precedent
// on the Vita shader compiler. Each component of `Flip` is 0.0 or 1.0.
const FRAGMENT: &str = r#"#version 100
precision mediump float;
uniform sampler2D Texture;
uniform vec2 Flip;
varying highp vec4 screenPosition;
void main() {
    highp vec2 uv = screenPosition.xy / screenPosition.w * 0.5 + 0.5;
    uv = uv + Flip * (1.0 - 2.0 * uv);
    gl_FragColor = vec4(texture2D(Texture, uv).rgb, 1.0);
}
"#;

/// DR-18 device proof without the profiler: one line when an aperture draws its first remote
/// view, then at most one line every few seconds per aperture while views keep drawing.
/// Silent while nothing draws.
fn log_views(portals: &mut [Portal]) {
    const PERIOD: std::time::Duration = std::time::Duration::from_secs(5);
    let now = std::time::Instant::now();
    for p in portals.iter_mut().filter(|p| p.drawn != p.logged) {
        if p.logged_at.is_some_and(|t| now.duration_since(t) < PERIOD) {
            continue;
        }
        println!(
            "[lg/portal] views surface={} kind={} drawn={} new={}",
            p.surface,
            if p.mirror { "mirror" } else { "remote" },
            p.drawn,
            p.drawn - p.logged,
        );
        p.logged = p.drawn;
        p.logged_at = Some(now);
    }
}

/// Staged host evidence. The flag and world renderer come from the normal
/// config, so separate processes exercise the same path as play.
#[cfg(not(target_os = "vita"))]
pub(crate) async fn check_mirror_alice(assets: &mut Assets, out: &std::path::Path) -> Result<()> {
    let (enabled, _) = mirror_settings();
    for name in ["hatter1", "keep"] {
        let Loaded { mut scene, world } = Scene::load(assets, name)?;
        let registration = crate::levels::serving(name, None).next().context("missing mirror visit")?;
        let level = (registration.load)(assets, &scene.map, name, None)?;
        let transforms = level.transforms();
        let (extra, hide) = level.reflection();
        scene.set_reflection(extra, hide);
        scene.set_reflection_actor(level.reflection_actor());
        if let Some(origin) = level.sky_origin() { scene.set_sky_origin(origin); }

        let portal = scene.camera_portals.iter().find(|p| p.mirror && p.transform(&transforms).is_some())
            .context("missing planar mirror with a brush transform")?;
        let (origin, rotation) = portal.transform(&transforms).unwrap();
        let center = origin + rotation * portal.center;
        let normal = rotation * portal.normal;
        let right = normal.cross(Vec3::Z).normalize();
        let surface = portal.surface;
        let camera = Camera3D {
            position: center + normal * 292. - right * 58.,
            target: center - Vec3::Z * 10.,
            up: Vec3::Z,
            fovy: 62_f32.to_radians(), z_near: 2., z_far: 20000.,
            ..Default::default()
        };
        let start = center + normal * 110. + right * 44.;
        let feet = world.actor_footing(start, Vec3::Z * 20., Vec3::splat(18.), 160.)
            .or_else(|| world.actor_footing(start - Vec3::Z * 35., Vec3::Z * 20., Vec3::splat(18.), 160.))
            .unwrap_or(start - Vec3::Z * 32.);
        let aim = -normal;
        let mut alice = crate::character::Character::load(assets)?;
        for (case_index, (case, feet, weapon)) in [
            ("held", feet, 1),
            ("unarmed", feet, crate::weapons::UNARMED),
            ("outside", feet + right * 1200., 1),
        ].into_iter().enumerate() {
            let mut player = crate::movement::Player::new(feet);
            player.grounded = true;
            alice.reset(&player, aim.y.atan2(aim.x));
            let context = crate::combat::Context { world: &world, targets: &[] };
            for _ in 0..96 {
                alice.update(1. / 120., &player, false,
                    crate::weapons::WeaponInput { selected: weapon, aim, ..Default::default() }, &context);
            }
            let frozen = serde_json::to_vec(&alice.snapshot())?;
            for sample in 0..2 {
                clear_background(BLACK);
                #[cfg(feature = "vita_renderer")]
                vita_renderer::prepare_3d(BLACK);
                let mut frame = None;
                scene.prepare_camera_portals_with_alice(&world, &camera, 0., false, &transforms,
                    Some((case_index * 2 + sample) as u64),
                    Some(MirrorAlice { actor: &mut alice, frame: &mut frame, feet, ghost: false }));
                ensure!(scene.camera_portals.iter().any(|p| p.surface == surface && p.ready),
                    "{name}: staged mirror did not draw");
                crate::lighting::select(Vec::new(), camera.position, &world);
                scene.begin_fx_view(&camera, 0., false, true);
                scene.draw(camera.position, 0., false, false, &transforms);
                alice.atmosphere(&scene.atmosphere, camera.position);
                alice.draw_ghost_in_frame(feet, false, false, frame.as_mut());
                super::depth_read_only(|| scene.draw(camera.position, 0., false, true, &transforms));
                scene.finish_fx(true);
                set_default_camera();
                #[cfg(feature = "vita_renderer")]
                vita_renderer::present_3d();
                crate::viewer::save_capture(&out.join(format!("{name}-{case}.png")))?;
                next_frame().await;
            }
            ensure!(serde_json::to_vec(&alice.snapshot())? == frozen, "{name}: rendering changed Alice's pose or simulation");
            println!("PASS mirror Alice map={name} case={case} enabled={enabled} surface={surface} eye={:?} target={:?} feet={feet:?}",
                camera.position, camera.target);
        }
        if name == "hatter1" && std::env::var_os("LOOKING_GLASS_CHECK_MIRROR_INTEGRATION").is_some() {
            let mut player = crate::movement::Player::new(feet);
            player.grounded = true;
            alice.reset(&player, aim.y.atan2(aim.x));
            // Reuse the same world pose for both main-view admissions. The
            // tight-camera case deliberately omits the body, as the viewer does.
            let context = crate::combat::Context { world: &world, targets: &[] };
            for _ in 0..96 {
                alice.update(1. / 120., &player, false,
                    crate::weapons::WeaponInput { selected: 1, aim, ..Default::default() }, &context);
            }
            let mut reference = None;
            for draw_main in [false, true] {
                clear_background(BLACK);
                #[cfg(feature = "vita_renderer")]
                vita_renderer::prepare_3d(BLACK);
                let mut frame = None;
                scene.prepare_camera_portals_with_alice(&world, &camera, 0., false, &transforms,
                    Some(10 + u64::from(draw_main)),
                    Some(MirrorAlice { actor: &mut alice, frame: &mut frame, feet, ghost: false }));
                ensure!(frame.as_ref().is_some_and(|f| f.reflected_body_skinned()) == enabled,
                    "main-view admission controlled the reflected body skin");
                let mirror = scene.camera_portals.iter().find(|p| p.surface == surface && p.ready)
                    .and_then(|p| p.target.as_ref()).context("integration mirror not ready")?;
                let pixels = mirror.texture.get_texture_data().bytes;
                if let Some(previous) = &reference {
                    ensure!(previous == &pixels, "mirror pixels depended on main-view body admission");
                } else {
                    reference = Some(pixels);
                }
                crate::lighting::select(Vec::new(), camera.position, &world);
                scene.begin_fx_view(&camera, 0., false, true);
                #[cfg(feature = "vita_renderer")]
                let silhouette = crate::render_fx::silhouette::arm(draw_main.then_some(feet));
                scene.draw(camera.position, 0., false, false, &transforms);
                if draw_main {
                    alice.atmosphere(&scene.atmosphere, camera.position);
                    alice.draw_ghost_in_frame(feet, false, false, frame.as_mut());
                }
                super::depth_read_only(|| scene.draw(camera.position, 0., false, true, &transforms));
                #[cfg(feature = "vita_renderer")]
                if silhouette {
                    use crate::render_fx::silhouette::{Admitted, Owner};
                    crate::render_fx::silhouette::prepare(&world, &[]);
                    scene.finish_retained_fx(true, Some(&mut |admitted: &Admitted| {
                        if !draw_main { assert!(!admitted.replaces(Owner::Alice)); }
                    }));
                } else {
                    scene.finish_fx(true);
                }
                #[cfg(not(feature = "vita_renderer"))]
                scene.finish_fx(true);
                set_default_camera();
                #[cfg(feature = "vita_renderer")]
                vita_renderer::present_3d();
                crate::viewer::save_capture(&out.join(format!("hatter1-main-{draw_main}.png")))?;
                next_frame().await;
            }
            println!("PASS reflected body independent of main-camera admission (enabled={enabled})");
            check_mirror_prop_edge(assets)?;
        }
    }
    Ok(())
}

#[cfg(not(target_os = "vita"))]
fn check_mirror_prop_edge(assets: &mut Assets) -> Result<()> {
    // The triangular test glass distinguishes its sloping edge from the
    // broad rectangular scissor. Use actual held TAN bounds, not a point.
    let glass = [vec3(-0.9, -0.9, 0.), vec3(0.9, -0.9, 0.), vec3(-0.9, 0.9, 0.)];
    let guard = Vec2::splat(0.002);
    let make = |indices: &[u16]| mirror_cull(Mat4::IDENTITY, Vec4::W, &glass, indices,
        Vec3::ZERO, Quat::IDENTITY, guard);
    let aperture = make(&[0, 1, 2]);
    let rectangular = make(&[]);
    let specs = texture::read_materials(assets)?;
    let prop = Prop::load(assets, &format!("w_{}", crate::inventory::WEAPONS[0].0), &specs)?;
    let pose = |x| Transform { translation: vec3(x, x, 0.), rotation: Quat::IDENTITY };
    let scale = 0.004;
    let admitted = |x| prop.may_reflect(pose(x), scale, &aperture);
    ensure!(admitted(-0.2) && !admitted(0.2) && prop.may_reflect(pose(0.2), scale, &rectangular),
        "sloping glass edge did not independently reject the held prop");
    let (mut inside, mut outside) = (-0.2, 0.2);
    for _ in 0..14 {
        let x = (inside + outside) * 0.5;
        if admitted(x) { inside = x; } else { outside = x; }
    }
    ensure!(admitted(inside) && !admitted(outside), "edge-straddling held prop was lost");
    println!("PASS held prop straddles the aperture edge (inside={inside:.5}, outside={outside:.5})");
    Ok(())
}

pub async fn check(assets: &mut Assets) -> Result<()> {
    let Loaded { mut scene, mut world } = Scene::load(assets, "fortress1")?;
    ensure!(
        scene
            .camera_portals
            .iter()
            .any(|p| p.model == 10 && p.pupil.is_some()),
        "School camera portal missing"
    );
    let mut fortress = crate::fortress::Fortress::load(assets, &scene.map, true)?;
    fortress.state.shutters = true;
    for (label, dx, time) in [("center", 0., 0.), ("left", -140., 3.), ("right", 140., 6.)] {
        let mut state = serde_json::to_value(fortress.snapshot())?;
        state["age"] = time.into();
        fortress.restore(&serde_json::from_value(state)?, &scene.map)?;
        let transforms: Vec<_> = fortress.transforms().collect();
        let (_, origin, rotation) = transforms
            .iter()
            .find(|t| t.0 == 10)
            .context("Window hidden")?;
        let center = *origin + *rotation * vec3(0., 6., 0.);
        let camera = Camera3D {
            position: center + *rotation * vec3(dx, 420., 24.),
            target: center,
            up: Vec3::Z,
            fovy: 60_f32.to_radians(),
            z_near: 2.,
            z_far: 30000.,
            ..Default::default()
        };
        let portal = scene.camera_portals.iter().find(|p| p.model == 10).unwrap();
        let bounds = portal
            .local
            .iter()
            .map(|p| {
                let v = camera.matrix() * (*origin + *rotation * *p).extend(1.);
                vec2(
                    (v.x / v.w * 0.5 + 0.5) * screen_width(),
                    (v.y / v.w * 0.5 + 0.5) * screen_height(),
                )
            })
            .fold(
                (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
                |(lo, hi), p| (lo.min(p), hi.max(p)),
            );
        let mut samples = Vec::new();
        for mode in 0..5 {
            if mode == 4 {
                let state = serde_json::to_vec(&fortress.snapshot())?;
                Loaded { scene, world } = Scene::load(assets, "fortress1")?;
                fortress.restore(&serde_json::from_slice(&state)?, &scene.map)?;
            }
            let pupils: Vec<_> = if mode == 1 {
                scene
                    .camera_portals
                    .iter_mut()
                    .map(|p| p.pupil.take())
                    .collect()
            } else {
                Vec::new()
            };
            set_camera(&camera);
            clear_background(BLACK);
            if mode > 0 {
                scene.prepare_camera_portals(&world, &camera, time, false, &transforms);
            } else {
                for p in &mut scene.camera_portals {
                    p.ready = false;
                }
            }
            crate::render_fx::begin_view(&camera, time, &scene.atmosphere, false);
            scene.draw(camera.position, time, false, false, &transforms);
            scene.draw(camera.position, time, false, true, &transforms);
            crate::render_fx::finish();
            set_default_camera();
            if mode == 2 {
                crate::viewer::save_capture(std::path::Path::new(&format!(
                    "private/fortress-window-{label}.png"
                )))?;
            }
            samples.push(get_screen_data());
            if mode == 1 {
                for (portal, pupil) in scene.camera_portals.iter_mut().zip(pupils) {
                    portal.pupil = pupil;
                }
            }
            next_frame().await;
        }
        let pixels = crate::character::visible_pixels(&samples[0], &samples[2]);
        ensure!(
            pixels > 1000,
            "School portal view missing at {label}: {pixels} pixels"
        );
        ensure!(
            samples[2].bytes == samples[3].bytes && samples[2].bytes == samples[4].bytes,
            "Paused or rebuilt portal changed (pause={}, rebuild={})",
            crate::character::visible_pixels(&samples[2], &samples[3]),
            crate::character::visible_pixels(&samples[2], &samples[4])
        );
        let pupil_pixels = crate::character::visible_pixels(&samples[1], &samples[2]);
        if label == "center" {
            ensure!(pupil_pixels > 50, "Portal pupil is missing: {pupil_pixels}");
        }
        for (i, (a, b)) in samples[0]
            .bytes
            .chunks_exact(4)
            .zip(samples[2].bytes.chunks_exact(4))
            .enumerate()
        {
            let point = vec2(
                (i % samples[0].width as usize) as f32,
                (i / samples[0].width as usize) as f32,
            );
            if point.cmplt(bounds.0 - Vec2::splat(2.)).any()
                || point.cmpgt(bounds.1 + Vec2::splat(2.)).any()
            {
                ensure!(a == b, "Portal leaked outside its aperture at {point:?}");
            }
        }
        println!("PASS school window {label}: {pixels} interior pixels, {pupil_pixels} pupil pixels, no exterior changes, identical pause/rebuild");
    }
    // The same doorway stays closed on the first visit and before the return
    // reveal. The portal must remain behind its shutters and ordinary scenery.
    for returning in [false, true] {
        let fortress = crate::fortress::Fortress::load(assets, &scene.map, returning)?;
        let transforms: Vec<_> = fortress.transforms().collect();
        let camera = Camera3D {
            position: vec3(-3840., 4100., 570.),
            target: vec3(-3840., 3500., 530.),
            up: Vec3::Z,
            fovy: 60_f32.to_radians(),
            z_near: 2.,
            z_far: 30000.,
            ..Default::default()
        };
        let mut samples = Vec::new();
        for enabled in [false, true] {
            set_camera(&camera);
            clear_background(BLACK);
            // Keep the separate lower-route portal identical in both images.
            scene.prepare_camera_portals(&world, &camera, 0., false, &transforms);
            for p in &mut scene.camera_portals {
                if p.model == 10 {
                    ensure!(returning || !p.ready, "School portal active on first visit");
                    if !enabled {
                        p.ready = false;
                    }
                }
            }
            crate::render_fx::begin_view(&camera, 0., &scene.atmosphere, false);
            scene.draw(camera.position, 0., false, false, &transforms);
            scene.draw(camera.position, 0., false, true, &transforms);
            crate::render_fx::finish();
            set_default_camera();
            if enabled {
                crate::viewer::save_capture(std::path::Path::new(&format!(
                    "private/fortress-window-closed-{returning}.png"
                )))?;
            }
            samples.push(get_screen_data());
            next_frame().await;
        }
        ensure!(
            samples[0].bytes == samples[1].bytes,
            "Closed shutters reveal the portal (return={returning}, pixels={}, prepared={:?})",
            crate::character::visible_pixels(&samples[0], &samples[1]),
            scene
                .camera_portals
                .iter()
                .filter(|p| p.ready)
                .map(|p| p.model)
                .collect::<Vec<_>>()
        );
        println!(
            "PASS closed school window (return={returning}): portal hidden by visit state/shutters"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alice_is_opted_in_only_for_planar_mirrors() {
        assert!(!reflect_alice(false, false));
        assert!(!reflect_alice(false, true));
        assert!(!reflect_alice(true, false));
        assert!(reflect_alice(true, true));
    }

    #[test]
    fn mirror_volume_keeps_edge_straddlers_and_rejects_outside_the_glass() {
        let aperture = [vec3(-0.8, -0.8, 0.), vec3(0.8, -0.8, 0.), vec3(0., 0.8, 0.)];
        let cull = mirror_cull(Mat4::IDENTITY, Vec3::Z.extend(0.), &aperture, &[0, 1, 2],
            Vec3::ZERO, Quat::IDENTITY, Vec2::splat(0.01));
        let excludes = |p: Vec3| cull.excludes(p - Vec3::splat(0.01), p + Vec3::splat(0.01));
        assert!(!excludes(vec3(0., 0., 0.3)));
        assert!(excludes(vec3(0.45, 0.5, 0.3)), "inside the rectangle but outside the glass");
        assert!(excludes(vec3(0., 0., -0.2)), "behind the mirror plane even in the raw frustum");
        assert!(!excludes(vec3(0., 0., 0.)), "a box crossing the plane must stay");
        assert!(!excludes(vec3(0., 0.805, 0.3)), "sample footprint can reach the edge");
        assert!(!cull.excludes(Vec3::splat(f32::NAN), Vec3::ZERO));
    }

    #[test]
    fn mirror_hull_falls_back_when_aperture_crosses_the_virtual_eye() {
        let projection = Mat4::perspective_rh_gl(1.0, 1.0, 0.1, 100.);
        let aperture = [vec3(-0.8, -0.8, -1.), vec3(0.8, -0.8, 0.5), vec3(0., 0.8, -1.)];
        let cull = mirror_cull(projection, Vec3::NEG_Z.extend(0.), &aperture, &[0, 1, 2],
            Vec3::ZERO, Quat::IDENTITY, Vec2::splat(0.01));
        assert_eq!(cull.matrix, projection);
        assert_eq!(cull.edge_count, 0);
        assert!(!cull.excludes(vec3(-0.1, -0.1, -1.1), vec3(0.1, 0.1, -0.9)));
    }

    #[test]
    fn reflected_actor_winding_and_aperture_cull_match_the_two_read_paths() {
        let eye = vec3(0., -200., 40.);
        let view = Mat4::look_at_rh(eye, vec3(0., 0., 40.), Vec3::Z);
        let p = Mat4::perspective_rh_gl(1.2, 16. / 9., REMOTE_NEAR, 20000.);
        let plane = Vec3::Y.extend(0.);
        let host = clipped_projection(Mat4::from_scale(vec3(-1., 1., 1.)) * p, view, plane) * view;
        let retained = clipped_projection(p, view, plane) * view;
        let actor = [vec3(-12., 50., 20.), vec3(12., 50., 21.), vec3(0., 50., 70.)];
        let area = |m: Mat4| {
            let [a, b, c] = actor.map(|p| {
                let clip = m * p.extend(1.);
                (clip.truncate() / clip.w).truncate()
            });
            (b - a).perp_dot(c - a)
        };
        assert!(area(retained).abs() > 0.001);
        // The host rasterizes double-sided. The retained target doesn't flip
        // winding until the mirror texture is read, and the final signs match.
        assert!((area(host) + area(retained)).abs() < 1e-6);
        let aperture = [vec3(-32., 0., 15.), vec3(32., 0., 15.), vec3(32., 0., 75.), vec3(-32., 0., 75.)];
        let outside = |m, center| crate::render::outside_matrix(m,
            center - Vec3::splat(4.), center + Vec3::splat(4.));
        for m in [host, retained] {
            let cropped = aperture_culling_matrix(m, aperture.into_iter(), Vec2::ZERO);
            assert!(!outside(cropped, vec3(0., 50., 42.)));
            assert!(!outside(m, vec3(100., 50., 42.)));
            assert!(outside(cropped, vec3(100., 50., 42.)));
            assert!(outside(cropped, vec3(0., -30., 42.)));
        }
    }

    #[test]
    fn mirror_flip_preserves_clipping_at_oblique_angles() {
        let flip = Mat4::from_scale(vec3(-1., 1., 1.));
        for aspect in [4. / 3., 16. / 9., 21. / 9.] {
            let projection = Mat4::perspective_rh_gl(75_f32.to_radians(), aspect, 0.1, 20000.);
            for degrees in [-110_f32, -70., -30., 0., 30., 70., 110.] {
                let angle = degrees.to_radians();
                let eye = vec3(0., -34., 390.);
                let direction = vec3(angle.sin(), angle.cos(), -0.03).normalize();
                let view = Mat4::look_at_rh(eye, eye + direction, Vec3::Z);
                let plane = Vec3::Y.extend(0.);
                let ordinary = clipped_projection(projection, view, plane);
                let reflected = clipped_projection(flip * projection, view, plane);
                let difference = (reflected - flip * ordinary).to_cols_array();
                assert!(difference.iter().all(|v| v.abs() < 0.001),
                    "Mirroring changed the clipping volume at {degrees} degrees, aspect {aspect}");
                // The aperture still forms the near plane on both projections.
                let point = vec3(80., 0., 380.).extend(1.);
                let clipped = reflected * view * point;
                assert!((clipped.z + clipped.w).abs() < 0.001);
            }
        }
    }
    #[test]
    fn vita_target_reads_invert_v_and_host_reads_do_not() {
        // Same rule as the upscale, the sky cube and the sky-room copy.
        for target in ["resolve", "direct"] {
            assert!(target_inverts_v(true, target), "Vita {target}");
            assert!(!target_inverts_v(false, target), "host {target}");
        }
        assert!(!target_inverts_v(true, "direct_flip"));
        assert!(target_inverts_v(false, "direct_flip"));
        #[cfg(not(target_os = "vita"))]
        assert!(!invert_target_v(), "host default target must not invert V");
        assert_eq!(aperture_flip(false, false), vec2(0., 0.));
        assert_eq!(aperture_flip(false, true), vec2(0., 1.));
        assert_eq!(aperture_flip(true, true), vec2(1., 1.));
    }
    #[test]
    fn vita_aperture_target_owns_one_colour_texture() {
        // Same parameters as the sky cube and sky room targets on Vita: no resolve
        // framebuffer to leak on unload, no blit at each pass end.
        let vita = target_params(true);
        assert_eq!(vita.sample_count, 0);
        assert!(!vita.depth);
        let host = target_params(false);
        assert_eq!(host.sample_count, RenderTargetParams::default().sample_count);
        assert!(host.depth);
    }
    #[test]
    fn aperture_flip_arithmetic_matches_one_minus_uv() {
        // Mirror of the fragment shader line, evaluated per component.
        fn flipped(uv: Vec2, flip: Vec2) -> Vec2 { uv + flip * (Vec2::ONE - 2. * uv) }
        assert!(FRAGMENT.contains("uv = uv + Flip * (1.0 - 2.0 * uv);"));
        assert!(!FRAGMENT.contains("mix("));
        for uv in [vec2(0., 0.), vec2(1., 1.), vec2(0.25, 0.75), vec2(0.5, 0.1), vec2(0.9, 0.3)] {
            assert_eq!(flipped(uv, aperture_flip(false, false)), uv);
            assert!((flipped(uv, aperture_flip(true, true)) - (Vec2::ONE - uv)).abs().max_element() < 1e-6);
            let u = flipped(uv, aperture_flip(true, false));
            assert!((u.x - (1. - uv.x)).abs() < 1e-6 && u.y == uv.y);
            let v = flipped(uv, aperture_flip(false, true));
            assert!(v.x == uv.x && (v.y - (1. - uv.y)).abs() < 1e-6);
        }
    }
    #[test]
    fn retained_mirror_u_flip_reads_the_host_mirror_picture() {
        // The host mirror flips the projection; the retained mirror keeps an ordinary
        // projection and samples `u = 1 - u`. Both must land on the same remote texel.
        let flip = Mat4::from_scale(vec3(-1., 1., 1.));
        let projection = Mat4::perspective_rh_gl(75_f32.to_radians(), 16. / 9., REMOTE_NEAR, 20000.);
        for degrees in [-60_f32, -20., 0., 20., 60.] {
            let angle = degrees.to_radians();
            let eye = vec3(30., -300., 60.);
            let direction = vec3(angle.sin(), angle.cos(), -0.05).normalize();
            let view = Mat4::look_at_rh(eye, eye + direction, Vec3::Z);
            let plane = Vec3::Y.extend(0.);
            let host = clipped_projection(flip * projection, view, plane) * view;
            let vita = clipped_projection(projection, view, plane) * view;
            for point in [vec3(0., 200., 40.), vec3(-150., 500., 10.), vec3(90., 80., 120.)] {
                let a = host * point.extend(1.);
                let b = vita * point.extend(1.);
                let host_uv = vec2(a.x / a.w, a.y / a.w) * 0.5 + Vec2::splat(0.5);
                let vita_uv = vec2(b.x / b.w, b.y / b.w) * 0.5 + Vec2::splat(0.5);
                let read = Vec2::ONE - vita_uv;
                assert!((host_uv.x - read.x).abs() < 1e-4, "U at {degrees} degrees");
                assert!((host_uv.y - vita_uv.y).abs() < 1e-4, "V at {degrees} degrees");
                assert!((a.z / a.w - b.z / b.w).abs() < 1e-4, "depth at {degrees} degrees");
            }
        }
    }
    #[test]
    fn remote_near_plane_is_replaced_by_the_aperture_plane() {
        // The oblique plane replaces the near plane, so raising near from 0.1 to REMOTE_NEAR
        // leaves the final matrix unchanged: depth precision is set by the aperture distance,
        // the far plane and the attachment, not by this value.
        let eye = vec3(40., -400., 24.);
        let view = Mat4::look_at_rh(eye, Vec3::ZERO, Vec3::Z);
        let plane = Vec3::Y.extend(0.);
        let far = 20000.;
        let old = clipped_projection(Mat4::perspective_rh_gl(1.2, 1.5, 0.1, far), view, plane) * view;
        let new = clipped_projection(Mat4::perspective_rh_gl(1.2, 1.5, REMOTE_NEAR, far), view, plane) * view;
        for p in [vec3(0., 1., 0.), vec3(10., 300., 5.), vec3(-200., 4000., 50.)] {
            let (a, b) = (old * p.extend(1.), new * p.extend(1.));
            assert!((a / a.w - b / b.w).abs().max_element() < 1e-3, "{p}");
        }
        let on_plane = new * vec3(80., 0., 30.).extend(1.);
        assert!((on_plane.z + on_plane.w).abs() < 0.01);
    }
    #[test]
    fn oblique_plane_clips_remote_back_wall_and_keeps_room() {
        let eye = vec3(40., -400., 24.);
        let view = Mat4::look_at_rh(eye, Vec3::ZERO, Vec3::Z);
        let projection = Mat4::perspective_rh_gl(1.2, 1.5, 0.1, 30000.);
        let matrix = clipped_projection(projection, view, Vec3::Y.extend(0.)) * view;
        for (p, visible) in [(vec3(0., -20., 0.), false), (vec3(0., 20., 0.), true)] {
            let clip = matrix * p.extend(1.);
            assert_eq!(clip.z >= -clip.w, visible);
        }
    }
}
