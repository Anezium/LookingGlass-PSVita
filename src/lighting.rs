//! Bounded original-declaration lights, occluded flares and projected contact shadows.
use crate::mesh::Mesh;
use crate::{assets::Assets, collision::World, texture};
use anyhow::Result;
use macroquad::prelude::*;
use std::cell::RefCell;

#[derive(Clone, Copy, Debug)]
pub struct Light {
    pub position: Vec3,
    pub color: Vec3,
    pub radius: f32,
    pub only_models: bool,
    pub flare: bool,
}
thread_local! {
    static LIGHTS: RefCell<Vec<Light>> = const {RefCell::new(Vec::new())};
    static SHADOW: RefCell<Option<Texture2D>> = const {RefCell::new(None)};
    static FLARE: RefCell<Option<Texture2D>> = const {RefCell::new(None)};
    static CROQUET: RefCell<Vec<Light>> = const {RefCell::new(Vec::new())};
}
/// Owned collision-resolved input. Publication owns the renderer TLS; extraction
/// never installs lights or retains World. This serial boundary is not Send proof.
pub(crate) struct Selection {
    lights: Vec<Light>,
    candidates: usize,
    sweeps: usize,
    reused: usize,
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    elapsed_ms: f64,
}
impl Selection {
    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.lights.len() * std::mem::size_of::<Light>()
    }
    pub(crate) fn capacity_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.lights.capacity() * std::mem::size_of::<Light>()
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
    let (lights, candidates, sweeps) = select_visible(lights, eye, limit, early, |l| {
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
    Selection { lights, candidates, sweeps, reused,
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
    let Selection { lights, candidates, sweeps, reused,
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
    LIGHTS.with(|v| *v.borrow_mut() = lights);
}
fn select_visible(mut lights: Vec<Light>, eye: Vec3, limit: usize, early: bool,
    mut visible: impl FnMut(&Light) -> bool) -> (Vec<Light>, usize, usize) {
    lights.retain(|l| {
        l.position.is_finite() && l.color.is_finite() && l.radius > 0. && l.radius <= 8192.
    });
    lights.sort_by(|a, b| score(*b, eye).total_cmp(&score(*a, eye)));
    lights.truncate(32);
    let candidates = lights.len();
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
    (lights, candidates, sweeps)
}

fn score(light: Light, eye: Vec3) -> f32 {
    light.radius / (light.position.distance(eye) + light.radius)
}
pub(crate) fn fixture_lights(lights: Vec<Light>) {
    LIGHTS.with(|v| *v.borrow_mut() = lights.into_iter().take(8).collect());
}
pub(crate) fn count() -> usize {
    LIGHTS.with(|l| l.borrow().len())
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
    LIGHTS.with(|lights| {
        let lights = lights.borrow();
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
                light.map_or(Vec4::ZERO, |l| l.color.extend(1.)),
            );
        }
    });
}
/// The direct actor shader receives the same selected lights and models-only mask.
#[cfg(feature = "vita_renderer")]
pub(crate) fn packed(model: bool, enabled: bool) -> [[f32; 4]; 16] {
    LIGHTS.with(|lights| {
        let lights = lights.borrow();
        let mut result = [[0.; 4]; 16];
        for i in 0..8 {
            if let Some(l) = lights
                .get(i)
                .filter(|l| enabled && (model || !l.only_models))
            {
                result[i * 2] = l.position.extend(l.radius).to_array();
                result[i * 2 + 1] = l.color.extend(1.).to_array();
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
/// Fixed-size collision results; texture and generated vertices remain renderer-owned.
#[derive(Clone,Copy)]
pub(crate) struct ShadowInput {center:Vec3,tangent:Vec3,bitangent:Vec3,radius:f32,alpha:[u8;26]}
impl ShadowInput {
    fn position(&self,index:usize)->(Vec3,Vec2) {
        if index==0 {return (self.center,Vec2::splat(0.5));}
        let a=(index-1) as f32*std::f32::consts::TAU/24.;
        (self.center+(self.tangent*a.cos()+self.bitangent*a.sin())*self.radius,vec2(a.cos(),a.sin())*0.5+Vec2::splat(0.5))
    }
}
fn shadow_geometry(world:&World,feet:Vec3,radius:f32)->(Option<ShadowInput>,u32) {
    let hit=world.sweep(feet+Vec3::Z*4.,feet-Vec3::Z*160.,Vec3::ZERO);
    if hit.fraction>=1. || hit.normal.z<0.4 {return (None,1);}
    let center=(feet+Vec3::Z*4.).lerp(feet-Vec3::Z*160.,hit.fraction)+hit.normal*0.3;
    let strength=(0.55*(1.-feet.distance(center)/160.)).clamp(0.,0.55);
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
pub(crate) fn draw_shadow_input(input:&Option<ShadowInput>) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) {return;}
    let Some(input)=input else{return;};
    let Some(texture)=SHADOW.with(|s|s.borrow().clone()) else{return;};
    let mut vertices=Vec::new();let mut indices=Vec::new();
    for i in 0..26 {let (position,uv)=input.position(i);vertices.push(Vertex{position,uv,normal:Vec4::ZERO,color:[0,0,0,input.alpha[i]]});}
    for i in 1..=24 {indices.extend([0,i,i+1]);}
    crate::render_fx::effect(&Mesh::new(crate::mesh::MeshData {upload_identity:None,surface:None,vertices,indices,texture:Some(texture)}),crate::materials::Blend::Alpha);
}
pub fn shadow(world: &World, feet: Vec3, radius: f32) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Decals) { return; }
    let Some(texture) = SHADOW.with(|s| s.borrow().clone()) else {
        return;
    };
    let hit = world.sweep(feet + Vec3::Z * 4., feet - Vec3::Z * 160., Vec3::ZERO);
    if hit.fraction >= 1. || hit.normal.z < 0.4 {
        return;
    }
    let center = (feet + Vec3::Z * 4.).lerp(feet - Vec3::Z * 160., hit.fraction) + hit.normal * 0.3;
    let strength = (0.55 * (1. - feet.distance(center) / 160.)).clamp(0., 0.55);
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
        crate::materials::Blend::Alpha,
    );
}
pub fn flares(eye: Vec3, direction: Vec3) {
    if crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx) { return; }
    let Some(texture) = FLARE.with(|s| s.borrow().clone()) else {
        return;
    };
    LIGHTS.with(|lights| {
        for l in lights.borrow().iter().filter(|l| l.flare) {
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
                color: vec3(frame as f32, i as f32, 1.), radius: 100., only_models: i%2==0, flare:i%3==0,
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
            color: vec3(i as f32, 2., 3.), radius:100., only_models:i%2==0, flare:i%3==0 }).collect();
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
            color:Vec3::ONE,radius:100.,only_models:false,flare:true}).collect();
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
                flare: false,
            })
            .collect::<Vec<_>>();
        lights.push(Light {
            position: Vec3::splat(f32::NAN),
            ..lights[0]
        });
        select(lights, Vec3::ZERO, &World::fixture(&[]));
        LIGHTS.with(|l| {
            let l = l.borrow();
            assert_eq!(l.len(), 8);
            assert_eq!(l[0].position, Vec3::ZERO);
        });
    }
    #[test]
    fn resolved_selection_survives_world_mutation_until_publication() {
        let mut world = World::fixture(&[]);
        let light = Light { position: Vec3::X * 10., color: Vec3::ONE,
            radius: 100., only_models: false, flare: true };
        let input = resolve(vec![light], Vec3::ZERO, &world);
        world.set_dynamic(vec![crate::collision::Collider::fixture(
            vec3(4., -1., -1.), vec3(6., 1., 1.))]);
        select(vec![light], Vec3::ZERO, &world);
        assert_eq!(count(), 0);
        publish(input);
        LIGHTS.with(|lights| {
            let lights = lights.borrow();
            assert_eq!(lights.len(), 1);
            assert_eq!(lights[0].position, light.position);
            assert!(lights[0].flare);
        });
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
                flare: true,
            }],
            Vec3::ZERO,
            &world,
        );
        assert_eq!(count(), 0);
    }
}

#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
pub(crate) fn selected_bits() -> Vec<Vec<u32>> {
    LIGHTS.with(|lights| lights.borrow().iter().map(|l| {
        let mut bits = l.position.to_array().map(f32::to_bits).to_vec();
        bits.extend(l.color.to_array().map(f32::to_bits));
        bits.extend([l.radius.to_bits(), u32::from(l.only_models), u32::from(l.flare)]);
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
