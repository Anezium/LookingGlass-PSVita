//! Numeric per-view snapshot; resources and publications stay on the game thread.
use crate::mesh::Mesh;
use super::{EmitterVisual, RenderPuffs};
use super::emitter_language::{sprite_axes, SpriteOrientation};
use crate::render_snapshot::ParticleInput;
use macroquad::prelude::*;
use crate::render_fx::prepared::Geometry;
use std::rc::Rc;
#[derive(Clone, Copy)]
struct Recipe {
    position: Vec3, size: f32, growth: f32, age: f32, life: f32, roll: f32,
    alpha: f32, fade: bool, fade_in: f32, color: Vec3, camera: Vec3,
    right: Vec3, up: Vec3, per_puff_basis: bool,
    orientation: SpriteOrientation, frame: Quat, travel: Vec3,
}
fn basis(direction: Vec3) -> (Vec3, Vec3) {
    let right = direction.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
    (right, right.cross(direction).normalize_or_zero())
}
fn recipe(p: &ParticleInput, e: &EmitterVisual, camera: Vec3, axes: (Vec3, Vec3),
    orientation: SpriteOrientation, frame: Quat, travel: Vec3) -> Recipe {
    // A compounding emitter arrives with its growth already in the size.
    let (size, growth) = if e.spec.growth_compounds { (e.spec.grown(p.size, p.age), 0.) } else { (p.size, e.spec.growth) };
    Recipe { position: p.position, size, growth, age: p.age,
        life: p.life, roll: p.roll, alpha: e.spec.alpha, fade: e.spec.fade,
        fade_in: e.spec.fade_in, color: e.spec.color, camera, right: axes.0, up: axes.1, per_puff_basis: false,
        orientation, frame, travel }
}
fn quad(p: &Recipe) -> [Vertex; 4] {
    let radius = p.size * (1. + p.growth * p.age).max(0.);
    // Billboard keeps the shared or per-puff camera basis exactly; the retail
    // non-billboard modes derive their own per-puff basis, like `puff_mesh`.
    let (right, up) = if p.orientation == SpriteOrientation::Billboard {
        if p.per_puff_basis { basis((p.position-p.camera).normalize_or_zero()) } else { (p.right, p.up) }
    } else {
        sprite_axes(p.orientation, p.camera, p.position, p.frame, p.travel)
    };
    let x = (right * p.roll.cos() + up * p.roll.sin()) * radius;
    let y = (-right * p.roll.sin() + up * p.roll.cos()) * radius;
    let opacity = p.alpha * if p.fade { 1. - p.age / p.life } else { 1. }
        * (p.age / p.fade_in.max(0.02)).min(1.)
        * (p.camera.distance(p.position) / 28.).min(1.);
    let color: [u8;4] = Color::new(p.color.x, p.color.y, p.color.z, opacity).into();
    let positions = [p.position-x-y,p.position+x-y,p.position+x+y,p.position-x+y];
    let uvs = [vec2(0.,1.),vec2(1.,1.),vec2(1.,0.),vec2(0.,0.)];
    std::array::from_fn(|i| Vertex {position: positions[i],uv:uvs[i],color,normal:Vec4::ZERO})
}
fn kernel(recipes: &[Recipe], output: &mut [[Vertex; 4]]) {
    for (r, out) in recipes.iter().zip(output) { *out = quad(r); }
}
fn worker_job(enabled: bool, inline: bool, quads: usize) -> bool {
    enabled && quads >= 32 && !(inline && quads <= 256)
}
#[derive(Default)]
pub(super) struct Buffer {
    recipes: Vec<Recipe>, output: Vec<[Vertex;4]>, publications: Vec<Rc<Geometry>>, live: usize, raw_live: usize,
}
impl Buffer {
    pub(super) fn prepare(&mut self, puffs: RenderPuffs<'_>, emitters: &[EmitterVisual], camera: Vec3, direction: Option<Vec3>) {
        self.prepare_mode(puffs, emitters, camera, direction, false);
    }
    pub(super) fn prepare_world(&mut self, puffs: RenderPuffs<'_>, emitters: &[EmitterVisual], camera: Vec3, direction: Vec3) {
        self.prepare_mode(puffs, emitters, camera, Some(direction), true);
    }
    pub(super) fn prepare_attached(&mut self, puffs: RenderPuffs<'_>, emitters: &[EmitterVisual], camera: Vec3) {
        self.prepare_mode(puffs, emitters, camera, None, true);
    }
    fn prepare_mode(&mut self, puffs: RenderPuffs<'_>, emitters: &[EmitterVisual], camera: Vec3, direction: Option<Vec3>, raw: bool) {
        let _span = crate::frame_profile::span("particle_producer");
        #[cfg(all(feature="sim_maps_probe", not(target_os="vita")))]
        let census_started = crate::sim_maps::probe::draw_query::armed().then(std::time::Instant::now);
        self.live = 0;
        self.raw_live = 0;
        self.recipes.clear();
        let axes = direction.map(basis); // Shared world camera basis, exactly the old arithmetic.
        // Per-puff bases are pure arithmetic on the recipe, so the kernel can do them off the game thread.
        if raw && axes.is_none() && crate::sim_maps::fx_attached_persist() {
            self.recipes.extend(puffs.iter().enumerate().map(|(i, p)| Recipe { per_puff_basis: true,
                ..recipe(&p, &emitters[p.emitter], camera, (Vec3::ZERO, Vec3::ZERO),
                    emitters[p.emitter].orientation, puffs.frame_at(i), puffs.travel_at(i)) }));
        } else {
            self.recipes.extend(puffs.iter().enumerate().map(|(i, p)| recipe(&p, &emitters[p.emitter], camera,
                axes.unwrap_or_else(|| basis((p.position-camera).normalize_or_zero())),
                emitters[p.emitter].orientation, puffs.frame_at(i), puffs.travel_at(i))));
        }
        self.output.resize(puffs.len(), [Vertex::new(0.,0.,0.,0.,0.,WHITE);4]);
        let config = crate::render::vita_renderer::config();
        let worker = worker_job(config.fx_worker_prep, crate::render::vita_renderer::fx_cpu_options().1, puffs.len());
        crate::render_fx::retained::count("particle_worker_jobs", u64::from(worker));
        crate::render_fx::retained::count("particle_inline_jobs", u64::from(!worker && !puffs.is_empty()));
        if worker {
            let mid = puffs.len()/2;
            let (a,b) = self.output.split_at_mut(mid);
            let (ra,rb) = self.recipes.split_at(mid);
            let _pair=crate::phase_census::span(crate::phase_census::Region::FxPairWait);
            crate::phase_census::count_under(crate::phase_census::Region::Fx,crate::phase_census::Counter::PairJobs,1);
            crate::character::skinning::overlap::cpu_pair(||kernel(ra,a),||kernel(rb,b));
        } else { kernel(&self.recipes,&mut self.output); }
        #[cfg(all(feature="sim_maps_probe", not(target_os="vita")))]
        if let Some(start) = census_started {
            println!("FX_PREPARE {}", serde_json::json!({"frame": crate::sim_maps::probe::frame(),
                "particles": puffs.len(), "cpu_ns": start.elapsed().as_nanos() as u64,
                "worker": worker, "raw": raw}));
            for (index, e) in emitters.iter().enumerate() {
                let count = puffs.iter().filter(|p| p.emitter == index).count();
                let started = std::time::Instant::now();
                for (p, r) in puffs.iter().zip(&self.recipes).filter(|(p, _)| p.emitter == index) {
                    std::hint::black_box((p, quad(r)));
                }
                println!("FX_EMITTER {}", serde_json::json!({"frame": crate::sim_maps::probe::frame(),
                    "entity": e.diagnostic.id, "name": e.diagnostic.name, "image": e.diagnostic.image, "particles": count,
                    "blend": if e.additive {"AlphaAdd"} else {"Alpha"}, "layers": 1,
                    "kernel_remeasure_ns": started.elapsed().as_nanos() as u64}));
            }
        }
        if raw {
            self.raw_live = puffs.len();
            crate::render_fx::retained::count("particle_direct_quads", self.raw_live as u64);
            return;
        }
        for vertices in &self.output {
            let i = self.live;
            if self.publications.len() <= i {
                self.publications.push(Rc::new(Geometry::new(Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,vertices:Vec::with_capacity(4),
                    indices:vec![0,1,2,0,2,3], texture:None}))));
            }
            // Reflections / queued prior views retain immutable publications.
            if Rc::get_mut(&mut self.publications[i]).is_none() {
                self.publications[i] = Rc::new(Geometry::new(Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,vertices:Vec::with_capacity(4),
                    indices:vec![0,1,2,0,2,3],texture:None})));
            }
            Rc::get_mut(&mut self.publications[i]).unwrap().update_quad(vertices);
            self.live += 1;
        }
        crate::render_fx::retained::count("particle_reused_quads", self.live as u64);
    }
    pub(super) fn geometry(&self, index: usize) -> Option<Rc<Geometry>> {
        (index < self.live).then(|| self.publications[index].clone())
    }
    pub(super) fn raw_quad(&self, index: usize) -> Option<[Vertex; 4]> {
        (index < self.raw_live).then(|| self.output[index])
    }
    pub(super) fn raw_ref(&self, index: usize) -> Option<&[Vertex; 4]> {
        (index < self.raw_live).then(|| &self.output[index])
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Range;
    #[test]
    fn inline_particle_boundary_preserves_large_jobs_and_worker_kill_switch() {
        for n in [0,1,31,32,255,256,257,4096] {
            assert_eq!(worker_job(true,false,n),n>=32);
            assert_eq!(worker_job(true,true,n),n>256);
            assert!(!worker_job(false,false,n));assert!(!worker_job(false,true,n));
        }
    }
    fn same(a: &[Vertex], b: &[Vertex]) -> bool {
        a.len()==b.len() && a.iter().zip(b).all(|(a,b)| a.position.to_array().map(f32::to_bits)==b.position.to_array().map(f32::to_bits)
            && a.uv.to_array().map(f32::to_bits)==b.uv.to_array().map(f32::to_bits)
            && a.normal.to_array().map(f32::to_bits)==b.normal.to_array().map(f32::to_bits) && a.color==b.color)
    }
    #[test]
    fn producer_reuses_arrays_without_allocations_and_worker_output_matches_legacy() {
        crate::character::skinning::overlap::startup(2,false);
        let mut steam=super::super::tests::attached_fixture(4).steam;
        steam.update(0.2,Vec3::ZERO,&crate::collision::World::fixture(&[]));
        assert!(steam.sim.puffs.len()>=32);
        let camera=vec3(25.,-10.,5.);
        let mut buffer=Buffer::default();buffer.prepare(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,Some(Vec3::X));
        let pointers=(buffer.recipes.as_ptr(),buffer.output.as_ptr(),buffer.publications[0].vertices.as_ptr());
        for _ in 0..8 {
            let scope=crate::kernel_alloc::Scope::begin();
            buffer.prepare(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,Some(Vec3::X));
            assert_eq!(scope.finish(),0);
            assert_eq!(pointers,(buffer.recipes.as_ptr(),buffer.output.as_ptr(),buffer.publications[0].vertices.as_ptr()));
            for i in 0..steam.sim.puffs.len() {
                assert!(same(&steam.live_draw().puff_mesh(i,camera,Vec3::X).vertices,&buffer.geometry(i).unwrap().vertices));
            }
        }
        let scope=crate::kernel_alloc::Scope::begin();
        for i in 0..steam.sim.puffs.len() {std::hint::black_box(steam.live_draw().puff_mesh(i,camera,Vec3::X));}
        assert!(scope.finish()>=steam.sim.puffs.len() as u64*2);
        let output=&mut buffer.output;let recipes=&buffer.recipes;
        crate::character::skinning::overlap::cpu_pair(|| {
            let scope=crate::kernel_alloc::Scope::begin();kernel(recipes,output);assert_eq!(scope.finish(),0);
        },||{});
        buffer.prepare(RenderPuffs::Live(&[]),&steam.art.emitters,camera,Some(Vec3::Z));assert!(buffer.geometry(0).is_none());
    }
    #[test]
    fn non_billboard_quads_match_puff_mesh_in_both_producer_paths() {
        let mut fixture = super::super::tests::attached_fixture(2);
        {
            let e = &mut fixture.steam.sim.emitters[0];
            e.spec.rate = 10.;
            e.spec.life = Range::fixed(2.);
            e.spec.start_off = false;
            e.spec.angles = [Range::fixed(90.), Range::fixed(0.), Range::fixed(0.)];
        }
        fixture.steam.art.emitters[0].orientation = SpriteOrientation::FlatOnPlane;
        {
            let e = &mut fixture.steam.sim.emitters[1];
            e.spec.rate = 10.;
            e.spec.life = Range::fixed(2.);
            e.spec.start_off = false;
            e.spec.velocity = [Range::default(), Range::default(), Range::fixed(-40.)];
        }
        fixture.steam.art.emitters[1].orientation = SpriteOrientation::VelocityAligned;
        let pose = |_: f32, _: Option<&str>| crate::skeletal::Transform {
            translation: vec3(0., 0., 3.), rotation: Quat::IDENTITY,
        };
        fixture.sample(1., 1., pose, |_, _, _| true);
        assert!(!fixture.steam.sim.puffs.is_empty());
        let camera = vec3(17., -23., 8.);
        let steam = fixture.steam;
        for (world, direction) in [(true, Vec3::X), (false, Vec3::ZERO)] {
            let mut buffer = Buffer::default();
            if world {
                buffer.prepare_world(RenderPuffs::Live(&steam.sim.puffs), &steam.art.emitters, camera, direction);
            } else {
                buffer.prepare(RenderPuffs::Live(&steam.sim.puffs), &steam.art.emitters, camera, None);
            }
            for i in 0..steam.sim.puffs.len() {
                let per_puff = (steam.sim.puffs[i].position - camera).normalize_or_zero();
                let reference = steam.live_draw().puff_mesh(i, camera, if world { direction } else { per_puff });
                // The world producer keeps raw quads; the plain producer
                // publishes geometry unless the persisted raw path is on.
                let produced: &[Vertex] = if world {
                    &buffer.raw_quad(i).unwrap()
                } else if crate::sim_maps::fx_attached_persist() {
                    &buffer.raw_quad(i).unwrap()
                } else {
                    &buffer.geometry(i).unwrap().vertices
                };
                assert!(same(&reference.vertices, produced), "puff {i} world {world}");
            }
        }
    }
    #[test]
    fn world_and_attached_quads_match_legacy_bits_and_keep_snapshots() {
        let mut steam = super::super::tests::attached_fixture(2).steam;
        steam.update(0.2, Vec3::ZERO, &crate::collision::World::fixture(&[]));
        assert!(!steam.sim.puffs.is_empty());
        for direction in [Vec3::X,Vec3::Z,Vec3::ZERO,vec3(0.2,-0.8,0.3)] {
            for frame in 0..20 {
                for (i,p) in steam.sim.puffs.iter_mut().enumerate() {
                    p.age=frame as f32*0.03; p.roll=i as f32*0.7; p.size=frame as f32;
                }
                for attached in [false,true] {
                    let camera=vec3(17.,-23.,8.);
                    let mut buffer=Buffer::default();
                    buffer.prepare(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,(!attached).then_some(direction));
                    for (i,p) in steam.sim.puffs.iter().enumerate() {
                        let d=if attached {(p.position-camera).normalize_or_zero()} else {direction};
                        let reference=steam.live_draw().puff_mesh(i,camera,d);
                        let g=buffer.geometry(i).unwrap();
                        assert!(same(&reference.vertices,&g.vertices));
                        assert_eq!(reference.indices,g.indices);
                    }
                    let old=buffer.geometry(0).unwrap(); let bytes=old.vertices.clone();
                    buffer.prepare(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,Vec3::ZERO,Some(Vec3::Z));
                    assert!(same(&old.vertices,&bytes));
                }
            }
        }
    }
    #[test]
    fn worker_basis_of_a_persisted_set_matches_the_legacy_quads_and_blend_does_not_matter() {
        crate::character::skinning::overlap::startup(2,false);
        let mut steam=super::super::tests::attached_fixture(4).steam;
        steam.update(0.2,Vec3::ZERO,&crate::collision::World::fixture(&[]));
        steam.art.emitters[0].additive=false;
        assert!(steam.sim.puffs.len()>=32);
        for (i,p) in steam.sim.puffs.iter_mut().enumerate() { p.roll=i as f32*0.3; p.position+=vec3(i as f32,0.,1.); p.size=2.; }
        let camera=vec3(17.,-23.,8.);
        let mut plain=Buffer::default();let mut deferred=Buffer::default();
        plain.prepare_attached(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera);
        crate::sim_maps::with_fx_attached_persist(true,||deferred.prepare_attached(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera));
        assert!(deferred.recipes.iter().all(|r|r.per_puff_basis));
        assert_eq!(deferred.raw_live,steam.sim.puffs.len());
        for i in 0..steam.sim.puffs.len() {
            assert!(same(deferred.raw_ref(i).unwrap(),&plain.raw_quad(i).unwrap()));
            let direction=(steam.sim.puffs[i].position-camera).normalize_or_zero();
            assert!(same(deferred.raw_ref(i).unwrap(),&steam.live_draw().puff_mesh(i,camera,direction).vertices));
        }
        // World sets keep their one shared basis; the publication path keeps its own.
        crate::sim_maps::with_fx_attached_persist(true,||deferred.prepare_world(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,Vec3::X));
        assert!(deferred.recipes.iter().all(|r|!r.per_puff_basis));
        crate::sim_maps::with_fx_attached_persist(true,||deferred.prepare(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,None));
        assert!(deferred.recipes.iter().all(|r|!r.per_puff_basis));
    }
    #[test]
    fn raw_world_producer_matches_legacy_without_per_quad_publications_or_warm_allocations() {
        let mut steam=super::super::tests::attached_fixture(2).steam;
        steam.update(0.2,Vec3::ZERO,&crate::collision::World::fixture(&[]));
        let camera=vec3(17.,-23.,8.);let mut buffer=Buffer::default();
        buffer.prepare_world(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,Vec3::X);
        for frame in 0..12 {
            for p in &mut steam.sim.puffs {p.age=frame as f32*0.03;p.roll=frame as f32*0.7;}
            let scope=crate::kernel_alloc::Scope::begin();
            buffer.prepare_world(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,Vec3::X);
            assert_eq!(scope.finish(),0);assert!(buffer.publications.is_empty());
            for i in 0..steam.sim.puffs.len(){assert!(same(&buffer.raw_quad(i).unwrap(),&steam.live_draw().puff_mesh(i,camera,Vec3::X).vertices));}
        }
        buffer.prepare_attached(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera);
        for i in 0..steam.sim.puffs.len() {
            let direction=(steam.sim.puffs[i].position-camera).normalize_or_zero();
            assert!(same(&buffer.raw_quad(i).unwrap(),&steam.live_draw().puff_mesh(i,camera,direction).vertices));
        }
        assert!(buffer.publications.is_empty());
        buffer.prepare(RenderPuffs::Live(&steam.sim.puffs),&steam.art.emitters,camera,None);
        assert!(buffer.raw_quad(0).is_none());assert!(buffer.geometry(0).is_some());
    }
}
