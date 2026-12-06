//! Clipped fixed-capacity world marks (`DR-19`, retail `cg_marks 1`, cgame
//! `0x3001e030`). One pool owns every mark fragment: decal quads are projected
//! and clipped against brush planes at spawn, fade over their lifetime and are
//! evicted deterministically from a fixed ring when the pool is full. The pool
//! never allocates in steady state: fragments and image names reuse their
//! storage, and a full ring overwrites the oldest slot in place.
// The pool is ingested by the Phase 2 merge's viewer hooks; until then only
// the tests construct it, so the API is dead code in shipped builds.
#![cfg_attr(not(test), allow(dead_code))]
use macroquad::prelude::*;

/// Retail default capacity of the mark pool, host side.
pub const HOST_MARK_CAPACITY: usize = 256;
/// Retail default capacity of the mark pool, Vita side.
pub const VITA_MARK_CAPACITY: usize = 64;
/// The world-unit offset along the face normal that keeps a mark out of the
/// surface it lies on.
pub const MARK_SURFACE_OFFSET: f32 = 0.25;
/// A clipped fragment never needs more vertices than a quad grown by the
/// bounding planes of its face and one neighbouring face.
const MAX_VERTICES: usize = 8;

/// The platform default capacity.
pub const fn mark_capacity() -> usize {
    if cfg!(target_os = "vita") {
        VITA_MARK_CAPACITY
    } else {
        HOST_MARK_CAPACITY
    }
}

/// One face a mark can lie on. `clips` are the planes that bound the fragment
/// on this face, in the keep-side form `normal . p + distance >= 0`; for a
/// corner they are the shared edge planes of the neighbouring faces.
#[derive(Clone, Copy)]
pub struct Face<'a> {
    /// Outward unit normal of the face plane.
    pub normal: Vec3,
    /// Any point on the face plane.
    pub point: Vec3,
    /// The surface rejects marks (retail `nomarks`).
    pub no_mark: bool,
    /// Bounding planes that clip this face's fragment.
    pub clips: &'a [(Vec3, f32)],
}

/// One ingested contact: the impact a mark is projected from.
#[derive(Clone, Copy)]
pub struct Contact<'a> {
    /// World impact point.
    pub point: Vec3,
    /// Faces the mark can lie on; the first is the impacted face.
    pub faces: &'a [Face<'a>],
    /// Mark radius in world units.
    pub radius: f32,
    /// Mark colour tint.
    pub color: [f32; 3],
    /// Straight alpha at birth; the fragment fades over its lifetime.
    pub alpha: f32,
    /// Lifetime in seconds.
    pub life: f32,
    /// Mark image or shader name.
    pub image: &'a str,
    /// Actors never take world marks.
    pub actor: bool,
}

/// One clipped mark fragment, ready for a renderer to draw as a polygon.
pub struct Decal {
    vertices: [Vec3; MAX_VERTICES],
    uvs: [Vec2; MAX_VERTICES],
    vertex_count: u8,
    /// Outward normal of the face the fragment lies on.
    pub normal: Vec3,
    pub color: [f32; 3],
    alpha: f32,
    age: f32,
    life: f32,
    image: String,
    next: usize,
}

const NONE: usize = usize::MAX;

impl Decal {
    /// The clipped polygon, offset above its face.
    pub fn vertices(&self) -> &[Vec3] {
        &self.vertices[..self.vertex_count as usize]
    }
    /// Texture coordinates of the clipped polygon.
    pub fn uvs(&self) -> &[Vec2] {
        &self.uvs[..self.vertex_count as usize]
    }
    /// The mark image or shader name this fragment was spawned with.
    pub fn image(&self) -> &str {
        &self.image
    }
    /// Remaining lifetime in seconds; zero once the mark has expired.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn remaining(&self) -> f32 {
        (self.life - self.age).max(0.)
    }
    /// Straight alpha faded linearly over the fragment's lifetime.
    pub fn alpha(&self) -> f32 {
        if self.life <= 0. {
            return 0.;
        }
        (self.alpha * (1. - self.age / self.life)).clamp(0., 1.)
    }
    fn alive(&self) -> bool {
        self.age < self.life
    }
}

/// Iterator over live marks in strict oldest-first birth order.
struct ActiveIter<'a> {
    entries: &'a [Decal],
    cur: usize,
}

impl<'a> Iterator for ActiveIter<'a> {
    type Item = &'a Decal;
    fn next(&mut self) -> Option<Self::Item> {
        while self.cur != NONE {
            let idx = self.cur;
            let d = &self.entries[idx];
            self.cur = d.next;
            if d.vertex_count > 0 && d.alive() {
                return Some(d);
            }
        }
        None
    }
}

/// A fixed-capacity pool of clipped world marks with O(1) free-slot reuse and
/// oldest-first eviction when full.
pub struct DecalPool {
    entries: Box<[Decal]>,
    head: usize,
    tail: usize,
    free: usize,
    alive: usize,
    enabled: bool,
}

impl Default for DecalPool {
    fn default() -> Self {
        Self::new()
    }
}

impl DecalPool {
    /// The retail `cg_marks 1` default pool for this platform.
    pub fn new() -> Self {
        Self::with_capacity(mark_capacity())
    }
    /// A pool with an explicit capacity. Zero is a valid empty pool.
    pub fn with_capacity(capacity: usize) -> Self {
        let mut entries = Vec::with_capacity(capacity);
        for i in 0..capacity {
            entries.push(Decal {
                vertices: [Vec3::ZERO; MAX_VERTICES],
                uvs: [Vec2::ZERO; MAX_VERTICES],
                vertex_count: 0,
                normal: Vec3::ZERO,
                color: [1.; 3],
                alpha: 0.,
                age: 0.,
                life: 0.,
                image: String::new(),
                next: if i + 1 < capacity { i + 1 } else { NONE },
            });
        }
        Self {
            entries: entries.into_boxed_slice(),
            head: NONE,
            tail: NONE,
            free: if capacity > 0 { 0 } else { NONE },
            alive: 0,
            enabled: true,
        }
    }
    /// Retail `cg_marks`: a disabled pool releases every contact.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    /// Whether the pool accepts new marks.
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// Number of live fragments in the pool.
    pub fn len(&self) -> usize {
        self.alive
    }
    /// True when no live fragment remains.
    pub fn is_empty(&self) -> bool {
        self.alive == 0
    }
    /// Every live fragment, oldest first.
    pub fn active(&self) -> impl Iterator<Item = &Decal> {
        ActiveIter { entries: &self.entries, cur: self.head }
    }
    /// Expire every fragment immediately.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn clear(&mut self) {
        let n = self.entries.len();
        for (i, d) in self.entries.iter_mut().enumerate() {
            d.vertex_count = 0;
            d.age = 0.;
            d.life = 0.;
            d.next = if i + 1 < n { i + 1 } else { NONE };
        }
        self.head = NONE;
        self.tail = NONE;
        self.free = if n > 0 { 0 } else { NONE };
        self.alive = 0;
    }
    /// Advance every fragment's lifetime. Expired fragments return to the free
    /// list without moving any storage.
    pub fn update(&mut self, dt: f32) {
        if !(dt > 0.) || !dt.is_finite() {
            return;
        }
        let mut alive = 0;
        let mut prev = NONE;
        let mut cur = self.head;
        while cur != NONE {
            let next = self.entries[cur].next;
            let d = &mut self.entries[cur];
            d.age += dt;
            if d.vertex_count > 0 && d.alive() {
                alive += 1;
                prev = cur;
            } else {
                d.vertex_count = 0;
                if prev == NONE {
                    self.head = next;
                } else {
                    self.entries[prev].next = next;
                }
                if self.tail == cur {
                    self.tail = prev;
                }
                self.entries[cur].next = self.free;
                self.free = cur;
            }
            cur = next;
        }
        self.alive = alive;
    }
    /// Ingest one contact, clipping the projected decal quad against the
    /// bounding planes of every eligible face. Returns the number of fragments
    /// stored; a rejected contact stores nothing.
    pub fn spawn_from_contact(&mut self, contact: &Contact) -> usize {
        if !self.enabled
            || contact.actor
            || !(contact.life > 0.)
            || !contact.life.is_finite()
            || !(contact.radius > 0.)
            || !contact.radius.is_finite()
            || contact.faces.is_empty()
            || contact.faces[0].no_mark
            || self.entries.is_empty()
        {
            return 0;
        }
        let mut stored = 0;
        for face in contact.faces {
            if face.no_mark {
                continue;
            }
            let Some(fragment) = clip_fragment(contact, face) else { continue };
            let index = if self.free != NONE {
                let idx = self.free;
                self.free = self.entries[idx].next;
                idx
            } else {
                // Every slot is live: evict the oldest fragment from the head.
                let idx = self.head;
                self.head = self.entries[idx].next;
                if self.head == NONE {
                    self.tail = NONE;
                }
                self.alive = self.alive.saturating_sub(1);
                idx
            };
            let slot = &mut self.entries[index];
            slot.vertices = fragment.vertices;
            slot.uvs = fragment.uvs;
            slot.vertex_count = fragment.vertex_count;
            slot.normal = face.normal;
            slot.color = contact.color;
            slot.alpha = contact.alpha.clamp(0., 1.);
            slot.age = 0.;
            slot.life = contact.life;
            slot.image.clear();
            slot.image.push_str(contact.image);
            slot.next = NONE;
            if self.tail == NONE {
                self.head = index;
                self.tail = index;
            } else {
                self.entries[self.tail].next = index;
                self.tail = index;
            }
            self.alive += 1;
            stored += 1;
        }
        stored
    }
}

struct Fragment {
    vertices: [Vec3; MAX_VERTICES],
    uvs: [Vec2; MAX_VERTICES],
    vertex_count: u8,
}

/// Project the contact's decal quad onto one face and clip it against that
/// face's bounding planes. The fragment is offset along the face normal so it
/// never z-fights with the surface it lies on.
fn clip_fragment(contact: &Contact, face: &Face) -> Option<Fragment> {
    let normal = face.normal.normalize_or_zero();
    if normal.length_squared() < 0.5 {
        return None;
    }
    let signed_dist = (contact.point - face.point).dot(normal);
    if !signed_dist.is_finite() || signed_dist.abs() > contact.radius {
        return None;
    }
    // Centre: the impact projected onto this face's plane.
    let center = contact.point - normal * signed_dist;
    // The quad's axes lie in the face plane; winding is CCW about +normal.
    let right = normal.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
    let up = normal.cross(right);
    let radius = contact.radius;
    let mut polygon = [Vec3::ZERO; MAX_VERTICES];
    polygon[..4].copy_from_slice(&[
        center - right * radius - up * radius,
        center + right * radius - up * radius,
        center + right * radius + up * radius,
        center - right * radius + up * radius,
    ]);
    let mut count = 4;
    for &(raw_normal, raw_distance) in face.clips {
        let len = raw_normal.length();
        if !len.is_finite() || len < 1e-6 {
            continue;
        }
        let plane_normal = raw_normal / len;
        let distance = raw_distance / len;
        // Sutherland-Hodgman against one keep-side plane; the convex polygon
        // grows by at most one vertex per cut.
        let mut next = [Vec3::ZERO; MAX_VERTICES];
        let mut next_count = 0;
        for i in 0..count {
            let current = polygon[i];
            let previous = polygon[(i + count - 1) % count];
            let inside = |p: Vec3| plane_normal.dot(p) + distance >= 0.;
            if inside(current) {
                if !inside(previous) {
                    let edge = current - previous;
                    let denominator = plane_normal.dot(edge);
                    if denominator.abs() > 1e-8 {
                        let t = -(plane_normal.dot(previous) + distance) / denominator;
                        if next_count >= MAX_VERTICES {
                            return None;
                        }
                        next[next_count] = previous + edge * t;
                        next_count += 1;
                    }
                }
                if next_count >= MAX_VERTICES {
                    return None;
                }
                next[next_count] = current;
                next_count += 1;
            } else if inside(previous) {
                let edge = current - previous;
                let denominator = plane_normal.dot(edge);
                if denominator.abs() > 1e-8 {
                    let t = -(plane_normal.dot(previous) + distance) / denominator;
                    if next_count >= MAX_VERTICES {
                        return None;
                    }
                    next[next_count] = previous + edge * t;
                    next_count += 1;
                }
            }
        }
        if next_count < 3 {
            return None;
        }
        polygon = next;
        count = next_count;
    }
    if count < 3 {
        return None;
    }
    // Offset off the face, along its outward normal, to avoid z-fighting.
    let mut vertices = [Vec3::ZERO; MAX_VERTICES];
    let mut uvs = [Vec2::ZERO; MAX_VERTICES];
    for (i, vertex) in polygon[..count].iter().enumerate() {
        vertices[i] = *vertex + normal * MARK_SURFACE_OFFSET;
        uvs[i] = vec2(
            0.5 + (*vertex - center).dot(right) / (2. * radius),
            0.5 + (*vertex - center).dot(up) / (2. * radius),
        );
    }
    Some(Fragment { vertices, uvs, vertex_count: count as u8 })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wall in the x = 0 plane facing +X, bounded below by the floor plane
    /// z = 0 (keep z >= 0).
    fn wall() -> Face<'static> {
        Face { normal: Vec3::X, point: Vec3::ZERO, no_mark: false, clips: &[(Vec3::Z, 0.)] }
    }
    fn contact_with<'a>(faces: &'a [Face<'a>]) -> Contact<'a> {
        Contact {
            point: vec3(0., 0., 64.),
            faces,
            radius: 8.,
            color: [0.5, 0.1, 0.1],
            alpha: 0.9,
            life: 10.,
            image: "blood",
            actor: false,
        }
    }
    fn pool() -> DecalPool {
        DecalPool::with_capacity(8)
    }

    #[test]
    fn flat_wall_mark_projects_clips_and_offsets_cleanly() {
        let mut pool = pool();
        let faces = [wall()];
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 1);
        let d = pool.active().next().unwrap();
        assert_eq!(d.vertices().len(), 4);
        assert_eq!(d.image(), "blood");
        assert!((d.alpha() - 0.9).abs() < 1e-6);
        // The fragment lies on the wall plane, offset along its normal.
        for v in d.vertices() {
            assert!((v.x - MARK_SURFACE_OFFSET).abs() < 1e-5, "offset off the face");
            assert!(v.z >= -1e-5, "clipped to the floor bound");
        }
        // The uv quad spans the projected disc.
        let us: Vec<f32> = d.uvs().iter().map(|uv| uv.x).collect();
        assert!(us.iter().any(|u| *u < 0.5) && us.iter().any(|u| *u > 0.5));
    }

    #[test]
    fn corner_contact_spans_two_faces_clipped_at_the_shared_edge() {
        let mut pool = pool();
        // Wall x = 0 facing +X (keep y >= 0 towards the corner) and wall
        // y = 0 facing +Y (keep x >= 0): a mark near the shared edge shows on
        // both faces, each fragment cut at the edge.
        let faces = [
            Face { normal: Vec3::X, point: Vec3::ZERO, no_mark: false, clips: &[(Vec3::Y, 0.)] },
            Face { normal: Vec3::Y, point: Vec3::ZERO, no_mark: false, clips: &[(Vec3::X, 0.)] },
        ];
        let mut contact = contact_with(&faces);
        contact.point = vec3(0., 4., 32.);
        assert_eq!(pool.spawn_from_contact(&contact), 2);
        let fragments: Vec<_> = pool.active().collect();
        assert_eq!(fragments.len(), 2);
        for (d, keep) in fragments.iter().zip([Vec3::Y, Vec3::X]) {
            for v in d.vertices() {
                assert!(keep.dot(*v) >= -1e-5, "no vertex past the shared edge");
            }
        }
        let on_wall_x: Vec<_> = fragments
            .iter()
            .filter(|d| d.normal == Vec3::X)
            .collect();
        assert_eq!(on_wall_x.len(), 1, "one fragment per face");
        let on_wall_y: Vec<_> = fragments
            .iter()
            .filter(|d| d.normal == Vec3::Y)
            .collect();
        assert_eq!(on_wall_y.len(), 1);
        // Each fragment stays on its own plane, offset along its own normal.
        for v in on_wall_x[0].vertices() {
            assert!((v.x - MARK_SURFACE_OFFSET).abs() < 1e-5);
            assert!(v.y >= -1e-5);
        }
        for v in on_wall_y[0].vertices() {
            assert!((v.y - MARK_SURFACE_OFFSET).abs() < 1e-5);
            assert!(v.x >= -1e-5);
        }
        // Every clipped fragment must stay convex with consistent CCW winding
        // about its outward face normal and positive area (no bow-tie crossings).
        let check_convex = |d: &Decal, expected_area: f32| {
            let verts = d.vertices();
            assert!(verts.len() >= 3);
            let mut area2 = 0f32;
            for i in 0..verts.len() {
                let a = verts[i];
                let b = verts[(i + 1) % verts.len()];
                let c = verts[(i + 2) % verts.len()];
                let cross = (b - a).cross(c - b).dot(d.normal);
                assert!(cross > 1e-3, "non-convex or reversed turn: {cross} in {verts:?}");
                area2 += (b - verts[0]).cross(c - verts[0]).dot(d.normal);
            }
            // Note: fan sum over i=0..len-2 equals twice the polygon area.
            let mut fan_area2 = 0f32;
            for i in 1..verts.len() - 1 {
                fan_area2 += (verts[i] - verts[0]).cross(verts[i + 1] - verts[0]).dot(d.normal);
            }
            assert!((fan_area2 * 0.5 - expected_area).abs() < 1e-2,
                "expected area {expected_area}, got {} (sum {area2})", fan_area2 * 0.5);
        };
        // Wall X: contact y=4, r=8 clipped to y>=0 -> y in [0, 12], z in [24, 40] -> 12 * 16 = 192.
        check_convex(on_wall_x[0], 192.);
        // Wall Y: contact x=0, r=8 clipped to x>=0 -> x in [0, 8], z in [24, 40] -> 8 * 16 = 128.
        check_convex(on_wall_y[0], 128.);
    }

    #[test]
    fn active_iterates_oldest_first_after_wraparound_and_reuses_expired_slots() {
        let mut pool = DecalPool::with_capacity(4);
        let faces = [wall()];
        let spawn = |pool: &mut DecalPool, y: f32, life: f32| {
            let mut c = contact_with(&faces);
            c.point = vec3(0., y, 64.);
            c.life = life;
            assert_eq!(pool.spawn_from_contact(&c), 1);
        };
        // Mix a long-lived oldest mark with a short-lived second mark.
        spawn(&mut pool, 10., 20.);
        spawn(&mut pool, 20., 1.);
        spawn(&mut pool, 30., 20.);
        spawn(&mut pool, 40., 20.);
        // Let only y=20 expire; spawning y=50 must reuse that dead slot, NOT evict y=10.
        pool.update(2.);
        assert_eq!(pool.len(), 3);
        spawn(&mut pool, 50., 20.);
        assert_eq!(pool.len(), 4);
        let order = |pool: &DecalPool| -> Vec<i32> {
            pool.active()
                .map(|d| (d.vertices().iter().map(|v| v.y).sum::<f32>() / d.vertices().len() as f32).round() as i32)
                .collect()
        };
        assert_eq!(order(&pool), vec![10, 30, 40, 50], "expired slot reused and order preserved");
        // Now pool is full: spawning y=60 and y=70 evicts strictly oldest first (10, then 30).
        spawn(&mut pool, 60., 20.);
        spawn(&mut pool, 70., 20.);
        assert_eq!(order(&pool), vec![40, 50, 60, 70], "oldest-first order survives wraparound");
    }

    #[test]
    fn nan_inputs_and_distant_faces_are_rejected() {
        let mut pool = pool();
        let faces = [wall()];
        let mut c = contact_with(&faces);
        c.life = f32::NAN;
        assert_eq!(pool.spawn_from_contact(&c), 0);
        c.life = 10.;
        c.radius = f32::NAN;
        assert_eq!(pool.spawn_from_contact(&c), 0);
        c.radius = f32::INFINITY;
        assert_eq!(pool.spawn_from_contact(&c), 0);
        // A face further than radius from the contact point gets skipped.
        let far_faces = [
            wall(),
            Face { normal: Vec3::Y, point: vec3(0., 500., 0.), no_mark: false, clips: &[] },
        ];
        let mut c = contact_with(&far_faces);
        c.point = vec3(0., 0., 64.);
        assert_eq!(pool.spawn_from_contact(&c), 1);
        assert!(pool.active().all(|d| d.normal == Vec3::X));
    }

    #[test]
    fn no_mark_surfaces_reject_the_contact_or_the_face_fragment() {
        let mut pool = pool();
        // The impacted face rejects marks: nothing is stored at all.
        let faces = [Face { normal: Vec3::X, point: Vec3::ZERO, no_mark: true, clips: &[] }];
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 0);
        assert!(pool.is_empty());
        // An adjacent no-mark face only loses its own fragment.
        let faces = [
            wall(),
            Face { normal: Vec3::Y, point: Vec3::ZERO, no_mark: true, clips: &[] },
        ];
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 1);
        assert_eq!(pool.len(), 1);
        assert!(pool.active().all(|d| d.normal == Vec3::X));
    }

    #[test]
    fn actor_contacts_and_nonpositive_lifetimes_never_mark() {
        let mut pool = pool();
        let faces = [wall()];
        let mut contact = contact_with(&faces);
        contact.actor = true;
        assert_eq!(pool.spawn_from_contact(&contact), 0);
        contact.actor = false;
        contact.life = 0.;
        assert_eq!(pool.spawn_from_contact(&contact), 0);
        contact.life = -1.;
        assert_eq!(pool.spawn_from_contact(&contact), 0);
        contact.life = 10.;
        contact.radius = 0.;
        assert_eq!(pool.spawn_from_contact(&contact), 0);
        assert!(pool.is_empty(), "negative controls stored nothing");
    }

    #[test]
    fn a_disabled_pool_releases_contacts_like_retail_cg_marks_zero() {
        let mut pool = pool();
        pool.set_enabled(false);
        let faces = [wall()];
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 0);
        assert!(!pool.enabled());
        pool.set_enabled(true);
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 1);
    }

    #[test]
    fn a_fully_clipped_fragment_is_rejected() {
        let mut pool = pool();
        // The floor bound sits above the whole projected quad: keep z >= 1000.
        let faces = [Face { normal: Vec3::X, point: Vec3::ZERO, no_mark: false,
            clips: &[(Vec3::Z, -1000.)] }];
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 0);
        assert!(pool.is_empty());
    }

    #[test]
    fn a_full_ring_evicts_the_oldest_fragment_deterministically() {
        let mut pool = DecalPool::with_capacity(4);
        let faces = [wall()];
        // Each contact centers its fragment at y = index, so the mean vertex y
        // identifies the fragment that produced it.
        let mean_y = |pool: &DecalPool| -> Vec<f32> {
            let mut ys: Vec<f32> = pool
                .active()
                .map(|d| d.vertices().iter().map(|v| v.y).sum::<f32>() / d.vertices().len() as f32)
                .collect();
            ys.sort_by(|a, b| a.total_cmp(b));
            ys
        };
        for i in 0..5 {
            let mut contact = contact_with(&faces);
            contact.image = "mark";
            contact.point = vec3(0., i as f32, 64.);
            assert_eq!(pool.spawn_from_contact(&contact), 1);
        }
        assert_eq!(pool.len(), 4, "the fifth spawn evicted the oldest");
        assert_eq!(mean_y(&pool), vec![1., 2., 3., 4.], "the oldest fragment left first");
        // Eviction is deterministic: the next spawn replaces the same slot.
        let mut contact = contact_with(&faces);
        contact.point = vec3(0., 9., 64.);
        pool.spawn_from_contact(&contact);
        assert_eq!(pool.len(), 4);
        assert_eq!(mean_y(&pool), vec![2., 3., 4., 9.]);
    }

    #[test]
    fn fragments_fade_out_linearly_and_expire_on_update() {
        let mut pool = pool();
        let faces = [wall()];
        pool.spawn_from_contact(&contact_with(&faces));
        assert!((pool.active().next().unwrap().alpha() - 0.9).abs() < 1e-6);
        pool.update(5.);
        assert!((pool.active().next().unwrap().alpha() - 0.45).abs() < 1e-6);
        assert!((pool.active().next().unwrap().remaining() - 5.).abs() < 1e-6);
        assert_eq!(pool.len(), 1);
        pool.update(5.);
        assert!(pool.is_empty(), "the mark expired after its lifetime");
        assert_eq!(pool.len(), 0);
        // An expired slot is reused by the next contact.
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 1);
        assert_eq!(pool.len(), 1);
        // A cleared pool starts its ring over.
        pool.clear();
        assert!(pool.is_empty());
        assert_eq!(pool.spawn_from_contact(&contact_with(&faces)), 1);
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn warm_spawns_and_updates_allocate_nothing() {
        let mut pool = DecalPool::with_capacity(4);
        let faces = [wall()];
        // Warm every ring slot with the longest image name the test uses, so
        // each slot's stored image keeps its capacity through the scope.
        let mut contact = contact_with(&faces);
        contact.image = "blood_splat";
        for i in 0..8 {
            contact.point = vec3(0., i as f32, 64.);
            pool.spawn_from_contact(&contact);
            pool.update(0.01);
        }
        assert_eq!(pool.len(), 4);
        let scope = crate::kernel_alloc::Scope::begin();
        for i in 0..16 {
            contact.point = vec3(0., i as f32, 64.);
            contact.image = "blood_splat";
            assert_eq!(pool.spawn_from_contact(&contact), 1);
            pool.update(0.01);
        }
        assert_eq!(scope.finish(), 0, "steady-state spawn and update must not allocate");
    }
}
