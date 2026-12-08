//! Independent continuous box sweeps against static convex brush and patch hulls.
//! No original executable or gameplay code is called by this module.
pub mod model_shape;
#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
pub(crate) use model_shape::lazy_profile;
mod sah;
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
pub(crate) mod sah_probe;
mod flight_grid;
mod nav_sweep;
pub(crate) use nav_sweep::NavSweepCache;
use crate::bsp::{Bsp, Plane};
#[cfg(target_os = "vita")]
use crate::frame_profile::{add_counter, Counter};
use anyhow::{ensure, Result};
#[cfg(test)]
use macroquad::prelude::vec3;
use macroquad::prelude::{Quat, Vec3};
use std::collections::BTreeMap;
// Count logical navigation queries once, including a blocked query that falls
// back to a full sweep. Nested geometry and collider tests are implementation details.
#[cfg(test)]
thread_local! { pub(crate) static TEST_SWEEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }

pub(crate) const SURF_NO_DAMAGE: i32 = 0x1;
pub(crate) const SURF_SLICK: i32 = 0x2;
pub(crate) const SURF_STRICT_GROUND: i32 = 0x0200_0000;
pub const SKIN: f32 = 0.03125;
pub const PLAYER_HALF: Vec3 = Vec3::new(15., 15., 32.);
pub const PLAYER_CENTER: Vec3 = Vec3::new(0., 0., 32.);
// Solid plus player-clip. Water, triggers, and monster-only clips are not solid.
const PLAYER_MASK: i32 = 0x0201_0001;
// Solid plus monster-clip: what a walking actor collides with in the static world.
const ACTOR_MASK: i32 = 0x0202_0001;
// Solid and body, neither clip: an actor's sight and shots. Retail's only verified actor
// trace mask, the melee sweep `0x0618_0001`, holds neither clip bit (assumed to extend to
// `MASK_OPAQUE` and `MASK_SHOT`, which were not read in the binary).
const ACTOR_SHOT_MASK: i32 = 0x0200_0001;
/// The contents a static query collides with. The map world holds the player's hulls and,
/// beside them, the monster-only clips; an actor query skips the player-only clips and adds
/// the monster clips. Every entry point is a player query unless it says otherwise. The
/// actor ground-walk family (`combat::walk_body_with_navigation`) names `Actor`, and every
/// unnamed query inside `with_actor_queries` (the NPC cast update, the grounds2 guards) uses it.
/// `Shot` is an actor's sight and shots: the player-only clips skipped and the monster-only
/// clips not added, so an actor sees and fires across both kinds of fence. Inside the actor
/// scope `npc_sight`, `sight_sweep`, `sight_blocked`, `shot_sweep` and `shot_sweep_except`
/// use it; outside it they are the scope's own mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueryMask { Player, Actor, Shot }
impl QueryMask {
    fn contents(self) -> i32 {
        match self { Self::Player => PLAYER_MASK, Self::Actor => ACTOR_MASK, Self::Shot => ACTOR_SHOT_MASK }
    }
}
/// EC-03 (V12 plan Wave 2b): whether actors query the map world under their own masks. On,
/// the NPC cast and the level-owned enemies run inside `with_actor_queries` and the ground
/// walk names the actor mask. Off, only the grounds2 guards take the actor scope, and the
/// walk uses the scope's mask, as before EC-03. The Vita reads `actor_query_masks` from its
/// runtime config, default off until the Wave 2b console gate passes. Host builds turn it on
/// unless `LOOKING_GLASS_ACTOR_QUERY_MASKS=0`.
pub(crate) fn actor_query_masks_configured() -> bool {
    #[cfg(all(feature = "vita_renderer", target_os = "vita"))]
    { crate::render::vita_renderer::config().actor_query_masks }
    #[cfg(not(all(feature = "vita_renderer", target_os = "vita")))]
    { std::env::var_os("LOOKING_GLASS_ACTOR_QUERY_MASKS").is_none_or(|v| v != "0") }
}
/// The ground rule NPC walkers use in a world (V12 master plan, Wave 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NpcGround {
    /// The rule before Wave 3: lift 16, drop 18, support within 16 under all four outer
    /// corners, floor normal 0.65, no liquid. Fixtures and boss owners use it.
    #[default]
    Legacy,
    /// The retail `fgamex86.dll` walk mover: step 31 up and down, floor normal z above 0.7,
    /// the bottom check at half the hull extent, shallow water walkable (AUDIT-02 §1.2-§1.3).
    Retail,
}
impl NpcGround {
    /// The rule a map world starts with. The Vita reads `retail_npc_nav` from its runtime
    /// config, default off until the Wave 3 console gate passes. Host builds use the retail
    /// rule unless `LOOKING_GLASS_RETAIL_NPC_NAV=0`: the whole host suite, route and replay
    /// tests included, passes with it (checked when Wave 3 landed), so no fixed-input
    /// recording depends on the legacy timing (plan risk R6).
    pub(crate) fn configured() -> Self {
        #[cfg(all(feature = "vita_renderer", target_os = "vita"))]
        let on = crate::render::vita_renderer::config().retail_npc_nav;
        #[cfg(not(all(feature = "vita_renderer", target_os = "vita")))]
        let on = std::env::var_os("LOOKING_GLASS_RETAIL_NPC_NAV").is_none_or(|v| v != "0");
        if on { Self::Retail } else { Self::Legacy }
    }
}
#[cfg(test)]
thread_local! {
    /// Flight queries the flight grid proved clear, on this thread.
    static FLIGHT_GRID_PROOFS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// Endpoint, extent and mask bits of one query. Caches key on all of them, so a player
/// and an actor query along the same segment never share an answer.
type QueryKey = [u32; 10];
const LEDGE_PULL_MASK: i32 = 0x0001_0001;
const CAMERA_CLIP: i32 = 0x0004_0000;
const CAMERA_WET_MASK: i32 = 0x0204_0009;
const CAMERA_DRY_MASK: i32 = 0x0204_0039;
pub const LIQUID_MASK: i32 = 0x08 | 0x10 | 0x20;

#[derive(Clone, Copy, Debug)]
struct Bounds {
    min: Vec3,
    max: Vec3,
}
impl Bounds {
    fn overlaps(self, other: Self) -> bool {
        self.min.cmple(other.max).all() && self.max.cmpge(other.min).all()
    }
    fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}
/// Conservative segment/expanded-box broad phase. A long diagonal sight line
/// must not test every brush in the entire rectangle between its endpoints.
struct SweepBounds {
    bounds: Bounds,
    start: Vec3,
    inverse: Vec3,
    padding: Vec3,
}
impl SweepBounds {
    fn new(start: Vec3, end: Vec3, half: Vec3) -> Self {
        let delta = end - start;
        let mut inverse = Vec3::ZERO;
        for axis in 0..3 {
            if delta[axis] != 0. { inverse[axis] = 1. / delta[axis]; }
        }
        let padding = half + Vec3::splat(SKIN);
        Self {
            bounds: Bounds {
                min: start.min(end) - padding,
                max: start.max(end) + padding,
            },
            start,
            inverse,
            padding,
        }
    }
    fn overlaps(&self, bounds: Bounds) -> bool {
        if !bounds.overlaps(self.bounds) { return false; }
        let mut enter = 0_f32;
        let mut leave = 1_f32;
        for axis in 0..3 {
            // The enclosing box above already checks parallel/zero-length axes.
            if self.inverse[axis] == 0. { continue; }
            let a = (bounds.min[axis] - self.padding[axis] - self.start[axis]) * self.inverse[axis];
            let b = (bounds.max[axis] + self.padding[axis] - self.start[axis]) * self.inverse[axis];
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
            if enter > leave { return false; }
        }
        true
    }
}
#[derive(Clone, Debug)]
struct Hull {
    planes: Vec<Plane>,
    bounds: Bounds,
}

/// Brush entities use their current publication slot, ice its weapon entity id.
/// These identities are scoped to one immutable world borrow.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum WalkSolid { Mover(usize), Fence(usize), Ice(usize) }

type OverlappedSolids<'a> = BTreeMap<WalkSolid, (&'a Collider, f32)>;

#[derive(Clone, Copy, Default)]
enum TraceIgnore<'a> {
    #[default]
    None,
    PlayerIce(&'a [&'a Hull]),
    Walk { solids: &'a OverlappedSolids<'a>, support_body: Option<(Vec3, Vec3)> },
}

#[derive(Clone, Copy)]
enum HullIgnore { None, All, BeforeExit(f32) }

impl HullIgnore {
    fn skips(self, hull: &Hull, start: Vec3, end: Vec3, half: Vec3) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::BeforeExit(exit) => hull.overlap_span(start, end, half, 0.)
                .is_some_and(|(enter, _)| enter < exit),
        }
    }
}

impl TraceIgnore<'_> {
    fn walk_collider(
        self, id: WalkSolid, collider: &Collider, start: Vec3, end: Vec3, half: Vec3,
    ) -> HullIgnore {
        let Self::Walk { solids, support_body } = self else { return HullIgnore::None };
        if !solids.contains_key(&id) { return HullIgnore::None; }
        if let Some((center, half)) = support_body {
            // A corner probe is not a moving body. An entity still overlapping
            // the landing box must not provide floor support for that box.
            return if collider.penetration_depth(center, half) > 0. {
                HullIgnore::All
            } else { HullIgnore::None };
        }
        let hulls = collider.hulls();
        if let [hull] = hulls {
            return if hull.overlaps_box(start, half) { HullIgnore::All } else { HullIgnore::None };
        }
        // A compound brush may have disjoint pieces. Only skip the initial
        // connected overlap along this sweep, never a later re-entry.
        let mut spans: Vec<_> = hulls.iter()
            .filter_map(|h| h.overlap_span(start, end, half, 0.)).collect();
        spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut exit = 0_f32;
        for (enter, leave) in spans {
            if enter >= exit { break; }
            exit = exit.max(leave);
        }
        if exit >= 1. { HullIgnore::All }
        else if exit > 0. { HullIgnore::BeforeExit(exit) }
        else { HullIgnore::None }
    }
}

/// A per-walker set rebuilt from published geometry every stride. Loads already
/// republish that geometry, so there is no new save state to reconcile.
pub(crate) struct WalkQueries<'a> {
    world: &'a World,
    solids: OverlappedSolids<'a>,
    center: Vec3,
    half: Vec3,
}
impl WalkQueries<'_> {
    /// Test the actual stride, not its artificial lift and support probes. A
    /// long move must not cut through deeper material even if it ends outside.
    pub(crate) fn deepens_overlap(&self, end: Vec3) -> bool {
        if self.solids.is_empty() { return false; }
        let query = SweepBounds::new(self.center, end, self.half);
        self.solids.values().any(|&(collider, depth)| collider.hulls().iter().any(|h| {
            query.overlaps(h.bounds)
                && h.overlap_span(self.center, end, self.half, depth + 1e-4).is_some()
        }))
    }

    fn trace(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>,
        support_body: Option<(Vec3, Vec3)>,
    ) -> Trace {
        if self.solids.is_empty() {
            self.world.actor_sweep_with_navigation(start, end, half, nav)
        } else {
            // Keep the static cache. Do not memoize mutable answers that depend
            // on which set the caller's stride started in.
            #[cfg(test)]
            TEST_SWEEPS.set(TEST_SWEEPS.get() + 1);
            let ignore = TraceIgnore::Walk { solids: &self.solids, support_body };
            self.world.sweep_filtered(start, end, half, None, nav, self.world.walk_mask(), ignore)
        }
    }

    pub(crate) fn sweep(&self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>) -> Trace {
        self.trace(start, end, half, nav, None)
    }

    pub(crate) fn support(
        &self, center: Vec3, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>,
    ) -> Trace {
        self.trace(start, end, half, nav, Some((center, self.half)))
    }

    pub(crate) fn blocked(&self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>) -> bool {
        if self.solids.is_empty() {
            self.world.actor_sweep_blocked_with_navigation(start, end, half, nav)
        } else {
            let trace = self.sweep(start, end, half, nav);
            trace.start_solid || trace.fraction < 1.
        }
    }
}
impl Hull {
    /// Strict Minkowski overlap, using the same plane distances as `clip_hull`.
    fn overlaps_box(&self, center: Vec3, half: Vec3) -> bool {
        center.cmpgt(self.bounds.min - half).all()
            && center.cmplt(self.bounds.max + half).all()
            && self.planes.iter().all(|p| p.normal.dot(center) < p.distance + p.normal.abs().dot(half))
    }

    /// Open segment interval inside the expanded hull, inset by `depth`.
    /// No skin: touching a face is separation, and tangency is not overlap.
    fn overlap_span(&self, start: Vec3, end: Vec3, half: Vec3, depth: f32) -> Option<(f32, f32)> {
        let mut enter = f32::NEG_INFINITY;
        let mut leave = f32::INFINITY;
        for p in &self.planes {
            let expanded = p.distance + p.normal.abs().dot(half);
            let a = (expanded - p.normal.dot(start)) - depth;
            let b = (expanded - p.normal.dot(end)) - depth;
            if a <= 0. && b <= 0. { return None; }
            if a <= 0. { enter = enter.max(a / (a - b)); }
            if b <= 0. { leave = leave.min(a / (a - b)); }
            if enter >= leave { return None; }
        }
        Some((enter, leave))
    }

    /// Exact convex-volume membership, the same test `World::liquid_at` applies to static liquids.
    fn contains(&self, point: Vec3) -> bool {
        point.cmpge(self.bounds.min).all()
            && point.cmple(self.bounds.max).all()
            && self
                .planes
                .iter()
                .all(|p| p.normal.dot(point) <= p.distance)
    }
}
impl Hull {
    /// Box sweeps also need world-axis and edge/axis separating planes. Rotating
    /// the BSP's precomputed bevels alone leaves phantom solid corners outside
    /// the model bounds, so a downward trace can report start-solid at clear feet.
    fn transformed(source: &[Plane], origin: Vec3, rotation: Quat) -> Result<Self> {
        crate::sim_maps::count("brush_hulls_built", 1);
        #[cfg(target_os = "vita")]
        let _vertices_profile = crate::frame_profile::span("collider_vertices");
        let vertices = local_vertices(source)?;
        #[cfg(target_os = "vita")]
        drop(_vertices_profile);
        #[cfg(target_os = "vita")]
        crate::frame_profile::counts(&[
            ("collider_source_planes", source.len() as u64),
            (
                "collider_plane_triplets",
                (source.len() as u64).saturating_sub(2)
                    * (source.len() as u64).saturating_sub(1)
                    * source.len() as u64
                    / 6,
            ),
            ("collider_local_vertices", vertices.len() as u64),
            (
                "collider_vertex_pairs",
                vertices.len() as u64 * (vertices.len() as u64).saturating_sub(1) / 2,
            ),
        ]);
        #[cfg(target_os = "vita")]
        let _edges_profile = crate::frame_profile::span("collider_edges");
        let edges = hull_edges(source, &vertices, rotation);
        #[cfg(target_os = "vita")]
        drop(_edges_profile);
        #[cfg(target_os = "vita")]
        let _transform_profile = crate::frame_profile::span("collider_transform");
        let points = vertices
            .iter()
            .map(|v| origin + rotation * *v)
            .collect::<Vec<_>>();
        let mut planes = source
            .iter()
            .map(|p| {
                let normal = rotation * p.normal;
                Plane {
                    normal,
                    distance: p.distance + normal.dot(origin),
                }
            })
            .collect::<Vec<_>>();
        support_candidates(&edges, |normal| add_support(&mut planes, &points, normal));
        Ok(Self {
            planes,
            bounds: Bounds {
                min: points.iter().copied().reduce(Vec3::min).unwrap(),
                max: points.iter().copied().reduce(Vec3::max).unwrap(),
            },
        })
    }
}
/// The corners of a convex brush in its own frame: every plane triple's meeting point that
/// lies inside all planes, without near duplicates.
fn local_vertices(source: &[Plane]) -> Result<Vec<Vec3>> {
    let mut vertices = Vec::<Vec3>::new();
    for (i, a) in source.iter().enumerate() {
        for (j, b) in source.iter().enumerate().skip(i + 1) {
            for c in &source[j + 1..] {
                let determinant = a.normal.dot(b.normal.cross(c.normal));
                if determinant.abs() < 0.00001 {
                    continue;
                }
                let v = (a.distance * b.normal.cross(c.normal)
                    + b.distance * c.normal.cross(a.normal)
                    + c.distance * a.normal.cross(b.normal))
                    / determinant;
                if v.is_finite()
                    && source.iter().all(|p| p.normal.dot(v) - p.distance <= 0.01)
                    && !vertices.iter().any(|p| p.distance_squared(v) < 0.0001)
                {
                    vertices.push(v);
                }
            }
        }
    }
    ensure!(
        vertices.len() >= 4,
        "Inline collision brush has no closed volume"
    );
    Ok(vertices)
}
/// The brush's distinct edge directions after `rotation`, unit length, up to sign.
fn hull_edges(source: &[Plane], vertices: &[Vec3], rotation: Quat) -> Vec<Vec3> {
    let mut edges = Vec::<Vec3>::new();
    edge_deltas(source, vertices, |delta| push_edge(&mut edges, (rotation * delta).normalize()));
    edges
}
/// `b - a` for each vertex pair that spans a hull edge, in pair order.
fn edge_deltas(source: &[Plane], vertices: &[Vec3], mut visit: impl FnMut(Vec3)) {
    for (i, a) in vertices.iter().enumerate() {
        for b in &vertices[i + 1..] {
            // Two shared supporting planes identify a hull edge. Do not add
            // diagonals joining vertices across a face or the brush interior.
            if source
                .iter()
                .filter(|p| {
                    (p.normal.dot(*a) - p.distance).abs() <= 0.01
                        && (p.normal.dot(*b) - p.distance).abs() <= 0.01
                })
                .count()
                >= 2
            {
                visit(*b - *a);
            }
        }
    }
}
fn push_edge(edges: &mut Vec<Vec3>, edge: Vec3) {
    if !edges
        .iter()
        .any(|e| e.distance_squared(edge).min(e.distance_squared(-edge)) < 1e-10)
    {
        edges.push(edge);
    }
}
/// The support plane normals `Hull::transformed` offers `add_support`, in order: the world
/// axes, then each edge crossed with each axis.
fn support_candidates(edges: &[Vec3], mut offer: impl FnMut(Vec3)) {
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    for axis in axes {
        offer(axis);
        offer(-axis);
    }
    for edge in edges {
        for axis in axes {
            let bevel = edge.cross(axis);
            if bevel.length_squared() > 0.000001 {
                offer(bevel.normalize());
                offer(-bevel.normalize());
            }
        }
    }
}
/// `mover_hull_cache`: what `Hull::transformed` computes from one brush's local planes alone,
/// kept across poses. The corners and edge vectors never change. The rotated corners, the
/// rotated source normals and the support normals `add_support` keeps depend on the rotation
/// only (its duplicate test reads normals, never distances), so they are redone only when the
/// rotation bits change. `place` then runs the origin arithmetic with the same operations in the
/// same order, so the hull is bit-identical to `Hull::transformed(source, origin, rotation)`.
#[derive(Debug)]
struct HullShape {
    source: Vec<Plane>,
    vertices: Vec<Vec3>,
    deltas: Vec<Vec3>,
    /// At the last rotation: the rotated vertices, and the plane normals in output order
    /// (rotated source normals, then the support normals).
    corners: Vec<Vec3>,
    normals: Vec<Vec3>,
    edges: Vec<Vec3>,
}
impl HullShape {
    fn new(source: Vec<Plane>) -> Result<Self> {
        let vertices = local_vertices(&source)?;
        let mut deltas = Vec::new();
        edge_deltas(&source, &vertices, |delta| deltas.push(delta));
        Ok(Self { source, vertices, deltas, corners: Vec::new(), normals: Vec::new(), edges: Vec::new() })
    }
    fn orient(&mut self, rotation: Quat) {
        self.edges.clear();
        for delta in &self.deltas {
            push_edge(&mut self.edges, (rotation * *delta).normalize());
        }
        self.corners.clear();
        self.corners.extend(self.vertices.iter().map(|v| rotation * *v));
        self.normals.clear();
        self.normals.extend(self.source.iter().map(|p| rotation * p.normal));
        let normals = &mut self.normals;
        support_candidates(&self.edges, |normal| {
            if !normals.iter().any(|n| n.distance_squared(normal) < 1e-10) {
                normals.push(normal);
            }
        });
    }
    /// Writes the hull at `origin` into `out`, reusing its plane storage.
    fn place(&self, origin: Vec3, points: &mut Vec<Vec3>, out: &mut Hull) {
        crate::sim_maps::count("brush_hulls_built", 1);
        points.clear();
        points.extend(self.corners.iter().map(|v| origin + *v));
        let (rotated, supports) = self.normals.split_at(self.source.len());
        out.planes.clear();
        out.planes.extend(rotated.iter().zip(&self.source).map(|(&normal, p)| Plane {
            normal,
            distance: p.distance + normal.dot(origin),
        }));
        out.planes.extend(supports.iter().map(|&normal| Plane {
            normal,
            distance: points.iter().map(|p| normal.dot(*p)).fold(f32::NEG_INFINITY, f32::max),
        }));
        out.bounds = Bounds {
            min: points.iter().copied().reduce(Vec3::min).unwrap(),
            max: points.iter().copied().reduce(Vec3::max).unwrap(),
        };
    }
}
/// One inline model's `HullShape`s for one solids mask, owned by the mover that places it
/// (`Collider::model_from`). It keeps its last two placements: once nothing else holds the
/// older one, the next placement is written into it, so a steady mover allocates nothing.
#[derive(Debug)]
pub struct ModelShape {
    model: usize,
    solids_only: bool,
    rotation: Option<[u32; 4]>,
    hulls: Vec<HullShape>,
    points: Vec<Vec3>,
    recent: [Option<std::sync::Arc<Vec<Hull>>>; 2],
}
impl ModelShape {
    fn new(map: &Bsp, index: usize, solids_only: bool) -> Result<Self> {
        let model = map
            .models
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("Invalid inline model {index}"))?;
        let mut hulls = Vec::new();
        for i in model.brushes.clone() {
            let brush = &map.brushes[i];
            if solids_only && map.shaders[brush.shader].contents & PLAYER_MASK == 0 {
                continue;
            }
            let planes = map.side_planes[brush.sides.clone()]
                .iter()
                .map(|&p| map.planes[p])
                .collect::<Vec<_>>();
            hulls.push(HullShape::new(planes)?);
        }
        let points = Vec::with_capacity(hulls.iter().map(|h| h.vertices.len()).max().unwrap_or(0));
        Ok(Self { model: index, solids_only, rotation: None, hulls, points, recent: [None, None] })
    }
    /// Whether `Collider::model_from` places this model and mask from these shapes.
    pub fn fits(&self, index: usize, solids_only: bool) -> bool {
        self.model == index && self.solids_only == solids_only
    }
    fn place(&mut self, origin: Vec3, rotation: Quat) -> std::sync::Arc<Vec<Hull>> {
        let key = Some(rotation.to_array().map(f32::to_bits));
        if self.rotation != key {
            for hull in &mut self.hulls {
                hull.orient(rotation);
            }
            self.rotation = key;
        }
        let mut out = self.recent[0]
            .take()
            .filter(|a| std::sync::Arc::strong_count(a) == 1 && std::sync::Arc::weak_count(a) == 0)
            .unwrap_or_else(|| {
                let empty = Bounds { min: Vec3::ZERO, max: Vec3::ZERO };
                std::sync::Arc::new(self.hulls.iter().map(|h| Hull {
                    planes: Vec::with_capacity(h.normals.len()),
                    bounds: empty,
                }).collect())
            });
        let hulls = std::sync::Arc::get_mut(&mut out).expect("unshared placement");
        for (shape, hull) in self.hulls.iter().zip(hulls.iter_mut()) {
            shape.place(origin, &mut self.points, hull);
        }
        self.recent = [self.recent[1].take(), Some(out.clone())];
        out
    }
}
fn add_support(planes: &mut Vec<Plane>, points: &[Vec3], normal: Vec3) {
    // Near-parallel is insufficient here: even the first fraction of a degree
    // of shelf rotation needs its own world-axis bevel to agree with the bounds.
    if planes
        .iter()
        .any(|p| p.normal.distance_squared(normal) < 1e-10)
    {
        return;
    }
    let distance = points
        .iter()
        .map(|p| normal.dot(*p))
        .fold(f32::NEG_INFINITY, f32::max);
    planes.push(Plane { normal, distance });
}
/// A checked inline BSP model, transformed independently of the static BVH.
#[derive(Clone, Debug)]
pub struct Collider {
    hulls: std::sync::Arc<Vec<Hull>>,
    bounds: Option<Bounds>,
    lazy: Option<std::sync::Arc<model_shape::Placed>>,
    /// The inline model these hulls were placed from, so a landing on them can read the
    /// winning side's surface flags from `World::model_surfaces`.
    model: Option<ModelTag>,
}
/// Which brushes of which inline model a collider holds, in `Collider::model` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModelTag { index: u32, solids_only: bool }
/// A brush-entity or moving liquid volume, published by a level controller each frame.
/// `contents` carries the liquid bits (`LIQUID_MASK`); the volume may move between frames.
#[derive(Clone, Debug)]
pub struct Liquid {
    pub contents: i32,
    pub volume: Collider,
}
impl Collider {
    /// Distance between a collider AABB and Alice's upright body AABB. Missing
    /// bounds or non-finite inputs cannot certify a safe deferred placement.
    pub(crate) fn far_from_player(&self, feet: Vec3, margin: f32) -> bool {
        self.bounds.is_some_and(|b| {
            let center = feet + PLAYER_CENTER;
            let half = PLAYER_HALF + Vec3::splat(SKIN);
            let gap = (b.min - (center + half)).max((center - half) - b.max).max(Vec3::ZERO);
            gap.is_finite() && gap.length_squared() > margin * margin
        })
    }
    #[cfg(test)]
    pub(crate) fn placement_pending(&self) -> bool {
        self.lazy.as_ref().is_some_and(|p| p.pending())
    }
    #[cfg(test)]
    pub(crate) fn probe_test_bounds(&self) -> (Vec3, Vec3) { self.bounds.map(|b| (b.min, b.max)).unwrap() }
    #[cfg(test)]
    pub(crate) fn from_test_hulls() -> Self { Self::from_hulls(Vec::new()) }
    #[cfg(test)]
    pub(crate) fn bounds_for_review(&self) -> Option<(Vec3, Vec3)> { self.bounds.map(|b| (b.min, b.max)) }
    /// Probe builds only: whether two colliders hold identical bounds, hulls and
    /// lazy placement. Arc-equal hulls or placements skip the deep comparison.
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    pub(crate) fn probe_contents_same(&self, other: &Self) -> bool {
        fn vec3_same(a: Vec3, b: Vec3) -> bool {
            a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits() && a.z.to_bits() == b.z.to_bits()
        }
        let bounds_same = match (self.bounds, other.bounds) {
            (Some(a), Some(b)) => vec3_same(a.min, b.min) && vec3_same(a.max, b.max),
            (None, None) => true,
            _ => false,
        };
        let hulls_same = std::sync::Arc::ptr_eq(&self.hulls, &other.hulls) || (
            self.hulls.len() == other.hulls.len()
            && self.hulls.iter().zip(other.hulls.iter()).all(|(a, b)| {
                vec3_same(a.bounds.min, b.bounds.min) && vec3_same(a.bounds.max, b.bounds.max)
                    && a.planes.len() == b.planes.len()
                    && a.planes.iter().zip(b.planes.iter()).all(|(p, q)| {
                        vec3_same(p.normal, q.normal) && p.distance.to_bits() == q.distance.to_bits()
                    })
            }));
        let lazy_same = match (&self.lazy, &other.lazy) {
            (None, None) => true,
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        };
        bounds_same && hulls_same && lazy_same
    }
    /// The bounds' furthest corner from `point`. Nothing for a collider with no bounds.
    pub(crate) fn far_reach_from(&self, point: Vec3) -> Option<f32> {
        self.bounds.map(|b| (b.min - point).abs().max((b.max - point).abs()).length())
    }
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) fn probe_bounds(&self) -> Option<(Vec3, Vec3)> { self.bounds.map(|b| (b.min, b.max)) }
    #[cfg(any(test, all(feature="sim_maps_probe",not(target_os="vita"))))]
    pub(crate) fn geometry_bits(&self) -> Vec<u32> {
        let mut bits = Vec::new();
        bits.push(u32::from(self.bounds.is_some()));
        if let Some(b) = self.bounds {
            bits.extend(b.min.to_array().map(f32::to_bits));
            bits.extend(b.max.to_array().map(f32::to_bits));
        }
        bits.push(self.hulls().len() as u32);
        for h in self.hulls() {
            bits.extend(h.bounds.min.to_array().map(f32::to_bits));
            bits.extend(h.bounds.max.to_array().map(f32::to_bits));
            bits.push(h.planes.len() as u32);
            for p in &h.planes {
                bits.extend(p.normal.to_array().map(f32::to_bits));
                bits.push(p.distance.to_bits());
            }
        }
        bits
    }
    /// The hulls allocation's address. Two colliders with one address share one build, so a
    /// test can prove a shape was reused rather than rebuilt. Never read in production.
    #[cfg(any(test, all(feature="sim_maps_probe",not(target_os="vita"))))]
    pub(crate) fn hulls_location(&self) -> usize {
        std::ptr::from_ref(self.hulls.as_ref()) as usize
    }
    fn hulls(&self) -> &[Hull] {
        self.lazy.as_ref().map_or(self.hulls.as_slice(), |p|p.hulls())
    }
    /// A representative point in one convex brush, even when the union's
    /// bounding-box centre lies in a gap between disconnected brushes.
    pub(crate) fn interior_point(&self) -> Option<Vec3> {
        for hull in self.hulls().iter() {
            let center = (hull.bounds.min + hull.bounds.max) * 0.5;
            if hull.contains(center) {
                return Some(center);
            }
            let mut sum = Vec3::ZERO;
            let mut count = 0;
            for (i, a) in hull.planes.iter().enumerate() {
                for (j, b) in hull.planes.iter().enumerate().skip(i + 1) {
                    for c in &hull.planes[j + 1..] {
                        let det = a.normal.dot(b.normal.cross(c.normal));
                        if det.abs() < 0.00001 {
                            continue;
                        }
                        let v = (a.distance * b.normal.cross(c.normal)
                            + b.distance * c.normal.cross(a.normal)
                            + c.distance * a.normal.cross(b.normal))
                            / det;
                        if v.is_finite()
                            && hull
                                .planes
                                .iter()
                                .all(|p| p.normal.dot(v) <= p.distance + 0.01)
                        {
                            sum += v;
                            count += 1;
                        }
                    }
                }
            }
            if count > 0 && hull.contains(sum / count as f32) {
                return Some(sum / count as f32);
            }
        }
        None
    }
    /// Whether the point lies inside any of this collider's convex hulls.
    pub fn contains(&self, point: Vec3) -> bool {
        self.hulls().iter().any(|h| h.contains(point))
    }
    #[cfg(test)]
    pub fn fixture(min: Vec3, max: Vec3) -> Self {
        Self::box_bounds(min, max)
    }
    /// An axis-aligned entity hull (model rotation does not rotate its bounds).
    pub fn box_bounds(min: Vec3, max: Vec3) -> Self {
        Self::from_hulls(World::box_hulls(&[(min, max)]))
    }
    fn from_hulls(hulls: Vec<Hull>) -> Self {
        let bounds = hulls.iter().map(|h| h.bounds).reduce(Bounds::union);
        Self {
            hulls: std::sync::Arc::new(hulls),
            bounds,
            lazy: None,
            model: None,
        }
    }
    pub fn triangles(triangles: &[[Vec3; 3]], origin: Vec3, rotation: Quat) -> Self {
        Self::from_hulls(
            triangles
                .iter()
                .filter_map(|t| {
                    triangle_hull(
                        origin + rotation * t[0],
                        origin + rotation * t[1],
                        origin + rotation * t[2],
                    )
                })
                .collect(),
        )
    }
    pub fn model(
        map: &Bsp,
        index: usize,
        origin: Vec3,
        rotation: Quat,
        solids_only: bool,
    ) -> Result<Self> {
        crate::sim_maps::count("collider_model_calls", 1);
        let model = map
            .models
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("Invalid inline model {index}"))?;
        #[cfg(target_os = "vita")]
        crate::frame_profile::counts(&[("collider_model_calls", 1)]);
        #[cfg(target_os = "vita")]
        crate::frame_profile::record_model(index);
        #[cfg(target_os = "vita")]
        let mut brushes_rebuilt = 0u64;
        let mut hulls = Vec::new();
        for i in model.brushes.clone() {
            let brush = &map.brushes[i];
            if solids_only && map.shaders[brush.shader].contents & PLAYER_MASK == 0 {
                continue;
            }
            #[cfg(target_os = "vita")]
            let _extract_profile = crate::frame_profile::span("collider_extract");
            let planes = map.side_planes[brush.sides.clone()]
                .iter()
                .map(|&p| map.planes[p])
                .collect::<Vec<_>>();
            #[cfg(target_os = "vita")]
            {
                brushes_rebuilt += 1;
            }
            #[cfg(target_os = "vita")]
            drop(_extract_profile);
            hulls.push(Hull::transformed(&planes, origin, rotation)?);
        }
        #[cfg(target_os = "vita")]
        crate::frame_profile::counts(&[("collider_brushes_rebuilt", brushes_rebuilt)]);
        let mut collider = Self::from_hulls(hulls);
        collider.model = Some(ModelTag { index: index as u32, solids_only });
        Ok(collider)
    }
    /// Inline model brushes with only the actor clip mask, never player solids.
    pub(crate) fn monster_fence(
        map: &Bsp, index: usize, origin: Vec3, rotation: Quat,
    ) -> Result<Option<Self>> {
        let model = map.models.get(index)
            .ok_or_else(|| anyhow::anyhow!("Invalid monster fence model {index}"))?;
        let mut hulls = Vec::new();
        for i in model.brushes.clone() {
            let brush = &map.brushes[i];
            let contents = map.shaders[brush.shader].contents;
            if contents & 0x0002_0000 == 0 || contents & PLAYER_MASK != 0 { continue; }
            let planes = map.side_planes[brush.sides.clone()].iter()
                .map(|&p| map.planes[p]).collect::<Vec<_>>();
            hulls.push(Hull::transformed(&planes, origin, rotation)?);
        }
        Ok((!hulls.is_empty()).then(|| Self::from_hulls(hulls)))
    }

    /// `Collider::model` bit for bit, placed from `shape` (`mover_hull_cache`). An empty slot is
    /// filled with this model's shapes for this mask. A slot built for another model or mask,
    /// or a model that fails to build, takes `Collider::model`, which gives the same error.
    /// Counts as `Collider::model` does.
    pub fn model_from(
        map: &Bsp,
        index: usize,
        origin: Vec3,
        rotation: Quat,
        solids_only: bool,
        shape: &mut Option<ModelShape>,
    ) -> Result<Self> {
        if shape.is_none() {
            *shape = ModelShape::new(map, index, solids_only).ok();
        }
        let Some(shape) = shape.as_mut().filter(|s| s.fits(index, solids_only)) else {
            return Self::model(map, index, origin, rotation, solids_only);
        };
        crate::sim_maps::count("collider_model_calls", 1);
        #[cfg(target_os = "vita")]
        {
            crate::frame_profile::counts(&[("collider_model_calls", 1)]);
            crate::frame_profile::record_model(index);
            crate::frame_profile::counts(&[("collider_brushes_rebuilt", shape.hulls.len() as u64)]);
        }
        let hulls = shape.place(origin, rotation);
        let bounds = hulls.iter().map(|h| h.bounds).reduce(Bounds::union);
        Ok(Self { hulls, bounds, lazy: None, model: Some(ModelTag { index: index as u32, solids_only }) })
    }
    fn penetration_depth(&self, center: Vec3, half: Vec3) -> f32 {
        // Use the deepest constituent convex hull for a compound entity.
        self.hulls().iter().filter(|h| {
            center.cmpgt(h.bounds.min - half).all() && center.cmplt(h.bounds.max + half).all()
        }).map(|h| h.planes.iter().map(|p| {
            (p.distance + p.normal.abs().dot(half)) - p.normal.dot(center)
        }).fold(f32::INFINITY, f32::min)).fold(0., f32::max)
    }

    pub fn trace(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        self.trace_query(start, end, half, &SweepBounds::new(start, end, half))
    }
    fn visit_query(&self, query: &SweepBounds, mut visit: impl FnMut(&Hull)) {
        if crate::sim_maps::triangle_candidates() {
            if let Some(p) = &self.lazy { p.visit_query(query, visit); return; }
        }
        for h in self.hulls() { visit(h); }
    }
    fn trace_query(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds) -> Trace {
        self.trace_query_filtered(start, end, half, query, HullIgnore::None)
    }
    fn trace_query_filtered(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, ignore: HullIgnore) -> Trace {
        #[cfg(target_os = "vita")]
        let (mut tested, mut clipped) = (0u32, 0u32);
        let mut out = Trace::default();
        if self.bounds.is_some_and(|b| query.overlaps(b)) {
            self.visit_query(query, |h| {
                #[cfg(target_os = "vita")]
                {
                    tested += 1;
                }
                if query.overlaps(h.bounds) && !ignore.skips(h, start, end, half) {
                    #[cfg(target_os = "vita")]
                    {
                        clipped += 1;
                    }
                    clip_hull(h, start, end, half, &mut out);
                }
            });
        }
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::ColliderTraceCalls, 1);
            add_counter(Counter::ColliderHullsTested, tested);
            add_counter(Counter::ColliderHullsClipped, clipped);
        }
        out
    }
    pub fn touches(&self, start: Vec3, end: Vec3, half: Vec3) -> bool {
        let t = self.trace(start, end, half);
        t.start_solid || t.fraction < 1.
    }
    /// Small contact correction for opt-in rotating pushers. Their passenger's
    /// axis-aligned box does not rotate with the model, so carrying its centre
    /// alone may leave a corner inside a neighbouring face. World obstruction
    /// must still be checked by the caller before committing this displacement.
    pub fn separate_body(&self, feet: Vec3, limit: f32) -> Option<Vec3> {
        let start=feet+PLAYER_CENTER;
        let mut point=start;
        for _ in 0..32 {
            let correction=self.hulls().iter().find_map(|h| {
                if point.cmplt(h.bounds.min-PLAYER_HALF).any() || point.cmpgt(h.bounds.max+PLAYER_HALF).any() {return None;}
                let mut nearest=(f32::INFINITY,Vec3::ZERO);
                for p in &h.planes {
                    let depth=p.distance+p.normal.abs().dot(PLAYER_HALF)-p.normal.dot(point);
                    if depth<0. {return None;}
                    if depth<nearest.0 {nearest=(depth,p.normal);}
                }
                nearest.0.is_finite().then_some(nearest.1*(nearest.0+SKIN))
            });
            let Some(delta)=correction else {
                return (!self.touches(point,point,PLAYER_HALF)).then_some(point-PLAYER_CENTER);
            };
            point+=delta;
            if point.distance(start)>limit {return None;}
        }
        None
    }
    /// A rider stays upright when a platform tilts. Rotating the feet alone can
    /// embed the bottom corner of the body in the newly tilted support.
    pub fn rider_feet(&self, carried: Vec3) -> Option<(Vec3, Vec3)> {
        let above = carried + Vec3::Z * 2.;
        let below = carried - Vec3::Z * 2.;
        let t = self.trace(above + PLAYER_CENTER, below + PLAYER_CENTER, PLAYER_HALF);
        let feet = above.lerp(below, t.fraction);
        (!t.start_solid
            && t.fraction < 1.
            && t.normal.z >= 0.65
            && !self.touches(feet + PLAYER_CENTER, feet + PLAYER_CENTER, PLAYER_HALF))
        .then_some((feet, t.normal))
    }
}
#[derive(Clone, Debug)]
enum Node {
    Leaf {
        bounds: Bounds,
        hulls: Vec<usize>,
    },
    Branch {
        bounds: Bounds,
        left: Box<Node>,
        right: Box<Node>,
    },
    Flat(FlatMedian),
}

/// Preorder nodes and their final partition of the input ranks. A leaf reuses
/// its interval in that partition instead of owning another heap allocation.
#[derive(Clone, Debug)]
struct FlatMedian {
    nodes: Vec<MedianEntry>,
    ranks: Vec<usize>,
}
#[derive(Clone, Copy, Debug)]
struct MedianEntry {
    bounds: Bounds,
    first: u32,
    second: u32,
}
impl FlatMedian {
    const LEAF: u32 = 1 << 31;

    fn build(hulls: &[Hull], cached: bool) -> Self {
        assert!(hulls.len() < Self::LEAF as usize);
        // Median splits have only two adjacent possible sizes at each depth.
        // Count their multiplicity without traversing all the eventual nodes.
        fn count(n: usize) -> usize {
            let mut width = 1;
            while n.div_ceil(width) > 9 { width *= 2; }
            let large_leaves = if n / width >= 8 { n % width } else { 0 };
            // A whole row of nine also splits when there is no remainder.
            (width + if n / width == 9 { width } else { large_leaves }) * 2 - 1
        }
        let bounds: Vec<_> = hulls.iter().map(|h| h.bounds).collect();
        let keys = cached.then(|| [0usize, 1, 2].map(|axis| {
            bounds.iter().map(|b| b.min[axis] + b.max[axis]).collect::<Vec<_>>()
        }));
        let mut nodes = Vec::with_capacity(count(hulls.len()));
        let mut ranks: Vec<_> = (0..hulls.len()).collect();
        Self::split(&bounds, keys.as_ref(), &mut ranks, 0, &mut nodes);
        debug_assert_eq!(nodes.len(), count(hulls.len()));
        Self { nodes, ranks }
    }

    fn split(hull_bounds: &[Bounds], keys: Option<&[Vec<f32>; 3]>,
             ranks: &mut [usize], offset: usize, nodes: &mut Vec<MedianEntry>) -> u32 {
        let bounds = ranks.iter().map(|&i| hull_bounds[i]).reduce(Bounds::union).unwrap();
        let id = nodes.len();
        nodes.push(MedianEntry { bounds, first: offset as u32, second: Self::LEAF | ranks.len() as u32 });
        if ranks.len() > 8 {
            let extent = bounds.max - bounds.min;
            let axis = if extent.x >= extent.y && extent.x >= extent.z { 0 }
                else if extent.y >= extent.z { 1 } else { 2 };
            // Same complete sort, type, comparator and tie order as the legacy build.
            if let Some(keys) = keys {
                let key = &keys[axis];
                ranks.sort_unstable_by(|&a, &b| key[a].total_cmp(&key[b]));
            } else {
                let key = |i: usize| hull_bounds[i].min[axis] + hull_bounds[i].max[axis];
                ranks.sort_unstable_by(|&a, &b| key(a).total_cmp(&key(b)));
            }
            let middle = ranks.len() / 2;
            let (left, right) = ranks.split_at_mut(middle);
            let first = Self::split(hull_bounds, keys, left, offset, nodes);
            let second = Self::split(hull_bounds, keys, right, offset + middle, nodes);
            nodes[id].first = first;
            nodes[id].second = second;
        }
        id as u32
    }
}

#[derive(Clone, Copy)]
enum MedianRef<'a> {
    Nested(&'a Node),
    Flat(&'a FlatMedian, u32),
}
enum MedianView<'a> {
    Leaf(Bounds, &'a [usize]),
    Branch(Bounds, MedianRef<'a>, MedianRef<'a>),
}
impl<'a> MedianRef<'a> {
    fn view(self) -> MedianView<'a> {
        match self {
            Self::Nested(Node::Leaf { bounds, hulls }) => MedianView::Leaf(*bounds, hulls),
            Self::Nested(Node::Branch { bounds, left, right }) =>
                MedianView::Branch(*bounds, Self::Nested(left), Self::Nested(right)),
            Self::Nested(Node::Flat(tree)) => Self::Flat(tree, 0).view(),
            Self::Flat(tree, id) => {
                let MedianEntry { bounds, first, second } = tree.nodes[id as usize];
                if second & FlatMedian::LEAF != 0 {
                    let start = first as usize;
                    MedianView::Leaf(bounds, &tree.ranks[start..start + (second & !FlatMedian::LEAF) as usize])
                } else {
                    MedianView::Branch(bounds, Self::Flat(tree, first), Self::Flat(tree, second))
                }
            }
        }
    }

    fn visit_counted(self, query: &SweepBounds, c: &mut sah::Counts, callback: &mut impl FnMut(usize, &mut sah::Counts)) {
        c.nodes += 1;
        match self.view() {
            MedianView::Leaf(bounds, hulls) => if query.overlaps(bounds) {
                for &h in hulls { callback(h, c); }
            },
            MedianView::Branch(bounds, left, right) => if query.overlaps(bounds) {
                left.visit_counted(query, c, callback);
                right.visit_counted(query, c, callback);
            },
        }
    }
}

impl Node {
    fn visit_counted(&self,query:&SweepBounds,c:&mut sah::Counts,callback:&mut impl FnMut(usize,&mut sah::Counts)) {
        c.nodes+=1;
        match self {
            Self::Flat(tree) => { c.nodes -= 1; MedianRef::Flat(tree, 0).visit_counted(query, c, callback); }
            Self::Leaf{bounds,hulls}=>if query.overlaps(*bounds) {for &h in hulls {callback(h,c);}},
            Self::Branch{bounds,left,right}=>if query.overlaps(*bounds) {left.visit_counted(query,c,callback);right.visit_counted(query,c,callback);}
        }
    }
    fn build(hulls: &[Hull], indices: &mut [usize]) -> Self {
        let bounds = indices
            .iter()
            .map(|&i| hulls[i].bounds)
            .reduce(Bounds::union)
            .unwrap();
        if indices.len() <= 8 {
            return Self::Leaf {
                bounds,
                hulls: indices.to_vec(),
            };
        }
        let extent = bounds.max - bounds.min;
        let axis = if extent.x >= extent.y && extent.x >= extent.z {
            0
        } else if extent.y >= extent.z {
            1
        } else {
            2
        };
        indices.sort_unstable_by(|&a, &b| {
            (hulls[a].bounds.min[axis] + hulls[a].bounds.max[axis])
                .total_cmp(&(hulls[b].bounds.min[axis] + hulls[b].bounds.max[axis]))
        });
        let middle = indices.len() / 2;
        let (a, b) = indices.split_at_mut(middle);
        Self::Branch {
            bounds,
            left: Box::new(Self::build(hulls, a)),
            right: Box::new(Self::build(hulls, b)),
        }
    }

    fn build_fast(hulls: &[Hull], indices: &mut [usize]) -> Self {
        let bounds: Vec<_> = hulls.iter().map(|h| h.bounds).collect();
        let keys = [0usize, 1, 2].map(|axis| {
            bounds.iter().map(|b| b.min[axis] + b.max[axis]).collect::<Vec<_>>()
        });
        Self::build_cached(&bounds, &keys, indices)
    }

    fn build_cached(hull_bounds: &[Bounds], keys: &[Vec<f32>; 3], indices: &mut [usize]) -> Self {
        let bounds = indices
            .iter()
            .map(|&i| hull_bounds[i])
            .reduce(Bounds::union)
            .unwrap();
        if indices.len() <= 8 {
            return Self::Leaf {
                bounds,
                hulls: indices.to_vec(),
            };
        }
        let extent = bounds.max - bounds.min;
        let axis = if extent.x >= extent.y && extent.x >= extent.z {
            0
        } else if extent.y >= extent.z {
            1
        } else {
            2
        };
        let key = &keys[axis];
        indices.sort_unstable_by(|&a, &b| key[a].total_cmp(&key[b]));
        let middle = indices.len() / 2;
        let (a, b) = indices.split_at_mut(middle);
        Self::Branch {
            bounds,
            left: Box::new(Self::build_cached(hull_bounds, keys, a)),
            right: Box::new(Self::build_cached(hull_bounds, keys, b)),
        }
    }
    fn visit(&self, query: &SweepBounds, callback: &mut impl FnMut(usize)) {
        match self {
            Self::Flat(tree) => MedianRef::Flat(tree, 0).visit_counted(query, &mut sah::Counts::default(), &mut |h, _| callback(h)),
            Self::Leaf { bounds, hulls } => {
                if query.overlaps(*bounds) {
                    for &h in hulls {
                        callback(h);
                    }
                }
            }
            Self::Branch {
                bounds,
                left,
                right,
            } => {
                if query.overlaps(*bounds) {
                    left.visit(query, callback);
                    right.visit(query, callback);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Trace {
    pub fraction: f32,
    pub normal: Vec3,
    pub start_solid: bool,
    pub all_solid: bool,
}
impl Default for Trace {
    fn default() -> Self {
        Self {
            fraction: 1.,
            normal: Vec3::ZERO,
            start_solid: false,
            all_solid: false,
        }
    }
}
fn merge_separate_trace(result: &mut Trace, other: Trace) {
    result.start_solid |= other.start_solid;
    result.all_solid |= other.all_solid;
    if other.fraction < result.fraction {
        result.fraction = other.fraction;
        result.normal = other.normal;
    }
}

/// The winning support in the world's current publication order. World
/// brushes/patches share one identity, while typed movers publish separate
/// collider slots. Weapon geometry already carries an owner ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum SupportKey {
    World,
    Settled(usize),
    Dynamic(usize),
    Weapon(usize),
    Body(usize),
}

pub(crate) const MAX_ACTOR_BODIES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BodyObstacle {
    pub id: usize,
    pub min: Vec3,
    pub max: Vec3,
}
impl BodyObstacle {
    pub(crate) fn from_target(t: crate::combat::Target) -> Self {
        Self { id: t.id, min: t.center - t.half, max: t.center + t.half }
    }
    pub(crate) fn alice(feet: Vec3) -> Self {
        Self::from_target(crate::combat::Target {
            id: crate::dice::ALICE, center: feet + PLAYER_CENTER, half: PLAYER_HALF,
        })
    }
    fn bounds(self) -> Bounds { Bounds { min: self.min, max: self.max } }

    /// The six planes of box_hulls, in the same order. Initial overlap is not a
    /// hit: either mover can walk out of overlaps from spawns, restores or leaps.
    fn clip(self, start: Vec3, end: Vec3, half: Vec3, result: &mut Trace) -> bool {
        let mut enter = f32::NEG_INFINITY;
        let mut leave: f32 = 1.;
        let mut axis_enter = 0;
        let mut sign_enter = 1.;
        let mut starts_out = false;
        for axis in 0..3 {
            for (sign, face) in [(1., self.max[axis]), (-1., -self.min[axis])] {
                let expanded = face + half[axis];
                let a = sign * start[axis] - expanded;
                let b = sign * end[axis] - expanded;
                starts_out |= a >= 0.;
                if a >= 0. && b >= a { return false; }
                if a < 0. && b < 0. { continue; }
                if a > b {
                    let fraction = (a - SKIN) / (a - b);
                    if fraction > enter {
                        enter = fraction;
                        axis_enter = axis;
                        sign_enter = sign;
                    }
                } else if b > a {
                    leave = leave.min((a + SKIN) / (a - b));
                }
                if enter > leave { return false; }
            }
        }
        if starts_out && enter.is_finite() && enter < leave && enter.max(0.) < result.fraction {
            result.fraction = enter.max(0.);
            let mut normal = Vec3::ZERO;
            normal[axis_enter] = 1.;
            // Match box_hulls, including the sign bits of the unused axes.
            result.normal = if sign_enter < 0. { -normal } else { normal };
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Default)]
struct ActorBodies {
    list: Vec<BodyObstacle>,
    bounds: Option<Bounds>,
}
impl ActorBodies {
    fn refresh_bounds(&mut self) {
        self.bounds = self.list.iter().map(|b| b.bounds()).reduce(Bounds::union);
    }
    fn push(&mut self, body: BodyObstacle) {
        if self.list.len() == MAX_ACTOR_BODIES {
            crate::sim_maps::count("body_overflow", 1);
            return;
        }
        self.list.push(body);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BodyRule {
    pub solid: bool,
    pub tops: bool,
}
impl Default for BodyRule {
    fn default() -> Self { Self { solid: false, tops: true } }
}
impl BodyRule {
    pub(crate) fn configured() -> Self {
        #[cfg(all(feature = "vita_renderer", target_os = "vita"))]
        {
            let config = crate::render::vita_renderer::config();
            Self { solid: config.solid_actor_bodies, tops: config.solid_actor_tops }
        }
        #[cfg(not(all(feature = "vita_renderer", target_os = "vita")))]
        {
            static RULE: std::sync::OnceLock<BodyRule> = std::sync::OnceLock::new();
            *RULE.get_or_init(|| Self {
                solid: std::env::var_os("LOOKING_GLASS_SOLID_ACTOR_BODIES").is_some_and(|v| v == "1"),
                tops: std::env::var_os("LOOKING_GLASS_SOLID_ACTOR_TOPS").is_none_or(|v| v != "0"),
            })
        }
    }
}

pub(crate) struct BodyScope<'a, T: Copy>(Option<(&'a std::cell::Cell<T>, T)>);
impl<T: Copy> Drop for BodyScope<'_, T> {
    fn drop(&mut self) {
        if let Some((cell, previous)) = self.0 { cell.set(previous); }
    }
}

/// Spatially sorted groups of four AABBs. Query results are sorted back into
/// publication order before narrow phase, including equal-fraction contacts.
#[derive(Debug)]
struct DynamicBucket { bounds: Bounds, indices: Vec<usize> }
impl DynamicBucket {
    fn build(colliders: &[Collider]) -> Vec<Self> {
        let mut indices: Vec<_> = (0..colliders.len()).filter(|&i| colliders[i].bounds.is_some()).collect();
        indices.sort_by(|&a, &b| {
            let a = colliders[a].bounds.unwrap();
            let b = colliders[b].bounds.unwrap();
            (a.min.x + a.max.x).total_cmp(&(b.min.x + b.max.x))
        });
        indices.chunks(4).map(|chunk| Self {
            bounds: chunk.iter().map(|&i| colliders[i].bounds.unwrap()).reduce(Bounds::union).unwrap(),
            indices: chunk.to_vec(),
        }).collect()
    }
}
/// End-of-step collision data used by audio rays. Cloned colliders retain the
/// same immutable shape placements, including their lazy caches.
pub(crate) struct AcousticView {
    static_geometry: std::sync::Arc<StaticGeometry>,
    settled_supports: Vec<Collider>,
    dynamic: Vec<Collider>,
    dynamic_bounds: Option<Bounds>,
    dynamic_buckets: std::sync::Arc<Vec<DynamicBucket>>,
    weapon_obstacles: Vec<(usize, Collider)>,
}

impl AcousticView {
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    pub(crate) fn owned_backing_bytes(&self) -> usize {
        (self.dynamic.capacity() + self.settled_supports.capacity()) * std::mem::size_of::<Collider>()
            + self.weapon_obstacles.capacity() * std::mem::size_of::<(usize, Collider)>()
    }

    pub(crate) fn acoustic_scene_key(&self) -> usize {
        std::sync::Arc::as_ptr(&self.static_geometry) as usize
    }

    pub(crate) fn audio_geometry(&self) -> std::sync::Arc<StaticGeometry> {
        self.static_geometry.clone()
    }

    pub(crate) fn audio_complete(&self, result: Trace, start: Vec3, end: Vec3) -> Trace {
        let dynamic = DynamicSweep {
            colliders: &self.dynamic,
            bounds: self.dynamic_bounds,
            buckets: &self.dynamic_buckets,
        };
        complete_audio(result, start, end, &self.settled_supports, &self.weapon_obstacles,
            |result| dynamic.sweep(result, start, end, Vec3::ZERO))
    }

    pub(crate) fn sweep(&self, start: Vec3, end: Vec3) -> Trace {
        self.audio_complete(self.static_geometry.sweep(start, end), start, end)
    }

    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    pub(crate) fn collider_counts(&self) -> (usize, usize, usize) {
        (self.settled_supports.len(), self.dynamic.len(), self.weapon_obstacles.len())
    }
}

struct DynamicSweep<'a> {
    colliders: &'a [Collider],
    bounds: Option<Bounds>,
    buckets: &'a [DynamicBucket],
}

impl DynamicSweep<'_> {
    fn sweep(&self, result: Trace, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        self.sweep_filtered(result, start, end, half, TraceIgnore::None)
    }
    fn sweep_filtered(&self, mut result: Trace, start: Vec3, end: Vec3, half: Vec3, ignore: TraceIgnore<'_>) -> Trace {
        if self.colliders.is_empty() {
            return result;
        }
        let query = SweepBounds::new(start, end, half);
        // This is the exact first predicate of Collider::trace, applied to a
        // conservative union. Include SKIN through the unchanged SweepBounds.
        if self.bounds.is_none_or(|b| !b.overlaps(query.bounds)) {
            #[cfg(target_os = "vita")]
            add_counter(Counter::DynamicBoundsRejected, 1);
            return result;
        }
        let candidates = crate::sim_maps::dynamic_buckets().then(|| {
            let mut indices = Vec::new();
            for bucket in self.buckets.iter() {
                crate::sim_maps::count("dynamic_buckets_tested", 1);
                // Use precisely the old AABB predicate, rather than a tighter
                // slab predicate whose rounding could prune an old candidate.
                if bucket.bounds.overlaps(query.bounds) { indices.extend_from_slice(&bucket.indices); }
            }
            indices.sort_unstable();
            indices
        });
        let count = candidates.as_ref().map_or(self.colliders.len(), Vec::len);
        crate::sim_maps::count("dynamic_colliders_tested", count as u64);
        #[cfg(target_os = "vita")]
        add_counter(Counter::DynamicCollidersTested, count as u32);
        let mut rejected = 0;
        for n in 0..count {
            let index = candidates.as_ref().map_or(n, |v| v[n]);
            let collider = &self.colliders[index];
            if collider.bounds.is_none_or(|b| !b.overlaps(query.bounds)) {
                rejected += 1;
                continue;
            }
            // Reuse reciprocal directions/padding rather than rebuilding them
            // for every dynamic collider. Slab rejection and clip remain exact.
            let filter = ignore.walk_collider(WalkSolid::Mover(index), collider, start, end, half);
            let t = collider.trace_query_filtered(start, end, half, &query, filter);
            result.start_solid |= t.start_solid;
            result.all_solid |= t.all_solid;
            if t.fraction < result.fraction {
                result.fraction = t.fraction;
                result.normal = t.normal;
            }
        }
        #[cfg(target_os = "vita")]
        add_counter(Counter::DynamicCollidersRejected, rejected);
        crate::sim_maps::count("dynamic_colliders_rejected", rejected as u64);
        result
    }
}

// Start with the static result and preserve the live world's clipping order.
fn complete_audio(
    mut result: Trace, start: Vec3, end: Vec3,
    settled_supports: &[Collider], weapon_obstacles: &[(usize, Collider)],
    sweep_dynamic: impl FnOnce(Trace) -> Trace,
) -> Trace {
    let query = SweepBounds::new(start, end, Vec3::ZERO);
    for c in settled_supports {
        if crate::sim_maps::npc_queries() && c.bounds.is_none_or(|b| !query.overlaps(b)) { continue; }
        for h in c.hulls().iter() {
            if crate::sim_maps::npc_queries() && !query.overlaps(h.bounds) { continue; }
            clip_hull(h, start, end, Vec3::ZERO, &mut result);
        }
    }
    let mut result = sweep_dynamic(result);
    for (_, c) in weapon_obstacles {
        for h in c.hulls().iter() { clip_hull(h, start, end, Vec3::ZERO, &mut result); }
    }
    result
}

#[derive(Debug, Default)]
struct LightCertificates { entries: Vec<(QueryKey, bool)>, next: usize }

#[derive(Debug)]
struct NoisePortal {
    areas: [i32; 2],
    sides: [Vec3; 2],
}

#[derive(Debug, Default)]
struct NoiseAreas {
    leaves: crate::visibility::NoiseLeaves,
    portals: Vec<NoisePortal>,
}

impl NoiseAreas {
    fn load(map: &Bsp) -> Self {
        let leaves = map.visibility.noise_leaves(&map.planes);
        let mut portals = Vec::new();
        // The FAKK areaportal contents bit on world brushes marks the
        // apertures that can connect different compiled leaf areas.
        for brush in map.world_brushes.clone().map(|index| &map.brushes[index]) {
            if map.shaders[brush.shader].contents & 0x8000 == 0 {
                continue;
            }
            let mut min = Vec3::splat(f32::NEG_INFINITY);
            let mut max = Vec3::splat(f32::INFINITY);
            for &index in &map.side_planes[brush.sides.clone()] {
                let p = map.planes[index];
                for axis in 0..3 {
                    if p.normal.abs()[axis] == 1. {
                        if p.normal[axis] > 0. { max[axis] = max[axis].min(p.distance); }
                        else { min[axis] = min[axis].max(-p.distance); }
                    }
                }
            }
            let size = max - min;
            if !size.is_finite() || size.min_element() <= 0. {
                continue;
            }
            let axis = (0..3).min_by(|&a, &b| size[a].total_cmp(&size[b])).unwrap();
            let center = (min + max) * 0.5;
            // Keep the crossing local to the aperture, never use a ray
            // between the emitter and receiver to stand in for connectivity.
            for margin in [1., 4., 8., 16., 32.] {
                let mut offset = Vec3::ZERO;
                offset[axis] = size[axis] * 0.5 + margin;
                let sides = [center - offset, center + offset];
                if let [Some(a), Some(b)] = sides.map(|p| leaves.area(p)) {
                    if a != b {
                        portals.push(NoisePortal { areas: [a, b], sides });
                        break;
                    }
                }
            }
        }
        Self { leaves, portals }
    }
}

/// Guard of `World::cast_queries`: restores the mask it replaced, if EC-03 is on.
pub(crate) struct CastQueries<'a>(Option<(&'a World, QueryMask)>);
impl Drop for CastQueries<'_> {
    fn drop(&mut self) {
        if let Some((world, mask)) = self.0 { world.query_mask.set(mask); }
    }
}

#[derive(Debug)]
pub struct World {
    noise_areas: NoiseAreas,
    // All mutable solid geometry is private and invalidates this bounded cache
    // on publication. Static hulls/tree are immutable for this World's lifetime.
    npc_sight_cache: std::cell::RefCell<std::collections::HashMap<QueryKey, Trace>>,
    query_cache: std::cell::RefCell<std::collections::HashMap<QueryKey, Trace>>,
    query_cache_active: std::cell::Cell<bool>,
    /// The mask of every query that does not name one; `Player` outside `with_actor_queries`.
    query_mask: std::cell::Cell<QueryMask>,
    sight_memo: std::cell::RefCell<SightMemo>,
    sweep_memo: std::cell::RefCell<SweepMemo>,
    pub traversal: crate::traversal::Traversal,
    dynamic: Vec<Collider>,
    dynamic_bounds: Option<Bounds>,
    dynamic_buckets: std::sync::Arc<Vec<DynamicBucket>>,
    flight_hint: std::cell::RefCell<Option<sah::BlockHint>>,
    /// The witness of actor-mask flight queries. Kept apart so a player-clip witness never
    /// answers an actor, and rejected when the actor filter skips its hull.
    actor_flight_hint: std::cell::RefCell<Option<sah::BlockHint>>,
    flight_counts: std::cell::Cell<[u32;4]>,
    /// Host-only class split of the flight clearance work (`LOOKING_GLASS_FLIGHT_SPLIT`).
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    flight_probe: std::cell::Cell<FlightProbe>,
    light_certificates: std::cell::RefCell<LightCertificates>,
    pub(crate) npc_profile: crate::npc::profile::CollisionCounts,
    model_surfaces: ModelSurfaces,
    /// The ground rule for NPC walkers in this world (`combat::walk_body`).
    npc_ground: NpcGround,
    /// EC-03 switch, read once per world (`actor_query_masks_configured`).
    actor_masks: bool,
    #[cfg(test)]
    pub(crate) legacy_dynamic_sweeps: bool,
    #[cfg(test)]
    pub(crate) dynamic_publications: Option<Vec<Vec<Collider>>>,
    settled_supports: Vec<Collider>,
    weapon_obstacles: Vec<(usize, Collider)>,
    actor_fences: Vec<Collider>,
    actor_bodies: std::cell::RefCell<ActorBodies>,
    body_mover: std::cell::Cell<Option<usize>>,
    player_bodies: std::cell::Cell<bool>,
    body_rule: BodyRule,
    camera_obstacles: Vec<Collider>,
    liquids: Vec<(i32, Hull)>,
    dynamic_liquids: Vec<Liquid>,
    static_geometry: std::sync::Arc<StaticGeometry>,
    /// How a map world built its static geometry, so a released one can rebuild it.
    static_source: Option<StaticSource>,
    pub brush_count: usize,
    pub patch_count: usize,
    pub min: Vec3,
    pub max: Vec3,
}
#[derive(Clone, Copy, Debug)]
struct StaticSource { mask: i32, accelerate: bool, released: bool }

/// Only map-derived data crosses a restore. Traversal has live enable flags,
/// and none of the dynamic geometry, counters or caches is carried over.
pub(crate) struct RetryCollision {
    geometry: std::sync::Arc<StaticGeometry>,
    liquids: Vec<(i32, Hull)>,
    brush_count: usize,
    patch_count: usize,
}

/// Sight traces reused inside one `with_sight_reuse` scope. The scope holds a
/// shared borrow of its World, so no geometry can be published while entries
/// exist; they are cleared on exit and by every solid mutation. The capacity is
/// reserved once and kept, so steady-state frames do not allocate.
/// A power of two. Direct mapped: a collision replaces the older entry and only costs a miss.
const SWEEP_MEMO_SLOTS: usize = 128;
#[derive(Clone, Copy, Debug)]
struct SweepMemoEntry { generation: u32, key: QueryKey, trace: Trace }
/// `sweep` answers inside one scope. Starting a scope bumps `generation`, which forgets every entry
/// without touching the table, so a scope with few queries pays for few entries.
#[derive(Debug, Default)]
struct SweepMemo { active: bool, generation: u32, slots: Vec<SweepMemoEntry>, #[cfg(test)] hits: u64, #[cfg(test)] misses: u64 }
fn sweep_memo_slot(key: &QueryKey) -> usize {
    let mut hash = 0u32;
    for &word in key { hash = (hash ^ word).wrapping_mul(0x9E37_79B1).rotate_left(5); }
    hash.wrapping_mul(0x9E37_79B1) as usize >> (32 - SWEEP_MEMO_SLOTS.trailing_zeros())
}
/// Holds the world borrowed while its entries live. Dropping it closes the scope.
pub(crate) struct SweepMemoScope<'a>(Option<&'a World>);
impl Drop for SweepMemoScope<'_> {
    fn drop(&mut self) { if let Some(world) = self.0 { world.sweep_memo.borrow_mut().active = false; } }
}
const SIGHT_MEMO_ENTRIES: usize = 32;
#[derive(Debug, Default)]
struct SightMemo {
    active: bool,
    entries: Vec<(QueryKey, Trace)>,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

/// Immutable backing shared by main-thread collision and acoustic packets.
/// No caches, lazy colliders or traversal state cross the producer boundary.
#[derive(Debug)]
pub(crate) struct StaticGeometry {
    hulls: Vec<Hull>,
    tree: Option<Node>,
    sah: Option<sah::Hierarchy>,
    flight_grid: Option<flight_grid::FlightGrid>,
    materials: SolidMaterials,
    camera_only: Vec<(i32, Hull)>,
    /// One bit per hull in `hulls` that an actor query skips (a player-only clip). Empty
    /// when the actor sees every hull.
    actor_skip: Vec<u64>,
    /// Static monster-only clips, outside `hulls` so the player's tree, SAH and flight grid
    /// are built from exactly the hulls they were before. Only actor queries visit them.
    actor_clips: Vec<Hull>,
    actor_tree: Option<Node>,
}

/// Map-local shader index can be resolved through the BSP's shader table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SurfaceMaterial {
    pub shader: usize,
    pub flags: i32,
}

/// Separate from hot sweep data. Patches repeat a single shader across all
/// triangles in a surface, while each brush has a short shader list in plane order.
#[derive(Default, Debug, PartialEq, Eq)]
struct SolidMaterials {
    flags: Vec<i32>,
    brush_starts: Vec<u32>,
    sides: Vec<u32>,
    patch_starts: Vec<(usize, u32)>,
    contents_starts: Vec<(usize, i32)>,
    footing_flags: bool,
}
impl SolidMaterials {
    fn brush(&mut self, shaders: impl Iterator<Item = usize>) {
        self.brush_starts.push(self.sides.len() as u32);
        for shader in shaders {
            self.footing_flags |= self.flags[shader] & FOOTING_FLAGS != 0;
            self.sides.push(shader as u32);
        }
    }

    fn patch(&mut self, hull: usize, shader: usize) {
        self.footing_flags |= self.flags[shader] & FOOTING_FLAGS != 0;
        if self.patch_starts.last().is_none_or(|&(_, prior)| prior != shader as u32) {
            self.patch_starts.push((hull, shader as u32));
        }
    }

    fn lookup(&self, hull: usize, plane: usize) -> Option<SurfaceMaterial> {
        let shader = if let Some(&start) = self.brush_starts.get(hull) {
            *self.sides.get(start as usize + plane)?
        } else {
            let patch = self.patch_starts.partition_point(|&(start, _)| start <= hull);
            self.patch_starts.get(patch.checked_sub(1)?)?.1
        } as usize;
        Some(SurfaceMaterial { shader, flags: self.flags[shader] })
    }

    fn retain_contents(&mut self, hull: usize, contents: i32) {
        if self.contents_starts.last().is_none_or(|&(_, prior)| prior != contents) {
            self.contents_starts.push((hull, contents));
        }
    }

    fn contents(&self, hull: usize) -> i32 {
        let n = self.contents_starts.partition_point(|&(start, _)| start <= hull);
        n.checked_sub(1).map_or(1, |i| self.contents_starts[i].1)
    }

    fn capacity_bytes(&self) -> usize {
        self.flags.capacity() * std::mem::size_of::<i32>()
            + (self.brush_starts.capacity() + self.sides.capacity()) * std::mem::size_of::<u32>()
            + self.patch_starts.capacity() * std::mem::size_of::<(usize, u32)>()
            + self.contents_starts.capacity() * std::mem::size_of::<(usize, i32)>()
    }
}
const FOOTING_FLAGS: i32 = SURF_NO_DAMAGE | SURF_SLICK | SURF_STRICT_GROUND;
/// Per-side surface flags of the inline models with a footing flag on any side. Retail traces
/// against an entity's brush model return that side's flags, so ice on a mover is slick
/// like ice in the world. Models without a footing side keep no entry.
#[derive(Debug, Default)]
struct ModelSurfaces {
    models: Vec<Option<ModelSides>>,
    footing: bool,
}
#[derive(Debug)]
struct ModelSides {
    /// Per brush in model order: first side in `flags`, side count, and whether
    /// `Collider::model(.., solids_only = true)` keeps the brush.
    brushes: Vec<(u32, u32, bool)>,
    flags: Vec<i32>,
}
impl ModelSurfaces {
    fn load(map: &Bsp) -> Self {
        let models: Vec<_> = map.models.iter().enumerate().map(|(index, model)| {
            // Model zero is the world, whose sides `SolidMaterials` already holds.
            if index == 0 { return None; }
            let mut sides = ModelSides { brushes: Vec::new(), flags: Vec::new() };
            for i in model.brushes.clone() {
                let brush = &map.brushes[i];
                let solid = map.shaders[brush.shader].contents & PLAYER_MASK != 0;
                sides.brushes.push((sides.flags.len() as u32, brush.sides.len() as u32, solid));
                sides.flags.extend(brush.sides.clone().map(|side| {
                    map.shaders[map.side_shaders.get(side).copied().unwrap_or(brush.shader)].flags
                }));
            }
            sides.flags.iter().any(|f| f & FOOTING_FLAGS != 0).then_some(sides)
        }).collect();
        let footing = models.iter().any(Option::is_some);
        Self { models, footing }
    }
    fn has(&self, tag: ModelTag) -> bool {
        self.models.get(tag.index as usize).is_some_and(Option::is_some)
    }
    /// The flags of `plane` in the collider's `hull`. A support plane added by the
    /// transform has no side and gives nothing.
    fn lookup(&self, tag: ModelTag, hull: usize, plane: usize) -> Option<i32> {
        let sides = self.models.get(tag.index as usize)?.as_ref()?;
        let (start, count, _) = sides.brushes.iter()
            .filter(|&&(_, _, solid)| solid || !tag.solids_only)
            .nth(hull)?;
        (plane < *count as usize).then(|| sides.flags[*start as usize + plane])
    }
}
type MapHulls = (Vec<Hull>, Vec<(i32, Hull)>, usize, SolidMaterials, Vec<(i32, Hull)>, Vec<Hull>);
/// Host-only per-class totals for one flight route search. `ns` buckets: grid
/// certificate, short static traversal, witness recheck, long fallback traversal,
/// mutable geometry, liquid probes, whole clear call. `count` buckets: calls, blocked answers, grid,
/// short traversals, blocked short traversals, witness hits, long fallbacks, liquid
/// probes, liquid blocks.
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
#[derive(Clone,Copy,Default,Debug)]
pub(crate) struct FlightProbe { pub ns: [u64;7], pub count: [u64;16] }
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
pub(crate) fn flight_split_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LOOKING_GLASS_FLIGHT_SPLIT").is_some())
}
/// Host-only, expensive ceiling probe for a rebuilt grid; runs only with its own flag.
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
pub(crate) fn flight_grid_probe_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LOOKING_GLASS_FLIGHT_GRID_PROBE").is_some())
}
#[cfg(test)]
thread_local! {
    static SAH_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_sah_enabled_for_test(enabled: Option<bool>) {
    SAH_OVERRIDE.with(|cell| cell.set(enabled));
}
fn sah_switch() -> bool {
    #[cfg(test)]
    if let Some(enabled) = SAH_OVERRIDE.with(|cell| cell.get()) { return enabled; }
    #[cfg(feature="vita_renderer")]
    { crate::render::vita_renderer::config().collision_sah }
    #[cfg(not(feature="vita_renderer"))]
    { false }
}
fn load_fast_r3() -> bool {
    #[cfg(feature = "vita_renderer")]
    { crate::render::vita_renderer::config().load_fast_r3 }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}
fn collision_build_fast() -> bool {
    #[cfg(feature = "vita_renderer")]
    { crate::render::vita_renderer::config().collision_build_fast }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}
#[cfg(test)]
thread_local! {
    static SHARE_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_geometry_share_for_test(enabled: Option<bool>) {
    SHARE_OVERRIDE.with(|cell| cell.set(enabled));
}
fn share_switch() -> bool {
    #[cfg(test)]
    if let Some(enabled) = SHARE_OVERRIDE.with(|cell| cell.get()) { return enabled; }
    #[cfg(feature="vita_renderer")]
    { crate::render::vita_renderer::config().collision_geometry_share }
    #[cfg(not(feature="vita_renderer"))]
    { false }
}
thread_local! {
    /// Static geometries still owned by some world on this thread. Weak, so a geometry is never
    /// kept alive by this list: a world dropped before the next build cannot be shared.
    static LIVE_GEOMETRY: std::cell::RefCell<Vec<std::sync::Weak<StaticGeometry>>> = const { std::cell::RefCell::new(Vec::new()) };
}
fn same_bits(a: &[Hull], b: &[Hull]) -> bool {
    let v = |x: Vec3| x.to_array().map(f32::to_bits);
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| {
        v(a.bounds.min) == v(b.bounds.min) && v(a.bounds.max) == v(b.bounds.max)
            && a.planes.len() == b.planes.len()
            && a.planes.iter().zip(&b.planes).all(|(p, q)| v(p.normal) == v(q.normal) && p.distance.to_bits() == q.distance.to_bits())
    })
}
static R13_GEOMETRIES:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
static R13_GEOMETRY_BYTES:[std::sync::atomic::AtomicUsize;3]=[const{std::sync::atomic::AtomicUsize::new(0)};3];
impl StaticGeometry {
    fn census_capacities(&self)->[usize;3] {
        fn tree(n:&Node)->usize {match n {
            Node::Leaf{hulls,..}=>hulls.capacity()*std::mem::size_of::<usize>(),
            Node::Flat(tree)=>tree.nodes.capacity()*std::mem::size_of::<MedianEntry>()
                +tree.ranks.capacity()*std::mem::size_of::<usize>(),
            Node::Branch{left,right,..}=>2*std::mem::size_of::<Node>()+tree(left)+tree(right),
        }}
        [self.flight_grid.as_ref().map_or(0,|g|g.bytes())+self.hulls.capacity()*std::mem::size_of::<Hull>()
            +self.materials.capacity_bytes()
            +self.camera_only.capacity()*std::mem::size_of::<(i32, Hull)>()
            +self.camera_only.iter().map(|(_,h)|h.planes.capacity()*std::mem::size_of::<Plane>()).sum::<usize>()
            +self.actor_skip.capacity()*std::mem::size_of::<u64>()
            +self.actor_clips.capacity()*std::mem::size_of::<Hull>()
            +self.actor_clips.iter().map(|h|h.planes.capacity()*std::mem::size_of::<Plane>()).sum::<usize>()
            +self.actor_tree.as_ref().map_or(0,tree)
            +self.hulls.iter().map(|h|h.planes.capacity()*std::mem::size_of::<crate::bsp::Plane>()).sum::<usize>(),
            self.tree.as_ref().map_or(0,tree),self.sah.as_ref().map_or(0,|h|h.storage_bytes())]
    }
    /// The tree and the SAH are pure functions of the hull list and the acceleration switches,
    /// and nothing mutates a built geometry, so a live geometry over bit-identical hulls with
    /// the same acceleration is the geometry this build would produce.
    #[cfg(test)]
    fn shared_or_built(hulls: Vec<Hull>, accelerate: bool) -> std::sync::Arc<Self> {
        Self::shared_map_geometry(hulls, accelerate, SolidMaterials::default(), Vec::new(), Vec::new())
    }

    fn shared_map_geometry(
        hulls: Vec<Hull>, accelerate: bool, materials: SolidMaterials, camera_only: Vec<(i32, Hull)>,
        actor_clips: Vec<Hull>,
    ) -> std::sync::Arc<Self> {
        let share = share_switch();
        if share {
            let accelerated = accelerate && sah_switch() && !hulls.is_empty();
            let found = LIVE_GEOMETRY.with(|live| {
                let mut live = live.borrow_mut();
                live.retain(|g| g.strong_count() > 0);
                live.iter().filter_map(std::sync::Weak::upgrade)
                    .find(|g| g.sah.is_some() == accelerated && g.materials == materials
                        && same_bits(&g.hulls, &hulls) && g.camera_only.len() == camera_only.len()
                        && g.camera_only.iter().zip(&camera_only).all(|((a, h), (b, j))|
                            a == b && same_bits(std::slice::from_ref(h), std::slice::from_ref(j)))
                        && same_bits(&g.actor_clips, &actor_clips))
            });
            if let Some(found) = found {
                eprintln!("[lg/collision] geometry_share hit hulls={} sah={accelerated}", hulls.len());
                return found;
            }
        }
        let tree = if hulls.is_empty() {
            None
        } else if load_fast_r3() && hulls.len() < FlatMedian::LEAF as usize {
            Some(Node::Flat(FlatMedian::build(&hulls, collision_build_fast())))
        } else {
            let mut indices: Vec<_> = (0..hulls.len()).collect();
            Some(if collision_build_fast() {
                Node::build_fast(&hulls, &mut indices)
            } else {
                Node::build(&hulls, &mut indices)
            })
        };
        let built = std::sync::Arc::new(Self::with_materials(
            hulls, tree, accelerate, materials, camera_only, actor_clips,
        ));
        if share { LIVE_GEOMETRY.with(|live| live.borrow_mut().push(std::sync::Arc::downgrade(&built))); }
        built
    }
    fn new(hulls: Vec<Hull>, tree: Option<Node>) -> Self {
        Self::with_acceleration(hulls, tree, true)
    }
    fn with_acceleration(hulls: Vec<Hull>, tree: Option<Node>, accelerate: bool) -> Self {
        Self::with_materials(hulls, tree, accelerate, SolidMaterials::default(), Vec::new(), Vec::new())
    }

    fn with_materials(
        hulls: Vec<Hull>, tree: Option<Node>, accelerate: bool, materials: SolidMaterials,
        camera_only: Vec<(i32, Hull)>, actor_clips: Vec<Hull>,
    ) -> Self {
        let sah = if accelerate && sah_switch() {
            tree.as_ref().map(|tree| sah::Hierarchy::build_with(&hulls, tree, collision_build_fast()))
        } else {
            None
        };
        #[cfg(feature="vita_renderer")]
        let flight_grid=crate::render::vita_renderer::config().sim_flight_memo.then(||flight_grid::FlightGrid::build(&hulls)).flatten();
        #[cfg(not(feature="vita_renderer"))]
        let flight_grid=None;
        let actor_skip = Self::actor_skip(&materials, hulls.len());
        let actor_tree = (!actor_clips.is_empty())
            .then(|| Node::build(&actor_clips, &mut (0..actor_clips.len()).collect::<Vec<_>>()));
        let out=Self {hulls,tree,sah,flight_grid,materials,camera_only,actor_skip,actor_clips,actor_tree};
        if crate::allocation_census::enabled(){
            use std::sync::atomic::Ordering::Relaxed;
            for (counter,n) in R13_GEOMETRY_BYTES.iter().zip(out.census_capacities()){counter.fetch_add(n,Relaxed);}
            R13_GEOMETRIES.fetch_add(1,Relaxed);
        }
        out
    }
    /// Bits over `hulls` for the hulls whose contents miss the actor mask.
    fn actor_skip(materials: &SolidMaterials, hulls: usize) -> Vec<u64> {
        let mut skip = Vec::new();
        for i in 0..hulls {
            if materials.contents(i) & ACTOR_MASK == 0 {
                if skip.is_empty() { skip = vec![0; hulls.div_ceil(64)]; }
                skip[i / 64] |= 1 << (i % 64);
            }
        }
        skip
    }
    /// The `hulls` filter for this mask: empty keeps every hull.
    fn skip_for(&self, mask: QueryMask) -> &[u64] {
        match mask { QueryMask::Player => &[], QueryMask::Actor | QueryMask::Shot => &self.actor_skip }
    }
    /// Clip the monster-only clips into `result` for an actor query.
    fn clip_actor_clips(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, mask: QueryMask, result: &mut Trace) {
        if mask != QueryMask::Actor { return; }
        if let Some(tree) = &self.actor_tree {
            tree.visit(query, &mut |i| {
                let hull = &self.actor_clips[i];
                if query.overlaps(hull.bounds) { clip_hull(hull, start, end, half, result); }
            });
        }
    }
    fn actor_clips_blocked(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, mask: QueryMask) -> bool {
        let mut result = Trace::default();
        self.clip_actor_clips(start, end, half, query, mask, &mut result);
        result.start_solid || result.fraction < 1.
    }
    fn trace(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds) -> (Trace,u32,u32) {
        self.trace_mask(start, end, half, query, QueryMask::Player)
    }
    fn trace_mask(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, mask: QueryMask) -> (Trace,u32,u32) {
        let mut counts = sah::Counts::default();
        let timer = crate::phase_census::static_traversal();
        let mut result = self.trace_inner_mask(start,end,half,query,&mut counts,mask);
        self.clip_actor_clips(start, end, half, query, mask, &mut result);
        timer.finish(counts.nodes,counts.tested,counts.clipped,counts.planes,counts.certificates,counts.fallbacks);
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if mask == QueryMask::Player { sah_probe::record(self,start,end,half,result,counts); }
        (result,counts.tested as u32,counts.clipped as u32)
    }
    /// `trace` reduced to start-in-solid or fraction below 1, stopping at the first hull that changes it.
    fn blocked(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds) -> bool {
        self.blocked_mask(start, end, half, query, QueryMask::Player)
    }
    fn blocked_mask(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, mask: QueryMask) -> bool {
        let mut counts = sah::Counts::default();
        let skip = self.skip_for(mask);
        let blocked = self.sah.as_ref()
            .and_then(|sah| sah.blocked_skip(self,start,end,half,query,&mut counts,skip))
            .unwrap_or_else(|| {
                let t = self.legacy_trace_mask(start,end,half,query,&mut counts,mask);
                t.start_solid || t.fraction < 1.
            });
        blocked || self.actor_clips_blocked(start, end, half, query, mask)
    }
    #[cfg(test)]
    fn trace_inner(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, counts: &mut sah::Counts) -> Trace {
        self.trace_inner_mask(start, end, half, query, counts, QueryMask::Player)
    }
    /// The `hulls` part of a query under `mask`; the monster-only clips are added by the caller.
    fn trace_inner_mask(&self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, counts: &mut sah::Counts, mask: QueryMask) -> Trace {
        if let Some(sah) = &self.sah {
            if let Some(result) = sah.trace_skip(self,start,end,half,query,counts,self.skip_for(mask)) {return result;}
            counts.fallbacks += 1;
        }
        self.legacy_trace_mask(start,end,half,query,counts,mask)
    }
    #[cfg(test)]
    fn legacy_trace(&self,start:Vec3,end:Vec3,half:Vec3,query:&SweepBounds,counts:&mut sah::Counts)->Trace {
        self.legacy_trace_mask(start,end,half,query,counts,QueryMask::Player)
    }
    fn legacy_trace_mask(&self,start:Vec3,end:Vec3,half:Vec3,query:&SweepBounds,counts:&mut sah::Counts,mask:QueryMask)->Trace {
        let mut result=Trace::default();
        let skip=self.skip_for(mask);
        if let Some(tree)=&self.tree {
            tree.visit_counted(query,counts,&mut |i,counts| {
                counts.tested+=1;
                if sah::skipped(skip, i as u32) { return; }
                let hull=&self.hulls[i];
                if query.overlaps(hull.bounds) {counts.clipped+=1;clip_hull_counted(hull,start,end,half,&mut result,counts);}
            });
        }
        result
    }
    fn trace_masked(
        &self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, mask: i32,
    ) -> Trace {
        let mut result = Trace::default();
        if let Some(tree) = &self.tree {
            tree.visit(query, &mut |i| {
                let hull = &self.hulls[i];
                if self.materials.contents(i) & mask != 0 && query.overlaps(hull.bounds) {
                    clip_hull(hull, start, end, half, &mut result);
                }
            });
        }
        result
    }

    pub(crate) fn sweep(&self, start: Vec3, end: Vec3) -> Trace {
        let query = SweepBounds::new(start, end, Vec3::ZERO);
        self.trace(start,end,Vec3::ZERO,&query).0
    }
}
impl Drop for StaticGeometry {fn drop(&mut self){
    if crate::allocation_census::enabled(){
        use std::sync::atomic::Ordering::Relaxed;
        for (counter,n) in R13_GEOMETRY_BYTES.iter().zip(self.census_capacities()){counter.fetch_sub(n,Relaxed);}
        R13_GEOMETRIES.fetch_sub(1,Relaxed);
    }
}}
const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    assert_send::<World>();
    assert_send::<AcousticView>();
    assert_sync::<Collider>();
};

impl World {
    pub(crate) fn census_payload(&self)->serde_json::Value {
        fn tree(n:&Node)->usize {match n {
            Node::Leaf{hulls,..}=>hulls.capacity()*std::mem::size_of::<usize>(),
            Node::Flat(tree)=>tree.nodes.capacity()*std::mem::size_of::<MedianEntry>()
                +tree.ranks.capacity()*std::mem::size_of::<usize>(),
            Node::Branch{left,right,..}=>2*std::mem::size_of::<Node>()+tree(left)+tree(right),
        }}
        let g=&self.static_geometry;
        serde_json::json!({"geometry_identity":std::sync::Arc::as_ptr(g) as usize,
            "geometry_arc_owners":std::sync::Arc::strong_count(g),
            "all_live_unique_static_geometries":R13_GEOMETRIES.load(std::sync::atomic::Ordering::Relaxed),
            "all_live_hulls_tree_sah_capacity_bytes":R13_GEOMETRY_BYTES.each_ref().map(|v|v.load(std::sync::atomic::Ordering::Relaxed)),
            "hulls_planes_capacity_bytes":g.hulls.capacity()*std::mem::size_of::<Hull>()
                +g.hulls.iter().map(|h|h.planes.capacity()*std::mem::size_of::<crate::bsp::Plane>()).sum::<usize>(),
            "legacy_tree_capacity_bytes":g.tree.as_ref().map_or(0,tree),
            "sah_capacity_bytes":g.sah.as_ref().map_or(0,|h|h.storage_bytes()),
            "scope":"one live static geometry; Arc aliases share it; excludes dynamic colliders and allocator metadata"})
    }

    fn invalidate_npc_sight(&mut self) {
        crate::phase_census::solid_publication();
        self.npc_sight_cache.get_mut().clear();
        // Unreachable while a reuse scope is open (it borrows self); kept so a
        // mutation can never leave an entry behind, whatever the call order.
        self.sight_memo.get_mut().entries.clear();
    }
    /// Inside the returned scope, `sweep` answers a bit-identical repeat from the first answer
    /// when `sim_sweep_memo` is on. The scope borrows `self`, so what `sweep` reads (static, settled,
    /// dynamic, weapon obstacles) cannot change while it lives: all of that is private and written
    /// through `&mut self`. A nested scope shares the outer one. The trace depends on nothing else,
    /// and sweeping leaves nothing behind but counters. A guard ticking at 120 Hz asks the same
    /// gravity question up to six times in a 50 ms frame.
    pub(crate) fn sweep_memo_scope(&self) -> SweepMemoScope<'_> {
        if !crate::sim_maps::sweep_memo() { return SweepMemoScope(None); }
        let mut memo = self.sweep_memo.borrow_mut();
        if memo.active { return SweepMemoScope(None); }
        memo.active = true;
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if crate::sim_maps::probe::negative_control() == Some("sweep-memo-keep") { return SweepMemoScope(Some(self)); }
        memo.generation = memo.generation.wrapping_add(1);
        // Entries of the last wrap would read as current, and generation zero is what a new slot holds.
        if memo.generation == 0 { memo.slots.clear(); memo.generation = 1; }
        SweepMemoScope(Some(self))
    }
    fn sweep_memoized(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>, mask: QueryMask,
    ) -> Trace {
        #[cfg_attr(not(all(feature="sim_maps_probe",not(target_os="vita"))), allow(unused_mut))]
        let mut key = Self::query_key(start, end, half, mask);
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if crate::sim_maps::probe::negative_control() == Some("sweep-memo-start-only") { key[3..].fill(0); }
        let slot = sweep_memo_slot(&key);
        {
            #[cfg_attr(not(test), allow(unused_mut))]
            let mut memo = self.sweep_memo.borrow_mut();
            if let Some(entry) = memo.slots.get(slot).copied() {
                if entry.generation == memo.generation && entry.key == key {
                    #[cfg(test)]
                    { memo.hits += 1; }
                    crate::sim_maps::count("sweep_memo_hits", 1);
                    // Every answer a repeat gets, against the sweep it replaced. Bits, so -0.0 counts.
                    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
                    if std::env::var_os("LOOKING_GLASS_SWEEP_MEMO_VERIFY").is_some() {
                        drop(memo);
                        let fresh = self.sweep_except_with_navigation(start, end, half, None, None, mask);
                        let bits = |t: Trace| (t.fraction.to_bits(), t.normal.to_array().map(f32::to_bits), t.start_solid, t.all_solid);
                        assert_eq!(bits(entry.trace), bits(fresh), "a memo hit differs from a fresh sweep: {start} {end} {half} {mask:?}");
                        crate::sim_maps::count("sweep_memo_verified", 1);
                    }
                    return entry.trace;
                }
            }
        }
        crate::sim_maps::count("sweep_memo_misses", 1);
        let trace = self.sweep_except_with_navigation(start, end, half, None, nav, mask);
        let mut memo = self.sweep_memo.borrow_mut();
        #[cfg(test)]
        { memo.misses += 1; }
        if memo.slots.is_empty() {
            memo.slots.resize(SWEEP_MEMO_SLOTS, SweepMemoEntry { generation: 0, key: [0; 10], trace: Trace::default() });
        }
        let generation = memo.generation;
        memo.slots[slot] = SweepMemoEntry { generation, key, trace };
        trace
    }
    #[cfg(test)]
    pub(crate) fn sweep_memo_counts(&self) -> (bool, u64, u64) {
        let memo = self.sweep_memo.borrow();
        (memo.active, memo.hits, memo.misses)
    }
    /// Run `run` with exact sight-trace reuse when `sim_sight_query_reuse` is on.
    /// `&self` is borrowed for the whole call, so the solid geometry that
    /// `sweep` reads (static, settled, dynamic, weapon obstacles) cannot change
    /// until the entries are dropped. Nested scopes share the outer one.
    pub fn with_sight_reuse<T>(&self, run: impl FnOnce() -> T) -> T {
        if !crate::sim_maps::sight_query_reuse() { return run(); }
        struct Reset<'a>(&'a World);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                let mut memo = self.0.sight_memo.borrow_mut();
                memo.entries.clear();
                memo.active = false;
            }
        }
        {
            let mut memo = self.sight_memo.borrow_mut();
            if memo.active { drop(memo); return run(); }
            debug_assert!(memo.entries.is_empty());
            memo.active = true;
        }
        let _reset = Reset(self);
        run()
    }
    /// `sweep`, returning a stored trace for bit-identical endpoints and extents
    /// inside a reuse scope. Outside one this is exactly `sweep`.
    pub fn sight_sweep(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        let trace = self.sight_sweep_memo(start, end, half);
        #[cfg(test)]
        sight_log::record(Self::query_key(start, end, half, self.shot_mask()), trace, || self.shot_sweep(start, end, half));
        trace
    }
    fn sight_sweep_memo(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        if !self.sight_memo.borrow().active {
            return self.shot_sweep(start, end, half);
        }
        let key = Self::query_key(start, end, half, self.shot_mask());
        {
            #[cfg_attr(not(test), allow(unused_mut))]
            let mut memo = self.sight_memo.borrow_mut();
            if let Some(trace) = memo.entries.iter().find(|(k, _)| *k == key).map(|(_, t)| *t) {
                // Keep the census query/repeat counts identical to an uncached sweep.
                crate::phase_census::query_key(self, start, end, half, 1, None);
                #[cfg(test)]
                { memo.hits += 1; }
                crate::sim_maps::count("sight_reuse_hits", 1);
                return trace;
            }
        }
        crate::sim_maps::count("sight_reuse_misses", 1);
        let trace = self.shot_sweep(start, end, half);
        let mut memo = self.sight_memo.borrow_mut();
        #[cfg(test)]
        { memo.misses += 1; }
        if memo.entries.len() < SIGHT_MEMO_ENTRIES {
            if memo.entries.capacity() == 0 { memo.entries.reserve_exact(SIGHT_MEMO_ENTRIES); }
            memo.entries.push((key, trace));
        }
        trace
    }
    #[cfg(test)]
    pub(crate) fn sight_memo_state(&self) -> (bool, usize, u64) {
        let memo = self.sight_memo.borrow();
        (memo.active, memo.entries.len(), memo.hits)
    }
    /// (hits, misses) inside reuse scopes; a miss runs a fresh `sweep`.
    #[cfg(test)]
    pub(crate) fn sight_memo_counts(&self) -> (u64, u64) {
        let memo = self.sight_memo.borrow();
        (memo.hits, memo.misses)
    }
    pub(crate) fn noise_areas_connected(&self, start: Vec3, end: Vec3) -> bool {
        let [Some(from), Some(to)] = [start, end].map(|point| self.noise_areas.leaves.area(point))
        else { return false; };
        if from == to { return true; }
        if self.noise_areas.portals.is_empty() { return false; }
        let mut reached = vec![from];
        let mut i = 0;
        while i < reached.len() {
            let from = reached[i];
            i += 1;
            for portal in &self.noise_areas.portals {
                let next = if portal.areas[0] == from { portal.areas[1] }
                    else if portal.areas[1] == from { portal.areas[0] }
                    else { continue; };
                if reached.contains(&next) { continue; }
                let [a, b] = portal.sides;
                let trace = self.sweep_dynamic(Trace::default(), a, b, Vec3::ZERO);
                if !trace.start_solid && trace.fraction >= 1. {
                    if next == to { return true; }
                    reached.push(next);
                }
            }
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn fixture_noise_portal(&mut self, has_portal: bool) {
        self.noise_areas = NoiseAreas {
            leaves: crate::visibility::NoiseLeaves::fixture(),
            portals: if has_portal {
                vec![NoisePortal { areas: [2, 1], sides: [Vec3::NEG_X * 8., Vec3::X * 8.] }]
            } else { Vec::new() },
        };
    }

    /// Full trace reuse, including dynamic/settled/weapon geometry. Keys use
    /// float bits (no tolerance), and never escape the owning collision world.
    pub(crate) fn npc_sight(&self, start: Vec3, end: Vec3) -> Trace {
        let _category=crate::phase_census::query_category(crate::phase_census::QueryCategory::Sight);
        if !crate::sim_maps::npc_sight_cache() {
            return self.shot_sweep(start, end, Vec3::splat(0.5));
        }
        let key = Self::query_key(start, end, Vec3::splat(0.5), self.shot_mask());
        if let Some(trace) = self.npc_sight_cache.borrow().get(&key).copied() {
            crate::phase_census::query_key(self,start,end,Vec3::splat(0.5),1,None);
            crate::sim_maps::count("npc_sight_cache_hits", 1);
            return trace;
        }
        crate::sim_maps::count("npc_sight_cache_misses", 1);
        let trace = self.shot_sweep(start, end, Vec3::splat(0.5));
        let mut cache = self.npc_sight_cache.borrow_mut();
        if cache.len() < 256 { cache.insert(key, trace); }
        trace
    }
    pub(crate) fn acoustic_scene_key(&self) -> usize { std::sync::Arc::as_ptr(&self.static_geometry) as usize }
    pub(crate) fn audio_geometry(&self) -> std::sync::Arc<StaticGeometry> {
        self.static_geometry.clone()
    }
    /// One actor_footing query, then this world is dropped. Share the main
    /// world's immutable static geometry when the caller already built it.
    /// Callers without a world get the legacy tree only, so a second SAH is
    /// never constructed for a shell that does not survive the query.
    pub(crate) fn footing_shared(shared: std::sync::Arc<StaticGeometry>, min: Vec3, max: Vec3) -> Self {
        eprintln!("[lg/collision] footing source=shared_static");
        Self::empty_shell(shared, 0, min, max)
    }
    pub(crate) fn footing(map: &Bsp, shared: Option<std::sync::Arc<StaticGeometry>>) -> Result<Self> {
        if let Some(static_geometry) = shared {
            return Ok(Self::footing_shared(static_geometry, map.world_min, map.world_max));
        }
        eprintln!("[lg/collision] footing source=legacy_tree");
        Self::from_bsp_mask(map, PLAYER_MASK, false)
    }
    fn empty_shell(static_geometry: std::sync::Arc<StaticGeometry>, brush_count: usize, min: Vec3, max: Vec3) -> Self {
        crate::phase_census::solid_publication();
        Self {
            noise_areas: NoiseAreas::default(),
            npc_sight_cache: std::cell::RefCell::default(),
            query_cache: std::cell::RefCell::default(),
            query_cache_active: std::cell::Cell::new(false),
            query_mask: std::cell::Cell::new(QueryMask::Player),
            sight_memo: std::cell::RefCell::default(),
            sweep_memo: std::cell::RefCell::default(),
            dynamic: Vec::new(),
            dynamic_bounds: None,
            dynamic_buckets: std::sync::Arc::default(),
            flight_hint: std::cell::RefCell::new(None),
            actor_flight_hint: std::cell::RefCell::new(None),
            flight_counts: std::cell::Cell::new([0;4]),
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            flight_probe: std::cell::Cell::default(),
            light_certificates: std::cell::RefCell::default(),
            npc_profile: Default::default(),
            model_surfaces: Default::default(),
            #[cfg(test)]
            legacy_dynamic_sweeps: false,
            #[cfg(test)]
            dynamic_publications: None,
            settled_supports: Vec::new(),
            weapon_obstacles: Vec::new(),
            actor_fences: Vec::new(),
            actor_bodies: Default::default(),
            body_mover: std::cell::Cell::new(None),
            player_bodies: std::cell::Cell::new(false),
            body_rule: BodyRule::default(),
            camera_obstacles: Vec::new(),
            liquids: Vec::new(),
            dynamic_liquids: Vec::new(),
            traversal: Default::default(),
            brush_count,
            patch_count: 0,
            static_geometry,
            npc_ground: NpcGround::Legacy,
            actor_masks: true,
            static_source: None,
            min,
            max,
        }
    }
    /// Take the view after the step's last solid publication.
    #[cfg_attr(not(any(test, all(feature = "sim_maps_probe", not(target_os = "vita")))), allow(dead_code))]
    pub(crate) fn acoustic_view(&self) -> AcousticView {
        let mut slot = None;
        self.capture_acoustic_view(&mut slot);
        slot.unwrap()
    }

    pub(crate) fn capture_acoustic_view<'a>(
        &self,
        slot: &'a mut Option<AcousticView>,
    ) -> &'a AcousticView {
        let view = slot.get_or_insert_with(|| AcousticView {
            static_geometry: self.static_geometry.clone(),
            settled_supports: Vec::new(),
            dynamic: Vec::new(),
            dynamic_bounds: None,
            dynamic_buckets: self.dynamic_buckets.clone(),
            weapon_obstacles: Vec::new(),
        });
        view.static_geometry = self.static_geometry.clone();
        view.dynamic_buckets = self.dynamic_buckets.clone();
        view.dynamic_bounds = self.dynamic_bounds;
        view.settled_supports.clone_from(&self.settled_supports);
        view.dynamic.clone_from(&self.dynamic);
        view.weapon_obstacles.clone_from(&self.weapon_obstacles);
        view
    }

    pub(crate) fn audio_complete(&self, result: Trace, start: Vec3, end: Vec3) -> Trace {
        complete_audio(result, start, end, &self.settled_supports, &self.weapon_obstacles,
            |result| self.sweep_dynamic(result, start, end, Vec3::ZERO))
    }

    /// Inside `run`, every query that does not name a mask uses the actor mask, as a world
    /// built for actors would. The NPC cast update runs inside it on every map, so an actor's
    /// gravity, footing, walk, sight and shots agree on one set of clips. Nested scopes keep
    /// the outer mask; the previous mask comes back on exit.
    pub(crate) fn with_actor_queries<T>(&self, run: impl FnOnce() -> T) -> T {
        struct Restore<'a>(&'a World, QueryMask);
        impl Drop for Restore<'_> {
            fn drop(&mut self) { self.0.query_mask.set(self.1); }
        }
        let _restore = Restore(self, self.query_mask.replace(QueryMask::Actor));
        run()
    }
    /// The actor scope of the NPC cast and the level-owned enemies: `with_actor_queries`
    /// when EC-03 is on, the caller's mask otherwise. The grounds2 guards take
    /// `with_actor_queries` directly, as they did before EC-03.
    pub(crate) fn with_cast_queries<T>(&self, run: impl FnOnce() -> T) -> T {
        let _scope = self.cast_queries();
        run()
    }
    /// `with_cast_queries` as a guard, for an owner loop with early returns. The previous
    /// mask comes back when it drops.
    pub(crate) fn cast_queries(&self) -> CastQueries<'_> {
        CastQueries(self.actor_masks.then(|| (self, self.query_mask.replace(QueryMask::Actor))))
    }
    /// The mask of an actor's sight and shots: `Shot` inside the actor scope when EC-03 is
    /// on, the scope's mask otherwise (the grounds2 guards keep the actor mask with it off).
    fn shot_mask(&self) -> QueryMask {
        match self.query_mask.get() {
            QueryMask::Actor if self.actor_masks => QueryMask::Shot,
            mask => mask,
        }
    }
    /// The mask the ground walk names: the actor mask with EC-03 on, the scope's mask off.
    fn walk_mask(&self) -> QueryMask {
        if self.actor_masks { QueryMask::Actor } else { self.query_mask.get() }
    }
    #[cfg(test)]
    pub(crate) fn actor_query_masks(&self) -> bool { self.actor_masks }
    #[cfg(test)]
    pub(crate) fn set_actor_query_masks(&mut self, on: bool) { self.actor_masks = on; }
    /// `sweep` for an actor's sight line or projectile: the player-only and monster-only
    /// clips both let it through inside the actor scope. Identical to `sweep` outside it.
    pub(crate) fn shot_sweep(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        self.sweep_mask_with_navigation(start, end, half, None, self.shot_mask())
    }
    /// `sweep_except` for an actor's damage line, under the same mask as `shot_sweep`.
    pub(crate) fn shot_sweep_except(&self, start: Vec3, end: Vec3, half: Vec3, ignore: Option<usize>) -> Trace {
        self.sweep_except_with_navigation(start, end, half, ignore, None, self.shot_mask())
    }
    #[cfg(test)]
    pub(crate) fn query_mask(&self) -> QueryMask { self.query_mask.get() }
    /// Scope exact static/settled query reuse to one immutable NPC update. Dynamic
    /// colliders are still swept on every request. Entries never survive a publication; scratch capacity is reused.
    pub fn with_npc_queries<T>(&self, run: impl FnOnce() -> T) -> T {
        if !crate::sim_maps::npc_queries() { return run(); }
        struct Reset<'a>(&'a World);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                let _prepare = crate::npc::profile::controller(
                    crate::npc::profile::Kind::Prepare, &self.0.npc_profile, false);
                self.0.query_cache.borrow_mut().clear();
                self.0.query_cache_active.set(false);
            }
        }
        // Nested users share the outer scope rather than discarding its entries.
        let prepare = crate::npc::profile::controller(
            crate::npc::profile::Kind::Prepare, &self.npc_profile, false);
        if self.query_cache_active.replace(true) { drop(prepare); return run(); }
        debug_assert!(self.query_cache.borrow().is_empty());
        drop(prepare);
        let _reset = Reset(self);
        run()
    }
    fn query_key(start: Vec3, end: Vec3, half: Vec3, mask: QueryMask) -> QueryKey {
        let mut key = [0; 10];
        key[..3].copy_from_slice(&start.to_array().map(f32::to_bits));
        key[3..6].copy_from_slice(&end.to_array().map(f32::to_bits));
        key[6..9].copy_from_slice(&half.to_array().map(f32::to_bits));
        key[9] = mask.contents() as u32;
        key
    }
    pub fn from_bsp(map: &Bsp) -> Result<Self> {
        Self::from_bsp_mask(map, PLAYER_MASK, true)
    }

    /// The caller supplies the player world constructed from this very BSP.
    /// Only the immutable geometry is shared. In particular, a camera query
    /// must never inherit the player's moving colliders, traversal or caches.
    pub(crate) fn player_camera(map: &Bsp, player: Option<&Self>) -> Result<Self> {
        #[cfg(feature = "vita_renderer")]
        let reuse = crate::render::vita_renderer::config().load_fast_r2;
        #[cfg(not(feature = "vita_renderer"))]
        let reuse = false;
        if reuse {
            if let Some(player) = player.filter(|world| world.static_source.is_some_and(|s|
                s.mask == PLAYER_MASK && s.accelerate && !s.released))
            {
                crate::phase_census::solid_publication();
                let _memory = crate::allocation_census::Scope::new(3);
                let world = Self::with_static(map, PLAYER_MASK, true, false, RetryCollision {
                    geometry: player.static_geometry.clone(),
                    liquids: player.liquids.clone(),
                    brush_count: player.brush_count,
                    patch_count: player.patch_count,
                })?;
                eprintln!("[lg/collision] pool_camera_static=reused hulls={}", world.static_geometry.hulls.len());
                return Ok(world);
            }
        }
        Self::from_bsp_surfaces(map, PLAYER_MASK, true, false)
    }

    /// Taking the static liquids invalidates the outgoing world. The caller must
    /// drop it before loading and must exclude `legacy_overlap()`, which keeps it
    /// alive as a rollback resource.
    pub(crate) fn take_retry_collision(&mut self) -> Option<RetryCollision> {
        self.static_source.filter(|source|
            source.mask == PLAYER_MASK && source.accelerate && !source.released)?;
        Some(RetryCollision {
            geometry: self.static_geometry.clone(),
            liquids: std::mem::take(&mut self.liquids),
            brush_count: self.brush_count,
            patch_count: self.patch_count,
        })
    }

    pub(crate) fn from_bsp_retry(map: &Bsp, collision: Option<RetryCollision>) -> Result<Self> {
        let Some(collision) = collision else { return Self::from_bsp(map); };
        crate::phase_census::solid_publication();
        Self::with_static(map, PLAYER_MASK, true, true, collision)
    }

    /// Scripted actors use solid and monster-clip, not Alice's player-only clips: the same
    /// `ACTOR_MASK` an actor query on the map world uses.
    pub fn actor_world(map: &Bsp) -> Result<Self> {
        Self::from_bsp_mask(map, ACTOR_MASK, true)
    }
    /// Static hulls under `mask`, liquids, the brush count, landing materials, camera-only
    /// hulls and, for the player mask, the monster-only clips that actor queries add.
    fn map_hulls(map: &Bsp, mask: i32) -> Result<MapHulls> {
        let mut hulls = Vec::new();
        let mut liquids = Vec::new();
        let mut camera_only = Vec::new();
        let mut actor_clips = Vec::new();
        let player = mask == PLAYER_MASK;
        let mut materials = SolidMaterials {
            flags: map.shaders.iter().map(|shader| shader.flags).collect(),
            ..Default::default()
        };
        for index in map.world_brushes.clone() {
            let brush = &map.brushes[index];
            let shader = &map.shaders[brush.shader];
            let contents = shader.contents;
            if contents & (mask | LIQUID_MASK | if player { CAMERA_CLIP | ACTOR_MASK } else { 0 }) == 0 {
                continue;
            }
            let planes = map.side_planes[brush.sides.clone()]
                .iter()
                .map(|&p| map.planes[p])
                .collect::<Vec<_>>();
            // The shipped brushes include six axial bounding planes. Require those rather than
            // guessing finite bounds and accidentally culling a collidable wall.
            let mut min = Vec3::splat(f32::NEG_INFINITY);
            let mut max = Vec3::splat(f32::INFINITY);
            for p in &planes {
                for axis in 0..3 {
                    let other = (axis + 1) % 3;
                    let last = (axis + 2) % 3;
                    if p.normal[other].abs() < 1e-6 && p.normal[last].abs() < 1e-6 {
                        if p.normal[axis] > 0.99999 {
                            max[axis] = max[axis].min(p.distance / p.normal[axis]);
                        }
                        if p.normal[axis] < -0.99999 {
                            min[axis] = min[axis].max(p.distance / p.normal[axis]);
                        }
                    }
                }
            }
            ensure!(
                min.is_finite() && max.is_finite() && min.cmple(max + Vec3::splat(0.01)).all(),
                "Brush {index} lacks valid axial bounds"
            );
            let hull = Hull {
                planes,
                bounds: Bounds { min, max },
            };
            if contents & LIQUID_MASK != 0 {
                liquids.push((contents & LIQUID_MASK, hull.clone()));
            }
            if contents & mask != 0 {
                materials.retain_contents(hulls.len(), contents);
                materials.brush(brush.sides.clone().map(|side| {
                    map.side_shaders.get(side).copied().unwrap_or(brush.shader)
                }));
                hulls.push(hull);
            } else {
                // Lava is always admitted via the shared liquid hulls below.
                let camera = player && contents & CAMERA_CLIP != 0 && contents & 0x08 == 0;
                if player && contents & ACTOR_MASK != 0 {
                    actor_clips.push(if camera { hull.clone() } else { hull });
                    if camera { camera_only.push((contents, actor_clips.last().unwrap().clone())); }
                } else if camera {
                    camera_only.push((contents, hull));
                }
            }
        }
        let brush_count = hulls.len();
        let fast = collision_build_fast();
        let reuse_patch = fast && load_fast_r3();
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for index in map.world_surfaces.clone() {
            let surface = &map.surfaces[index];
            let shader = &map.shaders[surface.shader];
            let body = shader.contents & mask != 0;
            let camera = player && shader.contents & CAMERA_DRY_MASK != 0;
            let actor = player && !body && shader.contents & ACTOR_MASK != 0;
            if surface.kind != 2 || !(body || camera || actor) || shader.flags & 0x4000 != 0 {
                continue;
            }
            let mut add_patch = |hull: Hull| {
                if body {
                    materials.retain_contents(hulls.len(), shader.contents);
                    materials.patch(hulls.len(), surface.shader);
                    hulls.push(hull);
                } else {
                    if actor { actor_clips.push(hull.clone()); }
                    if camera { camera_only.push((shader.contents, hull)); }
                }
            };
            if fast {
                let owned;
                let (vertices, indices) = if reuse_patch {
                    map.patch_positions_into(surface, &mut positions, &mut triangles);
                    (&positions, &triangles)
                } else {
                    owned = map.patch_positions(surface);
                    (&owned.0, &owned.1)
                };
                for t in indices.chunks_exact(3) {
                    if let Some(hull) = triangle_hull_fast(
                        vertices[t[0] as usize],
                        vertices[t[1] as usize],
                        vertices[t[2] as usize],
                    ) {
                        add_patch(hull);
                    }
                }
                continue;
            }
            let (v, i) = map.triangulate(surface);
            for t in i.chunks_exact(3) {
                if let Some(hull) = triangle_hull(
                    v[t[0] as usize].position,
                    v[t[1] as usize].position,
                    v[t[2] as usize].position,
                ) {
                    add_patch(hull);
                }
            }
        }
        Ok((hulls, liquids, brush_count, materials, camera_only, actor_clips))
    }
    /// Drop this world's hold on its map's static geometry while the map is unloaded.
    /// Until `restore_static` it answers static queries as an empty map. Every other
    /// field (movers, supports, obstacles, liquids, traversal, caches) is kept.
    pub(crate) fn release_static(&mut self) {
        let Some(source) = self.static_source.as_mut().filter(|s| !s.released) else { return; };
        source.released = true;
        self.static_geometry = std::sync::Arc::new(StaticGeometry::with_acceleration(Vec::new(), None, false));
    }
    /// Rebuild a released static geometry from the same map. Hulls and acceleration are pure
    /// functions of the map and mask, so the result (or the live geometry it shares) is
    /// bit-identical to the one released.
    pub(crate) fn restore_static(&mut self, map: &Bsp) -> Result<()> {
        let Some(source) = self.static_source.filter(|s| s.released) else { return Ok(()); };
        let _r13_memory = crate::allocation_census::Scope::new(3);
        let (hulls, _, _, materials, camera_only, actor_clips) = Self::map_hulls(map, source.mask)?;
        self.static_geometry = StaticGeometry::shared_map_geometry(hulls, source.accelerate, materials, camera_only, actor_clips);
        self.static_source = Some(StaticSource { released: false, ..source });
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn static_released(&self) -> bool { self.static_source.is_some_and(|s| s.released) }
    /// Brush-model surface flags are built for the player world only: only Alice lands on
    /// a mover's side flags. Actor and camera worlds never read them.
    fn from_bsp_mask(map: &Bsp, mask: i32, accelerate: bool) -> Result<Self> {
        Self::from_bsp_surfaces(map, mask, accelerate, mask == PLAYER_MASK)
    }
    fn from_bsp_surfaces(map: &Bsp, mask: i32, accelerate: bool, surfaces: bool) -> Result<Self> {
        crate::phase_census::solid_publication();
        let _r13_memory = crate::allocation_census::Scope::new(3);
        let (hulls, liquids, brush_count, materials, camera_only, actor_clips) = Self::map_hulls(map, mask)?;
        let patch_count = hulls.len() - brush_count;
        let geometry = StaticGeometry::shared_map_geometry(hulls, accelerate, materials, camera_only, actor_clips);
        Self::with_static(map, mask, accelerate, surfaces, RetryCollision { geometry, liquids, brush_count, patch_count })
    }

    fn with_static(map: &Bsp, mask: i32, accelerate: bool, surfaces: bool, data: RetryCollision) -> Result<Self> {
        let RetryCollision { geometry: static_geometry, liquids, brush_count, patch_count } = data;
        Ok(Self {
            traversal: crate::traversal::Traversal::load(map)?,
            noise_areas: NoiseAreas::load(map),
            npc_sight_cache: std::cell::RefCell::default(),
            query_cache: std::cell::RefCell::default(),
            query_cache_active: std::cell::Cell::new(false),
            query_mask: std::cell::Cell::new(QueryMask::Player),
            sight_memo: std::cell::RefCell::default(),
            sweep_memo: std::cell::RefCell::default(),
            dynamic: Vec::new(),
            dynamic_bounds: None,
            dynamic_buckets: std::sync::Arc::default(),
            flight_hint: std::cell::RefCell::new(None),
            actor_flight_hint: std::cell::RefCell::new(None),
            flight_counts: std::cell::Cell::new([0;4]),
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            flight_probe: std::cell::Cell::default(),
            light_certificates: std::cell::RefCell::default(),
            npc_profile: Default::default(),
            model_surfaces: if surfaces { ModelSurfaces::load(map) } else { ModelSurfaces::default() },
            #[cfg(test)]
            legacy_dynamic_sweeps: false,
            #[cfg(test)]
            dynamic_publications: None,
            settled_supports: Vec::new(),
            weapon_obstacles: Vec::new(),
            actor_fences: Vec::new(),
            actor_bodies: Default::default(),
            body_mover: std::cell::Cell::new(None),
            player_bodies: std::cell::Cell::new(false),
            body_rule: BodyRule::configured(),
            camera_obstacles: Vec::new(),
            liquids,
            dynamic_liquids: Vec::new(),
            static_geometry,
            npc_ground: NpcGround::configured(),
            actor_masks: actor_query_masks_configured(),
            static_source: Some(StaticSource { mask, accelerate, released: false }),
            brush_count,
            patch_count,
            min: map.world_min,
            max: map.world_max,
        })
    }

    /// A cached negative certificate is valid only at bit-identical endpoints
    /// in this World. Static hulls/tree never change after construction. Settled,
    /// dynamic and weapon geometry can only lower the final sweep fraction.
    /// Return (visible, reused_negative_certificate).
    pub(crate) fn light_visible_cached(&self, eye: Vec3, light: Vec3) -> (bool, bool) {
        let mask = self.query_mask.get();
        let key = Self::query_key(eye, light, Vec3::ZERO, mask);
        let cached = self.light_certificates.borrow().entries.iter().find(|(k, _)| *k == key).map(|(_, b)| *b);
        if cached == Some(true) { return (false, true); }
        if cached.is_none() {
            let query = SweepBounds::new(eye, light, Vec3::ZERO);
            let trace = self.static_geometry.trace_mask(eye,light,Vec3::ZERO,&query,mask).0;
            let blocked = trace.fraction < 0.995;
            crate::sim_maps::count("lights_certificate_builds", 1);
            let mut cache = self.light_certificates.borrow_mut();
            if cache.entries.len() < 64 { cache.entries.push((key, blocked)); }
            else { let next = cache.next; cache.entries[next] = (key, blocked); cache.next = (next + 1) % 64; }
            if blocked { return (false, false); }
        }
        (self.sweep(eye, light, Vec3::ZERO).fraction >= 0.995, false)
    }

    /// Trace a box centre from start to end. Zero extents give a point trace.
    pub fn sweep(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        self.sweep_with_navigation(start, end, half, None)
    }

    pub(crate) fn sweep_with_navigation(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>,
    ) -> Trace {
        self.sweep_mask_with_navigation(start, end, half, nav, self.query_mask.get())
    }
    /// `sweep_with_navigation` for a walking actor: the static world under `QueryMask::Actor`,
    /// every mutable class as for the player.
    pub(crate) fn actor_sweep_with_navigation(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>,
    ) -> Trace {
        self.sweep_mask_with_navigation(start, end, half, nav, self.walk_mask())
    }
    fn sweep_mask_with_navigation(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>, mask: QueryMask,
    ) -> Trace {
        #[cfg(test)]
        TEST_SWEEPS.set(TEST_SWEEPS.get() + 1);
        let _census = crate::phase_census::query_sweep(self,start,end,half,1,None);
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::SweepCalls, 1);
        }
        if self.sweep_memo.borrow().active { return self.sweep_memoized(start, end, half, nav, mask); }
        self.sweep_except_with_navigation(start, end, half, None, nav, mask)
    }
    /// True exactly when `sweep(start, end, half)` would start in solid or stop short (fraction below 1).
    /// With `sim_sweep_blocked` it stops at the first hull that blocks, where `sweep` keeps clipping to
    /// find the nearest one. It visits the same geometry in the same order with the same broad phase, and
    /// every change `clip_hull` makes to a trace is a block, so the first change answers. A trace's
    /// `sim_sweep_any` also enables this path, using unordered static traversal with the same hull
    /// and legacy admission tests. Only the boolean answer is used. A trace's
    /// fraction is never NaN (`clip_hull` stores only finite values), so `fraction < 1` and
    /// `!(fraction >= 1)` are the same test.
    pub(crate) fn sweep_blocked(&self, start: Vec3, end: Vec3, half: Vec3) -> bool {
        self.sweep_blocked_with(start, end, half, false, None, self.query_mask.get())
    }
    /// `sweep_blocked` for a walking actor (`QueryMask::Actor`), through its window cache.
    pub(crate) fn actor_sweep_blocked_with_navigation(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>,
    ) -> bool {
        self.sweep_blocked_with(start, end, half, false, nav, self.walk_mask())
    }
    /// The same predicate for a call site that reads only this boolean, selectable on
    /// its own switch. Used by the Snark sight arm, so that arm does not widen any
    /// other caller's path.
    pub(crate) fn sight_blocked(&self, start: Vec3, end: Vec3, half: Vec3) -> bool {
        self.sweep_blocked_with(start, end, half, true, None, self.shot_mask())
    }
    fn sweep_blocked_with(
        &self, start: Vec3, end: Vec3, half: Vec3, force: bool,
        nav: Option<&mut NavSweepCache>, mask: QueryMask,
    ) -> bool {
        let full = |t: Trace| t.start_solid || t.fraction < 1.;
        if !force && !crate::sim_maps::sweep_blocked() && !crate::sim_maps::sweep_any() {
            return full(self.sweep_mask_with_navigation(start, end, half, nav, mask));
        }
        #[cfg(test)]
        TEST_SWEEPS.set(TEST_SWEEPS.get() + 1);
        let _census = crate::phase_census::query_sweep(self,start,end,half,1,None);
        if self.sweep_memo.borrow().active {
            let key = Self::query_key(start, end, half, mask);
            let memo = self.sweep_memo.borrow();
            if let Some(entry) = memo.slots.get(sweep_memo_slot(&key)) {
                if entry.generation == memo.generation && entry.key == key { return full(entry.trace); }
            }
        }
        let blocked = self.blocked_geometry(start, end, half, mask);
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if std::env::var_os("LOOKING_GLASS_SWEEP_BLOCKED_VERIFY").is_some() {
            assert_eq!(blocked, full(self.sweep_except_with_navigation(start, end, half, None, None, mask)), "sweep_blocked differs: {start} {end} {half} {mask:?}");
            crate::sim_maps::count("sweep_blocked_verified", 1);
        }
        blocked
    }
    /// Re-test a static positive witness on long sweeps, without caching mutable answers.
    /// Counts are full static traversals, successful witnesses, direct short queries, empty-grid certificates.
    pub(crate) fn flight_counts(&self) -> [u32;4] { self.flight_counts.get() }
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) fn flight_probe(&self) -> FlightProbe { self.flight_probe.get() }
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) fn reset_flight_probe(&self) { self.flight_probe.set(FlightProbe::default()); }
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) fn add_flight_probe(&self, class: usize, ns: u64) {
        let mut probe = self.flight_probe.get();
        probe.ns[class] = probe.ns[class].wrapping_add(ns);
        self.flight_probe.set(probe);
    }
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) fn count_flight_probe(&self, index: usize, add: u64) {
        let mut probe = self.flight_probe.get();
        probe.count[index] = probe.count[index].wrapping_add(add);
        self.flight_probe.set(probe);
    }
    #[cfg(test)]
    pub(crate) fn flight_grid_proofs() -> u32 { FLIGHT_GRID_PROOFS.with(std::cell::Cell::get) }
    pub(crate) fn flight_blocked(&self, start: Vec3, end: Vec3, half: Vec3) -> bool {
        // The flight grid and the witness hint are built over the player's hulls. An actor
        // query sees a subset of those (player-only clips skipped) plus the monster-only
        // clips, so a grid proof still clears the shared hulls and only the monster clips are
        // left to test. A miss re-tests the actor witness, which is rejected when the actor
        // filter skips its hull, then traverses with that filter, then adds the monster clips.
        let mask = self.query_mask.get();
        // Host-only class split: each lap reads one clock; the shipped path has no timer.
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        let split = flight_split_on();
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        let mut mark = split.then(std::time::Instant::now);
        macro_rules! lap { ($class:expr) => {
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            if let Some(t) = mark {
                self.add_flight_probe($class, t.elapsed().as_nanos() as u64);
                mark = split.then(std::time::Instant::now);
            }
        }; }
        let q=SweepBounds::new(start,end,half);
        let free=self.static_geometry.flight_grid.as_ref().is_some_and(|grid|grid.proves_clear(start,end,half));
        #[cfg(test)]
        if free { FLIGHT_GRID_PROOFS.with(|n| n.set(n.get() + 1)); }
        lap!(0);
        let (blocked,hit)=if mask != QueryMask::Player {
            let g = &self.static_geometry;
            if free {
                (g.actor_clips_blocked(start, end, half, &q, mask), false)
            } else {
                let skip = g.skip_for(mask);
                let (blocked, hit) = g.sah.as_ref().and_then(|sah|
                    sah.blocked_hinted_skip(g,start,end,half,&q,&mut self.actor_flight_hint.borrow_mut(),skip))
                    .map(|(blocked, hit)| (blocked || g.actor_clips_blocked(start, end, half, &q, mask), hit))
                    .unwrap_or_else(|| (g.blocked_mask(start, end, half, &q, mask), false));
                (blocked, hit)
            }
        } else if free {(false,false)} else {
            self.static_geometry.sah.as_ref().and_then(|sah|
                sah.blocked_hinted(&self.static_geometry,start,end,half,&q,&mut self.flight_hint.borrow_mut()))
                .unwrap_or_else(||(self.static_geometry.blocked(start,end,half,&q),false))
        };
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if split {
            lap!(if free { 0 } else if hit { 2 } else if (end-start).length_squared()<=160.*160. { 1 } else { 3 });
            let mut probe=self.flight_probe.get();
            probe.count[0]+=1; probe.count[1]+=u64::from(blocked);
            let short=(end-start).length_squared()<=160.*160.;
            probe.count[if free {2} else if hit {5} else if short {3} else {6}]+=1;
            if !free && !hit && short && blocked { probe.count[4]+=1; }
            if !free && hit && short { probe.count[14]+=1; }
            self.flight_probe.set(probe);
        }
        // Counts feed only the spike line; the release path skips the cell writes.
        if crate::spike_log::on() {
            let mut counts=self.flight_counts.get();
            let index=if free {3} else {usize::from(hit)};
            counts[index]=counts[index].wrapping_add(1);
            if (end-start).length_squared()<=160.*160. {counts[2]=counts[2].wrapping_add(1);}
            self.flight_counts.set(counts);
        }
        let answer=blocked || self.blocked_mutable(start,end,half,&q,mask);
        lap!(4);
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if split {
            self.count_flight_probe(7,1);
            let short=(end-start).length_squared()<=160.*160.;
            if !free && !hit && short && flight_grid_probe_on() {
                // Ceiling for the same grid rebuilt with a finer cell or a tighter pad.
                // Measured outside the class laps so its scan cost lands in no class.
                let hulls=&self.static_geometry.hulls;
                let fine=flight_grid::FlightGrid::would_certify(hulls,start,end,32.,33.);
                let tight=flight_grid::FlightGrid::would_certify(hulls,start,end,64.,32.0625);
                let mut probe=self.flight_probe.get();
                probe.count[11]+=u64::from(fine);
                probe.count[12]+=u64::from(tight);
                self.flight_probe.set(probe);
            }
        }
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if std::env::var_os("LOOKING_GLASS_FLIGHT_VERIFY").is_some() {
            let full=self.sweep_except(start,end,half,None);
            let solid=full.start_solid || full.fraction<1.;
            assert_eq!(answer,solid,"flight certificate differs {start} {end} {half}");
            // The full clearance predicate also tests five liquid probes shifted down by
            // half.z. Check the memoised certificate against the original probe loop.
            let shift=Vec3::Z*half.z;
            let probes=(0..=4).all(|i| self.liquid_at(start.lerp(end,i as f32/4.)-shift)==0);
            let memo=crate::flight::liquid_clear(self,start,end,half);
            assert_eq!(memo,probes,"flight liquid certificate differs {start} {end} {half}");
            assert_eq!(answer||!memo,solid||!probes,
                "flight full clearance differs {start} {end} {half}");
        }
        answer
    }
    /// Full boolean sweep: immutable static geometry, then every mutable geometry class.
    fn blocked_geometry(&self, start: Vec3, end: Vec3, half: Vec3, mask: QueryMask) -> bool {
        self.npc_profile.sweep();
        crate::sim_maps::count("world_sweeps_blocked", 1);
        let query = SweepBounds::new(start, end, half);
        if self.static_geometry.blocked_mask(start, end, half, &query, mask) { return true; }
        self.blocked_mutable(start, end, half, &query, mask)
    }
    fn blocked_mutable(
        &self, start: Vec3, end: Vec3, half: Vec3, query: &SweepBounds, mask: QueryMask,
    ) -> bool {
        let full = |t: Trace| t.start_solid || t.fraction < 1.;
        let clips = |h: &Hull| { let mut t = Trace::default(); clip_hull(h, start, end, half, &mut t); full(t) };
        for c in &self.settled_supports {
            if crate::sim_maps::npc_queries() && c.bounds.is_none_or(|b| !query.overlaps(b)) { continue; }
            for hull in c.hulls().iter() {
                if crate::sim_maps::npc_queries() && !query.overlaps(hull.bounds) { continue; }
                if clips(hull) { return true; }
            }
        }
        if !self.dynamic.is_empty() && self.dynamic_bounds.is_some_and(|b| b.overlaps(query.bounds)) {
            for collider in &self.dynamic {
                if collider.bounds.is_none_or(|b| !b.overlaps(query.bounds)) { continue; }
                if full(collider.trace_query(start, end, half, &query)) { return true; }
            }
        }
        if mask == QueryMask::Actor && self.actor_fences.iter()
            .any(|c| full(c.trace_query(start, end, half, query)))
        {
            return true;
        }
        self.weapon_obstacles.iter().any(|(_, c)| c.hulls().iter().any(clips))
    }
    /// Damage traces may contact a destructible obstacle itself, but must still
    /// respect every other obstacle. Movement never supplies an exception.
    pub fn sweep_except(&self, start: Vec3, end: Vec3, half: Vec3, ignore: Option<usize>) -> Trace {
        self.sweep_except_with_navigation(start, end, half, ignore, None, self.query_mask.get())
    }
    fn sweep_except_with_navigation(
        &self, start: Vec3, end: Vec3, half: Vec3, ignore: Option<usize>,
        nav: Option<&mut NavSweepCache>, mask: QueryMask,
    ) -> Trace {
        self.sweep_filtered(start, end, half, ignore, nav, mask, TraceIgnore::None)
    }
    fn sweep_filtered(
        &self, start: Vec3, end: Vec3, half: Vec3, ignore: Option<usize>,
        nav: Option<&mut NavSweepCache>, mask: QueryMask, filter: TraceIgnore<'_>,
    ) -> Trace {
        let _census = crate::phase_census::query_sweep(self,start,end,half,1,ignore);
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::SweepExceptCalls, 1);
        }
        let mut result = self.sweep_geometry_filtered(start, end, half, nav, mask, filter);
        for (id, collider) in &self.weapon_obstacles {
            if Some(*id) == ignore {
                continue;
            }
            let walk = filter.walk_collider(WalkSolid::Ice(*id), collider, start, end, half);
            for h in collider.hulls().iter() {
                let player_skip = matches!(filter, TraceIgnore::PlayerIce(hulls)
                    if hulls.iter().any(|&inside| std::ptr::eq(inside, h)));
                if !player_skip && !walk.skips(h, start, end, half) {
                    clip_hull(h, start, end, half, &mut result);
                }
            }
        }
        result
    }

    pub(crate) fn walking_queries<'a>(&'a self, center: Vec3, half: Vec3) -> WalkQueries<'a> {
        let mut solids = BTreeMap::new();
        if self.body_rule.solid {
            let query = SweepBounds::new(center, center, half);
            let mut add = |id, collider: &'a Collider| {
                if collider.bounds.is_none_or(|b| !query.overlaps(b)) { return; }
                let depth = collider.penetration_depth(center, half);
                if depth > 0. { solids.insert(id, (collider, depth)); }
            };
            if self.dynamic_bounds.is_some_and(|b| b.overlaps(query.bounds)) {
                for (i, collider) in self.dynamic.iter().enumerate() { add(WalkSolid::Mover(i), collider); }
            }
            if self.walk_mask() == QueryMask::Actor {
                for (i, collider) in self.actor_fences.iter().enumerate() { add(WalkSolid::Fence(i), collider); }
            }
            for (id, collider) in &self.weapon_obstacles { add(WalkSolid::Ice(*id), collider); }
        }
        WalkQueries { world: self, solids, center, half }
    }

    /// Visible scenery can block the view without changing player or weapon collision.
    pub fn set_camera_obstacles(&mut self, obstacles: Vec<Collider>) {
        crate::phase_census::solid_publication();
        self.camera_obstacles = obstacles;
    }
    /// Follow-camera contents are selected once at the player view origin.
    /// Keep moving and visible scenery blockers additive for port safety.
    pub(crate) fn follow_camera_sweep(
        &self, start: Vec3, end: Vec3, half: Vec3, view_contents: i32,
    ) -> Trace {
        let mask = if view_contents & LIQUID_MASK == 0 { CAMERA_DRY_MASK } else { CAMERA_WET_MASK };
        let _owner = crate::phase_census::owner(crate::phase_census::Owner::Camera);
        let _census = crate::phase_census::query_sweep(self,start,end,half,3,None);
        #[cfg(target_os = "vita")]
        add_counter(Counter::CameraSweepCalls, 1);
        let query = SweepBounds::new(start, end, half);
        let mut result = self.static_geometry.trace_masked(start, end, half, &query, mask);
        for (contents, hull) in self.static_geometry.camera_only.iter().chain(&self.liquids) {
            if contents & mask != 0 && query.overlaps(hull.bounds) {
                clip_hull(hull, start, end, half, &mut result);
            }
        }
        for liquid in &self.dynamic_liquids {
            if liquid.contents & mask != 0 {
                merge_separate_trace(&mut result, liquid.volume.trace_query(start, end, half, &query));
            }
        }
        for collider in &self.settled_supports {
            merge_separate_trace(&mut result, collider.trace_query(start, end, half, &query));
        }
        result = DynamicSweep {
            colliders: &self.dynamic,
            bounds: self.dynamic_bounds,
            buckets: &self.dynamic_buckets,
        }.sweep(result, start, end, half);
        for collider in self.camera_obstacles.iter().chain(self.weapon_obstacles.iter().map(|(_, c)| c)) {
            merge_separate_trace(&mut result, collider.trace_query(start, end, half, &query));
        }
        result
    }

    pub fn camera_sweep(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        let _owner = crate::phase_census::owner(crate::phase_census::Owner::Camera);
        let _census = crate::phase_census::query_sweep(self,start,end,half,3,None);
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::CameraSweepCalls, 1);
        }
        let mut result = self.sweep(start, end, half);
        for collider in &self.camera_obstacles {
            let trace = collider.trace(start, end, half);
            result.start_solid |= trace.start_solid;
            result.all_solid |= trace.all_solid;
            if trace.fraction < result.fraction {
                result.fraction = trace.fraction;
                result.normal = trace.normal;
            }
        }
        result
    }
    pub fn set_weapon_obstacles(&mut self, obstacles: Vec<crate::combat::Target>) {
        self.invalidate_npc_sight();
        self.weapon_obstacles = obstacles
            .into_iter()
            .map(|t| {
                (
                    t.id,
                    Collider::from_hulls(
                        Self::box_hulls(&[(t.center - t.half, t.center + t.half)]),
                    ),
                )
            })
            .collect();
    }
    pub fn sweep_geometry(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        self.sweep_geometry_with_navigation(start, end, half, None, self.query_mask.get())
    }
    fn sweep_geometry_with_navigation(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>, mask: QueryMask,
    ) -> Trace {
        self.sweep_geometry_filtered(start, end, half, nav, mask, TraceIgnore::None)
    }
    fn sweep_geometry_filtered(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>, mask: QueryMask,
        ignore: TraceIgnore<'_>,
    ) -> Trace {
        #[cfg(any(target_os = "vita", feature = "sim_maps_probe"))]
        crate::viewer::sim_audit::sample_stack("sweep_geometry");
        let _census = crate::phase_census::query_sweep(self,start,end,half,2,None);
        self.npc_profile.sweep();
        crate::sim_maps::count("world_sweeps", 1);
        #[cfg(test)]
        if self.legacy_dynamic_sweeps {
            return self.sweep_geometry_legacy(start, end, half, mask);
        }
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::SweepGeometryCalls, 1);
        }
        let mut result = self.sweep_dynamic_mask(
            self.ledge_trace_with_navigation(start, end, half, nav, mask), start, end, half, mask, ignore,
        );
        if mask == QueryMask::Actor && !self.actor_fences.is_empty() {
            let query = SweepBounds::new(start, end, half);
            for (i, fence) in self.actor_fences.iter().enumerate() {
                let filter = ignore.walk_collider(WalkSolid::Fence(i), fence, start, end, half);
                merge_separate_trace(&mut result, fence.trace_query_filtered(start, end, half, &query, filter));
            }
        }
        result
    }
    fn sweep_dynamic(&self, result: Trace, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        self.sweep_dynamic_mask(result, start, end, half, QueryMask::Player, TraceIgnore::None)
    }
    /// `mask` only selects the static reference of the host equality check.
    #[cfg_attr(not(all(feature="sim_maps_probe",not(target_os="vita"))), allow(unused_variables))]
    fn sweep_dynamic_mask(
        &self, result: Trace, start: Vec3, end: Vec3, half: Vec3, mask: QueryMask, ignore: TraceIgnore<'_>,
    ) -> Trace {
        let dynamic = DynamicSweep {
            colliders: &self.dynamic,
            bounds: self.dynamic_bounds,
            buckets: &self.dynamic_buckets,
        };
        let result = dynamic.sweep_filtered(result, start, end, half, ignore);
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if !self.dynamic.is_empty()
            && std::env::var_os("LOOKING_GLASS_HEDGE3_VERIFY").is_some()
            && self.dynamic_bounds.is_some_and(|b| b.overlaps(SweepBounds::new(start, end, half).bounds))
        {
            let mut reference = self.ledge_trace_with_navigation(start, end, half, None, mask);
            let query = SweepBounds::new(start, end, half);
            for (i, collider) in self.dynamic.iter().enumerate() {
                let filter = ignore.walk_collider(WalkSolid::Mover(i), collider, start, end, half);
                let t = collider.trace_query_filtered(start, end, half, &query, filter);
                reference.start_solid |= t.start_solid;
                reference.all_solid |= t.all_solid;
                if t.fraction < reference.fraction { reference.fraction = t.fraction; reference.normal = t.normal; }
            }
            let bits = |t: Trace| (t.fraction.to_bits(), t.normal.to_array().map(f32::to_bits), t.start_solid, t.all_solid);
            assert_eq!(bits(result), bits(reference), "dynamic per-query equality");
            crate::sim_maps::count("dynamic_query_equal", 1);
        }
        result
    }
    #[cfg(test)]
    pub(crate) fn sweep_geometry_legacy(&self, start: Vec3, end: Vec3, half: Vec3, mask: QueryMask) -> Trace {
        // Independent 8de8940 dynamic loop, without the new broad phase/cache.
        let mut result = self.ledge_trace_with_navigation(start, end, half, None, mask);
        for collider in &self.dynamic {
            let t = collider.trace(start, end, half);
            result.start_solid |= t.start_solid;
            result.all_solid |= t.all_solid;
            if t.fraction < result.fraction {
                result.fraction = t.fraction;
                result.normal = t.normal;
            }
        }
        result
    }
    /// Static support probes for hanging; moving/rotating entities are excluded.
    pub fn ledge_trace(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        self.ledge_trace_with_navigation(start, end, half, None, self.query_mask.get())
    }
    fn ledge_trace_with_navigation(
        &self, start: Vec3, end: Vec3, half: Vec3, nav: Option<&mut NavSweepCache>, mask: QueryMask,
    ) -> Trace {
        let key = Self::query_key(start, end, half, mask);
        if let Some(hit) = self.query_cache.borrow().get(&key).copied() {
            crate::sim_maps::count("static_query_hits", 1);
            return hit;
        }
        crate::sim_maps::count("static_queries_executed", 1);
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::LedgeTraceCalls, 1);
        }
        #[cfg(target_os = "vita")]
        let mut support_hulls = 0u32;
        let query = SweepBounds::new(start, end, half);
        let (mut result,tested,_clipped) = nav
            .and_then(|cache| cache.trace(&self.static_geometry, start, end, half, &query, mask))
            .unwrap_or_else(|| self.static_geometry.trace_mask(start, end, half, &query, mask));
        for c in &self.settled_supports {
            // Match dynamic collision's conservative broad phase, including SKIN.
            // Test the placement before asking a lazy template for its hulls.
            if crate::sim_maps::npc_queries() && c.bounds.is_none_or(|b| !query.overlaps(b)) { continue; }
            for hull in c.hulls().iter() {
                if crate::sim_maps::npc_queries() && !query.overlaps(hull.bounds) { continue; }
                crate::sim_maps::count("settled_hull_tests", 1);
                #[cfg(target_os = "vita")]
                {
                    support_hulls += 1;
                }
                clip_hull(hull, start, end, half, &mut result);
            }
        }
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::StaticHullsTested, tested);
            add_counter(Counter::StaticHullsClipped, _clipped);
            add_counter(Counter::SettledHullsClipped, support_hulls);
        }
        self.npc_profile.hulls(tested as u64);
        if self.query_cache_active.get() {
            let mut cache = self.query_cache.borrow_mut();
            // Bound scratch memory even when a large cast issues unique queries.
            if cache.len() < 4096 { cache.insert(key, result); }
        }
        result
    }
    /// Keep movers, doors and live weapon obstacles when using an actor collision mask.
    pub fn copy_dynamic_from(&mut self, other: &Self) {
        self.invalidate_npc_sight();
        self.dynamic.clone_from(&other.dynamic);
        self.dynamic_bounds = other.dynamic_bounds;
        self.dynamic_buckets = other.dynamic_buckets.clone();
        self.traversal.actor_pushes.clone_from(&other.traversal.actor_pushes);
        self.settled_supports.clone_from(&other.settled_supports);
        self.weapon_obstacles.clone_from(&other.weapon_obstacles);
        self.dynamic_liquids.clone_from(&other.dynamic_liquids);
    }
    /// Host probe: the bits of what the world holds, and what a fixed lattice of body sweeps
    /// around `feet` and around every dynamic collider gets back from it.
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) fn probe_dynamic_bits(&self, feet: Vec3) -> (Vec<u32>, Vec<u32>) {
        let geometry: Vec<u32> = self.dynamic.iter().flat_map(Collider::geometry_bits).collect();
        let mut sweeps = Vec::new();
        let mut query = |start: Vec3, end: Vec3| {
            let t = self.body_trace(start, end);
            sweeps.push(t.fraction.to_bits());
            sweeps.extend(t.normal.to_array().map(f32::to_bits));
            sweeps.push(u32::from(t.start_solid));
        };
        let steps = [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z].map(|d| d * 48.);
        for d in steps { query(feet, feet + d); }
        for c in &self.dynamic {
            if let Some(b) = c.bounds {
                let center = (b.min + b.max) * 0.5;
                for d in steps { query(center + d, center); }
            }
        }
        (geometry, sweeps)
    }
    /// Actor-only BSP movers are dynamic geometry, so a change must not leave
    /// a cached sweep from the former solid state. Player/camera/audio never see them.
    pub(crate) fn set_actor_fences(&mut self, fences: Vec<Collider>) {
        if self.body_rule.solid && !(self.actor_fences.is_empty() && fences.is_empty()) {
            self.invalidate_npc_sight();
            self.actor_fences = fences;
        }
    }

    pub fn set_dynamic(&mut self, colliders: Vec<Collider>) {
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        {
            let identical = colliders.len() == self.dynamic.len()
                && colliders.iter().zip(self.dynamic.iter()).all(|(new, old)| new.probe_contents_same(old));
            crate::sim_maps::count("mover_publish_calls", 1);
            crate::sim_maps::count("mover_publish_colliders", colliders.len() as u64);
            if identical {
                crate::sim_maps::count("mover_publish_identical", 1);
                crate::sim_maps::count("mover_publish_identical_colliders", colliders.len() as u64);
            }
        }
        self.invalidate_npc_sight();
        self.dynamic_buckets = if crate::sim_maps::dynamic_buckets() {
            crate::sim_maps::count("dynamic_bucket_builds", 1);
            std::sync::Arc::new(DynamicBucket::build(&colliders))
        } else { std::sync::Arc::default() };
        self.dynamic_bounds = colliders.iter().filter_map(|c| c.bounds).reduce(Bounds::union);
        #[cfg(test)]
        if let Some(publications) = &mut self.dynamic_publications {
            publications.push(colliders.clone());
        }
        self.dynamic = colliders;
    }
    /// Geometry a controller has permanently settled may support hanging and pull-ups.
    /// Active movers are deliberately excluded.
    pub fn set_settled_supports(&mut self, colliders: Vec<Collider>) {
        self.invalidate_npc_sight();
        self.settled_supports = colliders;
    }
    /// Replace the brush-entity and moving liquid volumes. They add to the map's own liquids.
    pub fn set_dynamic_liquids(&mut self, liquids: Vec<Liquid>) {
        self.dynamic_liquids = liquids;
    }
    /// True when every point of the box `[min, max]` is outside every liquid.
    /// `liquid_at` tests a liquid's AABB before its planes, so an AABB that misses the
    /// box proves every point of the box is outside that liquid. Dynamic liquids are not
    /// excluded here; the caller falls back to exact per-point probes when any exist.
    pub(crate) fn liquid_box_clear(&self, min: Vec3, max: Vec3) -> bool {
        self.dynamic_liquids.is_empty() && self.liquids.iter().all(|(_, hull)| {
            let b = hull.bounds;
            min.x > b.max.x || max.x < b.min.x
                || min.y > b.max.y || max.y < b.min.y
                || min.z > b.max.z || max.z < b.min.z
        })
    }
    /// Exact convex-volume membership, including sloped liquid faces. Liquids are not solids.
    pub fn liquid_at(&self, point: Vec3) -> i32 {        let map_liquid = self.liquids.iter().fold(0, |mask, (contents, hull)| {
            if point.cmpge(hull.bounds.min).all()
                && point.cmple(hull.bounds.max).all()
                && hull
                    .planes
                    .iter()
                    .all(|p| p.normal.dot(point) <= p.distance)
            {
                mask | contents
            } else {
                mask
            }
        });
        self.dynamic_liquids
            .iter()
            .fold(map_liquid, |mask, liquid| {
                if liquid.volume.contains(point) {
                    mask | (liquid.contents & LIQUID_MASK)
                } else {
                    mask
                }
            })
    }
    /// The ground rule NPC walkers use here.
    pub(crate) fn npc_ground(&self) -> NpcGround {
        self.npc_ground
    }
    #[cfg(test)]
    pub(crate) fn set_npc_ground(&mut self, ground: NpcGround) {
        self.npc_ground = ground;
    }
    /// Cut fixture hull `index` with the plane through `through` facing `normal`: a box
    /// whose top is that plane where it lies below the box top.
    #[cfg(test)]
    pub(crate) fn tilt_fixture_hull(&mut self, index: usize, normal: Vec3, through: Vec3) {
        let normal = normal.normalize();
        let geometry = std::sync::Arc::get_mut(&mut self.static_geometry).expect("an unshared fixture");
        geometry.hulls[index].planes.push(Plane { normal, distance: normal.dot(through) });
    }
    #[cfg(test)]
    pub(crate) fn static_geometry_has_sah(&self) -> bool {
        self.static_geometry.sah.is_some()
    }
    pub fn liquid_count(&self) -> usize {
        self.liquids.len()
    }
    pub(crate) fn ledge_pull_probe(&self, feet: Vec3, end: Vec3) -> Trace {
        let start = feet + PLAYER_CENTER;
        let end = end + PLAYER_CENTER;
        let query = SweepBounds::new(start, end, PLAYER_HALF);
        let mut trace = self.static_geometry.trace_masked(start, end, PLAYER_HALF, &query, LEDGE_PULL_MASK);
        for collider in &self.settled_supports {
            merge_separate_trace(&mut trace, collider.trace_query(start, end, PLAYER_HALF, &query));
        }
        trace
    }

    pub(crate) fn solid_actor_bodies(&self) -> bool { self.body_rule.solid }

    #[cfg(test)]
    pub(crate) fn set_body_rule(&mut self, rule: BodyRule) { self.body_rule = rule; }

    pub(crate) fn set_actor_bodies(&self, bodies: impl IntoIterator<Item = BodyObstacle>) {
        if !self.body_rule.solid { return; }
        let mut set = self.actor_bodies.borrow_mut();
        set.list.clear();
        for body in bodies { set.push(body); }
        set.refresh_bounds();
        crate::sim_maps::count("body_publications", 1);
        crate::sim_maps::count("body_published_slots", set.list.len() as u64);
    }

    pub(crate) fn sync_actor_body(&self, id: usize, body: Option<BodyObstacle>) {
        if !self.body_rule.solid { return; }
        let mut set = self.actor_bodies.borrow_mut();
        let slot = set.list.iter().position(|b| b.id == id);
        match (slot, body) {
            (Some(i), Some(body)) if set.list[i] == body => return,
            (Some(i), Some(body)) => set.list[i] = body,
            (Some(i), None) => { set.list.remove(i); }
            (None, Some(body)) => set.push(body),
            (None, None) => return,
        }
        set.refresh_bounds();
    }

    pub(crate) fn sync_target_body(
        &self, id: usize, target: impl FnOnce() -> Option<crate::combat::Target>,
    ) {
        if self.body_rule.solid {
            self.sync_actor_body(id, target().map(BodyObstacle::from_target));
        }
    }

    pub(crate) fn body_mover_scope(&self, id: usize) -> BodyScope<'_, Option<usize>> {
        BodyScope(self.body_rule.solid.then(|| (&self.body_mover, self.body_mover.replace(Some(id)))))
    }

    pub(crate) fn without_body_mover(&self) -> BodyScope<'_, Option<usize>> {
        BodyScope(self.body_mover.get().map(|_| (&self.body_mover, self.body_mover.replace(None))))
    }

    pub(crate) fn player_body_scope(&self) -> BodyScope<'_, bool> {
        BodyScope(self.body_rule.solid.then(|| (&self.player_bodies, self.player_bodies.replace(true))))
    }

    /// Bodies move between queries even inside one memo scope. Only clip them
    /// after the world lookup so geometry and navigation caches stay body-free.
    fn clip_bodies(
        &self, start: Vec3, end: Vec3, half: Vec3, ignore: usize, result: &mut Trace,
    ) -> Option<usize> {
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        let _cost = crate::sim_maps::timer("body_clip");
        if start == end || half == Vec3::ZERO { return None; }
        let set = self.actor_bodies.borrow();
        let bounds = set.bounds?;
        let pad = half + Vec3::splat(SKIN);
        let query = Bounds { min: start.min(end) - pad, max: start.max(end) + pad };
        if !query.overlaps(bounds) { return None; }
        let mut tests = 0;
        let mut clips = 0;
        let mut hit = None;
        for &body in &set.list {
            if body.id == ignore { continue; }
            tests += 1;
            if !query.overlaps(body.bounds()) { continue; }
            if ignore == crate::dice::ALICE && !self.body_rule.tops
                && start.z - half.z >= body.max.z - 1.
            {
                continue;
            }
            clips += 1;
            if body.clip(start, end, half, result) { hit = Some(body.id); }
        }
        crate::sim_maps::count("body_sweeps", 1);
        crate::sim_maps::count("body_box_tests", tests);
        crate::sim_maps::count("body_clips", clips);
        #[cfg(target_os = "vita")]
        {
            add_counter(Counter::BodyBoxTests, tests as u32);
            add_counter(Counter::BodyClips, clips as u32);
        }
        hit
    }

    pub(crate) fn clip_mover_bodies(
        &self, start: Vec3, end: Vec3, half: Vec3, result: &mut Trace,
    ) -> bool {
        self.body_mover.get().is_some_and(|id| self.clip_bodies(start, end, half, id, result).is_some())
    }

    pub(crate) fn mover_sweep(&self, start: Vec3, end: Vec3, half: Vec3) -> Trace {
        let mut hit = self.sweep(start, end, half);
        self.clip_mover_bodies(start, end, half, &mut hit);
        hit
    }

    pub fn body_trace(&self, feet: Vec3, end: Vec3) -> Trace {
        self.player_trace(feet, end, false)
    }

    pub(crate) fn locomotion_body_trace(&self, feet: Vec3, end: Vec3) -> Trace {
        self.player_trace(feet, end, true)
    }

    fn player_trace(&self, feet: Vec3, end: Vec3, locomotion: bool) -> Trace {
        let (start, end) = (feet + PLAYER_CENTER, end + PLAYER_CENTER);
        let mut overlapping_ice = Vec::new();
        if locomotion && start != end && self.body_rule.solid && !self.weapon_obstacles.is_empty() {
            let query = SweepBounds::new(start, start, PLAYER_HALF);
            for (_, collider) in &self.weapon_obstacles {
                if collider.bounds.is_none_or(|b| !query.overlaps(b)) { continue; }
                overlapping_ice.extend(collider.hulls().iter().filter(|h| h.overlaps_box(start, PLAYER_HALF)));
            }
        }
        let mut hit = if overlapping_ice.is_empty() {
            self.sweep(start, end, PLAYER_HALF)
        } else {
            self.sweep_filtered(start, end, PLAYER_HALF, None, None, self.query_mask.get(),
                TraceIgnore::PlayerIce(&overlapping_ice))
        };
        if self.player_bodies.get() {
            self.clip_bodies(start, end, PLAYER_HALF, crate::dice::ALICE, &mut hit);
        }
        hit
    }
    pub(crate) fn body_support(&self, feet: Vec3, end: Vec3, contact: Trace) -> Option<SupportKey> {
        if contact.start_solid || contact.fraction >= 1. {
            return None;
        }
        let start = feet + PLAYER_CENTER;
        let end = end + PLAYER_CENTER;
        let half = PLAYER_HALF;
        let query = SweepBounds::new(start, end, half);
        let mut winner = self.static_geometry.trace(start, end, half, &query).0;
        let mut key = SupportKey::World;
        let mut test = |collider: &Collider, candidate: SupportKey| {
            let hit = collider.trace_query(start, end, half, &query);
            if hit.fraction < winner.fraction {
                winner = hit;
                key = candidate;
            }
        };
        for (i, c) in self.settled_supports.iter().enumerate() {
            test(c, SupportKey::Settled(i));
        }
        for (i, c) in self.dynamic.iter().enumerate() {
            test(c, SupportKey::Dynamic(i));
        }
        for (owner, c) in &self.weapon_obstacles {
            // An overlapping wall ignored by locomotion isn't a support.
            if !self.body_rule.solid || !c.trace(start, start, half).start_solid {
                test(c, SupportKey::Weapon(*owner));
            }
        }
        if self.player_bodies.get() {
            if let Some(id) = self.clip_bodies(start, end, half, crate::dice::ALICE, &mut winner) {
                key = SupportKey::Body(id);
            }
        }
        // `sweep` and this direct re-trace can break a seam tie differently by a few ulps.
        ((winner.fraction - contact.fraction).abs() <= 1e-4 && winner.normal.dot(contact.normal) >= 0.999)
            .then_some(key)
    }

    pub(crate) fn landing_surface_flags(&self, from: Vec3, to: Vec3, contact: Trace) -> i32 {
        let (start, end) = (from + PLAYER_CENTER, to + PLAYER_CENTER);
        if self.static_geometry.materials.footing_flags {
            if let Some(material) = self.static_surface(start, end, PLAYER_HALF, contact) {
                return material.flags;
            }
        }
        if self.model_surfaces.footing {
            return self.mover_surface_flags(start, end, PLAYER_HALF, contact).unwrap_or(0);
        }
        0
    }

    /// The winning side's flags when a settled or dynamic inline model supplies `contact`.
    /// The winner is found in the order `sweep` merges them: settled supports, then dynamic
    /// colliders, each in list order, the first to reach the contact fraction keeping it.
    /// A winner that is not a model with a footing side has no flags.
    fn mover_surface_flags(&self, start: Vec3, end: Vec3, half: Vec3, contact: Trace) -> Option<i32> {
        if contact.start_solid || contact.fraction >= 1. {
            return None;
        }
        let query = SweepBounds::new(start, end, half);
        let near = |c: &&Collider| c.bounds.is_some_and(|b| query.overlaps(b));
        let mut candidates = self.settled_supports.iter().chain(&self.dynamic).filter(near);
        if !candidates.clone().any(|c| c.model.is_some_and(|tag| self.model_surfaces.has(tag))) {
            return None;
        }
        candidates.find_map(|collider| {
            let mut trace = Trace::default();
            let mut winner = None;
            let mut counts = sah::Counts::default();
            for (i, hull) in collider.hulls().iter().enumerate() {
                if !query.overlaps(hull.bounds) {
                    continue;
                }
                if let Some(plane) = clip_hull_impl::<false>(hull, start, end, half, &mut trace, &mut counts) {
                    winner = Some((i, plane));
                }
            }
            if trace.fraction.to_bits() != contact.fraction.to_bits() || trace.normal != contact.normal {
                return None;
            }
            let found = collider.model.zip(winner)
                .and_then(|(tag, (hull, plane))| self.model_surfaces.lookup(tag, hull, plane));
            Some(found.unwrap_or(0))
        })
    }
    /// The winning world brush side or patch. A mutable collider, including a
    /// model on top of a world floor, must not inherit that floor's material.
    /// Opt in after a hit so sight and sweep caches stay unchanged.
    pub(crate) fn static_surface(
        &self, start: Vec3, end: Vec3, half: Vec3, contact: Trace,
    ) -> Option<SurfaceMaterial> {
        if contact.start_solid || contact.fraction >= 1. {
            return None;
        }
        let geometry = &self.static_geometry;
        let query = SweepBounds::new(start, end, half);
        let mut trace = Trace::default();
        let mut winner = None;
        let mut counts = sah::Counts::default();
        geometry.tree.as_ref()?.visit(&query, &mut |i| {
            let hull = &geometry.hulls[i];
            if query.overlaps(hull.bounds) {
                if let Some(plane) = clip_hull_impl::<false>(hull, start, end, half, &mut trace, &mut counts) {
                    winner = Some((i, plane));
                }
            }
        });
        let (hull, plane) = winner?;
        if trace.fraction != contact.fraction || trace.normal != contact.normal {
            return None;
        }
        // Settled and weapon hulls clip against the running result. A negative
        // skin-backed fraction can replace an earlier clamped zero here even
        // when both traces have identical fractions and normals.
        let replaces = |collider: &Collider, trace: &mut Trace| {
            collider.hulls().iter().any(|h| clip_hull(h, start, end, half, trace))
        };
        for collider in &self.settled_supports {
            if crate::sim_maps::npc_queries() && collider.bounds.is_none_or(|b| !query.overlaps(b)) {
                continue;
            }
            if replaces(collider, &mut trace) {
                return None;
            }
        }
        // Dynamic colliders use a strict comparison on their already-clamped
        // result, so equality cannot displace the static winner.
        for (_, collider) in &self.weapon_obstacles {
            if replaces(collider, &mut trace) {
                return None;
            }
        }
        geometry.materials.lookup(hull, plane)
    }
    pub fn body_clear(&self, feet: Vec3) -> bool {
        !self.body_trace(feet, feet).start_solid
    }
    /// Resolve an editor actor origin onto the first walkable support below it.
    /// Check the whole declared body, including dynamic platforms. A small lift
    /// permits editor placements that overlap the floor; walls and ceilings are
    /// never crossed to search for another room's floor.
    pub fn actor_footing(&self, origin: Vec3, center: Vec3, half: Vec3, drop: f32) -> Option<Vec3> {
        if !origin.is_finite()
            || !center.is_finite()
            || !half.is_finite()
            || half.min_element() <= 0.
            || !drop.is_finite()
            || drop < 0.
        {
            return None;
        }
        for lift in [0., 1., 2., 4., 8.] {
            let start = origin + Vec3::Z * lift;
            if self.sweep(start + center, start + center, half).start_solid {
                continue;
            }
            let end = origin - Vec3::Z * drop;
            let trace = self.sweep(start + center, end + center, half);
            if !trace.start_solid && trace.fraction < 1. && trace.normal.z >= 0.65 {
                let landed = start.lerp(end, trace.fraction);
                if !self
                    .sweep(landed + center, landed + center, half)
                    .start_solid
                {
                    return Some(landed);
                }
            }
            // The first clear body determines the accessible space. Raising it
            // farther could jump over a thin obstruction or change floors.
            return None;
        }
        None
    }
    /// Correct only tiny existing overlaps. The entire escape must avoid any
    /// newly encountered solid, and its endpoint must fit the full player box.
    /// Deep obstructions are left for explicit recovery, never a large teleport.
    pub fn correct_footing(&self, feet: Vec3) -> Option<Vec3> {
        if self.body_clear(feet) {
            return None;
        }
        for distance in [0.125, 0.25, 0.5, 1.] {
            // Prefer lifting off a floor, then check equally small side/diagonal escapes.
            for z in [1., 0., -1.] {
                for x in [0., -1., 1.] {
                    for y in [0., -1., 1.] {
                        let direction = Vec3::new(x, y, z).normalize_or_zero();
                        if direction == Vec3::ZERO {
                            continue;
                        }
                        let next = feet + direction * distance;
                        let trace = self.body_trace(feet, next);
                        if !trace.all_solid && trace.fraction >= 1. && self.body_clear(next) {
                            return Some(next);
                        }
                    }
                }
            }
        }
        None
    }

    fn box_hulls(boxes: &[(Vec3, Vec3)]) -> Vec<Hull> {
        boxes
            .iter()
            .map(|&(min, max)| {
                let mut planes = Vec::new();
                for axis in 0..3 {
                    let mut normal = Vec3::ZERO;
                    normal[axis] = 1.;
                    planes.push(Plane {
                        normal,
                        distance: max[axis],
                    });
                    planes.push(Plane {
                        normal: -normal,
                        distance: -min[axis],
                    });
                }
                Hull {
                    planes,
                    bounds: Bounds { min, max },
                }
            })
            .collect()
    }

    pub fn fixture(boxes: &[(Vec3, Vec3)]) -> Self {
        crate::phase_census::solid_publication();
        let hulls = Self::box_hulls(boxes);
        let tree = if hulls.is_empty() {
            None
        } else {
            Some(Node::build(
                &hulls,
                &mut (0..hulls.len()).collect::<Vec<_>>(),
            ))
        };
        Self {
            noise_areas: NoiseAreas::default(),
            npc_sight_cache: std::cell::RefCell::default(),
            query_cache: std::cell::RefCell::default(),
            query_cache_active: std::cell::Cell::new(false),
            query_mask: std::cell::Cell::new(QueryMask::Player),
            sight_memo: std::cell::RefCell::default(),
            sweep_memo: std::cell::RefCell::default(),
            dynamic: Vec::new(),
            dynamic_bounds: None,
            dynamic_buckets: std::sync::Arc::default(),
            flight_hint: std::cell::RefCell::new(None),
            actor_flight_hint: std::cell::RefCell::new(None),
            flight_counts: std::cell::Cell::new([0;4]),
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            flight_probe: std::cell::Cell::default(),
            light_certificates: std::cell::RefCell::default(),
            npc_profile: Default::default(),
            model_surfaces: Default::default(),
            #[cfg(test)]
            legacy_dynamic_sweeps: false,
            #[cfg(test)]
            dynamic_publications: None,
            settled_supports: Vec::new(),
            weapon_obstacles: Vec::new(),
            actor_fences: Vec::new(),
            actor_bodies: Default::default(),
            body_mover: std::cell::Cell::new(None),
            player_bodies: std::cell::Cell::new(false),
            body_rule: BodyRule::default(),
            camera_obstacles: Vec::new(),
            liquids: Vec::new(),
            dynamic_liquids: Vec::new(),
            traversal: Default::default(),
            brush_count: hulls.len(),
            patch_count: 0,
            static_geometry: std::sync::Arc::new(StaticGeometry::new(hulls, tree)),
            npc_ground: NpcGround::Legacy,
            actor_masks: true,
            static_source: None,
            min: Vec3::splat(-10000.),
            max: Vec3::splat(10000.),
        }
    }
    #[cfg(test)]
    pub fn fixture_unaccelerated(boxes: &[(Vec3, Vec3)]) -> Self {
        let hulls = Self::box_hulls(boxes);
        let tree = if hulls.is_empty() { None } else {
            Some(Node::build(&hulls, &mut (0..hulls.len()).collect::<Vec<_>>()))
        };
        let brush_count = hulls.len();
        let mut world = Self::fixture(&[]);
        world.static_geometry = std::sync::Arc::new(StaticGeometry::with_acceleration(hulls, tree, false));
        world.brush_count = brush_count;
        world
    }
    #[cfg(test)]
    pub fn add_liquid(&mut self, min: Vec3, max: Vec3, contents: i32, slope: Option<Plane>) {
        let mut hull = Self::box_hulls(&[(min, max)]).remove(0);
        if let Some(p) = slope {
            hull.planes.push(p);
        }
        self.liquids.push((contents, hull));
    }
    #[cfg(test)]
    pub fn ramp_fixture() -> Self {
        Self::slope_fixture(0.5)
    }
    /// A solid block whose top is the plane `normal · p = 0` through the origin.
    #[cfg(test)]
    pub fn plane_fixture(normal: Vec3) -> Self {
        let mut world = Self::fixture(&[(vec3(-3000., -3000., -3000.), vec3(3000., 3000., 3000.))]);
        std::sync::Arc::get_mut(&mut world.static_geometry).unwrap().hulls[0].planes.push(Plane {
            normal: normal.normalize(),
            distance: 0.,
        });
        world
    }
    #[cfg(test)]
    pub fn slope_fixture(rise_per_unit: f32) -> Self {
        let mut world = Self::fixture(&[(vec3(-200., -300., -1000.), vec3(500., 300., 1000.))]);
        std::sync::Arc::get_mut(&mut world.static_geometry).unwrap().hulls[0].planes.push(Plane {
            normal: vec3(-rise_per_unit, 0., 1.).normalize(),
            distance: 0.,
        });
        world
    }
}

// True only when this hull supplies the current impact plane.
fn clip_hull(hull: &Hull, start: Vec3, end: Vec3, half: Vec3, result: &mut Trace) -> bool {
    clip_hull_impl::<false>(hull,start,end,half,result,&mut sah::Counts::default()).is_some()
}
fn clip_hull_counted(hull:&Hull,start:Vec3,end:Vec3,half:Vec3,result:&mut Trace,counts:&mut sah::Counts) {
    if crate::phase_census::is_active() || cfg!(all(feature="sim_maps_probe",not(target_os="vita"))) {
        clip_hull_impl::<true>(hull,start,end,half,result,counts);
    } else {clip_hull_impl::<false>(hull,start,end,half,result,counts);}
}
fn clip_hull_impl<const COUNT:bool>(hull: &Hull, start: Vec3, end: Vec3, half: Vec3, result: &mut Trace, counts:&mut sah::Counts) -> Option<usize> {
    let mut enter = f32::NEG_INFINITY;
    let mut leave = 1.0f32;
    let mut plane = 0;
    let mut starts_out = false;
    let mut ends_out = false;
    for (i, p) in hull.planes.iter().enumerate() {
        if COUNT {counts.planes+=1;}
        let expanded = p.distance + p.normal.abs().dot(half);
        let a = p.normal.dot(start) - expanded;
        let b = p.normal.dot(end) - expanded;
        starts_out |= a >= 0.;
        ends_out |= b >= 0.;
        // A start exactly on a face is allowed to move along it or out of it.
        if a >= 0. && b >= a {
            return None;
        }
        if a < 0. && b < 0. {
            continue;
        }
        if a > b {
            let fraction = (a - SKIN) / (a - b);
            if fraction > enter {
                enter = fraction;
                plane = i;
            }
        } else if b > a {
            leave = leave.min((a + SKIN) / (a - b));
        }
        if enter > leave {
            return None;
        }
    }
    if !starts_out {
        result.start_solid = true;
        if !ends_out {
            result.all_solid = true;
            result.fraction = 0.;
        }
        return None;
    }
    if enter.is_finite() && enter < leave && enter < result.fraction {
        result.fraction = enter.max(0.);
        result.normal = hull.planes[plane].normal;
        return Some(plane);
    }
    None
}

// A thin, two-sided triangular prism. Face and edge/axis bevels describe the
// Minkowski expansion for a box. Tessellation is an approximation of curved patches.
fn triangle_hull(a: Vec3, b: Vec3, c: Vec3) -> Option<Hull> {
    crate::sim_maps::count("triangle_hulls_built", 1);
    let cross = (b - a).cross(c - a);
    if cross.length_squared() < 1e-6 {
        return None;
    }
    let n = cross.normalize();
    let thickness = 0.125;
    let points = [
        a + n * thickness,
        b + n * thickness,
        c + n * thickness,
        a - n * thickness,
        b - n * thickness,
        c - n * thickness,
    ];
    let mut normals = vec![n, -n];
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    for axis in axes {
        normals.push(axis);
        normals.push(-axis);
    }
    for edge in [b - a, c - b, a - c, n] {
        let edge = edge.normalize();
        let side = edge.cross(n);
        if side.length_squared() > 1e-6 {
            normals.push(side.normalize());
        }
        for axis in axes {
            let bevel = edge.cross(axis);
            if bevel.length_squared() > 1e-6 {
                normals.push(bevel.normalize());
                normals.push(-bevel.normalize());
            }
        }
    }
    let mut planes: Vec<Plane> = Vec::new();
    for normal in normals {
        if planes.iter().any(|p| p.normal.dot(normal) > 0.99999) {
            continue;
        }
        let distance = points
            .iter()
            .map(|p| normal.dot(*p))
            .fold(f32::NEG_INFINITY, f32::max);
        planes.push(Plane { normal, distance });
    }
    let min = points.iter().copied().reduce(Vec3::min)?;
    let max = points.iter().copied().reduce(Vec3::max)?;
    Some(Hull {
        planes,
        bounds: Bounds { min, max },
    })
}

fn triangle_hull_fast(a: Vec3, b: Vec3, c: Vec3) -> Option<Hull> {
    crate::sim_maps::count("triangle_hulls_built", 1);
    let cross = (b - a).cross(c - a);
    if cross.length_squared() < 1e-6 {
        return None;
    }
    let n = cross.normalize();
    let thickness = 0.125;
    let points = [
        a + n * thickness,
        b + n * thickness,
        c + n * thickness,
        a - n * thickness,
        b - n * thickness,
        c - n * thickness,
    ];
    // Two faces, six axial normals, and at most seven bevels for each of four edges.
    const MAX_PLANES: usize = 2 + 6 + 4 * 7;
    let mut planes = [Plane { normal: Vec3::ZERO, distance: 0. }; MAX_PLANES];
    let mut kept = 0;
    let mut push = |normal| {
        if planes[..kept].iter().any(|p| p.normal.dot(normal) > 0.99999) {
            return;
        }
        let distance = points
            .iter()
            .map(|p| normal.dot(*p))
            .fold(f32::NEG_INFINITY, f32::max);
        planes[kept] = Plane { normal, distance };
        kept += 1;
    };
    push(n);
    push(-n);
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    for axis in axes {
        push(axis);
        push(-axis);
    }
    for edge in [b - a, c - b, a - c, n] {
        let edge = edge.normalize();
        let side = edge.cross(n);
        if side.length_squared() > 1e-6 {
            push(side.normalize());
        }
        for axis in axes {
            let bevel = edge.cross(axis);
            if bevel.length_squared() > 1e-6 {
                let unit = bevel.normalize();
                push(unit);
                push(-unit);
            }
        }
    }
    let min = points.iter().copied().reduce(Vec3::min)?;
    let max = points.iter().copied().reduce(Vec3::max)?;
    Some(Hull {
        planes: planes[..kept].to_vec(),
        bounds: Bounds { min, max },
    })
}

#[cfg(test)]
impl World {
    /// Feet at rest on the upward faces of `collider`, published in this world, with the
    /// landing flags the retail walker reads there (a `probe`-deep body trace down, as in
    /// `Player::tick`). Only spots where the collider itself supplies the contact, and the
    /// static world is not as close, are returned.
    pub(crate) fn test_mover_footings(&self, collider: &Collider, probe: f32) -> Vec<(Vec3, i32)> {
        let mut out = Vec::new();
        for hull in collider.hulls() {
            let (min, max) = (hull.bounds.min, hull.bounds.max);
            for (u, v) in [(0.5, 0.5), (0.3, 0.3), (0.7, 0.3), (0.3, 0.7), (0.7, 0.7)] {
                let x = min.x + (max.x - min.x) * u;
                let y = min.y + (max.y - min.y) * v;
                let (from, to) = (vec3(x, y, max.z + 4.), vec3(x, y, max.z - 24.));
                let fall = self.body_trace(from, to);
                if fall.start_solid || fall.fraction >= 1. || fall.normal.z < 0.7 { continue; }
                let feet = from.lerp(to, fall.fraction);
                let end = feet - Vec3::Z * probe;
                let ground = self.body_trace(feet, end);
                let (a, b) = (feet + PLAYER_CENTER, end + PLAYER_CENTER);
                let own = collider.trace(a, b, PLAYER_HALF);
                let world = self.static_geometry.trace(a, b, PLAYER_HALF, &SweepBounds::new(a, b, PLAYER_HALF)).0;
                if ground.start_solid || ground.fraction >= 1. || own.fraction != ground.fraction
                    || world.start_solid || world.fraction <= own.fraction
                {
                    continue;
                }
                out.push((feet, self.landing_surface_flags(feet, end, ground)));
            }
        }
        out
    }
    /// SF-01 test oracle: Alice lands at `feet` (a footing from `test_mover_footings`). Among
    /// `colliders` in list order, the first whose own trace ties the contact wins, as in the
    /// sweep. Returns that collider's index and the flags of the side it lands on, read straight
    /// from the BSP: kept brushes in model order, sides in brush order, 0 for a support plane
    /// added by the transform or a collider without a model.
    pub(crate) fn test_landing_side(
        map: &Bsp, colliders: &[(&Collider, Option<usize>)], feet: Vec3, probe: f32,
    ) -> Option<(usize, i32)> {
        let (start, end) = (feet + PLAYER_CENTER, feet - Vec3::Z * probe + PLAYER_CENTER);
        let query = SweepBounds::new(start, end, PLAYER_HALF);
        let mut contact: Option<Trace> = None;
        for (collider, _) in colliders {
            let t = collider.trace(start, end, PLAYER_HALF);
            if !t.start_solid && t.fraction < 1. && contact.is_none_or(|c| t.fraction < c.fraction) {
                contact = Some(t);
            }
        }
        let contact = contact?;
        colliders.iter().enumerate().find_map(|(index, (collider, model))| {
            let mut trace = Trace::default();
            let mut winner = None;
            let mut counts = sah::Counts::default();
            for (i, hull) in collider.hulls().iter().enumerate() {
                if !query.overlaps(hull.bounds) { continue; }
                if let Some(plane) = clip_hull_impl::<false>(hull, start, end, PLAYER_HALF, &mut trace, &mut counts) {
                    winner = Some((i, plane));
                }
            }
            if trace.fraction.to_bits() != contact.fraction.to_bits() || trace.normal != contact.normal {
                return None;
            }
            let flags = model.zip(winner).map_or(0, |(model, (hull, plane))| {
                let brushes = map.models[model].brushes.clone()
                    .filter(|&b| map.shaders[map.brushes[b].shader].contents & PLAYER_MASK != 0);
                let brush = &map.brushes[brushes.clone().nth(hull).expect("one hull per kept brush")];
                let sides = brush.sides.clone();
                let side_flags = |side: usize| map.shaders[map.side_shaders.get(side).copied().unwrap_or(brush.shader)].flags;
                // A model without any footing side keeps no table and lands with no flags.
                let footing = brushes.flat_map(|b| {
                    let brush = &map.brushes[b];
                    brush.sides.clone().map(|side| map.shaders[map.side_shaders.get(side).copied().unwrap_or(brush.shader)].flags)
                }).any(|f| f & FOOTING_FLAGS != 0);
                if footing && plane < sides.len() { side_flags(sides.start + plane) } else { 0 }
            });
            Some((index, flags))
        })
    }
    /// Feet at rest on static floor within `radius` of `around`, with their landing flags.
    pub(crate) fn test_static_footings(&self, around: Vec3, radius: f32) -> Vec<(Vec3, i32)> {
        let mut out = Vec::new();
        for i in -8..=8 {
            for j in -8..=8 {
                let x = around.x + radius * i as f32 / 8.;
                let y = around.y + radius * j as f32 / 8.;
                let (from, to) = (vec3(x, y, around.z + 256.), vec3(x, y, around.z - 512.));
                let fall = self.body_trace(from, to);
                if fall.start_solid || fall.fraction >= 1. || fall.normal.z < 0.7 { continue; }
                let feet = from.lerp(to, fall.fraction);
                let end = feet - Vec3::Z * 0.25;
                let ground = self.body_trace(feet, end);
                if ground.start_solid || ground.fraction >= 1. { continue; }
                out.push((feet, self.landing_surface_flags(feet, end, ground)));
            }
        }
        out
    }
}
#[cfg(test)]
mod dynamic_tests;
#[cfg(test)]
mod mask_tests;
#[cfg(test)]
mod tests {
    #[test]
    fn s8_fix_compound_mover_cannot_be_reentered_after_a_gap_in_the_stride() {
        let floor = [(vec3(-160., -160., -40.), vec3(160., 160., 0.))];
        let first = (vec3(-8., -80., 0.), vec3(8., 80., 160.));
        for rule in [NpcGround::Legacy, NpcGround::Retail] {
            let mut world = World::fixture(&floor);
            world.set_body_rule(BodyRule { solid: true, tops: true });
            let into_second = |world: &World| crate::combat::walk_body_result(
                world, vec3(6., 0., 0.1), Vec3::X * 26., vec3(10., 10., 20.), 0, None, rule,
            );
            world.set_dynamic(vec![Collider::from_hulls(World::box_hulls(&[
                first, (vec3(36., -80., 0.), vec3(40., 80., 160.)),
            ]))]);
            assert_eq!(into_second(&world).outcome, crate::combat::MoveOutcome::Blocked);
            world.set_dynamic(vec![Collider::from_hulls(World::box_hulls(&[
                first, (vec3(20., -80., 0.), vec3(24., 80., 160.)),
            ]))]);
            assert!(into_second(&world).moved(), "continuous compound overlap ({rule:?})");
        }
    }

    /// `mover_hull_cache` on the real movers: wchess1 lesson spikes (translation only) and the
    /// potears1 lily pads and branch (rotating every frame). `model_from` against
    /// `Collider::model` bit for bit over their motion, host ns per collider build split by phase,
    /// and allocator calls per build in steady state.
    #[test]
    fn solid_body_slabs_match_box_hulls_but_allow_initial_overlap() {
        let min = vec3(-12., -8., -3.);
        let max = vec3(24., 13., 27.);
        let body = BodyObstacle { id: 4, min, max };
        let hull = &World::box_hulls(&[(min, max)])[0];
        let half = vec3(3., 7., 11.);
        for x in [-42., -15., -11., 0., 26., 27., 40.] {
            for y in [-22., -15., -2., 19., 20., 45.] {
                for z in [-22., -14., 10., 38., 52.] {
                    let start = vec3(x, y, z);
                    for end in [Vec3::ZERO, start + vec3(19., 8., -36.), -start] {
                        let mut want = Trace::default();
                        clip_hull(hull, start, end, half, &mut want);
                        let mut got = Trace::default();
                        body.clip(start, end, half, &mut got);
                        assert!(!got.start_solid && !got.all_solid);
                        if !want.start_solid {
                            assert_eq!(got.fraction.to_bits(), want.fraction.to_bits());
                            assert_eq!(got.normal.to_array().map(f32::to_bits),
                                want.normal.to_array().map(f32::to_bits));
                        } else {
                            assert_eq!(got.fraction, 1.);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn solid_body_scopes_see_serial_moves_and_same_frame_removal() {
        let mut world = World::fixture(&[]);
        world.set_body_rule(BodyRule { solid: true, tops: true });
        let body = BodyObstacle { id: 7, min: vec3(40., -20., 0.), max: vec3(70., 20., 80.) };
        world.set_actor_bodies([body]);
        let _memo = world.sweep_memo_scope();
        let outside = Vec3::X * 100.;
        assert_eq!(world.body_trace(Vec3::ZERO, outside).fraction, 1.);
        {
            let _player = world.player_body_scope();
            let tr = world.body_trace(Vec3::ZERO, outside);
            assert!(tr.fraction < 1. && tr.normal == Vec3::NEG_X);
            assert_eq!(world.body_trace(Vec3::X * 52., outside).fraction, 1.);
            let mut shifted = body;
            shifted.min += Vec3::Y * 90.;
            shifted.max += Vec3::Y * 90.;
            world.sync_actor_body(body.id, Some(shifted));
            assert_eq!(world.body_trace(Vec3::ZERO, outside).fraction, 1.);
            world.sync_actor_body(body.id, Some(body));
            assert!(world.body_trace(Vec3::ZERO, outside).fraction < 1.);
            world.sync_actor_body(body.id, None);
            assert_eq!(world.body_trace(Vec3::ZERO, outside).fraction, 1.);
        }
        world.set_actor_bodies([body]);
        let _actor = world.body_mover_scope(body.id);
        assert_eq!(world.mover_sweep(Vec3::Z * 32., outside + Vec3::Z * 32., PLAYER_HALF).fraction, 1.);
    }

    #[test]
    fn monster_fence_solid_state_changes_only_actor_movement() {
        let mut world = World::fixture(&[]);
        world.set_body_rule(BodyRule { solid: true, tops: true });
        let fence = Collider::box_bounds(vec3(40., -64., 0.), vec3(42., 64., 128.));
        let (start, end) = (Vec3::Z * 32., vec3(100., 0., 32.));
        for solid in [false, true, false, true] {
            world.set_actor_fences(if solid { vec![fence.clone()] } else { vec![] });
            let _memo = world.sweep_memo_scope();
            assert_eq!(world.sweep(start, end, PLAYER_HALF).fraction, 1.);
            let _actor = world.cast_queries();
            assert_eq!(world.sweep(start, end, PLAYER_HALF).fraction < 1., solid);
            assert_eq!(world.actor_sweep_blocked_with_navigation(start, end, PLAYER_HALF, None), solid);
            assert_eq!(world.shot_sweep(start, end, PLAYER_HALF).fraction, 1.);
        }
    }

    #[test]
    fn dense_solid_body_stress() {
        // Four 120 Hz ticks per frame, 20 hostile movers × three walk sweeps
        // plus eight player sweeps. The isolated timing excludes BSP and AI.
        const FRAMES: usize = 2000;
        let mut world = World::fixture(&[]);
        world.set_body_rule(BodyRule { solid: true, tops: true });
        let make = |i: usize, dx: f32| {
            let at = vec3((i % 5) as f32 * 67. + dx, (i / 5) as f32 * 67., 0.);
            BodyObstacle { id: i, min: at - vec3(32., 32., 0.), max: at + vec3(32., 32., 80.) }
        };
        let bodies = (0..20).map(|i| make(i, 0.));
        world.set_actor_bodies(bodies.chain([BodyObstacle::alice(vec3(134., 134., 80.))]));
        let timer = std::time::Instant::now();
        for f in 0..FRAMES {
            for _ in 0..4 {
                for i in 0..20 {
                    let _mover = world.body_mover_scope(i);
                    let body = make(i, (f & 1) as f32);
                    let start = (body.max + body.min) * 0.5;
                    let up = start + Vec3::Z * 31.;
                    let forward = up + Vec3::X * 5.;
                    let half = vec3(32., 32., 40.);
                    for (a, b) in [(start, up), (up, forward), (forward, forward - Vec3::Z * 62.)] {
                        let mut hit = Trace::default();
                        std::hint::black_box(world.clip_mover_bodies(a, b, half, &mut hit));
                    }
                    world.sync_actor_body(i, Some(body));
                }
                let feet = vec3(134., 134., 80.);
                for end in [Vec3::NEG_Z, Vec3::X, Vec3::Y, Vec3::Z, Vec3::NEG_X, Vec3::NEG_Y, Vec3::NEG_Z, Vec3::Z] {
                    let mut hit = Trace::default();
                    std::hint::black_box(world.clip_bodies(
                        feet + PLAYER_CENTER, feet + PLAYER_CENTER + end, PLAYER_HALF,
                        crate::dice::ALICE, &mut hit,
                    ));
                }
            }
        }
        println!("S8 dense-body fixture: {FRAMES} frames, 4x68 sweeps/frame, {:.3} us/frame",
            timer.elapsed().as_secs_f64() * 1_000_000. / FRAMES as f64);
    }

    #[test]
    #[ignore = "requires local assets (LOOKING_GLASS_TEST_DATA)"]
    fn mover_hull_cache_cost_on_wchess1_and_potears1() -> anyhow::Result<()> {
        use super::*;
        use std::time::Instant;
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&std::env::var("LOOKING_GLASS_TEST_DATA")?))?;
        let wobble = |a: Vec3| Quat::from_rotation_z(a.y.to_radians()) * Quat::from_rotation_y(a.x.to_radians())
            * Quat::from_rotation_x(a.z.to_radians());
        type PoseFn = fn(Vec3, u32, &dyn Fn(Vec3) -> Quat) -> (Vec3, Quat);
        let spike: PoseFn = |start, k, _| (start - Vec3::Z * ((k % 193) as f32 * 0.5), Quat::IDENTITY);
        let pool: PoseFn = |base, k, rot| {
            let r = rot(vec3(2., 10., 2.) * (k as f32 * 0.05 * std::f32::consts::TAU / 5.).sin());
            (base + r * vec3(16., -8., 4.), r)
        };
        let cases: [(&str, fn(&str) -> bool, PoseFn, bool); 2] = [
            ("wchess1", |n| n.starts_with("bsspike") || n.starts_with("knspike"), spike, false),
            ("potears1", |n| matches!(n, "woblily1obj" | "woblily2obj" | "swingingbranchobj"), pool, true),
        ];
        for (name, pick, pose, solids_only) in cases {
            let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
            let origin_of = |e: &std::collections::BTreeMap<String, String>| e.get("origin").map(|o| {
                let v: Vec<f32> = o.split_whitespace().map(|x| x.parse().unwrap()).collect();
                Vec3::new(v[0], v[1], v[2])
            });
            let mut movers = Vec::new();
            for e in &map.entities {
                let Some(target) = e.get("targetname") else { continue };
                if !pick(target) || !e.contains_key("model") { continue; }
                let start = map.entities.iter().find(|s| s.get("targetname") == Some(&format!("{target}_start")))
                    .and_then(origin_of).or_else(|| origin_of(e)).unwrap_or(Vec3::ZERO);
                movers.push((e["model"].trim_start_matches('*').parse::<usize>()?, start));
            }
            assert!(!movers.is_empty(), "{name}");
            const STEPS: u32 = 400;
            let masks: &[bool] = if solids_only { &[true] } else { &[true, false] };
            let (mut old_ns, mut new_ns, mut vert_ns, mut edge_ns, mut transformed_ns) = (0u128, 0u128, 0u128, 0u128, 0u128);
            let (mut colliders, mut brushes, mut planes, mut corners, mut compared) = (0u64, 0u64, 0u64, 0u64, 0u64);
            let (mut old_alloc, mut new_alloc) = (0u64, 0u64);
            for &(model, start) in &movers {
                for &solids in masks {
                    colliders += 1;
                    let mut slot = None;
                    // Exactness over the motion, with the previous collider held as the world holds it.
                    let mut held = None;
                    for k in 0..STEPS {
                        let (at, r) = pose(start, k, &wobble);
                        let a = Collider::model(&map, model, at, r, solids)?;
                        let b = Collider::model_from(&map, model, at, r, solids, &mut slot)?;
                        assert_eq!(a.geometry_bits(), b.geometry_bits(), "{name} model {model}");
                        held = Some(b);
                        compared += 1;
                    }
                    let (at, r) = pose(start, STEPS + 7, &wobble);
                    crate::kernel_alloc::heap_begin();
                    let _ = Collider::model(&map, model, at, r, solids)?;
                    old_alloc += crate::kernel_alloc::heap_finish()[4];
                    crate::kernel_alloc::heap_begin();
                    held = Some(Collider::model_from(&map, model, at, r, solids, &mut slot)?);
                    new_alloc += crate::kernel_alloc::heap_finish()[4];
                    let t = Instant::now();
                    for k in 0..STEPS {
                        let (at, r) = pose(start, k, &wobble);
                        held = Some(std::hint::black_box(Collider::model(&map, model, at, r, solids)?));
                    }
                    old_ns += t.elapsed().as_nanos();
                    let t = Instant::now();
                    for k in 0..STEPS {
                        let (at, r) = pose(start, k, &wobble);
                        held = Some(std::hint::black_box(Collider::model_from(&map, model, at, r, solids, &mut slot)?));
                    }
                    new_ns += t.elapsed().as_nanos();
                    drop(held);
                    for i in map.models[model].brushes.clone() {
                        let brush = &map.brushes[i];
                        if solids && map.shaders[brush.shader].contents & PLAYER_MASK == 0 { continue; }
                        let source = map.side_planes[brush.sides.clone()].iter().map(|&p| map.planes[p]).collect::<Vec<_>>();
                        let vertices = local_vertices(&source)?;
                        brushes += 1;
                        planes += source.len() as u64;
                        corners += vertices.len() as u64;
                        let t = Instant::now();
                        for _ in 0..STEPS { std::hint::black_box(local_vertices(std::hint::black_box(&source))?); }
                        vert_ns += t.elapsed().as_nanos();
                        let t = Instant::now();
                        for k in 0..STEPS { std::hint::black_box(hull_edges(&source, std::hint::black_box(&vertices), pose(start, k, &wobble).1)); }
                        edge_ns += t.elapsed().as_nanos();
                        let t = Instant::now();
                        for k in 0..STEPS {
                            let (at, r) = pose(start, k, &wobble);
                            std::hint::black_box(Hull::transformed(std::hint::black_box(&source), at, r)?);
                        }
                        transformed_ns += t.elapsed().as_nanos();
                    }
                }
            }
            let per = |ns: u128| (ns as f64 / (colliders * u64::from(STEPS)) as f64).round();
            println!("MOVER_HULL_BENCH {}", serde_json::json!({
                "map": name, "movers": movers.len(), "colliders": colliders, "steps": STEPS,
                "colliders_compared_bit_exact": compared,
                "brushes_per_collider": brushes as f64 / colliders as f64,
                "planes_per_brush": planes as f64 / brushes as f64, "corners_per_brush": corners as f64 / brushes as f64,
                "collider_model_ns": per(old_ns), "model_from_ns": per(new_ns),
                "phase_vertices_ns": per(vert_ns), "phase_edges_ns": per(edge_ns),
                "phase_transform_rest_ns": per(transformed_ns.saturating_sub(vert_ns + edge_ns)),
                "phase_outside_hulls_ns": per(old_ns.saturating_sub(transformed_ns)),
                "allocator_calls_per_collider_model": old_alloc as f64 / colliders as f64,
                "allocator_calls_per_model_from": new_alloc as f64 / colliders as f64,
            }));
        }
        Ok(())
    }
    #[test]
    fn acoustic_view_preserves_trace_bits_across_republication() {
        use super::*;

        let triangle = model_shape::Template::triangles(&[[
            vec3(-22., -12., 0.),
            vec3(22., -12., 0.),
            vec3(0., 20., 0.),
        ]]);
        let mut seed = 0x5920_AF41u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 10000) as f32 / 10000.
        };
        let mut rays = vec![
            (vec3(-60., 0., 100.), vec3(-60., 0., -10.)), // settled
            (vec3(0., 28., 100.), vec3(0., 28., -10.)),   // leaf
            (vec3(60., 0., 100.), vec3(60., 0., -10.)),   // weapon
            (vec3(60., 0., 45.), vec3(60., 0., 46.)),     // all solid
            (vec3(0., 500., 10.), vec3(0., 501., 10.)),   // miss
        ];
        for _ in 0..4096 {
            let a = vec3(next() * 240. - 120., next() * 200. - 100., next() * 140. - 40.);
            let b = a + vec3(next() * 240. - 120., next() * 200. - 100., next() * 140. - 70.);
            rays.push((a, b));
        }

        for sah in [false, true] {
            set_sah_enabled_for_test(Some(sah));
            for candidates in [false, true] {
                crate::sim_maps::with_r2_switches([candidates, false, false], || {
                    crate::sim_maps::with_test_switches([false, false, candidates, false], || {
                        let mut world = World::fixture(&[(vec3(-100., -80., -25.), vec3(100., 80., 0.))]);
                        let settled = triangle.at(vec3(-60., 0., 30.), Quat::IDENTITY);
                        let leaf = triangle.at(vec3(0., 28., 37.), Quat::from_rotation_z(0.4));
                        world.set_settled_supports(vec![settled.clone()]);
                        let weapon = crate::combat::Target { id: 7, center: vec3(60., 0., 45.), half: Vec3::splat(8.) };
                        world.set_weapon_obstacles(vec![weapon]);
                        // Rotated leaf patches, brush clips, and a moving boulder,
                        // in the same publication order used by Pool of Tears.
                        world.set_dynamic(vec![
                            triangle.at(vec3(0., -30., 24.), Quat::from_rotation_z(-0.6)),
                            leaf.clone(),
                            Collider::box_bounds(vec3(-12., -12., 0.), vec3(12., 12., 16.)),
                            Collider::box_bounds(vec3(30., 15., 0.), vec3(48., 48., 38.)),
                            Collider::box_bounds(vec3(50., 15., 0.), vec3(80., 36., 22.)),
                        ]);
                        if crate::sim_maps::dynamic_buckets() {
                            assert_eq!(world.dynamic_buckets.len(), 2);
                        }
                        let view = world.acoustic_view();
                        assert_eq!(view.acoustic_scene_key(), world.acoustic_scene_key());
                        assert!(settled.placement_pending() && leaf.placement_pending());
                        let mut captured = Vec::with_capacity(rays.len());
                        for &(a, b) in &rays {
                            let trace = sight_log::bits(view.sweep(a, b));
                            assert_eq!(trace, sight_log::bits(world.sweep(a, b, Vec3::ZERO)), "ray {a} -> {b}");
                            captured.push(trace);
                        }
                        assert!(!settled.placement_pending() && !leaf.placement_pending());
                        assert!(captured[0..3].iter().all(|trace| f32::from_bits(trace.0) < 0.75));
                        assert!(captured[3].2 && captured[3].3);
                        assert_eq!(captured[4], sight_log::bits(Trace::default()));

                        world.set_dynamic(vec![triangle.at(vec3(0., 28., 90.), Quat::IDENTITY)]);
                        world.set_settled_supports(Vec::new());
                        world.set_weapon_obstacles(Vec::new());
                        let later = world.acoustic_view();
                        drop(world);
                        for (&(a, b), expected) in rays.iter().zip(&captured) {
                            assert_eq!(sight_log::bits(view.sweep(a, b)), *expected);
                        }
                        for (i, &(a, b)) in rays[..3].iter().enumerate() {
                            assert_ne!(sight_log::bits(later.sweep(a, b)), captured[i]);
                        }
                    });
                });
            }
        }
        set_sah_enabled_for_test(None);
    }

    #[test]
    fn flight_witness_does_not_cache_mutable_geometry() {
        use super::*;
        let mut world=World::fixture(&[]);
        let a=Vec3::ZERO; let b=Vec3::X*100.; let h=Vec3::splat(2.);
        assert!(!world.flight_blocked(a,b,h));
        world.set_dynamic(vec![Collider::box_bounds(vec3(40.,-20.,-20.),vec3(60.,20.,20.))]);
        assert!(world.flight_blocked(a,b,h));
        world.set_dynamic(vec![]);
        assert!(!world.flight_blocked(a,b,h));
        world.set_settled_supports(vec![Collider::box_bounds(vec3(40.,-20.,-20.),vec3(60.,20.,20.))]);
        assert!(world.flight_blocked(a,b,h));
        world.set_settled_supports(vec![]);
        world.set_weapon_obstacles(vec![crate::combat::Target{id:1,center:Vec3::X*50.,half:Vec3::splat(10.)}]);
        assert!(world.flight_blocked(a,b,h));
        world.set_weapon_obstacles(vec![]);
        assert!(!world.flight_blocked(a,b,h));
    }
    #[test]
    fn liquid_box_clear_proves_all_five_probes_without_touching_liquid_at() {
        use super::*;
        let mut world=World::fixture(&[(vec3(-400.,-400.,-50.),vec3(400.,400.,0.))]);
        world.add_liquid(vec3(100.,-100.,-100.),vec3(200.,100.,150.),8,None);
        let shift=Vec3::Z*24.;
        let mut proved=0;
        for x in [-500.,0.,50.,99.9,100.,150.,200.,260.,400.] {
            for z in [-60.,0.,40.,160.] {
                let a=vec3(x,-150.,z);let b=a+vec3(160.,300.,0.);
                let clear=world.liquid_box_clear(a.min(b)-shift,a.max(b)-shift);
                let probes=(0..=4).all(|i| world.liquid_at(a.lerp(b,i as f32/4.)-shift)==0);
                assert!(!clear||probes,"box certificate skipped a liquid probe at {a} {b} {z}");
                proved+=u64::from(clear);
            }
        }
        assert!(proved>10,"exercise real box certificates: {proved}");
        assert!(!world.liquid_box_clear(vec3(120.,0.,0.),vec3(180.,10.,10.)));
        assert!(!world.liquid_box_clear(vec3(150.,-10.,150.),vec3(160.,10.,170.)));
        assert!(world.liquid_box_clear(vec3(-500.,-500.,-500.),vec3(-450.,-450.,-450.)));
        world.set_dynamic_liquids(vec![Liquid{contents:8,volume:Collider::box_bounds(vec3(-900.,-900.,-900.),vec3(-800.,-800.,-800.))}]);
        assert!(!world.liquid_box_clear(vec3(-500.,-500.,-500.),vec3(-450.,-450.,-450.)),
            "dynamic liquids must fall back to exact probes");
    }
    #[test]
    fn sweep_blocked_answers_as_the_full_sweep_on_every_kind_of_geometry() {
        use super::*;
        for sah in [false, true] {
            set_sah_enabled_for_test(Some(sah));
            let mut boxes = vec![(vec3(-400., -400., -40.), vec3(400., 400., 0.))];
            for i in 0..24 {
                let x = (i % 6) as f32 * 120. - 300.;
                let y = (i / 6) as f32 * 150. - 260.;
                boxes.push((vec3(x, y, 0.), vec3(x + 30. + (i % 5) as f32 * 9., y + 25., 40. + (i % 7) as f32 * 30.)));
            }
            let mut world = World::fixture(&boxes);
            let geometry=std::sync::Arc::get_mut(&mut world.static_geometry).unwrap();
            geometry.flight_grid=flight_grid::FlightGrid::build(&geometry.hulls);
            world.set_settled_supports(vec![Collider::box_bounds(vec3(-50., 300., 0.), vec3(50., 340., 90.))]);
            world.set_dynamic(vec![Collider::box_bounds(vec3(200., -50., 0.), vec3(230., 50., 150.))]);
            world.set_weapon_obstacles(vec![crate::combat::Target { id: 9, center: vec3(-200., 100., 60.), half: Vec3::splat(20.) }]);
            let mut seed = 0x2545_F491u32;
            let mut next = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; (seed % 10_000) as f32 / 10_000. };
            let (mut checked, mut blocked) = (0, 0);
            for _ in 0..4000 {
                let a = vec3(next() * 900. - 450., next() * 900. - 450., next() * 240. - 20.);
                let b = a + vec3(next() * 400. - 200., next() * 400. - 200., next() * 160. - 80.);
                let half = [Vec3::ZERO, Vec3::splat(0.5), Vec3::splat(8.), Vec3::splat(32.), vec3(24., 24., 40.)][(next() * 5.) as usize % 5];
                let t = world.sweep(a, b, half);
                let full = t.start_solid || t.fraction < 1.;
                assert_eq!(crate::sim_maps::with_sweep_blocked(true, || world.sweep_blocked(a, b, half)), full, "{a} {b} {half} sah={sah}");
                assert_eq!(crate::sim_maps::with_sweep_any(true, || world.sweep_blocked(a, b, half)), full, "unordered {a} {b} {half} sah={sah}");
                assert_eq!(world.sweep_blocked(a, b, half), full);
                assert_eq!(world.flight_blocked(a,b,half),full);
                assert_eq!(world.flight_blocked(a,b,half),full);
                checked += 1; blocked += usize::from(full);
            }
            assert!(blocked > 500 && checked - blocked > 500, "both answers are exercised: {blocked} of {checked}");
        }
        set_sah_enabled_for_test(None);
    }
    #[test]
    fn trigger_probe_is_inside_a_brush_in_a_disconnected_volume() {
        let world = super::World::fixture(&[
            (
                super::Vec3::new(-100., -10., -10.),
                super::Vec3::new(-60., 10., 10.),
            ),
            (
                super::Vec3::new(60., -10., -10.),
                super::Vec3::new(100., 10., 10.),
            ),
        ]);
        let collider = super::Collider::from_hulls(std::sync::Arc::try_unwrap(world.static_geometry).unwrap().hulls.clone());
        assert!(!collider.contains(super::Vec3::ZERO));
        assert!(collider.contains(collider.interior_point().unwrap()));
    }
    use super::*;
    #[test]
    fn only_settled_controller_geometry_can_support_a_ledge() {
        let mut w=World::fixture(&[]);
        let ledge=Collider::box_bounds(vec3(-64.,-64.,0.),vec3(64.,64.,128.));
        let high=vec3(0.,0.,160.);let low=vec3(0.,0.,80.);
        w.set_dynamic(vec![ledge.clone()]);
        assert!(w.sweep(high,low,Vec3::ZERO).fraction<1.);
        assert_eq!(w.ledge_trace(high,low,Vec3::ZERO).fraction,1.);
        w.set_settled_supports(vec![ledge]);
        assert!(w.ledge_trace(high,low,Vec3::ZERO).fraction<1.);
        let mut actor=World::fixture(&[]);actor.copy_dynamic_from(&w);
        assert!(actor.ledge_trace(high,low,Vec3::ZERO).fraction<1.);
        w.set_settled_supports(vec![]);
        assert_eq!(w.ledge_trace(high,low,Vec3::ZERO).fraction,1.);
    }
    #[test]
    fn controller_liquids_add_to_the_map_liquids_and_can_move_or_vanish() {
        let mut world = World::fixture(&[(vec3(-100., -100., -10.), vec3(100., 100., 0.))]);
        world.add_liquid(vec3(-100., -100., 0.), vec3(0., 100., 50.), 0x08, None);
        let in_map = vec3(-50., 0., 10.);
        let in_pool = vec3(50., 0., 10.);
        assert_eq!(world.liquid_at(in_map), 0x08);
        assert_eq!(world.liquid_at(in_pool), 0);
        let pool = |x: f32| Liquid {
            contents: 0x10 | 0x1000,
            volume: Collider::fixture(vec3(x, -100., 0.), vec3(x + 100., 100., 50.)),
        };
        world.set_dynamic_liquids(vec![pool(0.)]);
        // The controller's volume adds its liquid bits (only LIQUID_MASK bits survive).
        assert_eq!(world.liquid_at(in_pool), 0x10);
        assert_eq!(world.liquid_at(in_map), 0x08);
        // A moving liquid is replaced wholesale each frame.
        world.set_dynamic_liquids(vec![pool(100.)]);
        assert_eq!(world.liquid_at(in_pool), 0);
        world.set_dynamic_liquids(Vec::new());
        assert_eq!(world.liquid_at(in_map), 0x08);
    }
    #[test]
    fn trace_purposes_separate_camera_clip_ledge_clearance_and_liquid() {
        let mut map = crate::interaction::tests::fixture();
        map.shaders.extend([
            crate::bsp::Shader { name: "extra player contents".into(), flags: 0, contents: 0x0200_0000 },
            crate::bsp::Shader { name: "camera clip".into(), flags: 0, contents: CAMERA_CLIP },
        ]);
        map.brushes[0].shader = 1;
        map.brushes[1].shader = 2;
        map.world_brushes = 0..2;
        let mut world = World::from_bsp(&map).unwrap();
        let start = Vec3::Z * 5.;
        let end = -Vec3::Z;
        assert!(world.body_trace(start, end).fraction < 1.);
        assert_eq!(world.ledge_pull_probe(start, end).fraction, 1.);
        let start = vec3(32., -20., 80.);
        let end = vec3(32., 20., 80.);
        assert_eq!(world.sweep(start, end, Vec3::ZERO).fraction, 1.);
        assert!(world.follow_camera_sweep(start, end, Vec3::ZERO, 0).fraction < 1.);
        let start = vec3(100., -20., 80.);
        let end = vec3(100., 20., 80.);
        world.add_liquid(vec3(90., -3., 70.), vec3(110., 3., 90.), 0x20, None);
        assert!(world.follow_camera_sweep(start, end, Vec3::ZERO, 0).fraction < 1.);
        assert_eq!(world.follow_camera_sweep(start, end, Vec3::ZERO, 0x20).fraction, 1.);
    }

    #[test]
    fn one_brush_can_have_different_wall_floor_and_ceiling_materials() {
        let mut map = crate::interaction::tests::fixture();
        map.shaders.extend([
            crate::bsp::Shader { name: "ice".into(), flags: SURF_SLICK, contents: 0 },
            crate::bsp::Shader { name: "soft".into(), flags: SURF_NO_DAMAGE, contents: 0 },
        ]);
        // The brush shader is solid, but the +Z side is ice and the −Z side
        // is soft. Neither shader controls whether the hull is admitted.
        map.side_shaders = vec![0; map.side_planes.len()];
        map.side_shaders[4] = 1;
        map.side_shaders[5] = 2;
        let world = World::from_bsp(&map).unwrap();
        for (start, end, shader, flags) in [
            (vec3(505., 0., -10.), vec3(490., 0., -10.), 0, 0),
            (Vec3::Z * 5., -Vec3::Z * 5., 1, SURF_SLICK),
            (-Vec3::Z * 25., -Vec3::Z * 15., 2, SURF_NO_DAMAGE),
        ] {
            let contact = world.sweep(start, end, Vec3::ZERO);
            assert!(contact.fraction < 1.);
            assert_eq!(world.static_surface(start, end, Vec3::ZERO, contact),
                Some(SurfaceMaterial { shader, flags }));
        }
        let start = Vec3::Z;
        let end = -Vec3::Z;
        let contact = world.body_trace(start, end);
        assert_eq!(world.landing_surface_flags(start, end, contact), SURF_SLICK);
    }

    #[test]
    fn slick_on_the_support_side_changes_player_motion_not_brush_admission() {
        use crate::movement::{Controls, Player};
        let mut map = crate::interaction::tests::fixture();
        map.shaders.push(crate::bsp::Shader { name: "ice".into(), flags: SURF_SLICK, contents: 0 });
        map.side_shaders = vec![0; map.side_planes.len()];
        let speed = |map: &Bsp| {
            let world = World::from_bsp(map).unwrap();
            let mut player = Player::retail(Vec3::Z * SKIN);
            player.velocity = Vec3::X * 100.;
            player.tick(&world, Controls::default());
            assert!(player.grounded);
            player.velocity.x
        };
        let plain = speed(&map);
        map.side_shaders[0] = 1;
        assert_eq!(speed(&map), plain);
        map.side_shaders[4] = 1;
        assert!(speed(&map) > plain + 4.);
    }

    #[test]
    fn landing_material_follows_the_winning_support() {
        use super::*;
        use crate::movement::{Controls, FallEvent, Player};
        let mut world = World::fixture(&[
            (vec3(-100., -100., -30.), vec3(100., 100., -10.)),
            (vec3(-100., -100., -10.), vec3(100., 100., 0.)),
        ]);
        let geometry = std::sync::Arc::get_mut(&mut world.static_geometry).unwrap();
        geometry.materials.flags = vec![0, SURF_NO_DAMAGE];
        geometry.materials.brush(std::iter::repeat_n(1, 6));
        geometry.materials.brush(std::iter::repeat_n(0, 6));
        let event = |world: &World| {
            let mut player = Player::new(Vec3::Z * 10.);
            player.velocity.z = -1200.;
            player.tick(world, Controls::default());
            assert!(player.grounded);
            assert_eq!(player.landings, 1);
            player.landing_event
        };
        assert_eq!(event(&world), FallEvent::Severe);
        std::sync::Arc::get_mut(&mut world.static_geometry)
            .unwrap()
            .materials.sides[6..].fill(1);
        assert_eq!(event(&world), FallEvent::None);
        world.set_dynamic(vec![Collider::box_bounds(
            vec3(-100., -100., 0.),
            vec3(100., 100., 0.5),
        )]);
        assert_eq!(event(&world), FallEvent::Severe);
    }

    #[test]
    fn tangent_landing_at_large_coordinates_does_not_pin_player_or_break_saving() {
        // Synthetic floor and oblique wall, reproducing the rounded tangent
        // contact encountered beside a school entrance pillar. No game assets.
        let mut world = World::fixture(&[(vec3(-2200., 1400., -600.), vec3(-1300., 2400., -512.))]);
        let mut wall = World::box_hulls(&[(vec3(-1800., 1800., -600.), vec3(-1400., 2200., 0.))])
            .remove(0);
        wall.planes.push(Plane {
            normal: vec3(-0.65079135, 0.7592566, 0.),
            distance: 2543.2927,
        });
        world.set_dynamic(vec![Collider::from_hulls(vec![wall])]);
        let mut player = crate::movement::Player::new(vec3(-1761.25, 1867.965, -508.66));
        player.velocity = vec3(97.96471, 83.96974, -200.);
        let trace = world.body_trace(player.feet, player.feet + player.velocity / 120.);
        assert_eq!(trace.fraction, 0.);
        assert!(!trace.start_solid && !trace.all_solid);
        for _ in 0..1200 {
            player.tick(&world, crate::movement::Controls::default());
            assert!(world.body_clear(player.feet));
            player.validate_save().unwrap();
        }
        assert!(player.grounded);
        assert!(player.velocity.length() < 0.1);
        assert_eq!(player.landings, 1);
        assert!((player.feet.z + 512.).abs() < 0.1);
    }
    #[test]
    fn rotated_corner_is_clear_and_has_walkable_top_contact() {
        let source = World::fixture(&[(vec3(-4., -40., -4.), vec3(52., 40., 480.))]);
        for degrees in [0.1875_f32, 22.5, 45., -45.] {
            let hull = Hull::transformed(
                &source.static_geometry.hulls[0].planes,
                vec3(100., 3000., 64.),
                Quat::from_rotation_y(degrees.to_radians()),
            )
            .unwrap();
            // Both the broad phase and the convex sweep must agree just above
            // the highest corner, including the first tiny rotation increment.
            let top = vec3(if degrees > 0. { -4. } else { 52. }, 0., 480.);
            let corner = vec3(100., 3000., 64.) + Quat::from_rotation_y(degrees.to_radians()) * top;
            let feet = corner + Vec3::Z * 0.1;
            let mut world = World::fixture(&[]);
            world.set_dynamic(vec![Collider::from_hulls(vec![hull])]);
            assert!(world.body_clear(feet), "{degrees}");
            let t = world.body_trace(feet, feet - Vec3::Z * 2.);
            assert!(
                !t.start_solid && !t.all_solid && t.fraction < 1.,
                "{degrees}: {t:?}"
            );
            assert_eq!(t.normal, Vec3::Z, "{degrees}");
            let mut p = crate::movement::Player::new(feet + Vec3::Z * 40.);
            for _ in 0..240 {
                p.tick(&world, Default::default());
            }
            assert!(p.grounded && world.body_clear(p.feet), "{degrees}: {p:?}");
            let before = p.feet;
            p.tick(
                &world,
                crate::movement::Controls {
                    jump: true,
                    ..Default::default()
                },
            );
            assert!(p.jumps == 1 && p.feet.z > before.z, "{degrees}");
        }
    }
    #[test]
    fn tiny_overlap_escape_is_bounded_and_does_not_cross_another_solid() {
        let floor = (vec3(-100., -100., -10.), vec3(100., 100., 0.));
        let w = World::fixture(&[floor]);
        let feet = vec3(0., 0., -0.001);
        let corrected = w.correct_footing(feet).unwrap();
        assert!(corrected.z > 0. && corrected.distance(feet) <= 1. && w.body_clear(corrected));
        assert!(w.correct_footing(vec3(0., 0., -2.)).is_none());
        assert!(w.correct_footing(Vec3::Z).is_none());
        let roof = (vec3(-100., -100., 64.02), vec3(100., 100., 64.04));
        let tight = World::fixture(&[floor, roof]);
        assert!(
            tight.correct_footing(feet).is_none(),
            "Must not pass through the thin roof to a clear endpoint"
        );
        let mut p = crate::movement::Player::new(feet);
        p.tick(
            &w,
            crate::movement::Controls {
                jump: true,
                ..Default::default()
            },
        );
        assert!(p.jumps == 1 && p.feet.z > 0. && w.body_clear(p.feet));
    }
    #[test]
    fn sweep_prevents_tunnelling_and_allows_parallel_motion() {
        let w = World::fixture(&[(vec3(0., -100., -100.), vec3(1., 100., 100.))]);
        let t = w.sweep(vec3(-100., 0., 0.), vec3(1000., 0., 0.), Vec3::splat(2.));
        assert!(!t.start_solid);
        assert!(t.fraction < 0.1);
        assert_eq!(t.normal, -Vec3::X);
        let stop = -100. + 1100. * t.fraction;
        assert!((stop + 2. + SKIN).abs() < 0.001);
        assert_eq!(
            w.sweep(vec3(-2., 0., 0.), vec3(-2., 10., 0.), Vec3::splat(2.))
                .fraction,
            1.
        );
        assert_eq!(
            w.sweep(vec3(-2., 0., 0.), vec3(-1.99999, 0., 0.), Vec3::splat(2.))
                .fraction,
            0.
        );
        assert_eq!(
            w.sweep(vec3(-2., 0., 0.), vec3(-10., 0., 0.), Vec3::splat(2.))
                .fraction,
            1.
        );
    }
    #[test]
    fn reports_embedded_body_and_can_exit() {
        let w = World::fixture(&[(Vec3::splat(-10.), Vec3::splat(10.))]);
        let t = w.sweep(Vec3::ZERO, Vec3::X, Vec3::ZERO);
        assert!(t.start_solid && t.all_solid);
        assert_eq!(t.fraction, 0.);
        let t = w.sweep(Vec3::ZERO, vec3(20., 0., 0.), Vec3::ZERO);
        assert!(t.start_solid && !t.all_solid);
        assert_eq!(t.fraction, 1.);
    }
    #[test]
    fn patch_triangle_has_both_sides_and_bounds() {
        let hull = triangle_hull(
            vec3(-100., -100., 0.),
            vec3(100., -100., 0.),
            vec3(0., 100., 0.),
        )
        .unwrap();
        for (start, end) in [
            (vec3(0., 0., 100.), vec3(0., 0., -100.)),
            (vec3(0., 0., -100.), vec3(0., 0., 100.)),
        ] {
            let mut t = Trace::default();
            clip_hull(&hull, start, end, Vec3::splat(1.), &mut t);
            assert!(t.fraction > 0.4 && t.fraction < 0.5);
        }
        let mut t = Trace::default();
        clip_hull(
            &hull,
            vec3(200., 0., 100.),
            vec3(200., 0., -100.),
            Vec3::splat(1.),
            &mut t,
        );
        assert_eq!(t.fraction, 1.);
    }
}

#[cfg(test)]
mod performance_tests;

#[cfg(test)]
mod sim_query_tests {
    use super::*;
    fn bits(t: Trace) -> [u32; 6] {
        [t.fraction.to_bits(), t.normal.x.to_bits(), t.normal.y.to_bits(), t.normal.z.to_bits(), t.start_solid as u32, t.all_solid as u32]
    }
    #[test]
    fn settled_pruning_and_scoped_reuse_keep_exact_traces_and_invalidate() {
        let mut world = World::fixture(&[(vec3(-200., -200., -20.), vec3(200., 200., 0.))]);
        world.set_settled_supports((-8..=8).map(|x| Collider::box_bounds(vec3(x as f32 * 100., -30., 20.), vec3(x as f32 * 100. + 40., 30., 60.))).collect());
        let mut probes = Vec::new();
        for x in -30..=30 {
            for delta in [Vec3::ZERO, Vec3::Z * 200., vec3(150., -80., 120.)] {
                for half in [Vec3::ZERO, Vec3::ONE, PLAYER_HALF] {
                    let at = vec3(x as f32 * 15. + SKIN, -0., 60. + SKIN);
                    probes.push((at + delta, at - delta, half));
                }
            }
        }
        let reference = crate::sim_maps::with_test_switches([false; 4], || probes.iter().map(|&(a,b,h)| bits(world.ledge_trace(a,b,h))).collect::<Vec<_>>());
        crate::sim_maps::with_test_switches([false,false,true,false], || {
            world.with_npc_queries(|| {
                for ((a,b,h), expected) in probes.iter().copied().zip(reference) {
                    assert_eq!(bits(world.ledge_trace(a,b,h)), expected);
                    assert_eq!(bits(world.ledge_trace(a,b,h)), expected);
                }
                assert_eq!(world.query_cache.borrow().len(), probes.len());
            });
            assert!(world.query_cache.borrow().is_empty());
            assert!(!world.query_cache_active.get());
            let high = vec3(20.,0.,100.); let low = vec3(20.,0.,10.);
            assert!(world.with_npc_queries(|| world.ledge_trace(high,low,Vec3::ZERO)).fraction < 1.);
            world.set_settled_supports(Vec::new());
            assert_eq!(world.with_npc_queries(|| world.ledge_trace(high,low,Vec3::ZERO)).fraction, 1.);
        });
    }
    #[test]
    fn scoped_query_scratch_retains_capacity_and_clears_on_unwind() {
        crate::sim_maps::with_test_switches([false, false, true, false], || {
            let world = World::fixture(&[]);
            world.with_npc_queries(|| {
                for i in 0..5000 {
                    world.ledge_trace(Vec3::X * i as f32, Vec3::ZERO, Vec3::ZERO);
                }
                assert_eq!(world.query_cache.borrow().len(), 4096);
                world.with_npc_queries(|| assert_eq!(world.query_cache.borrow().len(), 4096));
            });
            let capacity = world.query_cache.borrow().capacity();
            assert!(capacity >= 4096);
            for _ in 0..3 {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    world.with_npc_queries(|| {
                        assert!(world.query_cache.borrow().is_empty());
                        world.ledge_trace(Vec3::ZERO, Vec3::Z, Vec3::ZERO);
                        panic!("exercise scope cleanup");
                    });
                }));
                assert!(result.is_err());
                assert!(!world.query_cache_active.get());
                assert!(world.query_cache.borrow().is_empty());
                assert_eq!(world.query_cache.borrow().capacity(), capacity);
            }
            world.ledge_trace(Vec3::ZERO, Vec3::Z, Vec3::ZERO);
            assert!(world.query_cache.borrow().is_empty());
        });
    }
    #[test]
    fn distant_settled_template_stays_lazy() {
        let t = model_shape::Template::triangles(&[[Vec3::ZERO, Vec3::X * 30., Vec3::Y * 30.]]);
        let c = t.at(Vec3::splat(2000.), Quat::IDENTITY);
        let mut world = World::fixture(&[]);
        world.set_settled_supports(vec![c.clone()]);
        crate::sim_maps::with_test_switches([false,false,true,false], || {
            assert_eq!(world.ledge_trace(Vec3::ZERO,Vec3::Z,PLAYER_HALF).fraction, 1.);
            assert!(c.lazy.as_ref().unwrap().pending());
        });
    }
}

/// Test recorder: every `sight_sweep` call with its returned trace and an
/// independent uncached sweep of the same query at the same moment.
#[cfg(test)]
pub(crate) mod sight_log {
    use super::{QueryKey, Trace};
    pub(crate) type Bits = (u32, [u32; 3], bool, bool);
    pub(crate) fn bits(t: Trace) -> Bits {
        (t.fraction.to_bits(), t.normal.to_array().map(f32::to_bits), t.start_solid, t.all_solid)
    }
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct Record { pub key: QueryKey, pub returned: Bits, pub fresh: Bits }
    thread_local! { static LOG: std::cell::RefCell<Option<Vec<Record>>> = const { std::cell::RefCell::new(None) }; }
    pub(super) fn record(key: QueryKey, returned: Trace, fresh: impl FnOnce() -> Trace) {
        if LOG.with(|l| l.borrow().is_none()) { return; }
        let record = Record { key, returned: bits(returned), fresh: bits(fresh()) };
        LOG.with(|l| l.borrow_mut().as_mut().unwrap().push(record));
    }
    pub(crate) fn capture<T>(run: impl FnOnce() -> T) -> (T, Vec<Record>) {
        let outer = LOG.with(|l| l.borrow_mut().replace(Vec::new()));
        let value = run();
        let log = LOG.with(|l| std::mem::replace(&mut *l.borrow_mut(), outer)).unwrap();
        (value, log)
    }
}

#[cfg(test)]
mod sight_reuse_tests {
    use super::*;
    use super::sight_log::bits;
    const HALF_SIGHT: Vec3 = Vec3::splat(0.5);
    fn wall() -> Collider { Collider::fixture(vec3(40., -10., -10.), vec3(50., 10., 10.)) }
    #[test]
    fn flag_off_never_opens_a_scope_or_stores_a_trace() {
        crate::sim_maps::with_sight_query_reuse(false, || {
            let world = World::fixture(&[]);
            world.with_sight_reuse(|| {
                for _ in 0..3 { world.sight_sweep(Vec3::ZERO, Vec3::X * 100., HALF_SIGHT); }
                assert_eq!(world.sight_memo_state(), (false, 0, 0));
            });
        });
    }
    fn memo_world() -> World {
        let mut world = World::fixture(&[(vec3(60., -10., -10.), vec3(70., 10., 10.))]);
        world.set_dynamic(vec![Collider::fixture(vec3(20., 5., -10.), vec3(30., 15., 10.))]);
        world
    }
    #[test]
    fn sweep_memo_is_off_by_default_and_never_opens() {
        let world = memo_world();
        assert!(!crate::sim_maps::sweep_memo() || std::env::var_os("LOOKING_GLASS_TEST_SWEEP_MEMO").is_some());
        crate::sim_maps::with_sweep_memo(false, || {
            let _scope = world.sweep_memo_scope();
            for _ in 0..3 { world.sweep(Vec3::ZERO, Vec3::X * 100., HALF_SIGHT); }
            assert_eq!(world.sweep_memo_counts(), (false, 0, 0));
        });
    }
    #[test]
    fn sweep_memo_repeats_are_bit_identical_and_keys_are_exact_bits() {
        crate::sim_maps::with_sweep_memo(true, || {
            let world = memo_world();
            let (start, end) = (Vec3::ZERO, Vec3::X * 100.);
            let expected = bits(world.sweep(start, end, HALF_SIGHT));
            assert_eq!(world.sweep_memo_counts(), (false, 0, 0), "no scope, no memo");
            let different = [
                (vec3(-0., 0., 0.), end, HALF_SIGHT),
                (start, vec3(f32::from_bits(100f32.to_bits() + 1), 0., 0.), HALF_SIGHT),
                (start, end, Vec3::splat(0.25)),
                (start, Vec3::Y * 100., HALF_SIGHT),
            ];
            {
                let _scope = world.sweep_memo_scope();
                for _ in 0..6 { assert_eq!(bits(world.sweep(start, end, HALF_SIGHT)), expected); }
                assert_eq!(world.sweep_memo_counts(), (true, 5, 1));
                // A one-ulp end, -0.0 and a different extent are different questions.
                for (a, b, h) in different {
                    let plain = bits(world.sweep_except(a, b, h, None));
                    assert_eq!(bits(world.sweep(a, b, h)), plain);
                }
                assert_eq!(world.sweep_memo_counts(), (true, 5, 5));
            }
            assert_eq!(world.sweep_memo_counts(), (false, 5, 5));
            assert_eq!(bits(world.sweep(start, end, HALF_SIGHT)), expected);
            assert_eq!(world.sweep_memo_counts(), (false, 5, 5), "closed again");
        });
    }
    #[test]
    fn sweep_memo_forgets_between_scopes_and_after_every_mutation() {
        crate::sim_maps::with_sweep_memo(true, || {
            let mut world = World::fixture(&[]);
            let (start, end) = (Vec3::ZERO, Vec3::X * 100.);
            let probe = |w: &World| {
                let _scope = w.sweep_memo_scope();
                let first = bits(w.sweep(start, end, HALF_SIGHT));
                assert_eq!(bits(w.sweep(start, end, HALF_SIGHT)), first);
                first
            };
            let open = probe(&world);
            let (_, hits, misses) = world.sweep_memo_counts();
            assert_eq!(probe(&world), open);
            assert_eq!(world.sweep_memo_counts(), (false, hits + 1, misses + 1), "a new scope starts empty");
            let check = |w: &World, blocked: bool| {
                let got = probe(w);
                let plain = bits(w.sweep_except(start, end, HALF_SIGHT, None));
                assert_eq!(got, plain);
                assert_eq!(got != open, blocked);
            };
            world.set_dynamic(vec![wall()]); check(&world, true);
            world.set_dynamic(vec![]); check(&world, false);
            world.set_settled_supports(vec![wall()]); check(&world, true);
            world.set_settled_supports(vec![]); check(&world, false);
            world.set_weapon_obstacles(vec![crate::combat::Target { id: 7, center: Vec3::X * 45., half: Vec3::splat(5.) }]);
            check(&world, true);
            world.set_weapon_obstacles(vec![]); check(&world, false);
        });
    }
    #[test]
    fn sweep_memo_nested_scope_shares_the_outer_and_only_the_outer_closes() {
        crate::sim_maps::with_sweep_memo(true, || {
            let world = memo_world();
            let (start, end) = (Vec3::ZERO, Vec3::X * 100.);
            let _outer = world.sweep_memo_scope();
            world.sweep(start, end, HALF_SIGHT);
            {
                let _inner = world.sweep_memo_scope();
                world.sweep(start, end, HALF_SIGHT);
            }
            assert_eq!(world.sweep_memo_counts(), (true, 1, 1), "still open, still known");
            world.sweep(start, end, HALF_SIGHT);
            assert_eq!(world.sweep_memo_counts(), (true, 2, 1));
        });
    }
    #[test]
    fn sweep_memo_collisions_only_cost_a_miss_and_the_generation_wrap_is_clean() {
        crate::sim_maps::with_sweep_memo(true, || {
            let world = memo_world();
            let end = Vec3::X * 100.;
            // More different questions than slots: each answer is still the plain answer.
            let _scope = world.sweep_memo_scope();
            for round in 0..2 {
                for i in 0..(SWEEP_MEMO_SLOTS as u32 * 3) {
                    let start = vec3(0., 0., i as f32 * 0.25);
                    let plain = bits(world.sweep_except(start, end, HALF_SIGHT, None));
                    assert_eq!(bits(world.sweep(start, end, HALF_SIGHT)), plain, "round {round} query {i}");
                }
            }
            drop(_scope);
            // A new world's first scope is generation 1, the same number the wrap lands on, so an
            // entry from it would read as current if the wrap kept the table.
            let world = memo_world();
            let start = Vec3::ZERO;
            { let _scope = world.sweep_memo_scope(); world.sweep(start, end, HALF_SIGHT); }
            assert_eq!(world.sweep_memo.borrow().generation, 1);
            world.sweep_memo.borrow_mut().generation = u32::MAX;
            let (_, _, misses) = world.sweep_memo_counts();
            let _scope = world.sweep_memo_scope();
            assert_eq!(world.sweep_memo.borrow().generation, 1, "zero is what a new slot holds");
            assert_eq!(bits(world.sweep(start, end, HALF_SIGHT)), bits(world.sweep_except(start, end, HALF_SIGHT, None)));
            assert_eq!(world.sweep_memo_counts().2, misses + 1, "nothing survives the wrap");
        });
    }
    #[test]
    fn repeats_inside_a_scope_are_bit_identical_and_keys_are_exact_bits() {
        crate::sim_maps::with_sight_query_reuse(true, || {
            let mut world = World::fixture(&[(vec3(60., -10., -10.), vec3(70., 10., 10.))]);
            world.set_dynamic(vec![Collider::fixture(vec3(20., 5., -10.), vec3(30., 15., 10.))]);
            let (start, end) = (Vec3::ZERO, Vec3::X * 100.);
            let expected = bits(world.sweep(start, end, HALF_SIGHT));
            assert!(world.sweep(start, end, HALF_SIGHT).fraction < 1.);
            world.with_sight_reuse(|| {
                for _ in 0..5 { assert_eq!(bits(world.sight_sweep(start, end, HALF_SIGHT)), expected); }
                assert_eq!(world.sight_memo_state(), (true, 1, 4));
                // -0.0, a one-ulp end and a different extent are different queries.
                world.sight_sweep(vec3(-0., 0., 0.), end, HALF_SIGHT);
                world.sight_sweep(start, vec3(f32::from_bits(100f32.to_bits() + 1), 0., 0.), HALF_SIGHT);
                world.sight_sweep(start, end, Vec3::splat(0.25));
                assert_eq!(world.sight_memo_state(), (true, 4, 4));
            });
            assert_eq!(world.sight_memo_state(), (false, 0, 4));
        });
    }
    #[test]
    fn every_solid_mutation_between_identical_queries_yields_the_new_trace() {
        crate::sim_maps::with_sight_query_reuse(true, || {
            let mut world = World::fixture(&[]);
            let (start, end) = (Vec3::ZERO, Vec3::X * 100.);
            // Query twice in a scope (second is a hit), mutate, then repeat.
            let probe = |w: &World| w.with_sight_reuse(|| {
                let first = bits(w.sight_sweep(start, end, HALF_SIGHT));
                assert_eq!(bits(w.sight_sweep(start, end, HALF_SIGHT)), first);
                first
            });
            let open = probe(&world);
            assert_eq!(open, bits(Trace::default()));
            let check = |w: &World, blocked: bool| {
                assert_eq!(w.sight_memo_state().1, 0, "no entry survives a scope or a mutation");
                let got = probe(w);
                assert_eq!(got, bits(w.sweep(start, end, HALF_SIGHT)));
                assert_eq!(got != open, blocked);
            };
            world.set_dynamic(vec![wall()]); check(&world, true);
            world.set_dynamic(vec![]); check(&world, false);
            world.set_settled_supports(vec![wall()]); check(&world, true);
            world.set_settled_supports(vec![]); check(&world, false);
            world.set_weapon_obstacles(vec![crate::combat::Target { id: 7, center: Vec3::X * 45., half: Vec3::splat(5.) }]);
            check(&world, true);
            world.set_weapon_obstacles(vec![]); check(&world, false);
            let mut blocker = World::fixture(&[]);
            blocker.set_dynamic(vec![wall()]);
            world.copy_dynamic_from(&blocker); check(&world, true);
            world.copy_dynamic_from(&World::fixture(&[])); check(&world, false);
        });
    }
    #[test]
    fn invalidation_clears_entries_even_if_a_mutation_could_follow_a_query() {
        // Not reachable through the public API (a scope borrows the world); this
        // drives the private state directly to prove the second line of defence.
        crate::sim_maps::with_sight_query_reuse(true, || {
            let mut world = World::fixture(&[]);
            let (start, end) = (Vec3::ZERO, Vec3::X * 100.);
            world.sight_memo.get_mut().active = true;
            assert_eq!(world.sight_sweep(start, end, HALF_SIGHT).fraction, 1.);
            assert_eq!(world.sight_memo_state().1, 1);
            world.set_dynamic(vec![wall()]);
            assert_eq!(world.sight_memo_state().1, 0);
            assert!(world.sight_sweep(start, end, HALF_SIGHT).fraction < 1.);
            for mutate in [
                (|w: &mut World| w.set_settled_supports(vec![])) as fn(&mut World),
                |w| w.set_weapon_obstacles(vec![]),
                |w| w.copy_dynamic_from(&World::fixture(&[])),
                |w| w.set_dynamic(vec![]),
            ] {
                world.sight_sweep(start, end, HALF_SIGHT);
                assert_eq!(world.sight_memo_state().1, 1);
                mutate(&mut world);
                assert_eq!(world.sight_memo_state().1, 0);
            }
        });
    }
    #[test]
    fn capacity_is_bounded_nesting_shares_and_unwinding_resets() {
        crate::sim_maps::with_sight_query_reuse(true, || {
            let world = World::fixture(&[(vec3(60., -10., -10.), vec3(70., 10., 10.))]);
            let end = Vec3::X * 100.;
            world.with_sight_reuse(|| {
                for n in 0..100 {
                    let start = Vec3::Z * n as f32;
                    assert_eq!(bits(world.sight_sweep(start, end, HALF_SIGHT)), bits(world.sweep(start, end, HALF_SIGHT)));
                }
                assert_eq!(world.sight_memo_state().1, SIGHT_MEMO_ENTRIES);
                assert_eq!(world.sight_memo.borrow().entries.capacity(), SIGHT_MEMO_ENTRIES);
                // Past the cap, queries are still exact and simply not stored.
                let late = Vec3::Z * 99.;
                assert_eq!(bits(world.sight_sweep(late, end, HALF_SIGHT)), bits(world.sweep(late, end, HALF_SIGHT)));
                world.with_sight_reuse(|| assert_eq!(world.sight_memo_state().1, SIGHT_MEMO_ENTRIES));
                assert_eq!(world.sight_memo_state().0, true);
            });
            assert_eq!(world.sight_memo_state().1, 0);
            assert_eq!(world.sight_memo.borrow().entries.capacity(), SIGHT_MEMO_ENTRIES);
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| world.with_sight_reuse(|| {
                world.sight_sweep(Vec3::ZERO, end, HALF_SIGHT);
                panic!("unwind through the scope");
            })));
            assert!(unwound.is_err());
            assert_eq!(world.sight_memo_state().0, false);
            assert_eq!(world.sight_memo_state().1, 0);
        });
    }
}

#[cfg(test)]
mod npc_sight_tests {
    use super::*;
    fn bits(t: Trace) -> (u32, [u32; 3], bool, bool) {
        (t.fraction.to_bits(), t.normal.to_array().map(f32::to_bits), t.start_solid, t.all_solid)
    }
    #[test]
    fn full_trace_cache_is_bounded_exact_and_invalidated_by_every_solid_publication() {
        crate::sim_maps::with_think_switches([false, true, false], || {
            let mut world = World::fixture(&[]);
            let start = Vec3::ZERO;
            let end = Vec3::X * 100.;
            let check = |w: &World| {
                let expected = bits(w.sweep(start, end, Vec3::splat(0.5)));
                assert_eq!(bits(w.npc_sight(start, end)), expected);
                assert_eq!(bits(w.npc_sight(start, end)), expected);
                assert_eq!(w.npc_sight_cache.borrow().len(), 1);
            };
            let wall = || Collider::fixture(vec3(40., -10., -10.), vec3(50., 10., 10.));
            check(&world);
            world.set_dynamic(vec![wall()]);
            assert!(world.npc_sight_cache.borrow().is_empty()); check(&world);
            world.set_dynamic(vec![]); check(&world);
            world.set_settled_supports(vec![wall()]);
            assert!(world.npc_sight_cache.borrow().is_empty()); check(&world);
            world.set_settled_supports(vec![]); check(&world);
            world.set_weapon_obstacles(vec![crate::combat::Target { id: 42, center: Vec3::X * 45., half: Vec3::splat(5.) }]);
            assert!(world.npc_sight_cache.borrow().is_empty()); check(&world);
            let other = World::fixture(&[]);
            world.copy_dynamic_from(&other);
            assert!(world.npc_sight_cache.borrow().is_empty()); check(&world);
            world.npc_sight(vec3(-0., 0., 0.), end);
            assert_eq!(world.npc_sight_cache.borrow().len(), 2);
            for n in 1..300 { world.npc_sight(Vec3::Z * n as f32, end); }
            assert_eq!(world.npc_sight_cache.borrow().len(), 256);
            let separate = World::fixture(&[(vec3(40., -10., -10.), vec3(50., 10., 10.))]);
            assert!(separate.npc_sight(start, end).fraction < 1.);
            assert_eq!(world.npc_sight(start, end).fraction, 1.);
        });
    }
}
