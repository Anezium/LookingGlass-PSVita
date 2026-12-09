//! Cached local geometry for opt-in moving brush and patch collision.
use super::*;
use std::sync::OnceLock;
#[derive(Debug)]
struct Convex {
    source: Vec<Plane>,
    vertices: Vec<Vec3>,
    edges: Vec<Vec3>,
}
impl Convex {
    fn orient(&self, rotation: Quat, edges: &mut Vec<Vec3>, normals: &mut Vec<Vec3>) {
        edges.clear();
        for delta in &self.edges {
            let edge = (rotation * *delta).normalize();
            if !edges
                .iter()
                .any(|e| e.distance_squared(edge).min(e.distance_squared(-edge)) < 1e-10)
            {
                edges.push(edge);
            }
        }
        normals.clear();
        normals.extend(self.source.iter().map(|p| rotation * p.normal));
        let mut support = |normal: Vec3| {
            if !normals.iter().any(|n| n.distance_squared(normal) < 1e-10) {
                normals.push(normal);
            }
        };
        // Same first representatives, thresholds and emission order as at().
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            support(axis);
            support(-axis);
        }
        for edge in edges.iter().copied() {
            for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                let n = edge.cross(axis);
                if n.length_squared() > 0.000001 {
                    support(n.normalize());
                    support(-n.normalize());
                }
            }
        }
    }
    fn new(source: &[Plane]) -> Result<Self> {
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
        let mut edges = Vec::<Vec3>::new();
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
                    // Keep the unnormalized edge and its original order. The
                    // legacy path normalizes/deduplicates after rotation; doing
                    // that locally changes rounding at nearly parallel bevels.
                    edges.push(*b - *a);
                }
            }
        }

        Ok(Self {
            source: source.to_vec(),
            vertices,
            edges,
        })
    }
    fn at(&self, origin: Vec3, rotation: Quat) -> Hull {
        let mut edges = Vec::<Vec3>::new();
        for delta in &self.edges {
            let edge = (rotation * *delta).normalize();
            if !edges
                .iter()
                .any(|e| e.distance_squared(edge).min(e.distance_squared(-edge)) < 1e-10)
            {
                edges.push(edge);
            }
        }
        let points = self
            .vertices
            .iter()
            .map(|v| origin + rotation * *v)
            .collect::<Vec<_>>();
        let mut planes = self
            .source
            .iter()
            .map(|p| {
                let normal = rotation * p.normal;
                Plane {
                    normal,
                    distance: p.distance + normal.dot(origin),
                }
            })
            .collect::<Vec<_>>();
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            add_support(&mut planes, &points, axis);
            add_support(&mut planes, &points, -axis);
        }
        for edge in edges {
            for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                let n = edge.cross(axis);
                if n.length_squared() > 0.000001 {
                    add_support(&mut planes, &points, n.normalize());
                    add_support(&mut planes, &points, -n.normalize());
                }
            }
        }
        Hull {
            planes,
            bounds: Bounds {
                min: points.iter().copied().reduce(Vec3::min).unwrap(),
                max: points.iter().copied().reduce(Vec3::max).unwrap(),
            },
        }
    }
}
#[derive(Debug)]
struct Mesh {
    vertices: Vec<Vec3>,
    triangles: Vec<[usize; 3]>,
}
#[derive(Debug)]
struct Geometry {
    mesh: Option<Mesh>,
    brushes: Vec<Convex>,
    patches: Vec<[Vec3; 3]>,
    bounds: Option<Bounds>,
}
#[derive(Debug, Default)]
struct EagerCache {
    rotation: Option<[u32; 4]>,
    last: Option<([u32; 3], Collider)>,
    normals: Vec<Vec<Vec3>>,
    edges: Vec<Vec3>,
    points: Vec<Vec3>,
}
#[derive(Debug)]
pub struct Template {
    geometry: std::sync::Arc<Geometry>,
    eager: std::sync::Mutex<EagerCache>,
    last_lazy: std::sync::Mutex<Option<([u32; 7], Collider)>>,
}
#[derive(Debug)]
pub(super) struct Placed {
    geometry: std::sync::Arc<Geometry>,
    origin: Vec3,
    rotation: Quat,
    hulls: ShapeCache<Vec<Hull>>,
    candidates: ShapeCache<Candidates>,
}
/// Immutable transformed vertices and exact prism bounds, with bevel planes
/// materialized only for intersecting queries. Order is the original primitive order.
#[derive(Debug)]
struct Candidates {
    brushes: Vec<Hull>,
    triangles: Vec<([Vec3; 3], Bounds, ShapeCache<Option<Hull>>)>,
}
fn prism_bounds([a, b, c]: [Vec3; 3]) -> Option<Bounds> {
    let cross = (b - a).cross(c - a);
    if cross.length_squared() < 1e-6 { return None; }
    let n = cross.normalize();
    let points = [a + n * 0.125, b + n * 0.125, c + n * 0.125,
        a - n * 0.125, b - n * 0.125, c - n * 0.125];
    Some(Bounds { min: points.into_iter().reduce(Vec3::min).unwrap(),
        max: points.into_iter().reduce(Vec3::max).unwrap() })
}
// The serial cache keeps the original in-place OnceLock. An overlap
// placement can be read by the next step while audio still holds its view.
// Publish only completed values so a descheduled builder holds no claim.
#[derive(Debug)]
enum ShapeCache<T> {
    Serial(OnceLock<T>),
    #[cfg(feature = "vita_renderer")]
    Overlap(once_cell::race::OnceBox<T>),
}

impl<T> ShapeCache<T> {
    fn for_placement() -> Self {
        #[cfg(feature = "vita_renderer")]
        if crate::render::vita_renderer::config().sim_overlap {
            return Self::Overlap(once_cell::race::OnceBox::new());
        }
        Self::Serial(OnceLock::new())
    }

    fn empty_like<U>(&self) -> ShapeCache<U> {
        match self {
            Self::Serial(_) => ShapeCache::Serial(OnceLock::new()),
            #[cfg(feature = "vita_renderer")]
            Self::Overlap(_) => ShapeCache::Overlap(once_cell::race::OnceBox::new()),
        }
    }

    #[inline]
    fn get(&self) -> Option<&T> {
        match self {
            Self::Serial(cell) => cell.get(),
            #[cfg(feature = "vita_renderer")]
            Self::Overlap(cell) => cell.get(),
        }
    }

    #[inline]
    fn get_or_init(&self, init: impl FnOnce() -> T, published: impl FnOnce()) -> &T {
        match self {
            Self::Serial(cell) => cell.get_or_init(|| {
                let value = init();
                published();
                value
            }),
            #[cfg(feature = "vita_renderer")]
            Self::Overlap(cell) => {
                if let Some(value) = cell.get() { return value; }
                if cell.set(Box::new(init())).is_ok() { published(); }
                cell.get().expect("lazy shape publication missing")
            }
        }
    }
}

#[derive(Clone, Copy)]
enum LazyShape { Hulls, Candidates, Bevel }

#[inline]
fn lazy_shape<T>(cache: &ShapeCache<T>, kind: LazyShape, init: impl FnOnce() -> T, published: impl FnOnce()) -> &T {
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    if lazy_profile::enabled() {
        if let Some(value) = cache.get() { return value; }
        let start = std::time::Instant::now();
        let mut built = false;
        let value = cache.get_or_init(|| {
            built = true;
            init()
        }, published);
        lazy_profile::record(kind, built, start.elapsed().as_nanos() as u64);
        return value;
    }
    let _ = kind;
    cache.get_or_init(init, published)
}

#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
pub(crate) mod lazy_profile {
    use super::LazyShape;
    use std::sync::{OnceLock, atomic::{AtomicU64, Ordering::Relaxed}};

    #[derive(Clone, Copy)]
    pub(crate) enum Lane { Owner, Audio, Worker }

    thread_local! {
        static LANE: std::cell::Cell<Lane> = const { std::cell::Cell::new(Lane::Owner) };
    }

    // These markers stay on the execution thread, including through unwinding.
    pub(crate) fn enter(lane: Lane) -> Option<impl Drop> {
        struct Restore(Lane);
        impl Drop for Restore {
            fn drop(&mut self) { LANE.set(self.0); }
        }
        enabled().then(|| Restore(LANE.replace(lane)))
    }

    // Index by shape and by whether this cold caller ran the initializer.
    // A cold caller may also observe a value published before get_or_init.
    struct Sample {
        count: AtomicU64,
        sum_ns: AtomicU64,
        max_ns: AtomicU64,
    }

    impl Sample {
        const fn new() -> Self {
            Self { count: AtomicU64::new(0), sum_ns: AtomicU64::new(0), max_ns: AtomicU64::new(0) }
        }
    }

    static SAMPLES: [[Sample; 2]; 3] = [const { [const { Sample::new() }; 2] }; 3];

    pub(super) fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("LOOKING_GLASS_SIM_LAZY_PROFILE").is_some())
    }

    pub(super) fn record(kind: LazyShape, built: bool, ns: u64) {
        let sample = &SAMPLES[kind as usize][usize::from(built)];
        sample.count.fetch_add(1, Relaxed);
        sample.sum_ns.fetch_add(ns, Relaxed);
        sample.max_ns.fetch_max(ns, Relaxed);
        if built {
            let counter = match LANE.get() {
                Lane::Owner => "lazy_cold_owner_ns",
                Lane::Audio => "lazy_cold_audio_ns",
                Lane::Worker => "lazy_cold_worker_ns",
            };
            crate::sim_maps::count(counter, ns);
        }
    }

    pub(crate) fn report() {
        if !enabled() { return; }
        for (kind, [published, build]) in ["hulls", "candidates", "bevel"].into_iter().zip(&SAMPLES) {
            println!("[lg/sim-lazy] kind={kind} build_attempts={} build_attempt_sum_ns={} build_attempt_max_ns={} found_published={} found_published_sum_ns={} found_published_max_ns={}",
                build.count.load(Relaxed), build.sum_ns.load(Relaxed), build.max_ns.load(Relaxed),
                published.count.load(Relaxed), published.sum_ns.load(Relaxed), published.max_ns.load(Relaxed));
        }
    }
}

impl Placed {
    fn candidates(&self) -> &Candidates {
        lazy_shape(&self.candidates, LazyShape::Candidates, || self.build_candidates(), || {
            crate::sim_maps::count("triangle_candidate_placements", 1);
            crate::sim_maps::count("triangle_candidate_bounds", self.geometry.mesh.as_ref()
                .map_or(self.geometry.patches.len(), |mesh| mesh.triangles.len()) as u64);
        })
    }

    fn build_candidates(&self) -> Candidates {
        #[cfg(any(target_os = "vita", feature = "sim_maps_probe"))]
        crate::viewer::sim_audit::sample_stack("build_candidates");
        let brushes = self.geometry.brushes.iter().map(|s| s.at(self.origin, self.rotation)).collect();
        let triangles = if let Some(mesh) = &self.geometry.mesh {
            let points: Vec<_> = mesh.vertices.iter().map(|v| self.origin + self.rotation * *v).collect();
            mesh.triangles.iter().map(|t| t.map(|i| points[i])).collect::<Vec<_>>()
        } else {
            self.geometry.patches.iter().map(|t| t.map(|v| self.origin + self.rotation * v)).collect()
        };
        let triangles = triangles.into_iter().filter_map(|t| {
            prism_bounds(t).map(|b| (t, b, self.candidates.empty_like()))
        }).collect();
        Candidates { brushes, triangles }
    }

    pub(super) fn visit_query(&self, query: &SweepBounds, mut visit: impl FnMut(&Hull)) {
        // Other consumers may already have requested the complete collider.
        if let Some(hulls) = self.hulls.get() { for h in hulls { visit(h); } return; }
        let candidates = self.candidates();
        for h in &candidates.brushes { visit(h); }
        for (triangle, bounds, hull) in &candidates.triangles {
            // Non-finite data cannot certify a broad-phase rejection.
            if bounds.min.is_finite() && bounds.max.is_finite() && !query.overlaps(*bounds) {
                crate::sim_maps::count("triangle_candidate_rejections", 1);
                continue;
            }
            if let Some(h) = lazy_shape(hull, LazyShape::Bevel, || triangle_hull(triangle[0], triangle[1], triangle[2]), || {}) { visit(h); }
        }
    }

    #[cfg(test)]
    pub(super) fn pending(&self) -> bool { self.hulls.get().is_none() && self.candidates.get().is_none() }
    pub(super) fn hulls(&self) -> &[Hull] {
        lazy_shape::<Vec<Hull>>(&self.hulls, LazyShape::Hulls, || {
                #[cfg(target_os = "vita")]
                let _profile = crate::frame_profile::span("collider_lazy_build");
                #[cfg(any(target_os = "vita", feature = "sim_maps_probe"))]
                crate::viewer::sim_audit::sample_stack("build_hulls");
                self.geometry.at(self.origin, self.rotation)
            }, || {
                #[cfg(target_os = "vita")]
                add_counter(Counter::LazyHullBuilds, 1);
                crate::sim_maps::count("lazy_hull_builds", 1);
            })
    }
}
impl Geometry {
    fn triangles_at(&self, origin: Vec3, rotation: Quat) -> Vec<Hull> {
        if let Some(mesh) = &self.mesh {
            let points = mesh.vertices.iter().map(|v| origin + rotation * *v).collect::<Vec<_>>();
            mesh.triangles.iter().filter_map(|t| triangle_hull(points[t[0]], points[t[1]], points[t[2]])).collect()
        } else {
            self.patches.iter().filter_map(|p| triangle_hull(origin + rotation * p[0], origin + rotation * p[1], origin + rotation * p[2])).collect()
        }
    }
    fn at_cached(&self, origin: Vec3, rotation: Quat, cache: &mut EagerCache) -> Vec<Hull> {
        // No epsilon or quaternion sign equivalence: only identical input bits
        // may reuse rotated normals. Translation never affects their selection.
        let key = Some(rotation.to_array().map(f32::to_bits));
        let reorient = cache.rotation != key;
        cache.normals.resize_with(self.brushes.len(), Vec::new);
        let mut hulls = Vec::with_capacity(self.brushes.len() + self.patches.len());
        for (brush, normals) in self.brushes.iter().zip(&mut cache.normals) {
            crate::sim_maps::count("template_brush_hulls_placed", 1);
            if reorient {
                brush.orient(rotation, &mut cache.edges, normals);
            }
            cache.points.clear();
            cache
                .points
                .extend(brush.vertices.iter().map(|v| origin + rotation * *v));
            let planes = normals
                .iter()
                .enumerate()
                .map(|(i, &normal)| {
                    let distance = if i < brush.source.len() {
                        brush.source[i].distance + normal.dot(origin)
                    } else {
                        // Preserve world-space f32 support products and maximum order.
                        // Translating a cached distance would round differently.
                        cache
                            .points
                            .iter()
                            .map(|p| normal.dot(*p))
                            .fold(f32::NEG_INFINITY, f32::max)
                    };
                    Plane { normal, distance }
                })
                .collect();
            hulls.push(Hull {
                planes,
                bounds: Bounds {
                    min: cache.points.iter().copied().reduce(Vec3::min).unwrap(),
                    max: cache.points.iter().copied().reduce(Vec3::max).unwrap(),
                },
            });
        }
        cache.rotation = key;
        hulls.extend(self.triangles_at(origin, rotation));
        hulls
    }
    fn at(&self, origin: Vec3, rotation: Quat) -> Vec<Hull> {
        let mut hulls = self
            .brushes
            .iter()
            .map(|s| s.at(origin, rotation))
            .collect::<Vec<_>>();
        hulls.extend(self.triangles_at(origin, rotation));
        hulls
    }
}
impl Template {
    /// Preserve triangle order and bit-identical vertices, including degenerate faces.
    pub fn triangles(triangles: &[[Vec3; 3]]) -> Self {
        let mut ids = std::collections::BTreeMap::new();
        let mut vertices = Vec::new();
        let triangles_indexed = triangles.iter().map(|t| t.map(|v| {
            *ids.entry(v.to_array().map(f32::to_bits)).or_insert_with(|| {
                let id = vertices.len(); vertices.push(v); id
            })
        })).collect();
        let mut template = Self::from_parts(Vec::new(), triangles.to_vec());
        std::sync::Arc::get_mut(&mut template.geometry).unwrap().mesh = Some(Mesh { vertices, triangles: triangles_indexed });
        template
    }
    /// Reuse only identical transform bits; published/lazy hulls remain immutable.
    pub fn at_for_npcs(&self, origin: Vec3, rotation: Quat) -> Collider {
        if crate::sim_maps::npc_queries() { self.at_reused(origin, rotation) }
        else { self.at(origin, rotation) }
    }
    pub fn at_reused(&self, origin: Vec3, rotation: Quat) -> Collider {
        let mut key = [0; 7];
        key[..3].copy_from_slice(&origin.to_array().map(f32::to_bits));
        key[3..].copy_from_slice(&rotation.to_array().map(f32::to_bits));
        let mut last = self.last_lazy.lock().unwrap();
        if let Some((old, collider)) = &*last {
            if *old == key { return collider.clone(); }
        }
        let collider = self.at(origin, rotation);
        *last = Some((key, collider.clone()));
        collider
    }
    pub fn model(map: &Bsp, index: usize) -> Result<Self> {
        Self::load(map, index, true)
    }
    /// Cache the same solid brushes used by Collider::model, without adding patches.
    pub fn brush_model(map: &Bsp, index: usize) -> Result<Self> {
        Self::load(map, index, false)
    }
    fn load(map: &Bsp, index: usize, include_patches: bool) -> Result<Self> {
        let model = map
            .models
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("Invalid moving model"))?;
        #[cfg(target_os = "vita")]
        crate::frame_profile::counts(&[("collider_local_builds", 1)]);
        let mut brushes = Vec::new();
        let mut patches = Vec::new();
        for i in model.brushes.clone() {
            let b = &map.brushes[i];
            if map.shaders[b.shader].contents & PLAYER_MASK == 0 {
                continue;
            }
            brushes.push(Convex::new(
                &map.side_planes[b.sides.clone()]
                    .iter()
                    .map(|p| map.planes[*p])
                    .collect::<Vec<_>>(),
            )?);
        }
        for i in model.surfaces.clone().filter(|_| include_patches) {
            let s = &map.surfaces[i];
            let shader = &map.shaders[s.shader];
            if s.kind != 2 || shader.contents & PLAYER_MASK == 0 || shader.flags & 0x4000 != 0 {
                continue;
            }
            let (v, indices) = map.triangulate(s);
            patches.extend(indices.chunks_exact(3).map(|i| {
                [
                    v[i[0] as usize].position,
                    v[i[1] as usize].position,
                    v[i[2] as usize].position,
                ]
            }));
        }
        Ok(Self::from_parts(brushes, patches))
    }
    fn from_parts(brushes: Vec<Convex>, patches: Vec<[Vec3; 3]>) -> Self {
        let points = brushes
            .iter()
            .flat_map(|b| b.vertices.iter().copied())
            .chain(patches.iter().flat_map(|p| p.iter().copied()))
            .collect::<Vec<_>>();
        let bounds = points
            .iter()
            .copied()
            .reduce(Vec3::min)
            .zip(points.iter().copied().reduce(Vec3::max))
            .map(|(min, max)| Bounds { min, max });
        Self {
            eager: std::sync::Mutex::default(),
            last_lazy: std::sync::Mutex::default(),
            geometry: std::sync::Arc::new(Geometry {
                mesh: None,
                brushes,
                patches,
                bounds,
            }),
        }
    }
    /// Place cached geometry immediately, with the exact union of hull bounds.
    /// Unlike `at`, this keeps Collider::model's broad phase and profiles the
    /// entire placement in the caller's construction span. Only world supports
    /// and bevel distances are regenerated; identical rotations also reuse their
    /// exact normal sequence. Scratch vectors retain capacity between placements.
    pub fn at_eager(&self, origin: Vec3, rotation: Quat) -> Collider {
        #[cfg(target_os = "vita")]
        let _transform_profile = crate::frame_profile::span("collider_transform");
        let mut cache = self.eager.lock().unwrap();
        let origin_key = origin.to_array().map(f32::to_bits);
        if cache.rotation == Some(rotation.to_array().map(f32::to_bits)) {
            if let Some((key, collider)) = &cache.last {
                if *key == origin_key {
                    // A rejected mover can request the same candidate on the
                    // next substep. Published Arc geometry stays immutable.
                    return collider.clone();
                }
            }
        }
        let collider = Collider::from_hulls(self.geometry.at_cached(origin, rotation, &mut cache));
        cache.last = Some((origin_key, collider.clone()));
        collider
    }
    pub fn at(&self, origin: Vec3, rotation: Quat) -> Collider {
        // Conservative transformed bounds reject distant contacts without building
        // thousands of patch hulls. The exact hulls are cached on the first query.
        let bounds = self.geometry.bounds.map(|b| {
            let mut min = Vec3::splat(f32::INFINITY);
            let mut max = -min;
            for x in [b.min.x, b.max.x] {
                for y in [b.min.y, b.max.y] {
                    for z in [b.min.z, b.max.z] {
                        let p = origin + rotation * Vec3::new(x, y, z);
                        min = min.min(p);
                        max = max.max(p);
                    }
                }
            }
            // Triangle prisms transform vertices FIRST, then add their world
            // thickness. Padding locally can round inward after translation.
            // For rotated corners, also cover the forward rounding error of
            // the quaternion multiply and translation (unit quaternions, fewer
            // than 32 operations, intermediate magnitudes <= 8 * |local|_1).
            let rounding = if rotation == Quat::IDENTITY {
                Vec3::ZERO
            } else {
                (origin.abs() + Vec3::splat(8. * b.min.abs().max(b.max.abs()).element_sum()))
                    * (32. * f32::EPSILON)
            };
            // Normalization can round a unit normal component one ulp above 1.
            let padding = Vec3::splat(0.125_f32.next_up()) + rounding;
            Bounds {
                min: (min - padding).to_array().map(f32::next_down).into(),
                max: (max + padding).to_array().map(f32::next_up).into(),
            }
        });
        let hulls = ShapeCache::for_placement();
        let candidates = hulls.empty_like();
        Collider {
            hulls: std::sync::Arc::new(Vec::new()),
            bounds,
            lazy: Some(std::sync::Arc::new(Placed {
                geometry: self.geometry.clone(),
                origin,
                rotation,
                hulls,
                candidates,
            })),
            model: None,
        }
    }
    pub fn counts(&self) -> (usize, usize) {
        (self.geometry.brushes.len(), self.geometry.patches.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "vita_renderer")]
    #[test]
    fn overlap_worker_traces_while_owner_is_building_each_lazy_shape() {
        use std::{sync::mpsc, thread, time::Duration};

        fn while_owner_builds<T: Send + Sync>(
            cache: &ShapeCache<T>,
            kind: LazyShape,
            build: impl FnOnce() -> T + Send,
            trace: impl FnOnce() -> Trace + Send,
        ) -> Trace {
            thread::scope(|threads| {
                let (started, owner_started) = mpsc::channel();
                let (release, released) = mpsc::channel();
                let (done, worker_done) = mpsc::channel();
                threads.spawn(move || {
                    let returned = lazy_shape(cache, kind, || {
                        started.send(()).unwrap();
                        released.recv().unwrap();
                        build()
                    }, || {});
                    assert!(std::ptr::eq(returned, cache.get().unwrap()));
                });
                let timeout = Duration::from_secs(5);
                owner_started.recv_timeout(timeout).expect("owner did not enter initializer");
                threads.spawn(move || done.send(trace()).unwrap());
                let result = worker_done.recv_timeout(timeout);
                // Release and join the owner even if the worker parked.
                let winner = cache.get();
                release.send(()).unwrap();
                assert!(winner.is_some(), "worker returned before publishing the shape");
                result.expect("worker waited for the owner's lazy shape initializer")
            })
        }

        let triangle = [Vec3::ZERO, vec3(18., 0., 1.), vec3(0., 18., -1.)];
        let template = Template::triangles(&[triangle, triangle.map(|p| p + Vec3::X * 100.)]);
        let at = || template.at(Vec3::ZERO, Quat::IDENTITY);
        let overlap = || crate::render::vita_renderer::with_config(|c| c.sim_overlap = true, at);
        let start = vec3(3., 3., 10.);
        let end = vec3(3., 3., -10.);
        let trace = |collider: &Collider, candidates| {
            crate::sim_maps::with_r2_switches([candidates, false, false], || {
                collider.trace(start, end, Vec3::ZERO)
            })
        };
        let expected = trace(&at(), false);
        assert!(expected.fraction < 1.);

        let full = overlap();
        let placement = full.lazy.as_ref().unwrap();
        let actual = while_owner_builds(&placement.hulls, LazyShape::Hulls,
            || placement.geometry.at(placement.origin, placement.rotation),
            || trace(&full, false));
        assert_eq!(sight_log::bits(actual), sight_log::bits(expected));

        let candidates = overlap();
        let placement = candidates.lazy.as_ref().unwrap();
        let actual = while_owner_builds(&placement.candidates, LazyShape::Candidates,
            || placement.build_candidates(), || trace(&candidates, true));
        assert_eq!(sight_log::bits(actual), sight_log::bits(expected));
        assert!(placement.candidates().triangles[1].2.get().is_none());

        let bevels = overlap();
        let placement = bevels.lazy.as_ref().unwrap();
        let triangles = &placement.candidates().triangles;
        let ([a, b, c], _, near) = &triangles[0];
        let actual = while_owner_builds(near, LazyShape::Bevel, || triangle_hull(*a, *b, *c),
            || trace(&bevels, true));
        assert_eq!(sight_log::bits(actual), sight_log::bits(expected));
        assert!(triangles[1].2.get().is_none());
    }

    #[test]
    fn triangle_candidates_preserve_exact_bounds_order_and_sweeps() {
        let mut triangles = (0..32).map(|i| {
            let a = vec3(i as f32 * 64., (i % 3) as f32 * 7., 0.);
            [a, a + vec3(40., 0., 1.), a + vec3(0., 40., -1.)]
        }).collect::<Vec<_>>();
        triangles.push([Vec3::ZERO; 3]);
        let shape = Template::triangles(&triangles);
        for step in 0..50 {
            let rotation = Quat::from_euler(glam::EulerRot::ZYX,
                step as f32 * 0.071, step as f32 * -0.037, step as f32 * 0.013);
            let origin = vec3(-4188. + step as f32 * 0.03125, 6004., -512.);
            let reference = shape.at(origin, rotation);
            let candidate = shape.at(origin, rotation);
            for &triangle in &triangles[..32] {
                let t = triangle.map(|v| origin + rotation * v);
                let h = triangle_hull(t[0], t[1], t[2]).unwrap();
                let b = prism_bounds(t).unwrap();
                assert_eq!(b.min.to_array().map(f32::to_bits), h.bounds.min.to_array().map(f32::to_bits));
                assert_eq!(b.max.to_array().map(f32::to_bits), h.bounds.max.to_array().map(f32::to_bits));
                let center = (t[0] + t[1] + t[2]) / 3.;
                for delta in [Vec3::ZERO, Vec3::Z * 100., vec3(120., -90., 100.)] {
                    for half in [Vec3::ZERO, Vec3::ONE, PLAYER_HALF] {
                        let a = crate::sim_maps::with_r2_switches([false; 3], || reference.trace(center + delta, center - delta, half));
                        let b = crate::sim_maps::with_r2_switches([true; 3], || candidate.trace(center + delta, center - delta, half));
                        assert_eq!(trace_bits(a), trace_bits(b), "pose {step}");
                    }
                }
            }
            assert_eq!(reference.geometry_bits(), candidate.geometry_bits());
        }
        let candidate = shape.at(Vec3::ZERO, Quat::IDENTITY);
        crate::sim_maps::with_r2_switches([true; 3], || {
            candidate.trace(vec3(8., 8., 50.), vec3(8., 8., -50.), Vec3::ZERO);
        });
        let placed = candidate.lazy.as_ref().unwrap();
        assert!(placed.hulls.get().is_none());
        let c = placed.candidates.get().unwrap();
        assert_eq!(c.triangles.len(), 32);
        assert_eq!(c.triangles.iter().filter(|(_,_,h)| h.get().is_some()).count(), 1);
    }
    #[test]
    fn randomized_lazy_bounds_enclose_translated_triangle_hulls() {
        let mut seed = 0x93a7_514du32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f64 / u32::MAX as f64 * 16384. - 8192.) as f32
        };
        let mut old_short_bounds = 0;
        for i in 0..200_000 {
            let local = vec3(random(), random(), random());
            let origin = vec3(random(), random(), random());
            let axis = i % 3;
            let u = [Vec3::Y, Vec3::Z, Vec3::X][axis];
            let v = [Vec3::Z, Vec3::X, Vec3::Y][axis];
            let triangle = [local, local + u * 3.37, local + v * 7.19];
            let shape = Template::triangles(&[triangle]);
            let rotation = if i < 100_000 { Quat::IDENTITY } else {
                Quat::from_euler(glam::EulerRot::ZYX, random(), random(), random())
            };
            let collider = shape.at(origin, rotation);
            let bounds = collider.bounds.unwrap();
            for hull in collider.hulls() {
                assert!(bounds.min.cmple(hull.bounds.min).all(), "min placement {i}: {bounds:?} {:?}", hull.bounds);
                assert!(bounds.max.cmpge(hull.bounds.max).all(), "max placement {i}: {bounds:?} {:?}", hull.bounds);
                if rotation == Quat::IDENTITY {
                    let b = shape.geometry.bounds.unwrap();
                    let old_min = origin + (b.min - Vec3::splat(0.125));
                    let old_max = origin + (b.max + Vec3::splat(0.125));
                    old_short_bounds += usize::from(!old_min.cmple(hull.bounds.min).all()
                        || !old_max.cmpge(hull.bounds.max).all());
                }
            }
        }
        assert!(old_short_bounds > 0, "random corpus must exercise the original rounding gap");
    }
    fn brush_map() -> Bsp {
        use crate::bsp::{MapBrush, Model, Shader};
        let box_planes = |min, max| World::box_hulls(&[(min, max)]).remove(0).planes;
        let shelf = box_planes(vec3(-80., -12., -5.), vec3(80., 12., 5.));
        let mut chamfered = box_planes(Vec3::splat(-24.), Vec3::splat(24.));
        for normal in [
            vec3(1., 1., 0.),
            vec3(-1., 1., 0.),
            vec3(-1., -1., 0.),
            vec3(1., -1., 0.),
        ] {
            chamfered.push(Plane {
                normal: normal.normalize(),
                distance: 32.,
            });
        }
        let prism = vec![
            Plane {
                normal: -Vec3::Y,
                distance: 20.,
            },
            Plane {
                normal: vec3(1., 1., 0.).normalize(),
                distance: 30.,
            },
            Plane {
                normal: vec3(-1., 1., 0.).normalize(),
                distance: 30.,
            },
            Plane {
                normal: Vec3::Z,
                distance: 8.,
            },
            Plane {
                normal: -Vec3::Z,
                distance: 8.,
            },
        ];
        let oblique = box_planes(vec3(-35., -17., -9.), vec3(35., 17., 9.))
            .into_iter()
            .map(|p| Plane {
                normal: Quat::from_rotation_x(0.37) * Quat::from_rotation_z(0.23) * p.normal,
                ..p
            })
            .collect();
        let mut map = crate::interaction::tests::fixture();
        map.models.clear();
        map.brushes.clear();
        map.planes.clear();
        map.side_planes.clear();
        map.entities.clear();
        map.shaders.extend([
            Shader {
                name: "nonsolid".into(),
                flags: 0,
                contents: 0,
            },
            Shader {
                name: "playerclip".into(),
                flags: 0,
                contents: 0x10000,
            },
        ]);
        for (i, source) in [shelf, chamfered, prism, oblique].into_iter().enumerate() {
            let start = map.planes.len();
            map.planes.extend(source);
            let end = map.planes.len();
            map.side_planes.extend(start..end);
            map.brushes.push(MapBrush {
                sides: start..end,
                shader: if i == 2 { 2 } else { 0 },
            });
            map.models.push(Model {
                min: Vec3::splat(-100.),
                max: Vec3::splat(100.),
                surfaces: 0..0,
                brushes: i..i + 1,
            });
        }
        // An invalid non-solid brush must be skipped by both solid-only paths.
        map.brushes.push(MapBrush {
            sides: 0..0,
            shader: 1,
        });
        map.models.push(Model {
            min: Vec3::splat(-100.),
            max: Vec3::splat(100.),
            surfaces: 0..0,
            brushes: 0..5,
        });
        map.models.push(Model {
            min: Vec3::ZERO,
            max: Vec3::ZERO,
            surfaces: 0..0,
            brushes: 4..5,
        });
        map
    }
    fn poses() -> Vec<(Vec3, Quat)> {
        let mut poses = [0., 0.0001, 0.31, 1.2, 2.5, std::f32::consts::FRAC_PI_2]
            .into_iter()
            .map(|a| (vec3(400., -200., 50.), Quat::from_rotation_z(a)))
            .collect::<Vec<_>>();
        poses.extend([
            (Vec3::ZERO, Quat::IDENTITY),
            (
                vec3(-4188., 6004., 32.03125),
                Quat::from_euler(glam::EulerRot::ZYX, 0.73, -0.41, 1.13),
            ),
            (
                vec3(-120., 210., -32.),
                Quat::from_euler(glam::EulerRot::ZYX, -1.71, 0.85, -0.37),
            ),
        ]);
        poses
    }
    #[test]
    fn model_from_is_bitwise_collider_model_across_poses_masks_and_errors() {
        let map = brush_map();
        let mut seed = 0x1D2C_3B4Au32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 100_000) as f32 / 100_000.
        };
        let (mut placed, mut refills) = (0, 0);
        for model in 0..map.models.len() + 1 {
            for solids in [true, false] {
                // One slot across every pose: rotation changes re-orient, repeats do not. Some
                // placements stay held (as the world holds published colliders), so both the
                // in-place refill and a fresh allocation run, and a held one must never change.
                let mut slot = None;
                let mut held: Vec<(Vec<u32>, Collider)> = Vec::new();
                let mut previous = [None, None];
                for (step, (base, rotation)) in poses().into_iter().cycle().take(40).enumerate() {
                    let mut origins = vec![base, -Vec3::ZERO, base + vec3(0., 0., -96.)];
                    origins.extend((0..24).map(|_| base + vec3(next() * 9e3 - 4.5e3, next() * 0.7, -next() * 96.)));
                    for (i, origin) in origins.into_iter().enumerate() {
                        let old = Collider::model(&map, model, origin, rotation, solids);
                        let new = Collider::model_from(&map, model, origin, rotation, solids, &mut slot);
                        match (old, new) {
                            (Ok(old), Ok(new)) => {
                                assert_eq!(old.geometry_bits(), new.geometry_bits(), "model {model} {solids} {origin} {rotation}");
                                placed += usize::from(slot.as_ref().is_some_and(|s: &ModelShape| s.fits(model, solids)));
                                refills += usize::from(previous[0] == Some(new.hulls_location()));
                                if (step + i) % 5 == 0 {
                                    held.push((new.geometry_bits(), new.clone()));
                                }
                                previous = [previous[1], Some(new.hulls_location())];
                            }
                            (Err(old), Err(new)) => assert_eq!(old.to_string(), new.to_string()),
                            (old, new) => panic!("model {model} {solids}: {:?} vs {:?}", old.is_ok(), new.is_ok()),
                        }
                    }
                    // A slot built for another mask takes Collider::model.
                    if let (Ok(old), Ok(new)) = (Collider::model(&map, model, base, rotation, !solids),
                                                 Collider::model_from(&map, model, base, rotation, !solids, &mut slot)) {
                        assert_eq!(old.geometry_bits(), new.geometry_bits());
                    }
                }
                for (bits, collider) in &held {
                    assert_eq!(*bits, collider.geometry_bits(), "a held placement changed");
                }
            }
        }
        assert!(placed > 1000 && refills > 100, "{placed} {refills}");
    }
    // Independently recover the reference hull vertices from its world planes.
    fn vertices(planes: &[Plane]) -> Vec<Vec3> {
        let mut points = Vec::<Vec3>::new();
        for (i, a) in planes.iter().enumerate() {
            for (j, b) in planes.iter().enumerate().skip(i + 1) {
                for c in &planes[j + 1..] {
                    let det = a.normal.dot(b.normal.cross(c.normal));
                    if det.abs() < 0.00001 {
                        continue;
                    }
                    let p = (a.distance * b.normal.cross(c.normal)
                        + b.distance * c.normal.cross(a.normal)
                        + c.distance * a.normal.cross(b.normal))
                        / det;
                    if p.is_finite()
                        && planes.iter().all(|a| a.normal.dot(p) <= a.distance + 0.01)
                        && !points.iter().any(|a| a.distance_squared(p) < 0.0001)
                    {
                        points.push(p);
                    }
                }
            }
        }
        points
    }
    fn near(a: Vec3, b: Vec3) {
        assert!((a - b).abs().max_element() <= 1e-3, "{a:?} != {b:?}");
    }
    fn same_trace(a: Trace, b: Trace) {
        assert_eq!(a.start_solid, b.start_solid);
        assert_eq!(a.all_solid, b.all_solid);
        assert!((a.fraction - b.fraction).abs() <= 1e-3, "{a:?} != {b:?}");
        near(a.normal, b.normal);
    }
    fn trace_bits(t: Trace) -> [u32; 6] {
        [
            t.fraction.to_bits(),
            t.normal.x.to_bits(),
            t.normal.y.to_bits(),
            t.normal.z.to_bits(),
            u32::from(t.start_solid),
            u32::from(t.all_solid),
        ]
    }
    #[test]
    fn eager_orientation_cache_is_bitwise_exact_across_pose_sequences() {
        let map = brush_map();
        let mut comparisons = 0;
        for model in 0..map.models.len() {
            let shape = Template::brush_model(&map, model).unwrap();
            // Cold rotation, unchanged rotation with translation, and return to
            // an earlier translation. Each next pose also invalidates rotation.
            for (base, rotation) in poses() {
                for origin in [
                    base,
                    base + vec3(0.003, -0.125, 1.),
                    base + Vec3::splat(100.),
                    base,
                ] {
                    // Geometry::at is the unchanged 8de8940 eager algorithm.
                    let reference = Collider::from_hulls(shape.geometry.at(origin, rotation));
                    let cached = shape.at_eager(origin, rotation);
                    assert_eq!(reference.geometry_bits(), cached.geometry_bits());
                    let repeated = shape.at_eager(origin, rotation);
                    assert!(std::sync::Arc::ptr_eq(&cached.hulls, &repeated.hulls));
                    assert_eq!(reference.geometry_bits(), repeated.geometry_bits());
                    for half in [Vec3::ZERO, Vec3::ONE, PLAYER_HALF] {
                        for x in -4..=4 {
                            for y in -4..=4 {
                                let offset = vec3(x as f32 * 25., y as f32 * 25., 0.);
                                for delta in [
                                    Vec3::Z * 150.,
                                    Vec3::X * 150.,
                                    vec3(120., -90., 100.),
                                    Vec3::ZERO,
                                ] {
                                    let start = origin + offset + delta;
                                    let end = origin + offset - delta;
                                    assert_eq!(
                                        trace_bits(reference.trace(start, end, half)),
                                        trace_bits(cached.trace(start, end, half))
                                    );
                                    comparisons += 1;
                                }
                            }
                        }
                    }
                }
            }
            // Very small rotations, adjacent f32 quarters, signed zero and
            // equivalent quaternion signs must not use an approximate key.
            let quarter = std::f32::consts::FRAC_PI_2;
            for angle in [
                0.,
                -0.,
                1e-6,
                1e-5,
                0.0001,
                f32::from_bits(quarter.to_bits() - 1),
                quarter,
                f32::from_bits(quarter.to_bits() + 1),
            ] {
                let q = Quat::from_rotation_y(angle);
                for rotation in [q, -q, q] {
                    for origin in [vec3(-4188., 6004., 32.03125), Vec3::ZERO] {
                        let reference = Collider::from_hulls(shape.geometry.at(origin, rotation));
                        let cached = shape.at_eager(origin, rotation);
                        assert_eq!(reference.geometry_bits(), cached.geometry_bits());
                    }
                }
            }
        }
        assert_eq!(comparisons, 209_952);
    }
    #[test]
    fn eager_cache_preserves_skin_sensitive_redundant_tetrahedron_bevel() {
        let source = [
            Plane {
                normal: -Vec3::X,
                distance: 0.,
            },
            Plane {
                normal: -Vec3::Y,
                distance: 0.,
            },
            Plane {
                normal: -Vec3::Z,
                distance: 0.,
            },
            Plane {
                normal: Vec3::ONE.normalize(),
                distance: 1. / 3_f32.sqrt(),
            },
        ];
        let shape = Template::from_parts(vec![Convex::new(&source).unwrap()], Vec::new());
        let normal = -vec3(1., 1., 0.).normalize();
        for origin in [Vec3::ZERO, vec3(-4188., 6004., 32.03125), Vec3::ZERO] {
            let old = Collider::from_hulls(shape.geometry.at(origin, Quat::IDENTITY));
            let new = shape.at_eager(origin, Quat::IDENTITY);
            assert_eq!(old.geometry_bits(), new.geometry_bits());
            let start = origin + vec3(-0.25, -0.25, 0.25);
            let end = origin + vec3(0.25, 0.25, 0.25);
            let t = new.trace(start, end, Vec3::ZERO);
            assert_eq!(trace_bits(old.trace(start, end, Vec3::ZERO)), trace_bits(t));
            assert!(t.normal.distance_squared(normal) < 1e-10);
            if origin == Vec3::ZERO {
                assert!((t.fraction - (0.5 - SKIN / (0.5 * 2_f32.sqrt()))).abs() < 1e-6);
                let mut reduced = old.hulls().to_vec();
                reduced[0]
                    .planes
                    .retain(|p| p.normal.distance_squared(normal) >= 1e-10);
                let reduced = Collider::from_hulls(reduced).trace(start, end, Vec3::ZERO);
                assert_ne!(trace_bits(t), trace_bits(reduced));
            }
        }
    }
    #[test]
    fn eager_brush_model_matches_legacy_planes_bounds_and_vertices() {
        let map = brush_map();
        for model in 0..map.models.len() {
            let shape = Template::brush_model(&map, model).unwrap();
            for (origin, rotation) in poses() {
                let old = Collider::model(&map, model, origin, rotation, true).unwrap();
                let new = shape.at_eager(origin, rotation);
                assert!(new.lazy.is_none());
                assert_eq!(old.bounds.is_some(), new.bounds.is_some());
                if let (Some(a), Some(b)) = (old.bounds, new.bounds) {
                    near(a.min, b.min);
                    near(a.max, b.max);
                }
                assert_eq!(old.hulls().len(), new.hulls().len());
                for (a, b) in old.hulls().iter().zip(new.hulls()) {
                    near(a.bounds.min, b.bounds.min);
                    near(a.bounds.max, b.bounds.max);
                    assert_eq!(a.planes.len(), b.planes.len());
                    for (p, q) in a.planes.iter().zip(&b.planes) {
                        near(p.normal, q.normal);
                        assert!((p.distance - q.distance).abs() <= 1e-3);
                    }
                    let a = vertices(&a.planes);
                    let b = vertices(&b.planes);
                    assert_eq!(a.len(), b.len());
                    for (a, b) in a.into_iter().zip(b) {
                        near(a, b);
                    }
                }
                for brush in &shape.geometry.brushes {
                    let reference = vertices(&brush.source);
                    assert_eq!(reference.len(), brush.vertices.len());
                    for (a, b) in reference.into_iter().zip(&brush.vertices) {
                        near(origin + rotation * a, origin + rotation * *b);
                    }
                }
            }
        }
    }
    fn assert_model_bits_at_fan_poses(map: &Bsp, model: usize, base: Vec3, axis: Vec3) {
        let shape = Template::brush_model(map, model).unwrap();
        // 49 distinct poses per model; repeat each pose and revisit each rotation
        // with changed origins to exercise both cache keys and scratch reuse.
        for degrees in [0.0_f32, 0.0001, 30., 90., 179.99, 270., 359.99] {
            let rotation = Quat::from_axis_angle(axis, degrees.to_radians());
            for offset in [Vec3::ZERO, Vec3::X, -Vec3::Y, Vec3::Z * 0.03125,
                vec3(-4188., 6004., 32.03125), vec3(400., -200., 50.), Vec3::splat(-0.125)] {
                let origin = base + offset;
                let old = Collider::model(map, model, origin, rotation, true).unwrap();
                let expected = old.geometry_bits();
                let lazy = shape.at(origin, rotation);
                for offset in [Vec3::ZERO, Vec3::X * 10., Vec3::Y * 50., Vec3::Z * 200., Vec3::splat(500.)] {
                    let center = origin + offset;
                    for delta in [Vec3::ZERO, Vec3::Z * 80., vec3(120., -90., 100.)] {
                        assert_eq!(trace_bits(old.trace(center + delta, center - delta, PLAYER_HALF)),
                            trace_bits(lazy.trace(center + delta, center - delta, PLAYER_HALF)));
                    }
                }
                // Template::at uses Convex::at, whereas the legacy collider uses
                // Hull::transformed. Trace equality alone cannot prove identical
                // bevel planes or hull bounds. Compare their ordered bits too;
                // only the lazy collider's outer broadphase box is conservative.
                let hull_bits = |collider: &Collider| {
                    collider.hulls().iter().map(|hull| {
                        let mut bits = hull.bounds.min.to_array().map(f32::to_bits).to_vec();
                        bits.extend(hull.bounds.max.to_array().map(f32::to_bits));
                        bits.push(hull.planes.len() as u32);
                        for plane in &hull.planes {
                            bits.extend(plane.normal.to_array().map(f32::to_bits));
                            bits.push(plane.distance.to_bits());
                        }
                        bits
                    }).collect::<Vec<_>>()
                };
                assert_eq!(hull_bits(&lazy), hull_bits(&old),
                    "lazy hull bits: model {model}, axis {axis:?}, {degrees}, {origin:?}");
                assert_eq!(expected, shape.at_eager(origin, rotation).geometry_bits(), "model {model}, {degrees}, {origin:?}");
                assert_eq!(expected, shape.at_eager(origin, rotation).geometry_bits());
            }
        }
    }
    #[test]
    fn eager_fan_fixture_matches_collider_model_bit_for_bit() {
        let map = brush_map();
        for model in 0..map.models.len() {
            for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                assert_model_bits_at_fan_poses(&map, model, Vec3::ZERO, axis);
            }
        }
    }
    #[test]
    #[ignore = "requires user-supplied archives via LOOKING_GLASS_TEST_DATA"]
    fn tower2_fan_models_match_collider_model_bit_for_bit() {
        let data = std::env::var_os("LOOKING_GLASS_TEST_DATA").expect("set LOOKING_GLASS_TEST_DATA to the absolute base path");
        assert!(std::path::Path::new(&data).is_absolute());
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&data)).unwrap();
        let map = Bsp::parse(&assets.read("maps/tower2.bsp").unwrap()).unwrap();
        for (i, axis) in [Vec3::X, Vec3::X, Vec3::Z, Vec3::Y, Vec3::Z].into_iter().enumerate() {
            let name = format!("fan{:02}", i + 1);
            let entity = map.entities.iter().find(|e| e.get("targetname") == Some(&name)).unwrap();
            let model = entity["model"].trim_start_matches('*').parse().unwrap();
            let base = crate::interaction::vector(&entity["origin"]).unwrap();
            assert_model_bits_at_fan_poses(&map, model, base, axis);
        }
    }
    #[test]
    fn eager_brush_model_matches_legacy_sweeps_and_rider_contacts() {
        let map = brush_map();
        let mut hits = 0;
        let mut solids = 0;
        let mut riders = 0;
        for model in 0..map.models.len() {
            let shape = Template::brush_model(&map, model).unwrap();
            for (origin, rotation) in poses() {
                let old = Collider::model(&map, model, origin, rotation, true).unwrap();
                let new = shape.at_eager(origin, rotation);
                for half in [Vec3::ZERO, Vec3::ONE, PLAYER_HALF] {
                    for x in -4..=4 {
                        for y in -4..=4 {
                            let offset = vec3(x as f32 * 25., y as f32 * 25., 0.);
                            for delta in [
                                Vec3::Z * 150.,
                                Vec3::X * 150.,
                                vec3(120., -90., 100.),
                                Vec3::ZERO,
                            ] {
                                let start = origin + offset + delta;
                                let end = origin + offset - delta;
                                let a = old.trace(start, end, half);
                                let b = new.trace(start, end, half);
                                hits += usize::from(a.fraction < 1.);
                                solids += usize::from(a.start_solid);
                                same_trace(a, b);
                                assert_eq!(
                                    old.touches(start, end, half),
                                    new.touches(start, end, half)
                                );
                            }
                            let feet = origin + offset + Vec3::Z * 5.;
                            let a = old.rider_feet(feet);
                            let b = new.rider_feet(feet);
                            assert_eq!(a.is_some(), b.is_some());
                            if let (Some((a, n)), Some((b, m))) = (a, b) {
                                riders += 1;
                                near(a, b);
                                near(n, m);
                            }
                        }
                    }
                }
                let mut a = World::fixture(&[]);
                let mut b = World::fixture(&[]);
                a.set_dynamic(vec![old]);
                b.set_dynamic(vec![new]);
                for x in -4..=4 {
                    let feet = origin + vec3(x as f32 * 25., 0., 80.);
                    same_trace(
                        a.body_trace(feet, feet - Vec3::Z * 160.),
                        b.body_trace(feet, feet - Vec3::Z * 160.),
                    );
                    assert_eq!(a.body_clear(feet), b.body_clear(feet));
                }
            }
        }
        assert!(hits > 0 && solids > 0 && riders > 0);
    }
    #[test]
    fn cached_convex_keeps_separating_planes_after_rotation() {
        let source = World::box_hulls(&[(vec3(-80., -12., -5.), vec3(80., 12., 5.))])
            .remove(0)
            .planes;
        let cached = Convex::new(&source).unwrap();
        for angle in [0., 0.31, 1.2, 2.5] {
            let rotation = Quat::from_rotation_z(angle) * Quat::from_rotation_y(0.2);
            let origin = vec3(400., -200., 50.);
            let a = Collider::from_hulls(vec![cached.at(origin, rotation)]);
            let b =
                Collider::from_hulls(vec![Hull::transformed(&source, origin, rotation).unwrap()]);
            for x in -12..=12 {
                for y in -12..=12 {
                    let start = origin + vec3(x as f32 * 10., y as f32 * 10., 100.);
                    let end = start - Vec3::Z * 200.;
                    let p = a.trace(start, end, PLAYER_HALF);
                    let q = b.trace(start, end, PLAYER_HALF);
                    assert_eq!(p.start_solid, q.start_solid);
                    assert!((p.fraction - q.fraction).abs() < 1e-5);
                }
            }
        }
    }
    #[test]
    fn patch_only_template_has_rotated_support_and_empty_outside() {
        let t = Template::from_parts(
            vec![],
            vec![[vec3(-60., -60., 0.), vec3(60., -60., 0.), vec3(0., 60., 0.)]],
        );
        let c = t.at(vec3(20., 30., 40.), Quat::from_rotation_y(0.3));
        assert!(c.lazy.as_ref().unwrap().hulls.get().is_none());
        assert!(!c.touches(vec3(300., 30., 40.), vec3(300., 30., 40.), PLAYER_HALF));
        assert!(c.lazy.as_ref().unwrap().hulls.get().is_none());
        let hit = c.trace(vec3(20., 30., 140.), vec3(20., 30., -60.), Vec3::ONE);
        assert!(hit.fraction < 1. && hit.normal.z > 0.9);
        assert!(!c.touches(vec3(300., 30., 40.), vec3(300., 30., 40.), PLAYER_HALF));
    }
    #[test]
    fn lazy_shapes_preserve_exact_sweeps_membership_and_clone_cache() {
        let source = World::box_hulls(&[(vec3(-70., -15., -8.), vec3(70., 15., 8.))])
            .remove(0)
            .planes;
        let t = Template::from_parts(
            vec![Convex::new(&source).unwrap()],
            vec![[
                vec3(-60., -80., 20.),
                vec3(60., -80., 20.),
                vec3(0., -20., 20.),
            ]],
        );
        for angle in [0., 0.3, 1.2, 2.5] {
            let rotation = Quat::from_rotation_z(angle) * Quat::from_rotation_y(0.2);
            let origin = vec3(400., -200., 50.);
            let lazy = t.at(origin, rotation);
            let clone = lazy.clone();
            let eager = Collider::from_hulls(t.geometry.at(origin, rotation));
            assert!(clone.lazy.as_ref().unwrap().hulls.get().is_none());
            for x in -12..=12 {
                for y in -12..=12 {
                    let start = origin + vec3(x as f32 * 10., y as f32 * 10., 100.);
                    let end = start - Vec3::Z * 200.;
                    let a = lazy.trace(start, end, PLAYER_HALF);
                    let b = eager.trace(start, end, PLAYER_HALF);
                    assert_eq!(a.start_solid, b.start_solid);
                    assert_eq!(a.fraction, b.fraction);
                    assert_eq!(
                        lazy.contains(start - Vec3::Z * 100.),
                        eager.contains(start - Vec3::Z * 100.)
                    );
                }
            }
            assert!(clone.lazy.as_ref().unwrap().hulls.get().is_some());
            assert_eq!(lazy.interior_point(), eager.interior_point());
        }
    }
}

#[cfg(test)]
mod mesh_tests {
    use super::*;
    fn bits(c: &Collider) -> Vec<u32> {
        c.hulls().iter().flat_map(|h| {
            h.bounds.min.to_array().into_iter().chain(h.bounds.max.to_array())
                .chain(h.planes.iter().flat_map(|p| p.normal.to_array().into_iter().chain([p.distance])))
                .map(f32::to_bits).collect::<Vec<_>>()
        }).collect()
    }
    #[test]
    fn template_clones_share_both_placement_caches() {
        use std::sync::Arc;
        let template = Arc::new(Template::triangles(&[[Vec3::ZERO, Vec3::X, Vec3::Y]]));
        let other = Arc::clone(&template);
        let a = template.at_eager(Vec3::ZERO, Quat::IDENTITY);
        let b = other.at_eager(Vec3::ZERO, Quat::IDENTITY);
        assert!(Arc::ptr_eq(&a.hulls, &b.hulls));
        let a = template.at_reused(Vec3::ZERO, Quat::IDENTITY);
        let b = other.at_reused(Vec3::ZERO, Quat::IDENTITY);
        assert!(Arc::ptr_eq(a.lazy.as_ref().unwrap(), b.lazy.as_ref().unwrap()));
    }

    #[test]
    fn indexed_mesh_placements_preserve_world_hull_bits_and_contacts() {
        let t = vec![
            [Vec3::ZERO, Vec3::X * 40., Vec3::Y * 30.],
            [Vec3::ZERO, Vec3::Y * 30., Vec3::Z * 20.],
            [Vec3::ONE; 3],
            [vec3(-2., 0.01, 1.), vec3(1., 0., -3.), vec3(4., 2., 0.)],
        ];
        let template = Template::triangles(&t);
        for i in 0..41 {
            let origin = vec3(i as f32 * 90.1 - 2000., -17.21, 100.31);
            let rotation = Quat::from_euler(macroquad::prelude::EulerRot::XYZ, i as f32 * 0.23, 0.17, -0.39);
            let legacy = Collider::triangles(&t, origin, rotation);
            let cached = template.at_reused(origin, rotation);
            assert_eq!(bits(&legacy), bits(&cached), "pose {i}");
            let again = template.at_reused(origin, rotation);
            assert!(std::sync::Arc::ptr_eq(cached.lazy.as_ref().unwrap(), again.lazy.as_ref().unwrap()));
            for j in 0..25 {
                let start = origin + vec3(j as f32 * 5. - 60., -55., 70.);
                let end = origin + vec3(15., 40., -30.);
                let a = legacy.trace(start, end, PLAYER_HALF);
                let b = cached.trace(start, end, PLAYER_HALF);
                assert_eq!(a.fraction.to_bits(), b.fraction.to_bits());
                assert_eq!(a.normal, b.normal);
                assert_eq!((a.start_solid, a.all_solid), (b.start_solid, b.all_solid));
            }
        }
    }
}
