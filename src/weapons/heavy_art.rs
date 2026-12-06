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
/// Vita fill budget for the Blunderbuss explosion cloud. Every sprite in the
/// cloud is blended, and the SGX543 pays for each covered pixel of each layer.
/// Under `vita_renderer`, `fx_blundersplode_stage2` and `_person` draw their
/// sprites by the original size law: as wide as the image times the TIKI
/// `scale`, with a compounding `scalerate` (`Attached::retail_sprite_size`).
/// Their fireball cards are 16-pixel images, so a card starts 80 units across,
/// not 320. Retail's own `cg_effectdetail` burst conversion (`DR-20`) then keeps
/// 9 of the 30 fire9 flames and 3 of each 30 large cards; every kept birth is a
/// retail birth. The rest is port tuning, not retail constants: burst sprites
/// grow at most 0.4 per second (retail 1.5 compounds a card to about 9.5 times
/// its birth width, 760 units), and the wall dust spawns at a sixteenth of its
/// rate and grows at most 0.5 per second (retail 1.3). Host builds keep the
/// retail data.
const BLAST_CARD_SCALE: f32 = 2.;
const BLAST_FLAME_DETAIL: f32 = 0.3;
/// Applied after the flame detail: a 30-card spawn keeps 9, then 3.
const BLAST_CARD_DETAIL: f32 = 0.4;
const BLAST_GROWTH_CAP: f32 = 0.4;
const BLAST_DUST_RATE: f32 = 0.0625;
const BLAST_DUST_GROWTH_CAP: f32 = 0.5;
const VITA_BLAST_BUDGET: bool = cfg!(feature = "vita_renderer");
/// `widths` holds each emitter's image width, as `Attached::sprite_widths`
/// reads it. Returns the burst sprites removed per explosion.
fn blast_budget(burst: &mut Attached, widths: &[Option<f32>]) -> u32 {
    // `burst_detail` compares the authored TIKI scale, so it runs before resizing.
    let removed = burst.burst_detail(0., BLAST_FLAME_DETAIL)
        + burst.burst_detail(BLAST_CARD_SCALE, BLAST_CARD_DETAIL);
    burst.retail_sprite_size(widths);
    burst.limit_growth(BLAST_GROWTH_CAP);
    removed
}
fn dust_budget(dust: &mut Attached) {
    dust.scale_rate(BLAST_DUST_RATE);
    dust.limit_growth(BLAST_DUST_GROWTH_CAP);
}

pub(super) struct Art {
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

    /// The whole Blunderbuss explosion cloud, sampled through the real attached
    /// sampler at 30 Hz with the stock sprite images: retail, the rc8 card cut
    /// (`2f6b6481`), rc9 (`fecc6467`) and the current Vita budget. Fill is in
    /// full-screen equivalents on the 768 x 436 target (`particles::tests::screens`),
    /// split into the fireball cards (`meta`, `metared`), the `fire9` flames and
    /// the wall dust. Each part and the total keep their own peak.
    #[test]
    fn the_vita_blunderbuss_cloud_stays_inside_the_fill_budget() -> Result<()> {
        use crate::particles::tests::{census, puff_bits, screens_of, sprite_images, untextured};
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
        let pose = |_: f32, _: Option<&str>| Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY };
        let tik = |assets: &mut Assets, name: &str| -> Result<String> {
            Ok(String::from_utf8_lossy(&assets.read(&format!("models/{name}.tik"))?).into_owned())
        };
        let cards = |image: &str| image.starts_with("meta");
        let flames = |image: &str| image.starts_with("fire9");
        let wall = tik(&mut assets, "fx_blundersplode_wall")?;
        for name in ["fx_blundersplode_stage2", "fx_blundersplode_person"] {
            let text = tik(&mut assets, name)?;
            let retail = untextured(&text, Some(0.05));
            let mut keys = std::collections::BTreeSet::new();
            let mut widths = vec![];
            for image in sprite_images(&retail).iter().chain(&sprite_images(&untextured(&wall, None))) {
                assert!(cards(image) || flames(image) || image.starts_with("dustball"), "{name}: {image}");
                let (path, width, additive) = material(&mut assets, image)?;
                widths.push(Some(width));
                keys.insert((path, additive));
            }
            widths.truncate(sprite_images(&retail).len());
            // Material batching merges by texture and blend: four draws for the cloud.
            assert_eq!(keys.len(), 4, "{name}: {keys:?}");
            // Arms: retail, rc8, rc9, the Vita counts at retail size, the Vita budget.
            let mut arms = [retail.fork(), retail.fork(), retail.fork(), retail.fork(), retail.fork()];
            let mut dusts = [(); 5].map(|_| untextured(&wall, None));
            arms[1].burst_detail(BLAST_CARD_SCALE, 0.25);
            arms[2].burst_detail(0., 0.5);
            arms[2].burst_detail(BLAST_CARD_SCALE, 0.5);
            arms[2].retail_sprite_size(&widths);
            dusts[2].scale_rate(0.25);
            arms[3].burst_detail(0., BLAST_FLAME_DETAIL);
            arms[3].burst_detail(BLAST_CARD_SCALE, BLAST_CARD_DETAIL);
            assert_eq!(blast_budget(&mut arms[4], &widths), 5 * 27 + 21, "{name}");
            dust_budget(&mut dusts[4]);
            // Per arm: peak live sprites, then [cards, fire9, dust, total] at 200/400/800 u.
            let mut sprites = [0_usize; 5];
            let mut peaks = [[[0_f32; 4]; 3]; 5];
            for frame in 0..=90 {
                let age = frame as f32 / 30.;
                for (arm, (burst, dust)) in arms.iter_mut().zip(&mut dusts).enumerate() {
                    burst.sample(age, 1., pose, |_, _, _| true);
                    dust.sample(age, 1., pose, |_, t, on| on && t < 0.7);
                    sprites[arm] = sprites[arm].max(census(burst).0 + census(dust).0);
                    for (peak, distance) in peaks[arm].iter_mut().zip([200., 400., 800.]) {
                        let part = [screens_of(burst, distance, cards), screens_of(burst, distance, flames),
                            screens_of(dust, distance, |_| true)];
                        let value = [part[0], part[1], part[2], part.iter().sum()];
                        for (peak, value) in peak.iter_mut().zip(value) {
                            *peak = peak.max(value);
                        }
                    }
                }
                // Every Vita birth is a retail birth: same place, age, life and travel.
                let all = puff_bits(&arms[0]);
                assert!(puff_bits(&arms[3]).iter().all(|p| all.contains(p)), "{name} at {age}");
                assert_eq!(census(&arms[3]).0, census(&arms[4]).0, "{name} at {age}");
            }
            for (label, arm) in [("retail", 0), ("rc8", 1), ("rc9", 2), ("vita", 4)] {
                let [near, mid, far] = peaks[arm].map(|p| p.map(|v| (v * 100.).round() / 100.));
                eprintln!("{name} {label}: {} sprites; [cards, fire9, dust, total] screens 200 u {near:?}, 400 u {mid:?}, 800 u {far:?}",
                    sprites[arm]);
            }
            // 150 cards, 30 flames and 224 dust sprites; then 15 cards, 9 flames and 16 dust.
            assert_eq!(sprites, [404, 289, 106, 248, 40], "{name}");
            let [retail, rc8, rc9, _, vita] = peaks.map(|p| p.map(|d| d[3]));
            assert!(retail[1] > 60. && rc8[1] > 20. && rc9[0] > 10., "{name}: {retail:?} {rc8:?} {rc9:?}");
            assert!(vita[0] <= 3.5 && vita[1] <= 2.5 && vita[2] <= 2.5, "{name}: {vita:?}");
            assert!(vita[0] < rc9[0] / 3., "{name}: {vita:?} against {rc9:?}");
            // The core burst keeps all three parts on screen at 200 u.
            assert!(peaks[4][0][..3].iter().all(|&part| part > 0.5), "{name}: {:?}", peaks[4][0]);
        }
        Ok(())
    }
}
impl Art {
    pub fn clear(&mut self) {
        self.emitters.clear();
    }
    pub(super) fn reset_for_restore(&mut self) {
        let Self { props, beam, templates: _, emitters, atmosphere: _ } = self;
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
        if VITA_BLAST_BUDGET {
            for burst in &mut templates[6..=7] {
                let widths = burst.sprite_widths();
                blast_budget(burst, &widths);
            }
            dust_budget(&mut templates[5]);
        }
        Ok(Self {
            beam: BeamRig::load(a, specs)?,
            props,
            templates,
            emitters: Default::default(),
            atmosphere: Default::default(),
        })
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
                let last = (p.age as f32 * 50.).floor() as u32;
                for i in 0..200 {
                    let t = last.saturating_sub(i) as f32 / 50.;
                    let elapsed = age - t;
                    if elapsed >= 4. || i > last {
                        break;
                    }
                    if t < 0. {
                        break;
                    }
                    let pose = p.trail.sample(t, p.pose());
                    for m in
                        self.props[5].meshes_at(pose, (5. - elapsed).max(0.), true, elapsed, false)
                    {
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
