//! World impact marks (DR-19): binds the clipped `DecalPool` to the visit's BSP brushes.
//!
//! A world impact (a projectile that hit no actor) names its point and the hit normal. The
//! marks index finds the world brush sides that face the impact (retail marks only land on
//! surfaces within 60 degrees of the projection, `dot >= 0.5`), lie within the mark radius,
//! and contain the impact inside their polygon grown by that radius. Each such side becomes
//! one `decals::Face`, clipped by the other sides of its own brush, so a mark stops at the
//! wall's edge and at an inside corner. The impacted face (best facing, nearest plane) goes
//! first, and its `nomarks`, `noimpact` or sky flag rejects the whole contact. Actor hits
//! never reach this module, and the pool rejects any contact flagged as an actor.
//!
//! Only world model 0 takes marks: movers would carry a mark off its surface.
//!
//! Every per-frame buffer is sized at bind time. Spawning, ageing and drawing a warm pool
//! allocate nothing; a map bind (load, restore) rebuilds the brush index once.
//!
//! The pool holds its map weakly and the scene unload calls `unbind`, so an outgoing
//! map's BSP is freed before the next one loads, as the transition memory rules require.
use crate::bsp::Bsp;
use crate::decals::{Contact, DecalPool, Face};
use macroquad::prelude::*;
use std::ops::Range;
use std::sync::{Arc, Weak};

/// Surface flags that refuse marks: sky (0x4), noimpact (0x10), nomarks (0x20).
const NO_MARK_FLAGS: i32 = 0x4 | 0x10 | 0x20;
/// The retail projection test: a face takes a fragment when `dot(face, impact) >= 0.5`.
const FACING: f32 = 0.5;
/// Faces one contact may mark, the impacted one included.
const MAX_FACES: usize = 4;
/// Clip planes kept per face; a box brush needs four.
const MAX_CLIPS: usize = 12;
/// Clip scratch: room for every face plus as many replaced ones.
const CLIP_SCRATCH: usize = 2 * MAX_FACES * MAX_CLIPS;
/// Fan vertices of a clipped fragment.
const FRAGMENT_VERTICES: usize = crate::decals::MAX_VERTICES;
/// Seconds a mark lives: `CG_AddMarks` (`0x3001e540`) frees a mark 10,000 ms after its
/// start and fades its alpha byte over the last 1,000 ms (`decals::Decal::alpha_byte`).
pub(crate) const LIFE: f32 = 10.;
/// Images a contact may name, loaded once with the scene art: the four stock projectile
/// `impactmarkshader` values (G0.3 4.5). Each draws with its material's first-stage blend.
pub(crate) const IMAGES: [&str; 4] = ["card_impact_decal", "markShadow", "boojum_impact_decal", "acid_splat_decal"];
/// Pending impacts kept between drains; older ones drop first. Headless runs never drain.
pub(crate) const PENDING: usize = 32;

/// One world impact waiting for the marks pool.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mark {
    pub point: Vec3,
    pub normal: Vec3,
    pub radius: f32,
    pub image: &'static str,
    /// Roll about the normal in degrees (`impactmarkorientation`); 0 takes the retail
    /// `vectoangles` basis.
    pub orientation: f32,
}

/// Bounded queue for impacts produced by the simulation before the renderer drains them.
pub(crate) fn queue(pending: &mut Vec<Mark>, mark: Mark) {
    if !crate::config_input::weapon_scorch_marks() { return; }
    if pending.len() >= PENDING { pending.remove(0); }
    pending.push(mark);
}

thread_local! {
    static ART: std::cell::RefCell<Vec<(&'static str, Texture2D, crate::materials::Blend)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Load the mark images with the scene art. A missing image leaves its marks undrawn.
pub(crate) fn load_art(assets: &mut crate::assets::Assets) -> anyhow::Result<()> {
    if !crate::config_input::weapon_scorch_marks() { return Ok(()); }
    if ART.with(|art| !art.borrow().is_empty()) { return Ok(()); }
    let specs = crate::texture::read_materials(assets)?;
    let mut loaded = Vec::with_capacity(IMAGES.len());
    for name in IMAGES {
        let Some(path) = crate::texture::resolve(assets, name, &specs) else {
            eprintln!("[lg/marks] no image for {name}; its marks stay undrawn");
            continue;
        };
        let image = match crate::texture::decode(assets, &path) {
            Ok(image) => image,
            Err(error) => {
                eprintln!("[lg/marks] {name} did not decode: {error:#}; its marks stay undrawn");
                continue;
            }
        };
        let texture = crate::texture::upload_rgba8(image.width, image.height, &image.pixels);
        texture.set_filter(FilterMode::Linear);
        loaded.push((name, texture, blend(specs.get(&name.to_ascii_lowercase()))));
    }
    ART.with(|art| *art.borrow_mut() = loaded);
    Ok(())
}
/// The draw blend of a mark shader: its first stage's `blendFunc`, alpha blend without a
/// script. `markShadow` is `GL_ZERO GL_ONE_MINUS_SRC_COLOR`, `acid_splat_decal`
/// `GL_DST_COLOR GL_ZERO`; the card and boojum decals blend by alpha.
fn blend(spec: Option<&crate::texture::MaterialSpec>) -> crate::materials::Blend {
    spec.and_then(|s| s.stages.first()).map_or(crate::materials::Blend::Alpha, |stage| stage.blend)
}
fn art(name: &str) -> Option<(Texture2D, crate::materials::Blend)> {
    ART.with(|art| art.borrow().iter().find(|(n, ..)| *n == name).map(|(_, t, b)| (t.clone(), *b)))
}

#[derive(Clone, Copy, Debug)]
struct Side { normal: Vec3, distance: f32, flags: i32 }
#[derive(Clone, Debug)]
struct Brush { min: Vec3, max: Vec3, sides: Range<usize> }

/// World brush sides of one visit, with per-brush bounds from the axial sides.
#[derive(Default)]
struct Surfaces { sides: Vec<Side>, brushes: Vec<Brush> }

impl Surfaces {
    fn from_bsp(map: &Bsp) -> Self {
        let mut s = Self::default();
        for brush in &map.brushes[map.world_brushes.clone()] {
            let sides = brush.sides.clone().map(|side| {
                let plane = map.planes[map.side_planes[side]];
                Side { normal: plane.normal, distance: plane.distance, flags: map.shaders[map.side_shaders[side]].flags }
            });
            s.push(sides);
        }
        s
    }
    fn push(&mut self, sides: impl Iterator<Item = Side>) {
        let start = self.sides.len();
        self.sides.extend(sides);
        let own = &self.sides[start..];
        // Axial sides bound the brush; an axis without one stays open.
        let (mut min, mut max) = (Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY));
        for side in own {
            for axis in 0..3 {
                if side.normal[axis] == 1. { max[axis] = max[axis].min(side.distance); }
                if side.normal[axis] == -1. { min[axis] = min[axis].max(-side.distance); }
            }
        }
        self.brushes.push(Brush { min, max, sides: start..self.sides.len() });
    }
}

/// The marks pool of the current visit and the scratch it draws through.
pub(crate) struct WorldMarks {
    pool: DecalPool,
    /// The bound visit's map. Weak, so the pool never keeps a released map alive; the
    /// handle also keeps the allocation's address from being reused by a later map.
    map: Weak<Bsp>,
    surfaces: Surfaces,
    clips: Vec<(Vec3, f32)>,
    faces: Vec<(f32, Vec3, Vec3, bool, Range<usize>)>,
    vertices: Vec<Vertex>,
    indices: Vec<u16>,
    #[cfg(feature = "vita_renderer")]
    publications: Vec<std::rc::Rc<crate::render_fx::prepared::Geometry>>,
}

impl Default for WorldMarks {
    fn default() -> Self { Self::new() }
}

impl WorldMarks {
    pub(crate) fn new() -> Self {
        let capacity = crate::decals::mark_capacity();
        Self {
            pool: DecalPool::with_capacity(capacity),
            map: Weak::new(),
            surfaces: Surfaces::default(),
            clips: Vec::with_capacity(CLIP_SCRATCH),
            faces: Vec::with_capacity(MAX_FACES),
            vertices: Vec::with_capacity(capacity * FRAGMENT_VERTICES),
            indices: Vec::with_capacity(capacity * (FRAGMENT_VERTICES - 2) * 3),
            #[cfg(feature = "vita_renderer")]
            publications: Vec::new(),
        }
    }

    /// Follow the visit's map. A new map (load, restore, reset) clears every mark and
    /// returns true.
    pub(crate) fn bind(&mut self, map: &Arc<Bsp>) -> bool {
        if self.map.strong_count() > 0 && std::ptr::eq(self.map.as_ptr(), Arc::as_ptr(map)) { return false; }
        self.pool.clear();
        self.surfaces = Surfaces::from_bsp(map);
        self.map = Arc::downgrade(map);
        true
    }

    /// Forget the visit's map: drop every mark, the brush index and the map handle. Called
    /// with `render_fx::release_scene` when a scene unloads, before the next map loads.
    pub(crate) fn unbind(&mut self) {
        self.pool.clear();
        self.surfaces = Surfaces::default();
        self.map = Weak::new();
    }

    /// One viewer frame: follow the map, age the marks by `dt`, take the queued impacts
    /// and, when the world draws, draw the marks. Impacts queued before a map change
    /// belong to the old map and are dropped.
    pub(crate) fn frame(&mut self, map: &Arc<Bsp>, pending: &mut Vec<Mark>, dt: f32, draw: bool) {
        if !crate::config_input::weapon_scorch_marks() { return; }
        if self.bind(map) { pending.clear(); }
        self.update(dt);
        self.ingest(pending);
        if draw { self.draw(); }
    }

    /// Age every mark by `dt` seconds.
    pub(crate) fn update(&mut self, dt: f32) { self.pool.update(dt); }

    /// Turn queued world impacts into clipped marks. Returns the fragments stored.
    pub(crate) fn ingest(&mut self, pending: &mut Vec<Mark>) -> usize {
        let stored = pending.iter().map(|m| self.spawn(m)).sum();
        pending.clear();
        stored
    }

    /// Clip one impact against the brush sides around it and store its fragments.
    fn spawn(&mut self, mark: &Mark) -> usize {
        let Some(normal) = mark.normal.try_normalize() else { return 0 };
        let (point, radius) = (mark.point, mark.radius);
        if !point.is_finite() || !(radius > 0.) || !radius.is_finite() { return 0; }
        self.faces.clear();
        self.clips.clear();
        let reach = Vec3::splat(radius + 1.);
        for brush in &self.surfaces.brushes {
            if (point + reach).cmplt(brush.min).any() || (point - reach).cmpgt(brush.max).any() { continue; }
            let sides = &self.surfaces.sides[brush.sides.clone()];
            for (i, side) in sides.iter().enumerate() {
                let facing = side.normal.dot(normal);
                if facing < FACING { continue; }
                let dist = side.normal.dot(point) - side.distance;
                // The impact sits on the open side of the face, within the mark radius.
                if !(-1. ..=radius).contains(&dist) { continue; }
                let centre = point - side.normal * dist;
                // The face polygon, grown by the radius, holds the projected impact.
                if sides.iter().enumerate().any(|(j, o)| j != i && o.normal.dot(centre) > o.distance + radius) { continue; }
                // A face is marked with all of its cutting planes or not at all.
                if self.clips.len() + MAX_CLIPS > CLIP_SCRATCH { continue; }
                let start = self.clips.len();
                let mut complete = true;
                for (j, o) in sides.iter().enumerate() {
                    if j == i || o.normal.dot(side.normal) > 0.999 { continue; }
                    // A plane that keeps the whole quad cuts nothing.
                    if o.normal.dot(centre) + radius * std::f32::consts::SQRT_2 <= o.distance { continue; }
                    if self.clips.len() - start == MAX_CLIPS { complete = false; break; }
                    self.clips.push((-o.normal, o.distance));
                }
                if !complete { self.clips.truncate(start); continue; }
                // Best facing, then nearest plane: the impacted face sorts first.
                let score = facing * 4. - dist.abs() / radius;
                let entry = (score, side.normal, centre, side.flags & NO_MARK_FLAGS != 0, start..self.clips.len());
                if self.faces.len() == MAX_FACES {
                    let worst = (0..MAX_FACES).min_by(|&a, &b| self.faces[a].0.total_cmp(&self.faces[b].0)).unwrap();
                    if self.faces[worst].0 >= score { self.clips.truncate(start); continue; }
                    self.faces[worst] = entry;
                } else {
                    self.faces.push(entry);
                }
            }
        }
        if self.faces.is_empty() { return 0; }
        let best = (0..self.faces.len()).max_by(|&a, &b| self.faces[a].0.total_cmp(&self.faces[b].0)).unwrap();
        self.faces.swap(0, best);
        let empty = Face { normal: Vec3::Z, point: Vec3::ZERO, no_mark: true, clips: &[] };
        let mut faces = [empty; MAX_FACES];
        for (slot, (_, normal, centre, no_mark, clips)) in faces.iter_mut().zip(&self.faces) {
            *slot = Face { normal: *normal, point: *centre, no_mark: *no_mark, clips: &self.clips[clips.clone()] };
        }
        self.pool.spawn_from_contact(&Contact {
            point, normal, orientation: mark.orientation, faces: &faces[..self.faces.len()], radius,
            color: [1.; 3], alpha: 1., life: LIFE, image: mark.image, actor: false,
        })
    }

    /// Fill the merged fan mesh for the marks drawn with `image`, oldest first.
    fn build(&mut self, image: &str) -> usize {
        self.vertices.clear();
        self.indices.clear();
        let mut drawn = 0;
        for decal in self.pool.active().filter(|d| d.image() == image) {
            let alpha = decal.alpha_byte();
            if alpha == 0 { continue; }
            let base = self.vertices.len() as u16;
            let color = decal.color.map(|c| (c.clamp(0., 1.) * 255.) as u8);
            for (position, uv) in decal.vertices().iter().zip(decal.uvs()) {
                self.vertices.push(Vertex { position: *position, uv: *uv, normal: decal.normal.extend(0.),
                    color: [color[0], color[1], color[2], alpha] });
            }
            for i in 1..decal.vertices().len() as u16 - 1 {
                self.indices.extend([base, base + i, base + i + 1]);
            }
            drawn += 1;
        }
        drawn
    }

    /// Draw every live mark with its shader's blend, depth tested, no depth write, one
    /// merged draw per mark image.
    pub(crate) fn draw(&mut self) {
        if self.pool.is_empty() { return; }
        if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) { return; }
        if crate::character::skinning::overlap::gather_only() { return; }
        for (group, image) in IMAGES.into_iter().enumerate() {
            let drawn = self.build(image);
            if drawn == 0 { continue; }
            let Some((texture, blend)) = art(image) else { continue };
            crate::sim_maps::count("world_mark_fragments", drawn as u64);
            self.submit(group, texture, blend);
        }
    }

    fn submit(&mut self, group: usize, texture: Texture2D, blend: crate::materials::Blend) {
        #[cfg(feature = "vita_renderer")]
        if crate::render_fx::retained_active() {
            use crate::render_fx::prepared::Geometry;
            use std::rc::Rc;
            if self.publications.len() <= group {
                self.publications.resize_with(group + 1, || Rc::new(Geometry::new(crate::mesh::Mesh::new(
                    crate::mesh::MeshData { upload_identity: None, surface: None, vertices: Vec::new(), indices: Vec::new(), texture: None }))));
            }
            // A view still holding last frame's publication gets a fresh one instead.
            if Rc::get_mut(&mut self.publications[group]).is_none() {
                self.publications[group] = Rc::new(Geometry::new(crate::mesh::Mesh::new(crate::mesh::MeshData {
                    upload_identity: None, surface: None, vertices: Vec::with_capacity(self.vertices.capacity()),
                    indices: Vec::with_capacity(self.indices.capacity()), texture: None })));
            }
            Rc::get_mut(&mut self.publications[group]).expect("unique publication").update_from(&self.vertices, &self.indices);
            crate::render_fx::effect_geometry(self.publications[group].clone(), Some(texture), blend);
            return;
        }
        let _ = group;
        let mesh = crate::mesh::Mesh::new(crate::mesh::MeshData {
            upload_identity: None, surface: None,
            vertices: std::mem::take(&mut self.vertices), indices: std::mem::take(&mut self.indices),
            texture: Some(texture),
        });
        crate::render_fx::effect(&mesh, blend);
        let data = mesh.into_data();
        self.vertices = data.vertices;
        self.indices = data.indices;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(normal: Vec3, distance: f32) -> Side { Side { normal, distance, flags: 0 } }
    /// An axis-aligned box brush, its six sides in retail order.
    fn cube(min: Vec3, max: Vec3, flags: i32) -> Vec<Side> {
        [(Vec3::NEG_X, -min.x), (Vec3::X, max.x), (Vec3::NEG_Y, -min.y), (Vec3::Y, max.y), (Vec3::NEG_Z, -min.z), (Vec3::Z, max.z)]
            .into_iter().map(|(n, d)| Side { normal: n, distance: d, flags }).collect()
    }
    fn marks(brushes: &[Vec<Side>]) -> WorldMarks {
        let mut m = WorldMarks::new();
        for b in brushes { m.surfaces.push(b.iter().copied()); }
        m
    }
    fn mark(point: Vec3, normal: Vec3) -> Mark { Mark { point, normal, radius: 12., image: IMAGES[0], orientation: 0. } }

    #[test]
    #[cfg(feature = "vita_renderer")]
    fn weapon_scorch_marks_off_leaves_no_impact_fragments() {
        for enabled in [false, true] {
            crate::render::vita_renderer::with_config(|c| c.weapon_scorch_marks = enabled, || {
                let mut m = marks(&[cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), 0)]);
                let mut pending = Vec::new();
                for image in IMAGES {
                    queue(&mut pending, Mark { image, ..mark(vec3(8., 0., 64.), Vec3::X) });
                }
                assert_eq!(m.ingest(&mut pending), if enabled { IMAGES.len() } else { 0 });
                for image in IMAGES {
                    assert_eq!(m.build(image), usize::from(enabled));
                }
            });
        }
    }

    #[test]
    fn a_wall_mark_lies_on_the_hit_face_and_stops_at_its_edge() {
        // Wall brush x in [-16, 0], y in [-64, 64], z in [0, 128], face +X at x = 0.
        let mut m = marks(&[cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), 0)]);
        assert_eq!(m.surfaces.brushes[0].min, vec3(-16., -64., 0.));
        // A card stops 8 units off the wall (its half extent).
        assert_eq!(m.spawn(&mark(vec3(8., 0., 64.), Vec3::X)), 1);
        let d = m.pool.active().next().unwrap();
        assert_eq!(d.normal, Vec3::X);
        assert!(d.vertices().iter().all(|v| (v.x - crate::decals::MARK_SURFACE_OFFSET).abs() < 1e-4));
        // Near the top edge the fragment is cut at z = 128, never overhanging the air.
        assert_eq!(m.spawn(&mark(vec3(8., 0., 124.), Vec3::X)), 1);
        let top = m.pool.active().nth(1).unwrap();
        assert!(top.vertices().iter().all(|v| v.z <= 128. + 1e-4));
        assert!(top.vertices().iter().any(|v| (v.z - 128.).abs() < 1e-4));
        // A face turned away from the impact takes nothing: a back hit spawns no mark.
        assert_eq!(m.spawn(&mark(vec3(-24., 0., 64.), Vec3::X)), 0);
    }

    #[test]
    fn an_inside_corner_splits_only_across_faces_facing_the_impact() {
        // Floor and a wall meeting at x = 0, z = 0. The floor faces up, the wall faces +X.
        let floor = cube(vec3(0., -64., -16.), vec3(64., 64., 0.), 0);
        let wall = cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), 0);
        let mut m = marks(&[floor, wall]);
        // Retail projection: a mark on the wall near the floor stays on the wall only.
        assert_eq!(m.spawn(&mark(vec3(8., 0., 4.), Vec3::X)), 1);
        assert_eq!(m.pool.active().next().unwrap().normal, Vec3::X);
        // A 45-degree impact into the crease marks both faces, each cut by its own brush.
        m.pool.clear();
        let diagonal = vec3(1., 0., 1.).normalize();
        assert_eq!(m.spawn(&mark(vec3(4., 0., 4.), diagonal)), 2);
        for d in m.pool.active() {
            if d.normal == Vec3::Z { assert!(d.vertices().iter().all(|v| v.x >= -1e-4)); }
            else { assert!(d.vertices().iter().all(|v| v.z >= -1e-4)); }
        }
    }

    #[test]
    fn a_blunderbuss_mark_in_a_corner_takes_at_most_four_slots_of_a_full_vita_pool() {
        let floor = cube(vec3(-1000., -1000., -16.), vec3(1000., 1000., 0.), 0);
        let wall_x = cube(vec3(-1000., -1000., 0.), vec3(-984., 1000., 500.), 0);
        let wall_y = cube(vec3(-1000., -1000., 0.), vec3(1000., -984., 500.), 0);
        let mut m = marks(&[floor, wall_x, wall_y]);
        m.pool = DecalPool::with_capacity(crate::decals::VITA_MARK_CAPACITY);
        let old = Mark { image: IMAGES[1], ..mark(Vec3::ZERO, Vec3::Z) };
        for i in 0..crate::decals::VITA_MARK_CAPACITY {
            let at = vec3((i % 8) as f32 * 60. + 200., (i / 8) as f32 * 60. + 200., 2.);
            assert_eq!(m.spawn(&Mark { point: at, ..old }), 1);
        }
        assert_eq!(m.pool.len(), crate::decals::VITA_MARK_CAPACITY);
        // Retail and Vita radii of the Blunderbuss mark, fired into the corner.
        for radius in [600., 150.] {
            let into = vec3(-1., -1., -1.).normalize();
            let stored = m.spawn(&Mark { point: vec3(-980., -980., 4.), normal: -into, radius, image: IMAGES[0], orientation: 0. });
            assert!((1..=MAX_FACES).contains(&stored), "radius {radius}: {stored}");
        }
        let survivors = m.pool.active().filter(|d| d.image() == IMAGES[1]).count();
        assert!(survivors >= crate::decals::VITA_MARK_CAPACITY - 2 * MAX_FACES, "{survivors}");
    }

    #[test]
    fn nomarks_sky_and_actor_contacts_leave_no_mark() {
        for flags in [0x20, 0x10, 0x4] {
            let mut m = marks(&[cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), flags)]);
            assert_eq!(m.spawn(&mark(vec3(8., 0., 64.), Vec3::X)), 0, "flags {flags:#x}");
        }
        let mut m = marks(&[cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), 0)]);
        assert_eq!(m.spawn(&mark(vec3(8., 0., 64.), Vec3::ZERO)), 0, "no normal");
        assert_eq!(m.spawn(&mark(vec3(80., 0., 64.), Vec3::X)), 0, "beyond the radius");
        assert_eq!(m.spawn(&Mark { radius: 0., ..mark(vec3(8., 0., 64.), Vec3::X) }), 0);
        // Actor hits never queue a mark; the pool refuses an actor contact as well.
        let faces = [Face { normal: Vec3::X, point: Vec3::ZERO, no_mark: false, clips: &[] }];
        assert_eq!(m.pool.spawn_from_contact(&Contact { point: Vec3::X, normal: Vec3::X, orientation: 0., faces: &faces, radius: 12., color: [1.; 3],
            alpha: 1., life: LIFE, image: IMAGES[0], actor: true }), 0);
    }

    #[test]
    fn marks_fade_expire_clear_on_a_new_map_and_queue_boundedly() {
        let mut m = marks(&[cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), 0)]);
        let mut pending = Vec::new();
        for i in 0..PENDING + 5 { queue(&mut pending, mark(vec3(8., (i % 8) as f32, 64.), Vec3::X)); }
        assert_eq!(pending.len(), PENDING);
        assert_eq!(pending[0].point.y, 5.);
        assert_eq!(m.ingest(&mut pending), PENDING);
        assert!(pending.is_empty());
        assert_eq!(m.build(IMAGES[0]), PENDING);
        m.update(LIFE / 2.);
        m.build(IMAGES[0]);
        assert_eq!(m.vertices[0].color[3], 255, "full strength until the last second");
        m.update(LIFE / 2. - 0.5);
        m.build(IMAGES[0]);
        assert_eq!(m.vertices[0].color[3], 127);
        m.update(LIFE);
        assert!(m.pool.is_empty());
    }

    #[test]
    fn shadow_marks_keep_full_strength_until_removed() {
        // `markShadow` (knife 8, croquet 48) blends `GL_ZERO GL_ONE_MINUS_SRC_COLOR` with
        // `rgbGen exactVertex`: only the white `Decal` colour darkens, so the alpha fade of
        // the last second must never scale the RGB (binary verification #8).
        let mut m = marks(&[cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), 0)]);
        for radius in [8., 48.] {
            assert!(m.spawn(&Mark { image: "markShadow", radius, ..mark(vec3(8., 0., 64.), Vec3::X) }) > 0);
        }
        let fragments = m.build("markShadow");
        assert!(fragments >= 2);
        let mut age = 0.;
        for step in [LIFE - 1.5, 1., 0.49, 0.005] {
            m.update(step);
            age += step;
            assert_eq!(m.build("markShadow"), fragments, "age {age}");
            assert!(m.vertices.iter().all(|v| v.color[..3] == [255; 3]), "age {age}");
        }
        assert!(m.vertices[0].color[3] < 255, "the alpha byte still fades");
        m.update(0.01);
        assert!(m.pool.is_empty(), "freed at 10 s");
    }

    #[test]
    fn warm_marks_spawn_age_and_build_without_allocating() {
        let mut m = marks(&[cube(vec3(-16., -64., 0.), vec3(0., 64., 128.), 0)]);
        let mut pending = Vec::with_capacity(PENDING);
        // Fill the ring so later spawns evict in place.
        for i in 0..crate::decals::mark_capacity() { m.spawn(&mark(vec3(8., (i % 32) as f32, 64.), Vec3::X)); }
        m.build(IMAGES[0]);
        let scope = crate::kernel_alloc::Scope::begin();
        for frame in 0..32 {
            queue(&mut pending, mark(vec3(8., frame as f32, 32.), Vec3::X));
            assert_eq!(m.ingest(&mut pending), 1);
            m.update(1. / 60.);
            assert!(m.build(IMAGES[0]) > 0);
        }
        assert_eq!(scope.finish(), 0);
    }

    /// Retail data: a card impact on the floor under the player start of a stock map marks
    /// the floor.
    #[test]
    fn retail_floor_impacts_mark_the_floor() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        for name in ["skool1", "wchess1", "hatter2"] {
            let map = Arc::new(Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?);
            let world = crate::collision::World::from_bsp(&map)?;
            // Take the first start with a floor below it.
            let (start, hit) = map.entities.iter()
                .filter(|e| e.get("classname").is_some_and(|c| c.starts_with("info_player")))
                .filter_map(|e| e.get("origin")).filter_map(|o| {
                    let v: Vec<f32> = o.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                    // Starts sit on the floor; begin the sweep above it, clear of solid.
                    let start = vec3(*v.first()?, *v.get(1)?, *v.get(2)?) + Vec3::Z * 32.;
                    let hit = world.sweep(start, start - Vec3::Z * 512., Vec3::splat(8.));
                    (!hit.start_solid && hit.fraction < 1. && hit.normal.z > 0.7).then_some((start, hit))
                }).next().unwrap_or_else(|| panic!("{name}: no player start over a floor"));
            let point = start.lerp(start - Vec3::Z * 512., hit.fraction);
            let mut m = WorldMarks::new();
            m.bind(&map);
            assert!(!m.surfaces.brushes.is_empty());
            assert!(m.spawn(&Mark { point, normal: hit.normal, radius: 12., image: IMAGES[0], orientation: 0. }) >= 1, "{name}");
            let d = m.pool.active().next().unwrap();
            assert!(d.normal.dot(hit.normal) >= FACING, "{name}");
            // The same visit keeps its marks; a new visit (another Arc) clears them.
            m.bind(&map);
            assert!(!m.pool.is_empty());
            m.bind(&Arc::new(Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?));
            assert!(m.pool.is_empty());
        }
        Ok(())
    }

    /// A small brush map: the interaction fixture with a shader on every side.
    fn floor_map() -> Bsp {
        let mut map = crate::interaction::tests::fixture();
        map.side_shaders = vec![0; map.side_planes.len()];
        map
    }

    /// The pool never keeps a map alive: once the caller drops its handle, the BSP goes,
    /// bound or unbound, and `unbind` also frees the brush index and the marks.
    #[test]
    fn marks_do_not_keep_the_previous_map_alive() {
        let map = Arc::new(floor_map());
        let mut m = WorldMarks::new();
        assert!(m.bind(&map));
        assert!(!m.bind(&map), "the same visit stays bound");
        assert_eq!(Arc::strong_count(&map), 1, "binding takes no strong handle");
        assert!(!m.surfaces.brushes.is_empty());
        // A card on the fixture's floor brush (z in [-20, 0]).
        assert_eq!(m.spawn(&mark(vec3(10., 10., 8.), Vec3::Z)), 1);
        m.unbind();
        assert!(m.pool.is_empty());
        assert!(m.surfaces.sides.is_empty() && m.surfaces.brushes.is_empty());
        let weak = Arc::downgrade(&map);
        drop(map);
        assert_eq!(weak.strong_count(), 0, "the dropped map is gone immediately");
        assert!(weak.upgrade().is_none());
        // A map dropped while still bound is gone as well, and its successor rebinds.
        let next = Arc::new(floor_map());
        assert!(m.bind(&next));
        let weak = Arc::downgrade(&next);
        drop(next);
        assert_eq!(weak.strong_count(), 0);
        let after = Arc::new(floor_map());
        assert!(m.bind(&after), "a new map after a dropped one rebinds");
    }
}
