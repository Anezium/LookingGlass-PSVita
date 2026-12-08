//! Bounded original-declaration lights, occluded flares and projected contact shadows.
use crate::mesh::Mesh;
use crate::{assets::Assets, collision::World, texture};
use anyhow::Result;
use macroquad::prelude::*;
use std::cell::RefCell;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Light {
    pub position: Vec3,
    pub color: Vec3,
    pub radius: f32,
    pub only_models: bool,
    pub flare: bool,
    pub additive: bool,
}
/// These are client renderer flags, not the server entity render-effect bits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClientFlags(u8);
impl ClientFlags {
    pub(crate) fn parse<'a>(tokens: impl IntoIterator<Item = &'a str>) -> Self {
        Self(tokens.into_iter().fold(0, |flags, token| flags | match token {
            "lensflare" => 1,
            "viewlensflare" => 2,
            "additive" => 4,
            "onlylightents" => 8,
            _ => 0,
        }))
    }
    pub(crate) fn flare(self) -> bool { self.0 & 3 != 0 }
    pub(crate) fn only_models(self) -> bool { self.0 & 8 != 0 }
    pub(crate) fn additive(self) -> bool { self.0 & 4 != 0 }
}

impl Light {
    /// Round-trip through the server entity representation, not the client FX representation.
    pub(crate) fn server_projectile(position: Vec3, color: Vec3, radius: f32) -> Self {
        Self {
            position,
            color: (color.clamp(Vec3::ZERO, Vec3::ONE) * 255.).floor() / 255.,
            radius: (radius / 8.).clamp(0., 255.).trunc() * 8.,
            only_models: false,
            flare: false, additive: false,
        }
    }
    pub(crate) fn client(position: Vec3, color: Vec3, radius: f32) -> Self {
        Self { position, color, radius, only_models: false, flare: false, additive: false }
    }
    pub(crate) fn with_additive(mut self, additive: bool) -> Self {
        self.additive = additive;
        self
    }
}
/// Retail actor lighting (DR-08): the lump 16 light grid for non-Sentient models and
/// the lumps 17-18 sphere-light cube (`betterlighting`) for Sentient actors.
/// Grid geometry, cell layout, sampling and path selection follow the G02-R0 spec
/// (retail loader `0x493f10`, sampler `0x4a6180`, path select `0x4a5ce0`).
use std::sync::Arc;

/// Face axes in the retail cube order: +X, -X, +Y, -Y, +Z, -Z (table `0x53e1d0`).
const CUBE_AXES: [Vec3; 6] = [
    vec3(1., 0., 0.), vec3(-1., 0., 0.), vec3(0., 1., 0.),
    vec3(0., -1., 0.), vec3(0., 0., 1.), vec3(0., 0., -1.),
];
/// Retail sampling radius is `frameRadius * entityScale * tikiScale * 0.5`
/// (`0x4a3c40`). The port reads the frame reach from the pose and the per-bone
/// skin clouds; the half factor is the retail one.
/// Retail actor light origin (`0x4a3c40`): the world-space centre of the posed
/// frame bounds, so the lower cube sample points do not clip below the floor.
pub(crate) fn light_origin(
    skin_bounds: &[(Vec3, Vec3)],
    pose: &[crate::skeletal::Transform],
    transform: crate::skeletal::Transform,
    scale: f32,
) -> Vec3 {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for (bone, (b_lo, b_hi)) in skin_bounds.iter().enumerate() {
        if b_lo.x > b_hi.x || b_lo.y > b_hi.y || b_lo.z > b_hi.z {
            continue;
        }
        if let Some(t) = pose.get(bone) {
            let center = t.point((*b_lo + *b_hi) * 0.5);
            let half = (*b_hi - *b_lo).abs() * 0.5;
            lo = lo.min(center - half);
            hi = hi.max(center + half);
        }
    }
    if lo.x.is_finite() && hi.x.is_finite() {
        transform.point((lo + hi) * 0.5 * scale)
    } else {
        transform.translation
    }
}

/// Retail actor radius (`frameRadius * entityScale * tikiScale * 0.5`).
pub(crate) fn frame_radius(
    skin_bounds: &[(Vec3, Vec3)], pose: &[crate::skeletal::Transform], scale: f32,
) -> f32 {
    let mut reach = 0_f32;
    for (bone, (lo, hi)) in skin_bounds.iter().enumerate() {
        if let Some(transform) = pose.get(bone) {
            reach = reach.max(transform.translation.length() + (*hi - *lo).length() * 0.5);
        }
    }
    (reach * scale * 0.5).max(1.)
}

/// Retail light constant `K` shared by the point, spot and dynamic-light terms.
const LIGHT_K: f32 = 30000.;
/// Dynamic lights one actor sample keeps. Retail keeps up to 32 refdef dlights
/// (`0x4a5ac0`); the port publishes at most eight model lights (two on the Vita),
/// so eight slots hold every published light without heap storage.
const ACTOR_DLIGHTS: usize = 8;
/// Retail fast inverse square root (`0x421c10`): the `0x5f3759df` estimate and
/// one Newton step, `y = 1.5*y - 0.5*x*y^3`.
///
/// Port guard: callers floor `x` at 1 (one unit of distance). How retail behaves
/// with a sample sitting on a light is not traced. In `f32` the term overflows to
/// infinity there and the cube renormalization turns that into NaN. At distances
/// of one unit or more the floor changes nothing.
fn rsqrt(x: f32) -> f32 {
    let y = f32::from_bits(0x5f37_59df_u32.wrapping_sub(x.to_bits() >> 1));
    1.5 * y - 0.5 * x * y * y * y
}
/// One dynamic light kept for an actor (`0x4a5ac0`), in world space. The retail
/// entity-local frame is rigid, so world-space dot products and lengths match.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ActorDlight {
    position: Vec3,
    radius: f32,
    color: Vec3,
}
const NO_DLIGHT: ActorDlight = ActorDlight { position: Vec3::ZERO, radius: 0., color: Vec3::ZERO };

/// One sphere-light cube sample for a Sentient actor, six faces in cube-axis
/// order, each face holding byte-scale colour (`betterlighting` path, 1.9), plus
/// the dynamic lights retail adds per vertex (`0x4a4fb0`) instead of to the cube.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CubeLight {
    faces: [Vec3; 6],
    dlights: [ActorDlight; ACTOR_DLIGHTS],
    dlight_count: u8,
}
impl CubeLight {
    /// Retail fallback when the map has no sphere lights or no leaf was found:
    /// every face is the identity-light byte and the path ends there.
    pub(crate) const IDENTITY: Self = Self::from_faces([Vec3::splat(255.); 6]);
    const fn from_faces(faces: [Vec3; 6]) -> Self {
        Self { faces, dlights: [NO_DLIGHT; ACTOR_DLIGHTS], dlight_count: 0 }
    }
    /// Retail per-vertex colour (`0x4a5400`): the sum of `|n[axis]|` times the face
    /// the axis sign selects, clamped to the byte range. This is the whole vertex
    /// function when no dynamic light was kept; `shade_vertex` adds them.
    pub(crate) fn shade(&self, normal: Vec3) -> [u8; 3] {
        let bytes = self.base(normal);
        [bytes.x as u8, bytes.y as u8, bytes.z as u8]
    }
    /// The truncated, clamped cube sum both retail vertex functions start from.
    fn base(&self, normal: Vec3) -> Vec3 {
        let mut color = Vec3::ZERO;
        for (axis, n) in normal.to_array().iter().enumerate() {
            color += self.faces[axis * 2 + usize::from(*n < 0.)] * n.abs();
        }
        color.clamp(Vec3::ZERO, Vec3::splat(255.)).trunc()
    }
    /// A copy with one extra kept dynamic light, for tests outside this module.
    #[cfg(test)]
    pub(crate) fn with_test_dlight(mut self, position: Vec3, radius: f32, color: Vec3) -> Self {
        self.dlights[usize::from(self.dlight_count)] = ActorDlight { position, radius, color };
        self.dlight_count += 1;
        self
    }
    /// Whether retail would pick the dynamic-light vertex function `0x4a4fb0`.
    pub(crate) fn has_dlights(&self) -> bool {
        self.dlight_count != 0
    }
    /// Retail per-vertex colour with dynamic lights (`0x4a4fb0`): the cube base
    /// (the overbright multiply is 1 at the retail default), then for each kept
    /// light with `n.L >= 0` the term `trunc(colour * K * radius * n.L * rsqrt(L.L)^3)`,
    /// and a channel past 255 renormalizes the colour to 255. `position` and
    /// `normal` are the world-space vertex and its unit normal.
    pub(crate) fn shade_vertex(&self, position: Vec3, normal: Vec3) -> [u8; 3] {
        let mut rgb = self.base(normal);
        for light in &self.dlights[..usize::from(self.dlight_count)] {
            let to_light = light.position - position;
            let nl = normal.dot(to_light);
            if nl >= 0. {
                let r = rsqrt(to_light.dot(to_light).max(1.));
                let v = LIGHT_K * light.radius * nl * (r * r * r);
                rgb += (light.color * v).trunc();
            }
        }
        // The channels are whole numbers here, so `rgb * 255 / max` lands the
        // brightest channel on exactly 255 (`rgb * (255 / max)` can give 254.99).
        let max = rgb.max_element();
        if max > 255. || rgb.min_element() < 0. {
            rgb = rgb * 255. / max;
        }
        let bytes = rgb.clamp(Vec3::ZERO, Vec3::splat(255.));
        [bytes.x as u8, bytes.y as u8, bytes.z as u8]
    }
    /// The six cube faces in axis order (`+X,-X,+Y,-Y,+Z,-Z`) for cache keys.
    pub(crate) fn faces(&self) -> [Vec3; 6] {
        self.faces
    }
    /// Six byte faces packed three bytes per float for the GPU skin vertex program.
    #[cfg(feature = "vita_renderer")]
    pub(crate) fn packed(&self) -> [f32; 8] {
        let mut out = [0.; 8];
        for (face, word) in self.faces.iter().zip(out.iter_mut()) {
            let bytes = face.clamp(Vec3::ZERO, Vec3::splat(255.));
            *word = bytes.x.trunc() + bytes.y.trunc() * 256. + bytes.z.trunc() * 65536.;
        }
        out
    }
    /// Retail step 9: overbright is zero at the retail default, and any channel
    /// past 255 renormalizes the whole cube.
    fn finish(&mut self) {
        let max = self.faces.iter().fold(0_f32, |m, f| m.max(f.max_element()));
        if max > 255. {
            for face in &mut self.faces {
                *face *= 255. / max;
            }
        }
        for face in &mut self.faces {
            *face = face.clamp(Vec3::ZERO, Vec3::splat(255.));
        }
    }
    /// One point light's contribution to the six faces: `v = normalize(radius *
    /// axis + delta)`, `cube[face] += max(0, dot(v, axis)) * intensity * colour`.
    fn accumulate(&mut self, delta: Vec3, radius: f32, intensity: f32, color: Vec3) {
        for (face, axis) in CUBE_AXES.iter().enumerate() {
            let weight = axis.dot((radius * *axis + delta).normalize_or_zero()).max(0.);
            self.faces[face] += color * (weight * intensity);
        }
    }
    /// Retail spot light into the cube (`0x4a43e0`). `sample` is the actor light
    /// origin and `entity_radius` its sampling radius. A non-negative spot radius
    /// is the cone slope; a negative one slides the light toward the sample's beam
    /// axis by at most `|radius|` and uses slope 1.25. The cone has a 32-unit soft
    /// edge. Unlike the point branch there is no `abs` and no cap.
    /// Retail spot light into the cube (`0x4a43e0`), the per-face part after
    /// `spot_term`: `w = -axis.dir`, faces with `w < 0` skipped, `c = w * intensity
    /// * edge` added when `c >= 0`. A non-negative spot radius is the cone slope; a
    /// negative one slides the light toward the sample's beam axis by at most
    /// `|radius|` and uses slope 1.25. The cone has a 32-unit soft edge. Unlike the
    /// point branch there is no `abs` and no cap.
    fn add_spot(&mut self, light: &crate::bsp::SphereLight, term: SpotTerm) {
        for (face, axis) in CUBE_AXES.iter().enumerate() {
            let w = -axis.dot(light.spot_dir);
            if w < 0. {
                continue;
            }
            let c = w * term.intensity * term.edge;
            if c >= 0. {
                self.faces[face] += light.color * c;
            }
        }
    }
}

/// The face-independent part of one spot light at one sample.
#[derive(Clone, Copy, Debug)]
struct SpotTerm {
    intensity: f32,
    edge: f32,
}
/// Everything in the retail spot branch (`0x4a43e0`) that does not depend on the
/// cube face: the slide, the falloff, the behind-the-light and cone rejects and
/// the soft edge. `None` means no face takes the light, so the caller skips its
/// visibility trace as well. Retail evaluates `r`, the cone and the edge inside the
/// face loop; they do not depend on the face, so hoisting them gives the same bits.
fn spot_term(light: &crate::bsp::SphereLight, sample: Vec3, entity_radius: f32) -> Option<SpotTerm> {
    let dir = light.spot_dir;
    let s = light.spot_radius;
    let (source, slope) = if s >= 0. {
        (light.origin, s)
    } else {
        let p = sample - light.origin;
        let mut perp = p - p.dot(dir) * dir;
        let len = perp.length();
        if len > -s {
            perp *= -s / len;
        }
        (light.origin + perp, 1.25)
    };
    let d = source - sample;
    // One-unit port floor on the denominator, as in `rsqrt`.
    let intensity = light.intensity * LIGHT_K / d.dot(d).max(1.);
    if intensity < 1. {
        return None;
    }
    let along = -dir.dot(d);
    if along < -entity_radius || along < 0. {
        return None;
    }
    let r = (d + along * dir).length();
    let cone = along * slope;
    if r > cone {
        return None;
    }
    let edge = if r > cone - 32. { (cone - r) / 32. } else { 1. };
    Some(SpotTerm { intensity, edge })
}

/// One light-grid sample for a non-Sentient model (lump 16 path, 1.4-1.6):
/// ambient already scaled by `r_ambientScale 0.5`, directed by 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GridLight {
    ambient: Vec3,
    directed: Vec3,
    dir: Vec3,
}
impl GridLight {
    /// Retail per-vertex colour (`0x498db0`): `d = dot(normal, lightDir)`;
    /// `d <= 0` keeps the ambient bytes, otherwise `min(255, ambient + d * directed)`.
    pub(crate) fn shade(&self, normal: Vec3) -> [u8; 3] {
        let d = normal.dot(self.dir);
        let color = if d <= 0. { self.ambient } else {
            (self.ambient + self.directed * d).min(Vec3::splat(255.))
        };
        [color.x as u8, color.y as u8, color.z as u8]
    }
}

thread_local! {
    static LEVEL: RefCell<Option<Arc<crate::bsp::Bsp>>> = const { RefCell::new(None) };
}
/// The scene installs the map's light data once per visit; every sampler reads it.
pub(crate) fn install_level(map: &Arc<crate::bsp::Bsp>) {
    LEVEL.with(|level| *level.borrow_mut() = Some(map.clone()));
}
/// Release the TLS map handle if it points to `map`, so load-time `Arc::get_mut`
/// (e.g. setting difficulty during save restore or death-retry) keeps exclusive ownership.
pub(crate) fn clear_level_if_same(map: &Arc<crate::bsp::Bsp>) {
    LEVEL.with(|level| {
        if level.borrow().as_ref().is_some_and(|cur| Arc::ptr_eq(cur, map)) {
            *level.borrow_mut() = None;
        }
    });
}
/// Fast-path re-install after load-time mutation: a single `Arc::ptr_eq` check on hits.
pub(crate) fn ensure_level(map: &Arc<crate::bsp::Bsp>) {
    LEVEL.with(|level| {
        if !level.borrow().as_ref().is_some_and(|cur| Arc::ptr_eq(cur, map)) {
            *level.borrow_mut() = Some(map.clone());
        }
    });
}
pub(crate) fn clear_level() {
    LEVEL.with(|level| *level.borrow_mut() = None);
}
fn level() -> Option<Arc<crate::bsp::Bsp>> {
    LEVEL.with(|level| level.borrow().clone())
}
fn has_level_lighting() -> bool {
    LEVEL.with(|level| {
        level.borrow().as_ref().is_some_and(|m| m.light_grid.is_some() || !m.sphere_lights.is_empty())
    })
}
/// The retail direction decode uses a 1,024-entry sine table with a
/// `360 / 1023` degree step (table `0x1bffef8`).
fn sine() -> &'static [f32; 1024] {
    static SINE: std::sync::OnceLock<Box<[f32; 1024]>> = std::sync::OnceLock::new();
    SINE.get_or_init(|| {
        let step = std::f64::consts::PI * 2. / 1023.;
        let table: Vec<f32> = (0..1024).map(|i| ((i as f64) * step).sin() as f32).collect();
        table.into_boxed_slice().try_into().unwrap()
    })
}
/// Retail cell direction (1.3): `x = S[(b7*4 + 256) & 1023] * S[b6*4]`,
/// `y = S[b7*4] * S[b6*4]`, `z = S[(b6*4 + 256) & 1023]`.
fn cell_direction(b6: u8, b7: u8) -> Vec3 {
    let (i6, i7) = ((b6 as usize & 255) * 4 & 1023, (b7 as usize & 255) * 4 & 1023);
    let s = sine();
    vec3(s[(i7 + 256) & 1023] * s[i6], s[i7] * s[i6], s[(i6 + 256) & 1023])
}

/// Leaf for a point, walking the compiled node tree. `None` outside or unclassified.
fn leaf_at(map: &crate::bsp::Bsp, point: Vec3) -> Option<usize> {
    if map.light_nodes.is_empty() || !point.is_finite() {
        return None;
    }
    let mut index = 0;
    for _ in 0..=map.light_nodes.len() {
        let node = &map.light_nodes[index];
        let plane = &map.planes[node.plane];
        let child = node.children[usize::from(point.dot(plane.normal) < plane.distance)];
        if child < 0 {
            let leaf = (-1_i64 - child as i64) as usize;
            return (leaf < map.leaf_solid.len()).then_some(leaf);
        }
        index = usize::try_from(child).ok()?;
    }
    None
}
/// Outcome of a point trace through the compiled tree. `Solid.sky` marks a solid
/// leaf entered through a plane that carries a sky-flagged brush side.
#[derive(Clone, Copy, PartialEq)]
enum Walk {
    Clear,
    Solid { sky: bool },
}
fn walk_child(map: &crate::bsp::Bsp, child: i32, start: Vec3, end: Vec3, entry_plane: usize) -> Walk {
    if child < 0 {
        let leaf = (-1_i64 - child as i64) as usize;
        return if map.leaf_solid.get(leaf).copied().unwrap_or(false) {
            Walk::Solid { sky: map.sky_planes.get(entry_plane).copied().unwrap_or(false) }
        } else {
            Walk::Clear
        };
    }
    walk(map, child as usize, start, end)
}
fn walk(map: &crate::bsp::Bsp, node: usize, start: Vec3, end: Vec3) -> Walk {
    let current = &map.light_nodes[node];
    let plane = &map.planes[current.plane];
    let (sd, ed) = (start.dot(plane.normal) - plane.distance, end.dot(plane.normal) - plane.distance);
    if sd >= 0. && ed >= 0. {
        return walk_child(map, current.children[0], start, end, current.plane);
    }
    if sd < 0. && ed < 0. {
        return walk_child(map, current.children[1], start, end, current.plane);
    }
    let mid = start.lerp(end, sd / (sd - ed));
    if sd >= 0. {
        match walk_child(map, current.children[0], start, mid, current.plane) {
            Walk::Clear => walk_child(map, current.children[1], mid, end, current.plane),
            hit => hit,
        }
    } else {
        match walk_child(map, current.children[1], start, mid, current.plane) {
            Walk::Clear => walk_child(map, current.children[0], mid, end, current.plane),
            hit => hit,
        }
    }
}
fn starts_solid(map: &crate::bsp::Bsp, start: Vec3) -> bool {
    leaf_at(map, start).is_some_and(|l| map.leaf_solid.get(l).copied().unwrap_or(false))
}
/// Unobstructed point trace, as the "needs a clear trace" light flag requires.
fn blocked(map: &crate::bsp::Bsp, start: Vec3, end: Vec3) -> bool {
    if map.light_nodes.is_empty() {
        return false;
    }
    starts_solid(map, start) || walk(map, 0, start, end) != Walk::Clear
}
/// Retail traces 16,384 units toward the sun and requires a sky surface at the
/// hit (`0x4a37a0`). The compiled tree has no surfaces, so a solid leaf entered
/// through a sky-flagged plane is the port's sky test; an unobstructed escape or
/// any other blocker is not sky.
fn sun_visible(map: &crate::bsp::Bsp, origin: Vec3, direction: Vec3) -> bool {
    if map.light_nodes.is_empty() || starts_solid(map, origin) {
        return false;
    }
    walk(map, 0, origin, origin + direction * 16384.) == Walk::Solid { sky: true }
}

/// The retail no-grid fallback: `identityLight * 150` in a world view (1.5 step 2).
pub(crate) fn fallback_grid() -> GridLight {
    GridLight { ambient: Vec3::splat(150.), directed: Vec3::splat(150.), dir: Vec3::ZERO }
}
/// Retail grid sampling (1.4-1.5) for a non-Sentient model light origin.
pub(crate) fn grid_sample(origin: Vec3) -> GridLight {
    let fallback = fallback_grid();
    let Some(map) = level() else { return fallback };
    let Some(grid) = map.light_grid.as_ref() else { return fallback };
    let size = vec3(192., 192., 320.);
    let v = (origin - grid.origin) / size;
    let mut pos = [0usize; 3];
    let mut frac = [0f32; 3];
    for axis in 0..3 {
        let floor = v[axis].floor();
        frac[axis] = v[axis] - floor;
        pos[axis] = (floor.max(0.) as usize).min(grid.bounds[axis].saturating_sub(1));
    }
    let (bx, by) = (grid.bounds[0], grid.bounds[1]);
    let mut light = GridLight { ambient: Vec3::ZERO, directed: Vec3::ZERO, dir: Vec3::ZERO };
    let mut total = 0.;
    for corner in 0..8 {
        let (x, y, z) = (corner & 1, (corner >> 1) & 1, (corner >> 2) & 1);
        let weight = if x == 0 { 1. - frac[0] } else { frac[0] }
            * if y == 0 { 1. - frac[1] } else { frac[1] }
            * if z == 0 { 1. - frac[2] } else { frac[2] };
        if weight == 0. {
            continue;
        }
        let cell = &grid.cells[(pos[0] + x).min(bx - 1) + ((pos[1] + y).min(by - 1)) * bx
            + ((pos[2] + z).min(grid.bounds[2] - 1)) * bx * by];
        // The "inside a wall" rule: a corner whose ambient sums to zero is skipped.
        if cell[0] as u32 + cell[1] as u32 + cell[2] as u32 == 0 {
            continue;
        }
        total += weight;
        light.ambient += weight * vec3(cell[0] as f32, cell[1] as f32, cell[2] as f32);
        light.directed += weight * vec3(cell[3] as f32, cell[4] as f32, cell[5] as f32);
        light.dir += weight * cell_direction(cell[6], cell[7]);
    }
    if total > 0. && total < 0.99 {
        let scale = 1. / total;
        light.ambient *= scale;
        light.directed *= scale;
        light.dir *= scale;
    }
    light.ambient *= 0.5; // r_ambientScale; directed keeps r_directedScale 1.
    light.dir = light.dir.normalize_or_zero();
    // Dynamic lights from the published model stream (1.5 step 4): the C1 flags
    // already routed `onlylightents` lights to the models-only stream.
    LIGHTS.with(|lights| {
        for published in lights.borrow().models.iter().take(32) {
            let d = (published.position - origin).length().max(1.);
            if d <= published.radius {
                light.directed += published.color * (published.radius * 30000. / (d * d));
            }
        }
    });
    // 1.5 step 5-7: renormalize past 255, then clamp ambient to the byte range.
    let peak = light.directed.max_element();
    if peak > 255. {
        light.ambient *= 255. / peak;
        light.directed *= 255. / peak;
    }
    light.ambient = light.ambient.min(Vec3::splat(255.));
    light
}

/// Retail sphere-light cube sampling (1.9) for a Sentient actor light origin.
pub(crate) fn cube_sample(origin: Vec3, radius: f32) -> CubeLight {
    let Some(map) = level() else { return CubeLight::IDENTITY };
    if map.sphere_lights.is_empty() {
        return CubeLight::IDENTITY;
    }
    // Step 2: up to four leafs from nine sample points around the origin.
    let mut leaves = [usize::MAX; 4];
    let mut found = 0;
    for (dx, dy, dz) in [(0., 0., 0.), (-1., -1., -1.), (1., -1., -1.), (-1., 1., -1.),
        (1., 1., -1.), (-1., -1., 1.), (1., -1., 1.), (-1., 1., 1.), (1., 1., 1.)] {
        let Some(leaf) = leaf_at(&map, origin + vec3(dx, dy, dz) * radius * 0.5) else { continue };
        if !leaves.contains(&leaf) {
            if found == leaves.len() {
                break;
            }
            leaves[found] = leaf;
            found += 1;
        }
    }
    // Step 3: no leaf means the identity-light byte and the path ends there.
    if found == 0 {
        return CubeLight::IDENTITY;
    }
    let mut cube = CubeLight::from_faces([map.ambient_light; 6]);
    // Step 4: the sun reaches a face as `suncolor * max(0, dot(sunDir, axis))`.
    if let (Some(color), Some(direction)) = (map.sun_color, map.sun_direction) {
        if sun_visible(&map, origin, direction) {
            for (face, axis) in CUBE_AXES.iter().enumerate() {
                cube.faces[face] += color * axis.dot(direction).max(0.);
            }
        }
    }
    // Step 5: static lights from the leaf lists, duplicate-guarded per sample
    // with an exact 1,536-bit bitset covering the 1,532 retail sphere-light cap.
    // A record with the spot flag takes the spot branch (`0x4a43e0`).
    let mut visited = [0u64; 24];
    for leaf in &leaves[..found] {
        for &index in map.leaf_lights.list(*leaf) {
            let index = index as usize;
            if index >= map.sphere_lights.len() {
                continue;
            }
            let word = index >> 6;
            let bit = 1u64 << (index & 63);
            if word < visited.len() {
                if visited[word] & bit != 0 {
                    continue;
                }
                visited[word] |= bit;
            }
            let light = &map.sphere_lights[index];
            // The "needs trace" test is a pure filter, so running it after the
            // cheap distance and cone checks (both branches) gives the same cube.
            if light.spot {
                if let Some(term) = spot_term(light, origin, radius) {
                    if !(light.needs_trace && blocked(&map, light.origin, origin)) {
                        cube.add_spot(light, term);
                    }
                }
                continue;
            }
            // Point branch (`0x4a48d0`): negative intensity is negated, and the
            // falloff uses the retail fast inverse square root (with the port's
            // one-unit floor, see `rsqrt`).
            let delta = light.origin - origin;
            let r = rsqrt(delta.dot(delta).max(1.));
            let mut intensity = light.intensity.abs() * LIGHT_K * (r * r);
            if intensity < 1. {
                continue;
            }
            if light.cap != 0. {
                intensity = intensity.min(light.cap);
            }
            if light.needs_trace && blocked(&map, light.origin, origin) {
                continue;
            }
            cube.accumulate(delta, radius, intensity, light.color);
        }
    }
    cube.finish();
    // Step 6 (`0x4a5ac0`): dynamic lights stay out of the cube. Retail keeps every
    // refdef dlight with `|dl - sample| <= dl.radius + entityRadius` and adds it
    // per vertex (`shade_vertex`). The published model stream is the refdef list;
    // the C1 `additive` flag has no counterpart on this path.
    LIGHTS.with(|lights| {
        for published in lights.borrow().models.iter() {
            if usize::from(cube.dlight_count) == ACTOR_DLIGHTS {
                break;
            }
            if (published.position - origin).length() <= published.radius + radius {
                cube.dlights[usize::from(cube.dlight_count)] = ActorDlight {
                    position: published.position, radius: published.radius, color: published.color,
                };
                cube.dlight_count += 1;
            }
        }
    });
    cube
}

/// CPU reference for the retail projection. The Vita single-pass shader remains bounded.
#[cfg(test)]
fn projected_vertex(delta: Vec3, normal: Vec3, radius: f32) -> (Vec2, u8) {
    let n = normal.abs();
    let xy = if n.z >= n.x.max(n.y) { vec2(delta.x, delta.y) }
        else if n.y >= n.x { vec2(delta.x, delta.z) } else { vec2(delta.y, delta.z) };
    let k = 0.75 / radius;
    let uv = Vec2::splat(0.5) + k * xy;
    let modulation = ((radius - delta.dot(normal).abs()) * (1.333333373 * k)).clamp(0., 1.);
    (uv, (255. * modulation) as u8)
}

#[cfg(test)]
fn projected_blend(base: Vec3, light: Vec3, flags: ClientFlags) -> Vec3 {
    let scale = if flags.additive() { Vec3::ONE - base } else { base };
    (base + scale * light).min(Vec3::ONE)
}

struct Published {
    models: Vec<Light>,
    world: Vec<Light>,
}
thread_local! {
    static LIGHTS: RefCell<Published> = const { RefCell::new(Published { models: Vec::new(), world: Vec::new() }) };
    static SHADOW: RefCell<Option<Texture2D>> = const {RefCell::new(None)};
    static FLARE: RefCell<Option<Texture2D>> = const {RefCell::new(None)};
    static CROQUET: RefCell<Vec<Light>> = const {RefCell::new(Vec::new())};
}
/// Owned collision-resolved input. Publication owns the renderer TLS; extraction
/// never installs lights or retains World. This serial boundary is not Send proof.
pub(crate) struct Selection {
    lights: Vec<Light>,
    world_lights: Vec<Light>,
    candidates: usize,
    sweeps: usize,
    reused: usize,
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    elapsed_ms: f64,
}
impl Selection {
    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>() + (self.lights.len() + self.world_lights.len()) * std::mem::size_of::<Light>()
    }
    pub(crate) fn capacity_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + (self.lights.capacity() + self.world_lights.capacity()) * std::mem::size_of::<Light>()
    }
}
pub fn select(lights: Vec<Light>, eye: Vec3, world: &World) {
    publish(resolve(lights, eye, world));
}
pub(crate) fn resolve(lights: Vec<Light>, eye: Vec3, world: &World) -> Selection {
    let _census = crate::phase_census::span(crate::phase_census::Region::Lights);
    #[cfg(target_os = "vita")]
    let limit = 2;
    #[cfg(not(target_os = "vita"))]
    let limit = 8;
    #[cfg(feature = "vita_renderer")]
    let early = crate::render::vita_renderer::config().lights_early_out;
    #[cfg(not(feature = "vita_renderer"))]
    let early = false;
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    let started = std::time::Instant::now();
    let mut reused = 0;
    let (lights, world_lights, candidates, sweeps) = select_streams(lights, eye, limit, early, |l| {
        if crate::sim_maps::lights_static_cache() {
            let (visible, hit) = world.light_visible_cached(eye, l.position);
            reused += usize::from(hit);
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            if std::env::var_os("LOOKING_GLASS_HEDGE3_VERIFY").is_some() {
                assert_eq!(visible, world.sweep(eye, l.position, Vec3::ZERO).fraction >= 0.995, "light per-query equality");
                crate::sim_maps::count("light_query_equal", 1);
            }
            visible
        } else { world.sweep(eye, l.position, Vec3::ZERO).fraction >= 0.995 }
    });
    let sweeps = sweeps - reused;
    Selection { lights, world_lights, candidates, sweeps, reused,
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.,
    }
}
/// Called at the original selection site, after portal rendering has restored
/// its own light state. No collision or simulation access is possible here.
/// Census accounting only: the publication bills to the light selection
/// region, as the inline selection path always did.
pub(crate) fn publish(selection: Selection) {
    let _census = crate::phase_census::span(crate::phase_census::Region::Lights);
    let Selection { lights, world_lights, candidates, sweeps, reused,
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        elapsed_ms,
    } = selection;
    #[cfg(not(feature="vita_renderer"))]
    crate::sim_maps::count("lights_candidates", candidates as u64);
    #[cfg(not(feature="vita_renderer"))]
    crate::sim_maps::count("lights_sweeps", sweeps as u64);
    crate::sim_maps::count("lights_cache_hits", reused as u64);
    #[cfg(not(feature="vita_renderer"))]
    crate::sim_maps::count("lights_selected", lights.len() as u64);
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    crate::sim_maps::probe::span("lights_select", elapsed_ms);
    #[cfg(target_os="vita")]
    crate::frame_profile::counts(&[("lights_candidates", candidates as u64),
        ("lights_sweeps", sweeps as u64), ("lights_selected", lights.len() as u64)]);
    #[cfg(all(not(target_os="vita"),feature="vita_renderer"))]
    for (name, value) in [("lights_candidates", candidates), ("lights_sweeps", sweeps), ("lights_selected", lights.len())] {
        crate::render_fx::retained::count(name,value as u64);
    }
    #[cfg(all(not(target_os="vita"),not(feature="vita_renderer")))]
    let _ = (candidates,sweeps);
    LIGHTS.with(|v| *v.borrow_mut() = Published { models: lights, world: world_lights });
}
#[cfg(test)]
fn select_visible(lights: Vec<Light>, eye: Vec3, limit: usize, early: bool,
    visible: impl FnMut(&Light) -> bool) -> (Vec<Light>, usize, usize) {
    let (lights, _, candidates, sweeps) = select_streams(lights, eye, limit, early, visible);
    (lights, candidates, sweeps)
}
fn select_streams(mut lights: Vec<Light>, eye: Vec3, limit: usize, early: bool,
    mut visible: impl FnMut(&Light) -> bool) -> (Vec<Light>, Vec<Light>, usize, usize) {
    lights.retain(|l| {
        l.position.is_finite() && l.color.is_finite() && l.radius > 0. && l.radius <= 8192.
    });
    lights.sort_by(|a, b| score(*b, eye).total_cmp(&score(*a, eye)));
    lights.truncate(32);
    let candidates = lights.len();
    // A receiver can be visible even when the light origin is behind a pillar
    // or in the floor. Camera line-of-sight belongs to the model/flare route,
    // not to world receiver selection.
    let world_lights = lights.iter().filter(|l| !l.only_models && l.color != Vec3::ZERO)
        .take(limit).copied().collect();
    let mut sweeps = 0;
    let mut successes = 0;
    lights.retain(|l| {
        if early && successes == limit { return false; }
        sweeps += 1;
        let accepted = visible(l);
        successes += usize::from(accepted);
        accepted
    });
    lights.truncate(limit);
    (lights, world_lights, candidates, sweeps)
}

fn score(light: Light, eye: Vec3) -> f32 {
    light.radius / (light.position.distance(eye) + light.radius)
}
pub(crate) fn fixture_lights(lights: Vec<Light>) {
    let lights: Vec<_> = lights.into_iter().take(8).collect();
    LIGHTS.with(|v| *v.borrow_mut() = Published { world: lights.clone(), models: lights });
}
pub(crate) fn count() -> usize {
    LIGHTS.with(|l| l.borrow().models.len())
}
pub fn uniforms() -> Vec<UniformDesc> {
    (0..8)
        .flat_map(|i| {
            [
                UniformDesc::new(&format!("FxLight{i}"), UniformType::Float4),
                UniformDesc::new(&format!("FxColor{i}"), UniformType::Float4),
            ]
        })
        .collect()
}
pub fn fragment(source: &str) -> String {
    fragment_slots(source, 8)
}

pub(crate) fn fragment_slots(source: &str, slots: usize) -> String {
    #[cfg(feature = "vita_renderer")]
    if crate::render::vita_renderer::config().simple_dynamic_lights {
        return source.replace("// LIGHTS", "vec3 dynamicLight(vec3 position){return vec3(0.0);}\n");
    }
    let mut s = String::new();
    for i in 0..slots {
        s += &format!("uniform vec4 FxLight{i}; uniform vec4 FxColor{i};\n");
    }
    s += "vec3 dynamicLight(vec3 position){vec3 light=vec3(0.0);\n";
    for i in 0..slots {
        s+=&format!("if(FxColor{i}.w>0.5)light+=FxColor{i}.rgb*max(0.0,1.0-distance(position,FxLight{i}.xyz)/max(FxLight{i}.w,0.001));\n");
    }
    s += "return light;}\n";
    source.replace("// LIGHTS", &s)
}
pub fn apply(material: &Material, model: bool, enabled: bool) {
    // When retail actor/prop vertex lighting is active, model-stream dynamic
    // lights already reach the vertices: `cube_sample` keeps them beside the
    // cube and the CPU skin adds the retail per-vertex term (a GPU skin draw
    // with one falls back to the CPU skin). Avoid adding them a second time
    // per pixel in the fragment shader.
    let enabled = enabled && !(model && has_level_lighting());
    LIGHTS.with(|lights| {
        let selected = lights.borrow();
        let lights = if model { &selected.models } else { &selected.world };
        for i in 0..8 {
            let light = lights
                .get(i)
                .filter(|l| enabled && (model || !l.only_models));
            material.set_uniform(
                &format!("FxLight{i}"),
                light.map_or(Vec4::ZERO, |l| l.position.extend(l.radius)),
            );
            material.set_uniform(
                &format!("FxColor{i}"),
                light.map_or(Vec4::ZERO, |l| l.color.extend(if l.additive { 2. } else { 1. })),
            );
        }
    });
}
/// The direct actor shader receives the same selected lights and models-only mask.
#[cfg(feature = "vita_renderer")]
pub(crate) fn packed(model: bool, enabled: bool) -> [[f32; 4]; 16] {
    let enabled = enabled && !(model && has_level_lighting());
    LIGHTS.with(|lights| {
        let selected = lights.borrow();
        let lights = if model { &selected.models } else { &selected.world };
        let mut result = [[0.; 4]; 16];
        for i in 0..8 {
            if let Some(l) = lights
                .get(i)
                .filter(|l| enabled && (model || !l.only_models))
            {
                result[i * 2] = l.position.extend(l.radius).to_array();
                result[i * 2 + 1] = l.color.extend(if l.additive { 2. } else { 1. }).to_array();
            }
        }
        result
    })
}
pub fn load_art(assets: &mut Assets) -> Result<()> {
    if SHADOW.with(|s| s.borrow().is_some()) {
        return Ok(());
    }
    let specs = texture::read_materials(assets)?;
    CROQUET.with(|s| {
        *s.borrow_mut() =
            crate::particles::declared_lights(assets, "croquetball").unwrap_or_default()
    });
    for (slot, names) in [
        (false, &["markshadow", "textures/common/shadow"] as &[&str]),
        (true, &["flare", "lensflare", "textures/sprites/flare"]),
    ] {
        for name in names {
            if let Some(path) = texture::resolve(assets, name, &specs) {
                let image = texture::decode(assets, &path)?;
                let t = crate::texture::upload_rgba8(image.width, image.height, &image.pixels);
                t.set_filter(FilterMode::Linear);
                if slot {
                    FLARE.with(|s| *s.borrow_mut() = Some(t));
                } else {
                    SHADOW.with(|s| *s.borrow_mut() = Some(t));
                }
                break;
            }
        }
    }
    Ok(())
}
pub fn croquet(position: Vec3) -> Vec<Light> {
    CROQUET.with(|s| {
        s.borrow()
            .iter()
            .map(|l| Light {
                position: position + l.position,
                ..*l
            })
            .collect()
    })
}
/// Retail Alice shadow (DR-12, cgame `0x3001eb60`): a 130-unit downward trace from
/// `origin + 5`, a model-derived radius, alpha `(1 - fraction) * 0.7`, and a
/// multiplicative darken blend (`dst * (1 - src)`).
const SHADOW_TRACE: f32 = 130.;
const SHADOW_ALPHA: f32 = 0.7;
thread_local! { static PLAYER_SHADOW_RADIUS: std::cell::Cell<f32> = const { std::cell::Cell::new(0.) }; }
/// The player's model-derived shadow radius, published by the Alice draw path.
pub fn set_player_shadow_radius(radius: f32) {
    PLAYER_SHADOW_RADIUS.with(|r| r.set(radius.max(0.)));
}
fn player_shadow_radius(fallback: f32) -> f32 {
    PLAYER_SHADOW_RADIUS.with(|r| { let radius = r.get(); if radius > 0. { radius } else { fallback } })
}
/// Fixed-size collision results; texture and generated vertices remain renderer-owned.
#[derive(Clone,Copy)]
pub(crate) struct ShadowInput {center:Vec3,tangent:Vec3,bitangent:Vec3,radius:f32,alpha:[u8;26]}
impl ShadowInput {
    /// Fan vertex count: the centre plus 25 rim points (the last closes the fan).
    pub(crate) const VERTICES: usize = 26;
    pub(crate) fn alpha(&self, index: usize) -> u8 { self.alpha[index] }
    pub(crate) fn position(&self,index:usize)->(Vec3,Vec2) {
        if index==0 {return (self.center,Vec2::splat(0.5));}
        let a=(index-1) as f32*std::f32::consts::TAU/24.;
        (self.center+(self.tangent*a.cos()+self.bitangent*a.sin())*self.radius,vec2(a.cos(),a.sin())*0.5+Vec2::splat(0.5))
    }
}
/// The retail darken blend `dst * (1 - src)`: source factor zero, destination
/// factor one minus source alpha, with the vertex alpha `(1 - fraction) * 0.7`.
pub(crate) fn shadow_blend() -> crate::materials::Blend {
    crate::materials::Blend::Factors(0, 7)
}
fn shadow_geometry(world:&World,feet:Vec3,radius:f32)->(Option<ShadowInput>,u32) {
    contact_shadow(world,feet,player_shadow_radius(radius))
}
/// The DR-12 contact rule for any caster with an explicit radius (Alice and NPCs, DR-13).
/// Returns the shadow, or `None` past the 130-unit trace, and the number of world sweeps.
pub(crate) fn contact_shadow(world:&World,feet:Vec3,radius:f32)->(Option<ShadowInput>,u32) {
    let start=feet+Vec3::Z*5.;
    let hit=world.sweep(start,start-Vec3::Z*SHADOW_TRACE,Vec3::ZERO);
    if hit.fraction>=1. || hit.normal.z<0.4 {return (None,1);}
    let center=start.lerp(start-Vec3::Z*SHADOW_TRACE,hit.fraction)+hit.normal*0.3;
    let strength=(1.-hit.fraction)*SHADOW_ALPHA;
    let tangent=hit.normal.cross(Vec3::X).normalize_or_zero();let bitangent=hit.normal.cross(tangent);
    let mut input=ShadowInput{center,tangent,bitangent,radius,alpha:[0;26]};
    for i in 0..26 {
        let position=input.position(i).0;
        let h=world.sweep(position+hit.normal*2.,position-hit.normal*5.,Vec3::ZERO);
        input.alpha[i]=if h.fraction<1. {(strength*255.) as u8}else{0};
    }
    (Some(input),27)
}
pub(crate) fn resolve_shadow(world:&World,feet:Vec3,radius:f32)->(Option<ShadowInput>,u32) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) {return (None,0);}
    shadow_geometry(world,feet,radius)
}
/// The shared contact-shadow image (`markshadow`), once `load_art` found it.
pub(crate) fn shadow_texture() -> Option<Texture2D> { SHADOW.with(|s| s.borrow().clone()) }
#[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
pub(crate) fn with_fixture_shadow_texture<T>(texture: Texture2D, draw: impl FnOnce() -> T) -> T {
    struct Reset(Option<Texture2D>);
    impl Drop for Reset { fn drop(&mut self) { SHADOW.with(|s| s.replace(self.0.take())); } }
    let _reset = Reset(SHADOW.with(|s| s.replace(Some(texture))));
    draw()
}
pub(crate) fn draw_shadow_input(input:&Option<ShadowInput>) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) {return;}
    let Some(input)=input else{return;};
    let Some(texture)=SHADOW.with(|s|s.borrow().clone()) else{return;};
    let mut vertices=Vec::new();let mut indices=Vec::new();
    for i in 0..26 {let (position,uv)=input.position(i);vertices.push(Vertex{position,uv,normal:Vec4::ZERO,color:[0,0,0,input.alpha[i]]});}
    for i in 1..=24 {indices.extend([0,i,i+1]);}
    crate::render_fx::effect(&Mesh::new(crate::mesh::MeshData {upload_identity:None,surface:None,vertices,indices,texture:Some(texture)}),shadow_blend());
}
pub fn shadow(world: &World, feet: Vec3, radius: f32) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) { return; }
    let Some(texture) = SHADOW.with(|s| s.borrow().clone()) else {
        return;
    };
    let radius = player_shadow_radius(radius);
    let start = feet + Vec3::Z * 5.;
    let hit = world.sweep(start, start - Vec3::Z * SHADOW_TRACE, Vec3::ZERO);
    if hit.fraction >= 1. || hit.normal.z < 0.4 {
        return;
    }
    let center = start.lerp(start - Vec3::Z * SHADOW_TRACE, hit.fraction) + hit.normal * 0.3;
    let strength = (1. - hit.fraction) * SHADOW_ALPHA;
    let tangent = hit.normal.cross(Vec3::X).normalize_or_zero();
    let bitangent = hit.normal.cross(tangent);
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for (position, uv) in [(center, Vec2::splat(0.5))]
        .into_iter()
        .chain((0..=24).map(|i| {
            let a = i as f32 * std::f32::consts::TAU / 24.;
            (
                center + (tangent * a.cos() + bitangent * a.sin()) * radius,
                vec2(a.cos(), a.sin()) * 0.5 + Vec2::splat(0.5),
            )
        }))
    {
        // Clip each rim point against nearby support; shadows never bridge a pit.
        let h = world.sweep(
            position + hit.normal * 2.,
            position - hit.normal * 5.,
            Vec3::ZERO,
        );
        vertices.push(Vertex {
            position,
            uv,
            normal: Vec4::ZERO,
            color: [
                0,
                0,
                0,
                if h.fraction < 1. {
                    (strength * 255.) as u8
                } else {
                    0
                },
            ],
        });
    }
    for i in 1..=24 {
        indices.extend([0, i, i + 1]);
    }
    crate::render_fx::effect(
        &Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
            vertices,
            indices,
            texture: Some(texture),
        }),
        shadow_blend(),
    );
}
pub fn flares(eye: Vec3, direction: Vec3) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    let Some(texture) = FLARE.with(|s| s.borrow().clone()) else {
        return;
    };
    LIGHTS.with(|lights| {
        for l in lights.borrow().models.iter().filter(|l| l.flare) {
            let right = direction.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
            let up = right.cross(direction).normalize_or_zero();
            let r = l.radius.clamp(8., 48.);
            let color: [u8; 4] = Color::new(
                l.color.x,
                l.color.y,
                l.color.z,
                (eye.distance(l.position) / 32.).min(1.),
            )
            .into();
            let vertices = [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)]
                .into_iter()
                .map(|(x, y)| Vertex {
                    position: l.position + (right * x + up * y) * r,
                    uv: vec2(x * 0.5 + 0.5, 0.5 - y * 0.5),
                    normal: Vec4::ZERO,
                    color,
                })
                .collect();
            crate::render_fx::effect(
                &Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                    vertices,
                    indices: vec![0, 1, 2, 0, 2, 3],
                    texture: Some(texture.clone()),
                }),
                crate::materials::Blend::Add,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn per_frame_cached_selection_matches_with_camera_lights_and_dynamic_blockers_moving() {
        let mut world = World::fixture(&[(vec3(4., -4., -100.), vec3(6., 4., 100.))]);
        let mut frames = 0;
        for frame in 0..200 {
            world.set_dynamic(vec![crate::collision::Collider::fixture(
                vec3(3., frame as f32 % 11. - 5., -20.), vec3(4., frame as f32 % 11. - 3., 20.))]);
            world.set_settled_supports(vec![]);
            let eye = vec3(0., (frame / 20) as f32 - 5., 0.);
            let lights: Vec<_> = (0..40).map(|i| Light {
                position: vec3(10., i as f32 - 20. + (frame / 7) as f32, 0.),
                color: vec3(frame as f32, i as f32, 1.), radius: 100., only_models: i%2==0, flare:i%3==0, additive: i%5==0,
            }).collect();
            for limit in [2, 8] {
                let (a,_,_) = select_visible(lights.clone(),eye,limit,true, |l| world.sweep(eye,l.position,Vec3::ZERO).fraction >= 0.995);
                let (b,_,_) = select_visible(lights.clone(),eye,limit,true, |l| world.light_visible_cached(eye,l.position).0);
                assert_eq!(format!("{a:?}"),format!("{b:?}"), "frame={frame} limit={limit}");
            }
            frames += 1;
        }
        assert_eq!(frames,200);
        // A static-clear certificate never caches visibility of a dynamic door.
        let mut world = World::fixture(&[]);
        let light = vec3(10.,0.,0.);
        assert_eq!(world.light_visible_cached(Vec3::ZERO,light),(true,false));
        world.set_dynamic(vec![crate::collision::Collider::fixture(vec3(4.,-1.,-1.),vec3(6.,1.,1.))]);
        assert_eq!(world.light_visible_cached(Vec3::ZERO,light),(false,false));
        world.set_dynamic(vec![]);
        assert_eq!(world.light_visible_cached(Vec3::ZERO,light),(true,false));
        // Cache ownership cannot cross maps, even with identical endpoints.
        let wall = World::fixture(&[(vec3(4.,-1.,-1.),vec3(6.,1.,1.))]);
        assert_eq!(wall.light_visible_cached(Vec3::ZERO,light),(false,false));
        assert_eq!(wall.light_visible_cached(Vec3::ZERO,light),(false,true));
        assert_eq!(world.light_visible_cached(Vec3::ZERO,light),(true,false));
    }
    #[test]
    fn early_visibility_preserves_stable_order_boundary_values_and_flares() {
        let lights: Vec<_> = (0..40).map(|i| Light { position: Vec3::X * i as f32,
            color: vec3(i as f32, 2., 3.), radius:100., only_models:i%2==0, flare:i%3==0, additive: i%5==0 }).collect();
        for mask in 0_u32..256 {
            for limit in [2,8] {
                let visible = |l: &Light| {
                    let id = l.position.x as u32;
                    id < 8 && mask & (1 << id) != 0
                };
                let (old, candidates, full) = select_visible(lights.clone(), Vec3::ZERO,limit,false,visible);
                let (new, _, early) = select_visible(lights.clone(), Vec3::ZERO,limit,true,visible);
                assert_eq!(candidates,32); assert_eq!(full,32); assert!(early<=full);
                assert_eq!(format!("{old:?}"),format!("{new:?}"));
                if new.len()==limit {assert!(early<=8);}
            }
        }
        // Equal scores retain declaration order. The 33rd candidate cannot enter.
        let tied: Vec<_> = (0..40).map(|i|Light {position:Vec3::ZERO,color:Vec3::splat(i as f32),..lights[0]}).collect();
        let (selected,_,sweeps)=select_visible(tied,Vec3::ZERO,2,true,|l|l.color.x>=30.);
        assert_eq!(selected.iter().map(|l|l.color.x).collect::<Vec<_>>(),[30.,31.]);
        assert_eq!(sweeps,32);
    }
    #[test]
    fn early_visibility_matches_reference_across_moving_blockers() {
        let lights:Vec<_>=(0..40).map(|i|Light {position:vec3(10.,i as f32-20.,0.),
            color:Vec3::ONE,radius:100.,only_models:false,flare:true,additive:false}).collect();
        for shift in [-30.,-10.,0.,10.,30.] {
            let world=World::fixture(&[(vec3(5.,shift-4.,-20.),vec3(6.,shift+4.,20.))]);
            let visible=|l:&Light|world.sweep(Vec3::ZERO,l.position,Vec3::ZERO).fraction>=0.995;
            let (a,_,_)=select_visible(lights.clone(),Vec3::ZERO,2,false,visible);
            let (b,_,_)=select_visible(lights.clone(),Vec3::ZERO,2,true,visible);
            assert_eq!(format!("{a:?}"),format!("{b:?}"));
        }
    }
    #[test]
    fn light_selection_is_bounded_and_rejects_nonfinite() {
        let mut lights = (0..100)
            .map(|i| Light {
                position: Vec3::X * i as f32,
                color: Vec3::ONE,
                radius: 100.,
                only_models: false,
                flare: false, additive: false,
            })
            .collect::<Vec<_>>();
        lights.push(Light {
            position: Vec3::splat(f32::NAN),
            ..lights[0]
        });
        select(lights, Vec3::ZERO, &World::fixture(&[]));
        LIGHTS.with(|l| {
            let l = l.borrow();
            assert_eq!(l.models.len(), 8);
            assert_eq!(l.models[0].position, Vec3::ZERO);
        });
    }
    #[test]
    fn resolved_selection_survives_world_mutation_until_publication() {
        let mut world = World::fixture(&[]);
        let light = Light { position: Vec3::X * 10., color: Vec3::ONE,
            radius: 100., only_models: false, flare: true, additive: true };
        let input = resolve(vec![light], Vec3::ZERO, &world);
        world.set_dynamic(vec![crate::collision::Collider::fixture(
            vec3(4., -1., -1.), vec3(6., 1., 1.))]);
        select(vec![light], Vec3::ZERO, &world);
        assert_eq!(count(), 0);
        publish(input);
        LIGHTS.with(|lights| {
            let lights = lights.borrow();
            assert_eq!(lights.models.len(), 1);
            assert_eq!(lights.models[0].position, light.position);
            assert!(lights.models[0].flare && lights.models[0].additive);
            assert!(lights.world[0].additive);
        });
    }
    #[test]
    fn world_receivers_are_not_starved_by_model_slots_or_camera_occlusion() {
        let model = Light { only_models: true, ..Light::client(Vec3::ZERO, Vec3::ONE, 32.) };
        let world = Light::client(Vec3::X * 4., Vec3::ONE, 32.);
        let (models, receivers, _, _) =
            select_streams(vec![model, model, world], Vec3::ZERO, 2, true, |l| l.only_models);
        assert!(models.iter().all(|l| l.only_models));
        assert_eq!(receivers.len(), 1);
        assert_eq!(receivers[0].position, world.position);
    }
    #[test]
    fn retail_projection_uses_plane_distance_dominant_axis_and_blend_bit() {
        let (uv, color) = projected_vertex(vec3(1., 2., -4.), Vec3::Z, 8.);
        assert_eq!(uv, vec2(0.59375, 0.6875));
        assert_eq!(color, 127);
        assert_eq!(projected_vertex(vec3(-4., 1., 2.), Vec3::X, 8.), (uv, color));
        assert_eq!(projected_vertex(Vec3::Z * 9., Vec3::Z, 8.).1, 0);
        let b = Vec3::splat(0.25);
        let s = Vec3::splat(0.5);
        assert_eq!(projected_blend(b, s, ClientFlags::parse(["1"])), Vec3::splat(0.375));
        assert_eq!(projected_blend(b, s, ClientFlags::parse(["additive"])), Vec3::splat(0.625));
    }
    #[test]
    fn server_pack_truncates_high_bytes_and_keeps_client_radius_unquantized() {
        let pack = |r| Light::server_projectile(Vec3::ZERO, vec3(3., 0.5, -1.), r);
        assert_eq!(pack(7.99).radius, 0.);
        assert_eq!(pack(8.).radius, 8.);
        assert_eq!(pack(3000.).radius, 2040.);
        assert_eq!(pack(150.).color, vec3(1., 127. / 255., 0.));
        assert_eq!(Light::client(Vec3::ZERO, Vec3::ONE, 125.).radius, 125.);
    }
    #[test]
    fn opaque_wall_rejects_light_and_flare() {
        let world = World::fixture(&[(vec3(5., -20., -20.), vec3(6., 20., 20.))]);
        select(
            vec![Light {
                position: Vec3::X * 10.,
                color: Vec3::ONE,
                radius: 100.,
                only_models: false,
                flare: true, additive: false,
            }],
            Vec3::ZERO,
            &world,
        );
        assert_eq!(count(), 0);
    }
}

#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
pub(crate) fn selected_bits() -> Vec<Vec<u32>> {
    LIGHTS.with(|lights| lights.borrow().models.iter().map(|l| {
        let mut bits = l.position.to_array().map(f32::to_bits).to_vec();
        bits.extend(l.color.to_array().map(f32::to_bits));
        bits.extend([l.radius.to_bits(), u32::from(l.only_models), u32::from(l.flare), u32::from(l.additive)]);
        bits
    }).collect())
}

#[cfg(test)]
mod snapshot_shadow_tests {
    use super::*;
    #[test]
    fn shadow_collision_input_is_owned_clips_pit_rims_and_handles_no_support() {
        fn send<T:Send>(){}send::<ShadowInput>();
        let mut world=World::fixture(&[(vec3(-4.,-4.,-20.),vec3(4.,4.,-10.))]);
        let (input,queries)=shadow_geometry(&world,Vec3::ZERO,22.);let input=input.unwrap();assert_eq!(queries,27);
        assert!(input.alpha[0]>0);assert!(input.alpha[1..].iter().all(|a|*a==0));
        let original=input.position(0).0.to_array().map(f32::to_bits);
        world=World::fixture(&[]);assert!(shadow_geometry(&world,Vec3::ZERO,22.).0.is_none());
        assert_eq!(input.position(0).0.to_array().map(f32::to_bits),original);
        assert!((0..26).all(|i|input.position(i).0.is_finite()));
    }
}

/// Retail actor lighting and the DR-12 Alice shadow (track P2-4a-2).
#[cfg(test)]
mod retail_actor_lighting_tests {
    use super::*;
    use crate::bsp::Bsp;
    use std::sync::Arc;

    /// A synthetic map with one plane, two leafs (one solid), a 1x1x1 grid cell and
    /// the given sphere lights in leaf 0. `ambientlight` is absent, so the cube base
    /// is black, which makes every contribution measurable.
    fn synthetic_map(lights: &[(Vec3, Vec3, f32)]) -> Arc<Bsp> {
        let spots: Vec<_> = lights.iter().map(|&(o, c, i)| (o, c, i, None)).collect();
        synthetic_spot_map(&spots)
    }
    /// As `synthetic_map`, with an optional `(direction, signed radius)` spot per light.
    fn synthetic_spot_map(lights: &[(Vec3, Vec3, f32, Option<(Vec3, f32)>)]) -> Arc<Bsp> {
        let mut b = vec![0u8; 212];
        b[..4].copy_from_slice(b"FAKK");
        b[4..8].copy_from_slice(&42i32.to_le_bytes());
        let mut add = |lump: usize, bytes: &[u8]| {
            let at = 12 + lump * 8;
            let start = b.len();
            b[at..at + 4].copy_from_slice(&(start as i32).to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
            b.extend_from_slice(bytes);
        };
        let mut plane = [0u8; 16];
        plane[8..12].copy_from_slice(&1f32.to_le_bytes()); // normal (0, 0, 1), distance 0
        add(1, &plane);
        let mut leafs = [0u8; 96];
        leafs[48..52].copy_from_slice(&(-1i32).to_le_bytes()); // leaf 1 is solid
        add(8, &leafs);
        let mut node = [0u8; 36];
        node[4..8].copy_from_slice(&(-1i32).to_le_bytes()); // front child: leaf 0
        node[8..12].copy_from_slice(&(-2i32).to_le_bytes()); // behind child: leaf 1
        add(9, &node);
        // World model 0: zero bounds, so the grid is one cell at the origin.
        add(13, &[0; 40]);
        add(16, &[10, 20, 30, 100, 50, 200, 64, 64]);
        let mut lump17 = Vec::new();
        for (origin, color, intensity, spot) in lights {
            lump17.extend(origin.to_array().into_iter().flat_map(f32::to_le_bytes));
            lump17.extend(color.to_array().into_iter().flat_map(f32::to_le_bytes));
            lump17.extend(intensity.to_le_bytes());
            lump17.extend(0i32.to_le_bytes()); // leaf 0
            lump17.extend(0i32.to_le_bytes()); // no trace
            lump17.extend(i32::from(spot.is_some()).to_le_bytes()); // spot flag
            let (dir, radius) = spot.unwrap_or((Vec3::ZERO, 0.));
            lump17.extend(dir.to_array().into_iter().flat_map(f32::to_le_bytes)); // offset 40
            lump17.extend(radius.to_le_bytes()); // offset 52
            lump17.extend(0f32.to_le_bytes()); // no cap
        }
        add(17, &lump17);
        let mut lump18 = Vec::new();
        for index in 0..lights.len() {
            lump18.extend((index as i32).to_le_bytes());
        }
        lump18.extend((-1i32).to_le_bytes()); // leaf 0 list
        lump18.extend((-1i32).to_le_bytes()); // leaf 1 list
        add(18, &lump18);
        Arc::new(Bsp::parse(&b).expect("synthetic map"))
    }

    #[test]
    fn grid_sampling_matches_the_retail_formulas() {
        install_level(&synthetic_map(&[]));
        let light = grid_sample(Vec3::ZERO);
        // Trilinear over one cell: ambient x 0.5, directed x 1, direction decoded
        // from the 1024-entry sine table with a 360/1023 degree step.
        assert_eq!(light.ambient, vec3(5., 10., 15.));
        assert_eq!(light.directed, vec3(100., 50., 200.));
        assert!(light.dir.length() > 0.99 && (light.dir - vec3(0., 1., 0.)).length() < 0.01);
        // 0x498db0: facing the light adds `d * directed`, facing away keeps ambient.
        let facing = light.shade(vec3(0., 1., 0.));
        assert_eq!(facing, [(5. + 100. * light.dir.y) as u8, (10. + 50. * light.dir.y) as u8,
            (15. + 200. * light.dir.y) as u8]);
        assert_eq!(light.shade(vec3(0., -1., 0.)), [5, 10, 15]);
        // Outside the grid the position clamps to the edge cell and never panics.
        let clamped = grid_sample(vec3(1e6, -1e6, 1e6));
        assert_eq!(clamped.ambient, vec3(5., 10., 15.));
        // Without an installed level the retail fallback is identityLight * 150.
        clear_level();
        assert_eq!(grid_sample(Vec3::ZERO).ambient, Vec3::splat(150.));
        clear_level();
    }

    #[test]
    fn cube_base_sun_and_identity_follow_the_retail_paths() {
        // A map without sphere lights ends the path at the identity-light byte.
        install_level(&synthetic_map(&[]));
        assert_eq!(cube_sample(Vec3::ZERO, 16.), CubeLight::IDENTITY);
        assert_eq!(CubeLight::IDENTITY.shade(vec3(0., 0., -1.)), [255; 3]);
        // One static light: base 0 plus `max(0, dot(v, axis)) * I * colour` per face.
        let map = synthetic_map(&[(vec3(192., 0., 0.), Vec3::splat(1.), 30.)]);
        install_level(&map);
        let cube = cube_sample(Vec3::ZERO, 16.);
        // Deep behind the plane every sample point lands in the solid leaf, whose
        // list is empty, so the cube keeps only the black ambient base.
        assert_eq!(cube_sample(vec3(0., 0., -100.), 16.).shade(Vec3::Y), [0; 3]);
        let intensity = 30. * 30000. / (192. * 192.);
        let face = cube.shade(Vec3::X)[0] as f32;
        assert!((face - intensity).abs() < 1.5, "plus-X face {face} vs {intensity}");
        // The opposite face sees the light edge-on: zero contribution, and a
        // side face only gains the small tilt `radius` gives the vector.
        assert_eq!(cube.shade(-Vec3::X), [0; 3]);
        let side = cube.shade(Vec3::Y)[0];
        assert!(side > 0 && side <= 3, "side face {side}");
        clear_level();
    }

    #[test]
    fn retail_rsqrt_matches_the_magic_constant_step() {
        // One Newton step on the 0x5f3759df estimate: within 0.18 % of 1/sqrt(x).
        for x in [1e-3_f32, 0.5, 1., 2., 1024., 40000., 1e7] {
            let exact = 1. / x.sqrt();
            assert!(((rsqrt(x) - exact) / exact).abs() < 1.8e-3, "rsqrt({x})");
        }
        assert_eq!(rsqrt(1024.), 1.5 * f32::from_bits(0x5f37_59df - (1024f32.to_bits() >> 1))
            - 0.5 * 1024. * f32::from_bits(0x5f37_59df - (1024f32.to_bits() >> 1)).powi(3));
        assert!(rsqrt(0.).is_finite());
    }

    /// The hoisted spot branch (`spot_term` + `add_spot`) against the per-face loop it
    /// replaced, bit for bit, over slopes, sliding radii, distances and directions.
    #[test]
    fn hoisted_spot_branch_matches_the_per_face_loop() {
        fn per_face(faces: &mut [Vec3; 6], light: &crate::bsp::SphereLight, sample: Vec3, entity_radius: f32) {
            let dir = light.spot_dir;
            let s = light.spot_radius;
            let (source, slope) = if s >= 0. { (light.origin, s) } else {
                let p = sample - light.origin;
                let mut perp = p - p.dot(dir) * dir;
                let len = perp.length();
                if len > -s { perp *= -s / len; }
                (light.origin + perp, 1.25)
            };
            let d = source - sample;
            let intensity = light.intensity * LIGHT_K / d.dot(d).max(1.);
            if intensity < 1. { return; }
            let along = -dir.dot(d);
            if along < -entity_radius { return; }
            for (face, axis) in CUBE_AXES.iter().enumerate() {
                let w = -axis.dot(dir);
                if w < 0. || along < 0. { continue; }
                let r = (d + along * dir).length();
                let cone = along * slope;
                if r > cone { continue; }
                let edge = if r > cone - 32. { (cone - r) / 32. } else { 1. };
                let c = w * intensity * edge;
                if c >= 0. { faces[face] += light.color * c; }
            }
        }
        let mut seed = 0x2545_f491_u32;
        let mut next = || { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 8) as f32 / (1u32 << 24) as f32 };
        let mut lit = 0;
        for _ in 0..20_000 {
            let dir = vec3(next() - 0.5, next() - 0.5, next() - 0.8).normalize_or(Vec3::NEG_Z);
            let spot_radius = if next() < 0.3 { 0.1 + next() * 1.2 } else { -next() * 200. };
            let light = crate::bsp::SphereLight {
                origin: vec3(next() * 600. - 300., next() * 600. - 300., next() * 300.),
                color: vec3(next(), next(), next()), intensity: next() * 20. - 2., leaf: 0,
                needs_trace: false, spot: true, spot_dir: dir, spot_radius, cap: 0.,
            };
            let sample = vec3(next() * 400. - 200., next() * 400. - 200., next() * 100. - 50.);
            let entity_radius = next() * 40.;
            let mut reference = [Vec3::splat(3.); 6];
            per_face(&mut reference, &light, sample, entity_radius);
            let mut cube = CubeLight::from_faces([Vec3::splat(3.); 6]);
            if let Some(term) = spot_term(&light, sample, entity_radius) {
                cube.add_spot(&light, term);
            }
            let bits = |f: &[Vec3; 6]| f.map(|v| v.to_array().map(f32::to_bits));
            assert_eq!(bits(&cube.faces), bits(&reference), "{light:?} at {sample}");
            lit += usize::from(cube.faces != [Vec3::splat(3.); 6]);
        }
        assert!(lit > 500, "the sweep must light enough samples to mean something: {lit}");
    }
    #[test]
    fn spot_lights_follow_the_retail_cone() {
        let down = vec3(0., 0., -1.);
        let intensity = 40.;
        // Slope 1: the cone is as wide as it is deep, with a 32-unit soft edge.
        install_level(&synthetic_spot_map(&[(vec3(0., 0., 200.), Vec3::ONE, intensity, Some((down, 1.)))]));
        let face = |cube: CubeLight, axis: usize| cube.faces[axis].x;
        let centre = cube_sample(Vec3::ZERO, 16.);
        let expected = intensity * LIGHT_K / (200. * 200.);
        assert_eq!(face(centre, 4), expected, "+Z face in the beam");
        // Only faces turned toward the light (`-dot(axis, dir) >= 0`) receive it.
        for axis in [0, 1, 2, 3, 5] {
            assert_eq!(face(centre, axis), 0., "face {axis}");
        }
        // Inside the soft edge the contribution falls linearly over 32 units.
        let edge = cube_sample(vec3(190., 0., 0.), 16.);
        let d = vec3(-190., 0., 200.);
        let soft = intensity * LIGHT_K / d.dot(d) * ((200. - 190.) / 32.);
        assert!((face(edge, 4) - soft).abs() < 1e-3, "edge {} vs {soft}", face(edge, 4));
        // Outside the cone nothing is added, unlike the point form.
        assert_eq!(face(cube_sample(vec3(210., 0., 0.), 16.), 4), 0.);
        // Below the light but behind the beam (`along < 0`) is dark too.
        install_level(&synthetic_spot_map(&[(vec3(0., 0., 200.), Vec3::ONE, intensity, Some((-down, 1.)))]));
        assert!(cube_sample(Vec3::ZERO, 16.).faces.iter().all(|f| *f == Vec3::ZERO));
        // A negative radius slides the light toward the sample by at most |s|,
        // then lights with slope 1.25.
        install_level(&synthetic_spot_map(&[(vec3(0., 0., 200.), Vec3::ONE, intensity, Some((down, -50.)))]));
        let slid = cube_sample(vec3(100., 0., 0.), 16.);
        let d = vec3(50., 0., 200.) - vec3(100., 0., 0.);
        let expected = intensity * LIGHT_K / d.dot(d);
        assert!((face(slid, 4) - expected).abs() < 1e-3, "slid {} vs {expected}", face(slid, 4));
        // At 300 units out the slid light is 250 off-axis: past the 1.25 cone of 250 - 32.
        let far = cube_sample(vec3(300., 0., 0.), 16.);
        let d = vec3(50., 0., 200.) - vec3(300., 0., 0.);
        let expected = intensity * LIGHT_K / d.dot(d) * ((250. - 250.) / 32.);
        assert_eq!(face(far, 4), expected);
        clear_level();
    }

    #[test]
    fn dynamic_lights_shade_per_vertex_and_leave_the_cube() {
        // One distant static light keeps the cube off the identity path.
        let map = synthetic_map(&[(vec3(2048., 0., 0.), Vec3::splat(1.), 1.)]);
        install_level(&map);
        fixture_lights(vec![]);
        let base = cube_sample(Vec3::ZERO, 16.);
        assert!(!base.has_dlights());
        let plain = grid_sample(Vec3::ZERO);
        let light = |position: Vec3, color: f32, additive: bool| Light {
            position, color: Vec3::splat(color), radius: 32.,
            only_models: true, flare: false, additive,
        };
        fixture_lights(vec![light(vec3(32., 0., 0.), 0.01, false)]);
        let lit = cube_sample(Vec3::ZERO, 16.);
        // 0x4a5ac0 selects the light; the cube faces do not change.
        assert!(lit.has_dlights());
        assert_eq!(lit.faces, base.faces);
        assert_eq!(lit.shade(Vec3::X), base.shade(Vec3::X));
        // 0x4a4fb0: `trunc(colour * K * radius * n.L * rsqrt(L.L)^3)` per vertex.
        let r = rsqrt(1024.);
        let gain = (0.01 * (LIGHT_K * 32. * 32. * (r * r * r))).trunc();
        let before = base.shade(Vec3::X)[0] as f32;
        assert_eq!(lit.shade_vertex(Vec3::ZERO, Vec3::X)[0] as f32, before + gain);
        // A vertex facing away (`n.L < 0`) keeps the cube colour.
        assert_eq!(lit.shade_vertex(Vec3::ZERO, -Vec3::X), base.shade(-Vec3::X));
        // The grid path is unchanged: `directed += colour * radius * 30000 / d^2`.
        let lit_grid = grid_sample(Vec3::ZERO);
        assert_eq!(lit_grid.directed, plain.directed + Vec3::splat(0.01 * 32. * 30000. / (32. * 32.)));
        // Selection gate: `|dl - sample| <= radius + entityRadius`.
        fixture_lights(vec![light(vec3(64., 0., 0.), 0.01, false)]);
        assert!(!cube_sample(Vec3::ZERO, 16.).has_dlights());
        assert!(cube_sample(Vec3::ZERO, 40.).has_dlights());
        // The C1 additive flag has no counterpart on this path.
        fixture_lights(vec![light(vec3(32., 0., 0.), 0.01, true)]);
        assert_eq!(cube_sample(Vec3::ZERO, 16.), lit);
        // A channel past 255 renormalizes the colour to 255.
        fixture_lights(vec![Light { color: vec3(1., 0.5, 0.), ..light(vec3(32., 0., 0.), 0., false) }]);
        let hot = cube_sample(Vec3::ZERO, 16.).shade_vertex(Vec3::ZERO, Vec3::X);
        assert_eq!(hot[0], 255);
        assert!(hot[1] > 100 && hot[1] < 200 && hot[2] < hot[1], "renormalized {hot:?}");
        fixture_lights(vec![]);
        clear_level();
    }

    /// The retail Alice shadow (DR-12): 130-unit trace from `origin + 5`,
    /// alpha `(1 - fraction) * 0.7`, model-derived radius, and no shadow past 130.
    #[test]
    fn alice_shadow_follows_the_retail_rule() {
        set_player_shadow_radius(0.);
        let floor = |top: f32| World::fixture(&[(vec3(-4., -4., top - 10.), vec3(4., 4., top))]);
        // Ground contact: the trace starts five units above the origin.
        let (input, queries) = shadow_geometry(&floor(-10.), Vec3::ZERO, 22.);
        assert_eq!(queries, 27);
        let input = input.expect("ground contact shadow");
        assert_eq!(input.alpha[0], ((1. - 15. / 130.) * 0.7 * 255.) as u8);
        assert!(input.alpha[0] > 150, "contact alpha {}", input.alpha[0]);
        // Elevated fade-out: one unit short of the trace the shadow nearly vanishes.
        let (fade, _) = shadow_geometry(&floor(-124.), Vec3::ZERO, 22.);
        assert!(fade.unwrap().alpha[0] <= 2);
        // Beyond the 130-unit trace there is no shadow, at any depth.
        assert!(shadow_geometry(&floor(-126.), Vec3::ZERO, 22.).0.is_none());
        assert!(shadow_geometry(&floor(-300.), Vec3::ZERO, 22.).0.is_none());
        // The model-derived radius replaces the caller's fallback once published.
        set_player_shadow_radius(40.);
        let (input, _) = shadow_geometry(&floor(-10.), Vec3::ZERO, 22.);
        let input = input.unwrap();
        let center = input.position(0).0;
        assert_eq!(input.position(1).0.distance(center), 40.);
        set_player_shadow_radius(0.);
        let (input, _) = shadow_geometry(&floor(-10.), Vec3::ZERO, 22.);
        assert_eq!(input.unwrap().position(1).0.distance(center), 22.);
        set_player_shadow_radius(0.);
    }

    fn retail_map(assets: &mut crate::assets::Assets, name: &str) -> Arc<Bsp> {
        let map = Arc::new(Bsp::parse(&assets.read(&format!("maps/{name}.bsp")).unwrap()).unwrap());
        install_level(&map);
        map
    }
    fn average(cube: CubeLight) -> f32 {
        cube.faces.iter().map(|f| (f.x + f.y + f.z) / 3.).sum::<f32>() / 6.
    }

    /// Actors follow the local room brightness on four retail maps instead of the
    /// old fixed grey: near a strong sphere light the cube is bright, in the void
    /// it falls back to the worldspawn ambient, and the grid tracks its own cell.
    #[test]
    fn retail_actors_match_local_room_brightness() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).unwrap();
        for name in ["wchess1", "hatter2", "centipede1", "grounds2"] {
            let map = retail_map(&mut assets, name);
            let grid = map.light_grid.as_ref().expect("grid");
            let cell = |index: usize| -> (f32, Vec3) {
                let cell = &grid.cells[index];
                let ambient = cell[0] as f32 + cell[1] as f32 + cell[2] as f32;
                let (bx, by) = (grid.bounds[0], grid.bounds[1]);
                let (x, y, z) = (index % bx, index / bx % by, index / (bx * by));
                (ambient, grid.origin + vec3((x as f32 + 0.5) * 192., (y as f32 + 0.5) * 192.,
                    (z as f32 + 0.5) * 320.))
            };
            let mut cells = (0..grid.cells.len()).map(cell).collect::<Vec<_>>();
            cells.sort_by(|a, b| a.0.total_cmp(&b.0));
            let (dark, bright) = (cells.first().unwrap(), cells.last().unwrap());
            assert!(bright.0 > dark.0 + 200., "{name} grid cells {bright:?} {dark:?}");
            assert!(grid_sample(bright.1).ambient.element_sum() > grid_sample(dark.1).ambient.element_sum() + 100.,
                "{name} grid sampling must track the cell");
            // Outside the map the cube keeps only the worldspawn ambient base.
            let outside = map.world_min + vec3(-50000., 0., 0.);
            let void = cube_sample(outside, 16.);
            let expected = map.ambient_light;
            assert!(void.faces.iter().all(|f| (*f - expected).length() < 0.5),
                "{name} void cube {:?} vs ambient {expected:?}", void.faces);
            // Near the strongest lights actors are bright; the brightest cube on
            // the map far exceeds the void, so no fixed grey can stand in.
            let mut best = 0_f32;
            for light in &map.sphere_lights {
                best = best.max(average(cube_sample(light.origin, 16.)));
            }
            assert!(best > 150., "{name} brightest cube {best}");
            assert!(best > average(void) + 100., "{name} bright {best} vs void");
            clear_level();
        }
        clear_level();
    }

    /// Steady-state sampling allocates nothing: no TLS growth, no table rebuilds.
    #[test]
    fn retail_actor_sampling_is_allocation_free() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).unwrap();
        for name in ["wchess1", "grounds2"] {
            let map = retail_map(&mut assets, name);
            fixture_lights(vec![]);
            // Warm every lazily built table (sine, TLS) before measuring.
            for light in map.sphere_lights.iter().take(4) {
                cube_sample(light.origin, 16.);
                grid_sample(light.origin);
            }
            // Two published dynamic lights, as the Vita selection keeps.
            let near = map.sphere_lights[0].origin;
            fixture_lights(vec![Light::client(near, Vec3::ONE, 300.), Light::client(near + Vec3::X * 40., Vec3::X, 200.)]);
            let scope = crate::kernel_alloc::Scope::begin();
            let mut sum = 0u32;
            for light in map.sphere_lights.iter().take(64) {
                cube_sample(light.origin, 16.);
                let cube = cube_sample(light.origin + Vec3::Z * 33., 24.);
                sum += u32::from(cube.shade_vertex(light.origin, Vec3::Z)[0]);
                grid_sample(light.origin);
            }
            std::hint::black_box(sum);
            let allocations = scope.finish();
            assert_eq!(allocations, 0, "{name} steady-state sampler allocations");
            fixture_lights(vec![]);
            clear_level();
        }
        clear_level();
    }
}
