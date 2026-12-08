//! Original archive materials and animation-owned smoke; shared GPU resources.
use crate::mesh::Mesh;
use super::{
    heavy::Kind,
    Prop,
};
use crate::{
    assets::Assets, environment::Atmosphere, particles::Attached, skeletal::Transform, texture,
};
use anyhow::{Context, Result};
use macroquad::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// The core ribbon scrolls its UVs, so its base skin is uploaded repeat-keyed.
/// `fx/eyebeam5` resolves to `textures/special/purple`, which other models sample
/// clamped; the key separation keeps the two samplings apart.
const CORE_SKIN_SAMPLER: texture::Sampler = texture::Sampler::Repeat;

struct BeamRig {
    skeleton: crate::skeletal::Skeleton,
    pose: Vec<Transform>,
    root: usize,
    tip: usize,
    core: Prop,
}
impl BeamRig {
    fn load(a: &mut Assets, specs: &BTreeMap<String, texture::MaterialSpec>) -> Result<Self> {
        let (mut def, model) = super::read_model(a, "fx_beam")?;
        let skeleton =
            crate::skeletal::Skeleton::parse(&a.read(&format!("{}/{}", def.path, def.model))?)?;
        let animation = crate::skeletal::Animation::parse(
            &a.read(&format!("{}/{}", def.path, def.animations["idle"]))?,
            skeleton.bones.len(),
        )?;
        let bone = |name| {
            skeleton
                .bones
                .iter()
                .position(|b| b.name == name)
                .context("Missing beam controller")
        };
        let root = bone("Bone01")?;
        let tip = bone("Bone03")?;
        let pose = skeleton.global_pose(&animation.sample(0., false));
        def.skins.insert("all".into(), "fx/eyebeam5".into());
        let core = Prop::build_sampled(a, def, model, specs, CORE_SKIN_SAMPLER)?;
        // The core ribbon scrolls its UVs, so its base skin was uploaded
        // repeat-keyed. Nothing is rewrapped after upload: the shared cache hands
        // the same texture to other consumers.
        Ok(Self {
            skeleton,
            pose,
            root,
            tip,
            core,
        })
    }
    fn draw(&mut self, outer: &mut Prop, source: Transform, end: Vec3, time: f32, camera: Vec3) {
        let length = source.translation.distance(end);
        if length < 0.01 {
            return;
        }
        let rotation = Quat::from_rotation_arc(Vec3::Z, (end - source.translation) / length);
        // Two orbiting blue beams and the purple core are visible in the
        // original setup. Root scaling stretches the body; the distal
        // controller cancels that scale so the end cap keeps its size.
        for lane in 0..3 {
            let stretch = (length / 200.).max(0.0001);
            let mut pose = self.pose.clone();
            let scales = crate::skeletal::scale_pose(
                &self.skeleton,
                &mut pose,
                &[
                    (self.root, stretch),
                    (self.tip, if lane == 2 { 2. } else { 0.5 } / stretch),
                ],
            );
            let points: Vec<Vec<Vec3>> = self
                .skeleton
                .surfaces
                .iter()
                .map(|s| {
                    s.vertices
                        .iter()
                        .map(|v| {
                            v.weights
                                .iter()
                                .map(|w| pose[w.bone].point(w.offset * scales[w.bone]) * w.amount)
                                .sum()
                        })
                        .collect()
                })
                .collect();
            let (low, high) = points
                .iter()
                .flatten()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), p| {
                    (low.min(p.z), high.max(p.z))
                });
            let phase = time * 6. + lane as f32 * 3.1;
            let orbit = if lane < 2 {
                vec3(phase.sin(), phase.cos(), 0.) * 5.
            } else {
                Vec3::ZERO
            };
            let prop = if lane == 2 {
                &mut self.core
            } else {
                &mut *outer
            };
            for (mesh, points) in prop
                .meshes_at(
                    Transform {
                        translation: Vec3::ZERO,
                        rotation: Quat::IDENTITY,
                    },
                    1.,
                    true,
                    0.,
                    false,
                )
                .iter_mut()
                .zip(points)
            {
                for (v, p) in mesh.vertices.iter_mut().zip(points) {
                    let along = ((p.z - low) / (high - low).max(0.001)).clamp(0., 1.);
                    let p = vec3(p.x, p.y, along * length)
                        + orbit * (std::f32::consts::PI * along).sin();
                    v.position = source.translation + rotation * p;
                    v.normal = Vec4::ZERO;
                }
                crate::render_fx::skin_effect(mesh, time, 1.);
            }
        }
        // From the shoulder camera the narrow, cutout cone is viewed nearly
        // end-on. Keep a continuous, camera-facing core between the same two
        // collision endpoints, using the original purple beam texture.
        let axis = (end - source.translation) / length;
        let side = axis
            .cross(camera - source.translation.lerp(end, 0.5))
            .try_normalize()
            .unwrap_or(rotation * Vec3::X)
            * 2.;
        let scroll = time * -2.;
        let vertices = [
            (source.translation - side, vec2(0., scroll)),
            (end - side, vec2(0., scroll + length / 128.)),
            (end + side, vec2(1., scroll + length / 128.)),
            (source.translation + side, vec2(1., scroll)),
        ]
        .into_iter()
        .map(|(position, uv)| Vertex {
            position, uv, normal: Vec4::ZERO, color: [255; 4],
        })
        .collect();
        crate::render_fx::effect(&Mesh::new(crate::mesh::MeshData { upload_identity: self.core.meshes.first().and_then(|m| m.upload_identity), surface: None,
            vertices,
            indices: vec![0, 1, 2, 0, 2, 3],
            texture: self.core.meshes.first().and_then(|m| m.texture.clone()),
        }), crate::materials::Blend::AlphaAdd);
    }
}
/// Vita budget for the whole Blunderbuss shot. The rc10 console profile
/// (`v14/playtest-rc10-blunder/blunder-profile.log`) shows frame pacing in
/// whole vblanks: before the shot this grounds2 view draws in 30 to 33 ms, so
/// any blended work that outlives the blast keeps every frame at 50 ms (3
/// vblanks) until it dies. The cloud is gone 2 s after impact; the shot
/// itself left two longer tails that no earlier budget touched:
/// - `prj_blunderbuss` emits an `fx_blunderproj` sphere every 20 ms of flight
///   that lives 4 s (scale 5, scalerate -1). The port drew one skinned,
///   environment-mapped mesh per sphere per frame, up to 200 of them;
/// - the `w_blunderbuss` fire clip spawns 15 `detailsmoke` puffs at the strike
///   plate (frame 4) and 15 at the barrel (frame 15, the launch) that live 2 to
///   3 s.
///
/// In the default retained-renderer budget:
/// - the trail keeps every retail birth and its 5-to-1 shrink, run over
///   `TRAIL_LIFE` (1.25 s) instead of 4 s, so at most 63 spheres are drawn;
/// - the gun keeps 6 of each 15 smoke puffs (`DR-20` conversion) for half
///   their retail life;
/// - `fx_blundersplode_stage2` and `_person` draw their sprites by the
///   original size law: as wide as the image times the TIKI `scale`, with a
///   compounding `scalerate` (`Attached::retail_sprite_size`). The fireball
///   cards are 16-pixel images, so a card starts 80 units across, not 320. The
///   burst conversion keeps 12 of the 30 fire9 flames and 4 of each 30 cards;
///   every kept birth is a retail birth. Flames grow at most 1.2 per second and
///   cards 0.8 (retail 1.5), so a flame reaches about 560 units across;
/// - the wall dust spawns at a thirty-second of its rate and grows at most 0.5
///   per second (retail 1.3).
/// Rates, lives and growth caps are port tuning, not retail constants.
const BLAST_CARD_SCALE: f32 = 2.;
const BLAST_FLAME_DETAIL: f32 = 0.4;
/// Applied after the flame detail: a 30-card spawn keeps 12, then 4.
const BLAST_CARD_DETAIL: f32 = 0.4;
const BLAST_FLAME_GROWTH_CAP: f32 = 1.2;
const BLAST_CARD_GROWTH_CAP: f32 = 0.8;
const BLAST_DUST_RATE: f32 = 1. / 32.;
const BLAST_DUST_GROWTH_CAP: f32 = 0.5;
const GUN_SMOKE_DETAIL: f32 = 0.4;
const GUN_SMOKE_LIFE: f32 = 0.5;
/// Retail `fx_blunderproj` emitter: 50 spheres per second of flight, each
/// born at scale 5 and shrinking by 1 per second for 4 s.
const TRAIL_RATE: f32 = 50.;
const TRAIL_RETAIL_LIFE: f32 = 4.;
const VITA_TRAIL_LIFE: f32 = 1.25;
#[derive(Clone, Copy)]
struct BlunderbussFx { full: bool }
impl BlunderbussFx {
    fn trail_life(self) -> f32 {
        if self.full { TRAIL_RETAIL_LIFE } else { VITA_TRAIL_LIFE }
    }

    fn tune_burst(self, burst: &mut Attached, widths: &[Option<f32>]) -> u32 {
        if self.full { burst.retail_sprite_size(widths); 0 }
        else { blast_budget(burst, widths) }
    }

    fn tune(self, gun: &mut Attached, dust: &mut Attached, bursts: &mut [Attached]) {
        for burst in bursts {
            let widths = burst.sprite_widths();
            self.tune_burst(burst, &widths);
        }
        if self.full {
            for emitter in [gun, dust] {
                let widths = emitter.sprite_widths();
                emitter.retail_sprite_size(&widths);
            }
        } else {
            gun_smoke_budget(gun);
            dust_budget(dust);
        }
    }
}

/// A trail sphere's scale `elapsed` seconds after its birth, or `None` once it
/// has died. Under the Vita budget the retail 5-to-1 shrink runs over `life`.
fn trail_scale(elapsed: f32, life: f32) -> Option<f32> {
    (elapsed < life).then(|| 5. - 4. * elapsed.max(0.) / life)
}
fn is_card(image: &str) -> bool {
    image.starts_with("meta")
}
fn is_flame(image: &str) -> bool {
    image.starts_with("fire9")
}
/// `widths` holds each emitter's image width, as `Attached::sprite_widths`
/// reads it. Returns the burst sprites removed per explosion.
fn blast_budget(burst: &mut Attached, widths: &[Option<f32>]) -> u32 {
    // `burst_detail` compares the authored TIKI scale, so it runs before resizing.
    let removed = burst.burst_detail(0., BLAST_FLAME_DETAIL)
        + burst.burst_detail(BLAST_CARD_SCALE, BLAST_CARD_DETAIL);
    burst.retail_sprite_size(widths);
    burst.limit_growth_where(is_flame, BLAST_FLAME_GROWTH_CAP);
    burst.limit_growth_where(is_card, BLAST_CARD_GROWTH_CAP);
    removed
}
fn dust_budget(dust: &mut Attached) {
    dust.scale_rate(BLAST_DUST_RATE);
    dust.limit_growth(BLAST_DUST_GROWTH_CAP);
}
/// Returns the smoke puffs removed per shot.
fn gun_smoke_budget(gun: &mut Attached) -> u32 {
    let removed = gun.burst_detail(0., GUN_SMOKE_DETAIL);
    gun.scale_life(GUN_SMOKE_LIFE);
    removed
}

pub(super) struct Art {
    blunderbuss: BlunderbussFx,
    props: Vec<Prop>,
    beam: BeamRig,
    templates: Vec<Attached>,
    emitters: BTreeMap<(usize, u32), Attached>,
    pub atmosphere: std::cell::RefCell<Atmosphere>,
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Wrap state is GPU state, not texels, so the shared-upload readback cannot
    /// see it. The beam core must be uploaded repeat-keyed and must never change
    /// a (possibly shared) sampler after upload.
    #[test]
    fn the_beam_core_is_uploaded_repeat_keyed_and_never_rewrapped() {
        assert_eq!(CORE_SKIN_SAMPLER, texture::Sampler::Repeat);
        let source = include_str!("heavy_art.rs");
        assert!(
            !source.contains(concat!("texture_set", "_wrap")),
            "no post-upload sampler mutation in the beam: ask for the repeat key instead"
        );
    }

    /// One arm of the whole-shot timeline: which budget each part gets.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Arm { Retail, Rc10, Vita }
    /// The rc10 cloud and dust budget (`2180aaa2`), kept for comparison.
    fn rc10_budget(burst: &mut Attached, dust: &mut Attached, widths: &[Option<f32>]) {
        burst.burst_detail(0., 0.3);
        burst.burst_detail(BLAST_CARD_SCALE, 0.4);
        burst.retail_sprite_size(widths);
        burst.limit_growth(0.4);
        dust.scale_rate(1. / 16.);
        dust.limit_growth(0.5);
    }
    /// Screen fill of the trail spheres in full-screen equivalents, with the
    /// geometry of `particles::tests::screens`: camera at `distance` on +X
    /// looking down -X, 90-degree field of view, 768 x 436. A sphere is drawn
    /// back-face culled, so one that holds the eye covers nothing. Births sit
    /// on the flight line, one per 20 ms of flight from `launch_x`.
    /// Returns (screens, spheres drawn).
    fn trail_screens(t: f32, flight: f32, launch_x: f32, radius: f32, life: f32, distance: f32) -> (f32, usize) {
        let (w, h) = (768_f32, 436_f32);
        let (mut fill, mut drawn) = (0., 0);
        let last = (t.min(flight) * TRAIL_RATE).floor() as u32;
        for i in 0..=last {
            let birth = i as f32 / TRAIL_RATE;
            let Some(scale) = trail_scale(t - birth, life) else { continue; };
            drawn += 1;
            let depth = distance - (launch_x - 2500. * birth);
            let r = radius * scale;
            if depth <= r { continue; }
            let half = (std::f32::consts::PI.sqrt() / 2.) * r / depth * (w / 2.);
            fill += half.min(w / 2.) * 2. * half.min(h / 2.) * 2. / (w * h);
        }
        (fill, drawn)
    }

    /// The whole Blunderbuss shot from launch to 4.5 s, through the real attached
    /// samplers at 30 Hz with the stock sprite images: the gun smoke of the
    /// `w_blunderbuss` fire clip, the `fx_blunderproj` trail, the
    /// `fx_blundersplode_stage2` or `_person` cloud and the wall dust. Arms:
    /// retail, rc10 (`2180aaa2`) and the current Vita budget. The camera looks
    /// at the blast from 200, 400 and 800 units; the barrel is 140 units in
    /// front of it (the gameplay camera sits 128 units behind Alice) and the
    /// ball flies the rest at 2500 units per second. Fill is in full-screen
    /// equivalents on the 768 x 436 target (`particles::tests::screens`).
    #[test]
    fn the_whole_vita_blunderbuss_shot_stays_inside_the_fill_budget() -> Result<()> {
        use crate::particles::tests::{census, puff_bits, screens_of, sprite_images, sprite_list, untextured};
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let specs = texture::read_materials(&mut assets)?;
        // Each emitter's stock image width and blend, through the loader's own resolution.
        let material = |assets: &mut Assets, image: &str| -> Result<(String, f32, bool)> {
            let stage = specs.get(image).and_then(|s| s.stages.first()).context("sprite shader")?;
            let path = texture::resolve(assets, &stage.images[0], &specs).context("sprite image")?;
            let width = texture::decode(assets, &path)?.width as f32;
            let additive = matches!(stage.blend, crate::materials::Blend::Add | crate::materials::Blend::AlphaAdd);
            Ok((path, width, additive))
        };
        assert_eq!(material(&mut assets, "meta")?.1, 16.);
        assert_eq!(material(&mut assets, "metared")?.1, 16.);
        assert_eq!(material(&mut assets, "fire9")?.1, 64.);
        assert_eq!(material(&mut assets, "dustball")?.1, 64.);
        assert_eq!(material(&mut assets, "detailsmoke")?.1, 64.);
        let tik = |assets: &mut Assets, name: &str| -> Result<String> {
            Ok(String::from_utf8_lossy(&assets.read(&format!("models/{name}.tik"))?).into_owned())
        };
        // The trail sphere: the retail emitter and the model radius at scale 1.
        let ball = tik(&mut assets, "prj_blunderbuss")?;
        for line in ["model models/fx_blunderproj.tik", "scale 5", "scalerate -1", "life 4", "spawnrate 50"] {
            assert!(ball.contains(line), "prj_blunderbuss: {line}");
        }
        let (_, sphere) = super::super::read_model(&mut assets, "fx_blunderproj")?;
        let radius = sphere.surfaces.iter().flat_map(|s| s.frames.iter().flatten()).map(|p| p.length()).fold(0., f32::max);
        assert!((7. ..8.).contains(&radius), "fx_blunderproj radius {radius}");
        let mut gun = untextured(&tik(&mut assets, "w_blunderbuss")?, Some(0.05));
        assert_eq!(sprite_images(&gun), ["detailsmoke", "detailsmoke"]);
        gun.orient_velocity("burst0");
        gun.orient_velocity("burst1");
        let wall = tik(&mut assets, "fx_blundersplode_wall")?;
        let pose = |_: f32, _: Option<&str>| Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY };
        // The aim points down -X, away from the camera.
        let aim = Quat::from_rotation_z(std::f32::consts::PI);
        // Per hit: [arm][distance] -> peaks of [smoke, trail, cards, fire9, dust, total].
        for name in ["fx_blundersplode_stage2", "fx_blundersplode_person"] {
            let retail = untextured(&tik(&mut assets, name)?, Some(0.05));
            let mut keys = std::collections::BTreeSet::new();
            let mut widths = vec![];
            for image in sprite_images(&retail) {
                assert!(is_card(&image) || is_flame(&image), "{name}: {image}");
                let (path, width, additive) = material(&mut assets, &image)?;
                widths.push(Some(width));
                keys.insert((path, additive));
            }
            // Material batching merges by texture and blend: three draws for the burst.
            assert_eq!(keys.len(), 3, "{name}: {keys:?}");
            let arms = [Arm::Retail, Arm::Rc10, Arm::Vita];
            let mut peaks = [[[0_f32; 6]; 3]; 3];
            let mut tails = [[0_f32; 3]; 3];
            let mut fire = [[0_f32; 3]; 3];
            let mut biggest = [0_f32; 3];
            let mut buckets = [[[0_f32; 9]; 3]; 3];
            for (a, arm) in arms.into_iter().enumerate() {
                let mut burst = retail.fork();
                let mut dust = untextured(&wall, None);
                let mut smoke = gun.fork();
                let trail_life = match arm {
                    Arm::Retail | Arm::Rc10 => TRAIL_RETAIL_LIFE,
                    Arm::Vita => VITA_TRAIL_LIFE,
                };
                match arm {
                    Arm::Retail => {
                        assert_eq!((BlunderbussFx { full: true }).tune_burst(&mut burst, &widths), 0);
                        smoke.retail_sprite_size(&[Some(64.); 2]);
                        dust.retail_sprite_size(&[Some(64.); 8]);
                    }
                    Arm::Rc10 => rc10_budget(&mut burst, &mut dust, &widths),
                    Arm::Vita => {
                        assert_eq!((BlunderbussFx { full: false }).tune_burst(&mut burst, &widths), 5 * 26 + 18, "{name}");
                        dust_budget(&mut dust);
                        assert_eq!(gun_smoke_budget(&mut smoke), 2 * 9);
                    }
                }
                // Every Vita cloud birth is a retail birth: same place, age, life and travel.
                let mut counted = retail.fork();
                counted.burst_detail(0., BLAST_FLAME_DETAIL);
                counted.burst_detail(BLAST_CARD_SCALE, BLAST_CARD_DETAIL);
                let mut all = retail.fork();
                for (d, distance) in [200_f32, 400., 800.].into_iter().enumerate() {
                    let barrel = vec3(distance - 140., 0., -10.);
                    let flight = (distance - 140.) / 2500.;
                    for frame in 0..=135 {
                        let t = frame as f32 / 30.;
                        // The fire clip launches the ball at its frame 15.
                        smoke.sample(t + 0.75, 1., |_, _| Transform { translation: barrel, rotation: aim }, |_, _, _| true);
                        let (trail, _) = trail_screens(t, flight, barrel.x, radius, trail_life, distance);
                        let age = t - flight;
                        let mut cloud = [0.; 3];
                        if age >= 0. {
                            burst.sample(age, 1., pose, |_, _, _| true);
                            dust.sample(age, 1., pose, |_, t, on| on && t < 0.7);
                            cloud = [screens_of(&burst, distance, is_card), screens_of(&burst, distance, is_flame),
                                screens_of(&dust, distance, |_| true)];
                            if arm == Arm::Vita && d == 0 {
                                counted.sample(age, 1., pose, |_, _, _| true);
                                all.sample(age, 1., pose, |_, _, _| true);
                                let all = puff_bits(&all);
                                assert!(puff_bits(&counted).iter().all(|p| all.contains(p)), "{name} at {age}");
                                assert_eq!(census(&counted).0, census(&burst).0, "{name} at {age}");
                            }
                            if (0.5..=1.).contains(&age) {
                                fire[a][d] += (cloud[0] + cloud[1]) / 16.;
                            }
                            for (_, r) in sprite_list(&burst) {
                                biggest[a] = biggest[a].max(2. * r);
                            }
                        }
                        let parts = [screens_of(&smoke, distance, |_| true), trail, cloud[0], cloud[1], cloud[2]];
                        let total: f32 = parts.iter().sum();
                        for (peak, value) in peaks[a][d].iter_mut().zip(parts.into_iter().chain([total])) {
                            *peak = peak.max(value);
                        }
                        // Anything still drawn 2.2 s after the impact outlives the blast.
                        if age >= 2.2 {
                            tails[a][d] = tails[a][d].max(total);
                        }
                        let bucket = &mut buckets[a][d][(frame / 15).min(8) as usize];
                        *bucket = bucket.max(total);
                    }
                }
            }
            let round = |v: f32| (v * 100.).round() / 100.;
            for (a, arm) in arms.into_iter().enumerate() {
                for (d, distance) in [200, 400, 800].into_iter().enumerate() {
                    eprintln!("{name} {arm:?} {distance} u: [smoke, trail, cards, fire9, dust, total] peaks {:?}; \
                        total by 0.5 s from launch {:?}; tail {}; fire 0.5-1 s after impact {}",
                        peaks[a][d].map(round), buckets[a][d].map(round), round(tails[a][d]), round(fire[a][d]));
                }
                eprintln!("{name} {arm:?}: widest cloud sprite {} u", biggest[a].round());
            }
            let [_, rc10, vita] = [0, 1, 2];
            for d in 0..3 {
                // The whole shot, every part together, stays inside 4.5 screens at all times.
                assert!(peaks[vita][d][5] <= 4.5, "{name} {d}: {:?}", peaks[vita][d]);
                // Nothing outlives the blast on the Vita; rc10 kept the trail and smoke for seconds.
                assert_eq!(tails[vita][d], 0., "{name} {d}");
                assert!(tails[rc10][d] > 0., "{name} {d}");
                // The gun smoke and the trail stay small at every moment.
                assert!(peaks[vita][d][0] + peaks[vita][d][1] <= 0.5, "{name} {d}: {:?}", peaks[vita][d]);
                // The fireball is back: at least 1.5 times rc10's fire in the half second after the burst.
                assert!(fire[vita][d] >= 1.5 * fire[rc10][d], "{name} {d}: {:?} against {:?}", fire[vita], fire[rc10]);
                // Fire, not dust, fills the blast.
                assert!(peaks[vita][d][2] + peaks[vita][d][3] > 2. * peaks[vita][d][4], "{name} {d}: {:?}", peaks[vita][d]);
            }
            assert!(fire[vita][0] >= 1., "{name}: {:?}", fire[vita]);
            // Flames grow to over 400 units across again (rc10 stopped at 173).
            assert!(biggest[vita] >= 400. && biggest[vita] >= 2.5 * biggest[rc10], "{name}: {biggest:?}");
        }
        // A missed shot flies its whole 5 s life: rc10 drew 200 trail spheres a frame, the Vita budget 63.
        let missed = |life| (0..=150).map(|f| trail_screens(f as f32 / 30., 5., 0., radius, life, 1e6).1).max().unwrap_or(0);
        let counts = [true, false].map(|full| missed(BlunderbussFx { full }.trail_life()));
        assert_eq!(counts, [200, 63]);
        Ok(())
    }
}
impl Art {
    pub fn clear(&mut self) {
        self.emitters.clear();
    }
    pub(super) fn reset_for_restore(&mut self) {
        let Self { props, beam, emitters, .. } = self;
        let BeamRig { skeleton: _, pose: _, root: _, tip: _, core } = beam;
        emitters.clear();
        core.reset_render_cache();
        for prop in props {
            prop.reset_render_cache();
        }
    }
    pub fn load(a: &mut Assets, specs: &BTreeMap<String, texture::MaterialSpec>) -> Result<Self> {
        let mut props = vec![];
        for (name, clip) in [
            ("w_blunderbuss", "fire"),
            ("prj_blunderbuss", "idle"),
            ("fx_eyestaff_spiral", "idle"),
            ("prj_eyestaff_comet", "idle"),
            ("fx_beam", "idle"),
            ("fx_blunderproj", "idle"),
            ("fx_blundersplode_wall", "idle"),
            ("fx_shockwave", "idle"),
        ] {
            props.push(
                Prop::load_animation(a, name, clip, specs).with_context(|| name.to_string())?,
            );
        }
        let mut templates = vec![];
        for (name, burst) in [
            ("fx_eyestaff_charge", false),
            ("fx_eyestaff_spiral", false),
            ("prj_eyestaff_comet", false),
            ("fx_eyestaff_splode", true),
            ("w_blunderbuss", true),
            ("fx_blundersplode_wall", false),
            ("fx_blundersplode_stage2", true),
            ("fx_blundersplode_person", true),
            ("fx_eyestaff_launcher", false),
            ("fx_eyestaff_comet", false),
        ] {
            templates.push(
                if burst {
                    Attached::load_bursts(a, name, 0.05, specs)?
                } else {
                    Attached::load(a, name, specs)?
                }
                .with_context(|| format!("Missing {name} particles"))?,
            );
        }
        templates[0].orient_velocity("spiral");
        templates[0].orient_velocity("pulsetest");
        // Hundreds of overlapping charge sprites otherwise cover the entire
        // beam at the gameplay camera distance. Keep their travel and cadence,
        // reducing only the billboard size and accumulated brightness.
        templates[0].resize(0.2);
        templates[0].attenuate(0.45);
        templates[4].orient_velocity("burst0");
        templates[4].orient_velocity("burst1");
        let blunderbuss = BlunderbussFx { full: crate::config_input::blunderbuss_full_density() };
        let [_, _, _, _, gun, dust, burst @ .., _, _] = templates.as_mut_slice() else { unreachable!() };
        blunderbuss.tune(gun, dust, burst);
        Ok(Self {
            blunderbuss,
            beam: BeamRig::load(a, specs)?,
            props,
            templates,
            emitters: Default::default(),
            atmosphere: Default::default(),
        })
    }
    pub(super) fn cannon_may_reflect(&self, pose: Transform, scale: f32, cull: &crate::render::MirrorCull) -> bool {
        self.props[0].may_reflect(pose, scale, cull)
    }
    pub fn cannon(&mut self, pose: Transform, scale: f32, time: f32, fullbright: bool) {
        self.props[0].draw_frame(pose, scale, fullbright, time, false);
    }
    pub(crate) fn draw_input(
        &mut self,
        s: super::heavy::RenderView<'_>,
        view_muzzle: Option<Vec3>,
        camera: Vec3,
        fullbright: bool,
        first_person: bool,
        body: &crate::character::SkinMaterial,
    ) {
        let mut active = BTreeSet::new();
        let atmosphere = self.atmosphere.borrow();
        if let Some(c) = s.charge {
            let source = Transform {
                translation: view_muzzle.unwrap_or(c.pose.translation),
                ..c.pose
            };
            let view_offset = source.translation - c.pose.translation;
            let key = (0, c.id);
            active.insert(key);
            self.emitters
                .entry(key)
                .or_insert_with(|| self.templates[0].fork())
                .draw(
                    c.age as f32,
                    // The hand is much closer to the eye in first person.
                    // Keep the charge glow from obscuring the beam and aim.
                    if first_person { 0.65 } else { 1. },
                    |t, _| {
                        let mut pose = c.trail.sample(t, c.pose);
                        pose.translation += view_offset;
                        pose
                    },
                    |name, t, _| match name {
                        "sparkle" => c.alternate || t < 2.15,
                        "sparkle2" | "spiral" | "pulsetest" => !c.alternate && t >= 2.15,
                        _ => false,
                    },
                    camera,
                    &atmosphere,
                );
            if !c.alternate && c.age >= 2.3 {
                body.bind();
                self.beam
                    .draw(&mut self.props[4], source, c.end, c.age as f32, camera);
            }
        }
        if let Some((age, pose)) = s.ignition {
            #[cfg(feature = "vita_renderer")]
            let _scope = crate::render_fx::blunderbuss_scope(self.blunderbuss.full);
            let key = (4, 0);
            active.insert(key);
            let prop = &self.props[0];
            self.emitters
                .entry(key)
                .or_insert_with(|| self.templates[4].fork())
                .draw(
                    age as f32,
                    1.,
                    |t, tag| Transform {
                        translation: prop.point_at(pose, tag.unwrap_or("tag_barrel"), t),
                        rotation: pose.rotation,
                    },
                    |_, _, _| true,
                    camera,
                    &atmosphere,
                );
        }
        for (p, age, stop) in
            s.shots
                .iter()
                .map(|p| (p, p.age as f32, None))
                .chain(s.impacts.iter().filter_map(|i| {
                    i.source
                        .as_ref()
                        .map(|p| (p, (p.age + i.age) as f32, Some(p.age as f32)))
                }))
        {
            let index = match p.kind {
                Kind::Cannon => 1,
                Kind::Spiral => 2,
                Kind::Comet => 3,
            };
            body.bind();
            if stop.is_none() {
                self.props[index].draw_frame(p.pose(), 1., fullbright, p.age as f32, true);
            }
            if p.kind == Kind::Cannon {
                #[cfg(feature = "vita_renderer")]
                let _scope = crate::render_fx::blunderbuss_scope(self.blunderbuss.full);
                let life = self.blunderbuss.trail_life();
                let fallback = p.pose();
                let last = (p.age as f32 * TRAIL_RATE).floor() as u32;
                for i in 0..=last {
                    let t = (last - i) as f32 / TRAIL_RATE;
                    let elapsed = age - t;
                    let Some(scale) = trail_scale(elapsed, life) else {
                        break;
                    };
                    let pose = p.trail.sample(t, fallback);
                    for m in self.props[5].meshes_at(pose, scale, true, elapsed, false) {
                        crate::render_fx::skin_effect(m, elapsed, 1.);
                    }
                }
            } else {
                let k = if p.kind == Kind::Spiral { 1 } else { 2 };
                let key = (k, p.id);
                active.insert(key);
                let prop = &self.props[index];
                self.emitters
                    .entry(key)
                    .or_insert_with(|| self.templates[k].fork())
                    .draw(
                        age,
                        1.,
                        |t, tag| {
                            let pose = p.trail.sample(t, p.pose());
                            Transform {
                                translation: prop.point_at(pose, tag.unwrap_or("tag_origin"), t),
                                rotation: pose.rotation,
                            }
                        },
                        |_, t, on| on && stop.is_none_or(|stop| t <= stop),
                        camera,
                        &atmosphere,
                    );
            }
        }
        for v in s.volleys.iter() {
            let key = (8, v.id);
            active.insert(key);
            self.emitters
                .entry(key)
                .or_insert_with(|| self.templates[8].fork())
                .draw(
                    v.age as f32,
                    1.,
                    |_, _| Transform {
                        translation: v.origin,
                        rotation: Quat::from_rotation_arc(Vec3::X, Vec3::Z),
                    },
                    |_, t, on| on && (t as f64) < v.duration,
                    camera,
                    &atmosphere,
                );
            // The launcher emits upward cosmetic comets at 3/s. The native
            // attack schedules separate damaging comets from the ceiling.
            for i in 0..16_u32 {
                let birth = i as f32 / 3.;
                let age = v.age as f32 - birth;
                if birth as f64 >= v.duration || !(0. ..7.5).contains(&age) {
                    continue;
                }
                let mut seed = v.id.wrapping_mul(7919).wrapping_add(i);
                let mut random = || {
                    seed = seed.wrapping_mul(214013).wrapping_add(2531011);
                    ((seed >> 16) & 32767) as f32 / 16384. - 1.
                };
                let origin = v.origin + vec3(random() * 100., random() * 100., 0.);
                let velocity = vec3(random() * 50., random() * 50., 1300.);
                let key = (9, v.id.wrapping_mul(16).wrapping_add(i));
                active.insert(key);
                self.emitters
                    .entry(key)
                    .or_insert_with(|| self.templates[9].fork())
                    .draw(
                        age,
                        1.,
                        |t, _| Transform {
                            translation: origin + velocity * t,
                            rotation: Quat::from_rotation_arc(Vec3::X, Vec3::Z),
                        },
                        |_, t, on| on && t < 5.,
                        camera,
                        &atmosphere,
                    );
            }
        }
        for p in s.impacts.iter() {
            let pose = Transform {
                translation: p.origin,
                rotation: Quat::from_rotation_arc(Vec3::X, p.normal),
            };
            if p.kind != Kind::Cannon {
                let key = (3, p.id);
                active.insert(key);
                self.emitters
                    .entry(key)
                    .or_insert_with(|| self.templates[3].fork())
                    .draw(
                        p.age as f32,
                        1.,
                        |_, _| pose,
                        |_, _, _| true,
                        camera,
                        &atmosphere,
                    );
                if p.age < 0.5 {
                    body.bind();
                    for m in self.props[7].meshes_at(
                        pose,
                        1. + p.age as f32 * 5.,
                        true,
                        p.age as f32,
                        false,
                    ) {
                        crate::render_fx::skin_effect(m, p.age as f32, 1. - p.age as f32 * 2.);
                    }
                }
            } else {
                #[cfg(feature = "vita_renderer")]
                let _scope = crate::render_fx::blunderbuss_scope(self.blunderbuss.full);
                for k in [5, if p.actor { 7 } else { 6 }] {
                    let key = (k, p.id);
                    active.insert(key);
                    let prop = &self.props[6];
                    self.emitters
                        .entry(key)
                        .or_insert_with(|| self.templates[k].fork())
                        .draw(
                            p.age as f32,
                            1.,
                            |t, tag| {
                                let pose = Transform {
                                    rotation: pose.rotation
                                        * Quat::from_rotation_x(t * 1300_f32.to_radians()),
                                    ..pose
                                };
                                Transform {
                                    translation: prop.point_at(
                                        pose,
                                        tag.unwrap_or("tag_origin"),
                                        t,
                                    ) * 1.,
                                    rotation: pose.rotation,
                                }
                            },
                            |_, t, on| k != 5 || (on && t < 0.7),
                            camera,
                            &atmosphere,
                        );
                }
            }
        }
        self.emitters.retain(|key, _| active.contains(key));
    }
}

/// Actor eye attacks use the same native effect rig as the Eye Staff.
pub(crate) struct EnemyBeam { rig: BeamRig, outer: Prop }
impl EnemyBeam {
    pub(crate) fn load(a: &mut Assets, specs: &BTreeMap<String, texture::MaterialSpec>) -> Result<Self> {
        Ok(Self { rig: BeamRig::load(a, specs)?, outer: Prop::load(a, "fx_beam", specs)? })
    }
    pub(crate) fn draw(&mut self, from: Vec3, to: Vec3, time: f32, camera: Vec3) {
        self.rig.draw(&mut self.outer, Transform { translation: from, rotation: Quat::IDENTITY }, to, time, camera);
    }
}
