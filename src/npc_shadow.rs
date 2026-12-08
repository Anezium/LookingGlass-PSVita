//! Batched retail ground shadows for living NPCs (DR-13).
//!
//! Each caster uses the Alice rule (DR-12, cgame `0x3001eb60`) through
//! `lighting::contact_shadow`: a 130-unit downward trace from `origin + 5`, alpha
//! `(1 - fraction) * 0.7`, and the darken blend `dst * (1 - src)`. The radius is the retail
//! `frameRadius * tikiScale * entityScale * 0.5`, which the NPC draw records per caster.
//!
//! Port choices for the Vita budget, not retail facts:
//! - only casters within `RANGE` of the eye are kept, and at most `MAX` of them, nearest
//!   first; the last `FADE` units of the range fade the alpha linearly so a shadow never
//!   pops at the cut;
//! - all kept shadows go out as one merged mesh, one draw call per frame;
//! - a caster whose feet and radius did not move since the last frame reuses its traced
//!   fan, so standing NPCs cost no collision sweeps.
//!
//! Every buffer is sized once for `MAX` casters. A warm frame allocates nothing. The NPC art
//! owns one batch per visit, so a traced fan never outlives its map.
use crate::collision::World;
use crate::lighting::ShadowInput;
use macroquad::prelude::*;

/// Shadows farther than this from the eye are not drawn.
pub(crate) const RANGE: f32 = 900.;
/// Width of the alpha fade at the end of `RANGE`.
pub(crate) const FADE: f32 = 150.;
/// Most shadows drawn in one frame.
pub(crate) const MAX: usize = 24;
const FAN: usize = ShadowInput::VERTICES;
#[cfg(feature = "vita_renderer")]
pub(crate) const MAX_BATCH_VERTICES: usize = MAX * FAN;
const TRIANGLES: usize = FAN - 2;

/// One living, drawn NPC: its feet and its shadow radius.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Caster {
    #[cfg(feature = "vita_renderer")]
    pub owner: crate::character::skinning::identity::ActorId,
    pub feet: Vec3,
    pub radius: f32,
}
impl Caster {
    fn key(&self) -> [u32; 4] {
        [self.feet.x.to_bits(), self.feet.y.to_bits(), self.feet.z.to_bits(), self.radius.to_bits()]
    }
}

/// Reusable per-frame state for the merged NPC shadow mesh.
pub(crate) struct NpcShadows {
    /// Nearest casters in range, sorted by squared distance.
    picked: Vec<(f32, Caster)>,
    /// Traced fans of the previous and of this frame, keyed by exact caster bits.
    previous: Vec<([u32; 4], Option<ShadowInput>)>,
    current: Vec<([u32; 4], Option<ShadowInput>)>,
    vertices: Vec<Vertex>,
    indices: Vec<u16>,
    /// Shadows in the last built mesh and sweeps it cost.
    drawn: usize,
    sweeps: u32,
    #[cfg(feature = "vita_renderer")]
    publication: Option<std::rc::Rc<crate::render_fx::prepared::Geometry>>,
}

impl Default for NpcShadows {
    fn default() -> Self { Self::new() }
}

impl NpcShadows {
    pub(crate) fn new() -> Self {
        Self {
            picked: Vec::with_capacity(MAX),
            previous: Vec::with_capacity(MAX),
            current: Vec::with_capacity(MAX),
            vertices: Vec::with_capacity(MAX * FAN),
            indices: Vec::with_capacity(MAX * TRIANGLES * 3),
            drawn: 0,
            sweeps: 0,
            #[cfg(feature = "vita_renderer")]
            publication: None,
        }
    }

    /// Select, trace and merge the shadows of `casters` seen from `eye`. Returns the number
    /// of shadows in the merged mesh.
    pub(crate) fn prepare(&mut self, world: &World, eye: Vec3, casters: &[Caster]) -> usize {
        self.picked.clear();
        let range2 = RANGE * RANGE;
        for caster in casters {
            if !(caster.radius > 0.) || !caster.feet.is_finite() { continue; }
            let d2 = caster.feet.distance_squared(eye);
            if !(d2 <= range2) { continue; }
            if self.picked.len() == MAX {
                if d2 >= self.picked[MAX - 1].0 { continue; }
                self.picked.pop();
            }
            let at = self.picked.partition_point(|(other, _)| *other <= d2);
            self.picked.insert(at, (d2, *caster));
        }
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.clear();
        self.vertices.clear();
        self.indices.clear();
        self.drawn = 0;
        self.sweeps = 0;
        for &(d2, caster) in &self.picked {
            let key = caster.key();
            let input = match self.previous.iter().find(|(k, _)| *k == key) {
                Some((_, input)) => *input,
                None => {
                    let (input, sweeps) = crate::lighting::contact_shadow(world, caster.feet, caster.radius);
                    self.sweeps += sweeps;
                    input
                }
            };
            self.current.push((key, input));
            let Some(input) = input else { continue };
            let fade = ((RANGE - d2.sqrt()) / FADE).clamp(0., 1.);
            let base = self.vertices.len() as u16;
            for i in 0..FAN {
                let (position, uv) = input.position(i);
                let alpha = (f32::from(input.alpha(i)) * fade) as u8;
                self.vertices.push(Vertex { position, uv, normal: Vec4::ZERO, color: [0, 0, 0, alpha] });
            }
            for i in 1..=TRIANGLES as u16 {
                self.indices.extend([base, base + i, base + i + 1]);
            }
            self.drawn += 1;
        }
        self.drawn
    }

    /// Submit the merged mesh as one draw with the retail darken blend.
    pub(crate) fn draw(&mut self, world: &World, eye: Vec3, casters: &[Caster]) {
        if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) { return; }
        if crate::character::skinning::overlap::gather_only() { return; }
        let drawn = self.prepare(world, eye, casters);
        crate::sim_maps::count("npc_shadow_sweeps", u64::from(self.sweeps));
        if drawn == 0 { return; }
        crate::sim_maps::count("npc_shadow_draws", drawn as u64);
        let Some(texture) = crate::lighting::shadow_texture() else { return };
        let blend = crate::lighting::shadow_blend();
        #[cfg(feature = "vita_renderer")]
        if crate::render_fx::retained_active() {
            use crate::render_fx::prepared::Geometry;
            use std::rc::Rc;
            // The renderer drops its clone at the end of the frame; a view still holding
            // it gets a fresh publication instead of a rewrite.
            if self.publication.as_mut().is_none_or(|g| Rc::get_mut(g).is_none()) {
                self.publication = Some(Rc::new(Geometry::new(crate::mesh::Mesh::new(crate::mesh::MeshData {
                    upload_identity: None, surface: None,
                    vertices: Vec::with_capacity(MAX * FAN), indices: Vec::with_capacity(MAX * TRIANGLES * 3),
                    texture: None,
                }))));
            }
            let publication = self.publication.as_mut().expect("publication");
            Rc::get_mut(publication).expect("unique publication").update_from(&self.vertices, &self.indices);
            crate::render_fx::effect_geometry(publication.clone(), Some(texture), blend);
            return;
        }
        // The immediate path draws the borrowed mesh without copying it.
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

    fn ground(top: f32) -> World {
        World::fixture(&[(vec3(-4000., -4000., top - 10.), vec3(4000., 4000., top))])
    }
    fn caster(x: f32, y: f32) -> Caster {
        Caster {
            #[cfg(feature = "vita_renderer")]
            owner: Default::default(),
            feet: vec3(x, y, 0.), radius: 16.,
        }
    }

    #[test]
    fn npc_shadows_merge_into_one_mesh_and_cull_by_distance() {
        let world = ground(-10.);
        let mut batch = NpcShadows::new();
        let casters = [caster(100., 0.), caster(-300., 50.), caster(950., 0.), caster(0., 2000.)];
        assert_eq!(batch.prepare(&world, Vec3::ZERO, &casters), 2, "two inside 900 units");
        assert_eq!(batch.vertices.len(), 2 * FAN);
        assert_eq!(batch.indices.len(), 2 * TRIANGLES * 3);
        // The second fan is offset into the same buffers: one mesh, one draw.
        assert_eq!(batch.indices[TRIANGLES * 3], FAN as u16);
        assert!(batch.indices.iter().all(|&i| usize::from(i) < batch.vertices.len()));
        // Nearest first: the caster at 100 units comes before the one at about 304.
        assert!((batch.vertices[0].position.x - 100.).abs() < 1e-3);
        // Exactly on the range edge stays, one unit past it goes.
        assert_eq!(batch.prepare(&world, Vec3::ZERO, &[caster(RANGE, 0.)]), 1);
        assert_eq!(batch.prepare(&world, Vec3::ZERO, &[caster(RANGE + 1., 0.)]), 0);
        // Dead or degenerate inputs never draw.
        let bad = [Caster { feet: vec3(f32::NAN, 0., 0.), ..caster(0., 0.) }, Caster { radius: 0., ..caster(0., 0.) }];
        assert_eq!(batch.prepare(&world, Vec3::ZERO, &bad), 0);
    }

    #[test]
    fn npc_shadows_keep_the_nearest_up_to_the_cap() {
        let world = ground(-10.);
        let mut batch = NpcShadows::new();
        let casters: Vec<Caster> = (0..40).rev().map(|i| caster(10. + 20. * i as f32, 0.)).collect();
        assert_eq!(batch.prepare(&world, Vec3::ZERO, &casters), MAX);
        assert_eq!(batch.vertices.len(), MAX * FAN);
        let centres: Vec<f32> = (0..MAX).map(|i| batch.vertices[i * FAN].position.x).collect();
        for (i, x) in centres.iter().enumerate() {
            assert!((x - (10. + 20. * i as f32)).abs() < 1e-3, "slot {i} holds {x}");
        }
    }

    #[test]
    fn npc_shadow_alpha_follows_the_retail_rule_and_fades_at_the_range_edge() {
        let mut batch = NpcShadows::new();
        // Ground contact: the trace starts five units above the feet, the floor is 10 below.
        batch.prepare(&ground(-10.), Vec3::ZERO, &[caster(0., 0.)]);
        let contact = ((1. - 15. / 130.) * 0.7 * 255.) as u8;
        assert_eq!(batch.vertices[0].color, [0, 0, 0, contact]);
        // Elevated: the shadow fades with the trace fraction. A standing caster reuses its
        // last trace, and the cache belongs to one level, so each test world gets a fresh batch.
        let mut batch = NpcShadows::new();
        batch.prepare(&ground(-100.), Vec3::ZERO, &[caster(0., 0.)]);
        let high = batch.vertices[0].color[3];
        assert!(high < contact / 3, "{high}");
        // Beyond the 130-unit trace: no shadow at all.
        let mut batch = NpcShadows::new();
        assert_eq!(batch.prepare(&ground(-200.), Vec3::ZERO, &[caster(0., 0.)]), 0);
        // Range fade: full alpha before the band, half in its middle, near zero at the edge.
        let world = ground(-10.);
        let mut batch = NpcShadows::new();
        batch.prepare(&world, Vec3::ZERO, &[caster(RANGE - FADE, 0.)]);
        assert_eq!(batch.vertices[0].color[3], contact);
        batch.prepare(&world, Vec3::ZERO, &[caster(RANGE - FADE / 2., 0.)]);
        assert_eq!(batch.vertices[0].color[3], (f32::from(contact) * 0.5) as u8);
        batch.prepare(&world, Vec3::ZERO, &[caster(RANGE, 0.)]);
        assert_eq!(batch.vertices[0].color[3], 0);
    }

    #[test]
    fn standing_casters_reuse_their_trace_and_warm_frames_allocate_nothing() {
        let world = ground(-10.);
        let mut batch = NpcShadows::new();
        let mut casters: Vec<Caster> = (0..MAX).map(|i| caster(20. * i as f32, 30.)).collect();
        batch.prepare(&world, Vec3::ZERO, &casters);
        assert_eq!(batch.sweeps, (MAX * 27) as u32);
        batch.prepare(&world, Vec3::ZERO, &casters);
        assert_eq!(batch.sweeps, 0, "nobody moved");
        casters[3].feet.x += 1.;
        batch.prepare(&world, Vec3::ZERO, &casters);
        assert_eq!(batch.sweeps, 27, "one caster moved");
        // Steady state, moving and standing casters alike: no heap allocation.
        let scope = crate::kernel_alloc::Scope::begin();
        for frame in 0..16 {
            casters[frame % MAX].feet.y += 1.;
            assert_eq!(batch.prepare(&world, Vec3::new(frame as f32, 0., 0.), &casters), MAX);
        }
        assert_eq!(scope.finish(), 0);
    }
}
