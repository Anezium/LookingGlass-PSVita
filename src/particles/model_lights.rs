//! Clip-gated TIKI lights without retaining meshes or graphics resources.
use super::{light_style::{End, Style}, parse, sampled, EmitterLight};
use crate::{animation_events::{EmitterTimeline, Model}, assets::Assets, lighting::Light, skeletal::Transform};
use anyhow::Result;
use macroquad::prelude::*;
use std::collections::BTreeMap;

struct Binding {
    name: String,
    initially_on: bool,
    light: EmitterLight,
    offset: Vec3,
    axis_offset: Vec3,
    tag: Option<String>,
    style: Option<Style>,
}

fn bindings(a: &mut Assets, text: &str) -> Result<Vec<Binding>> {
    let mut bindings = Vec::new();
    for s in parse(text).into_iter().map(|s| s.emission) {
        if let Some(light) = s.light {
            bindings.push(Binding {
                name: s.name, initially_on: !s.start_off, light,
                offset: sampled(s.offset, &mut 1), axis_offset: sampled(s.axis_offset, &mut 1),
                tag: s.tag, style: Style::load(a, &s.light_style)?,
            });
        }
    }
    Ok(bindings)
}

impl Binding {
    fn sample(&self, position: Vec3, time: f32) -> Light {
        let rgba = self.style.as_ref().map_or_else(
            || self.light.color.extend(1.),
            |style| style.rgba(time, End::Wrap),
        );
        self.light.at(position, rgba.truncate(), self.light.radius * rgba.w)
    }
}

/// Skeletal producers already own their rig and clip clock. Compile only the
/// emitter timelines and sample the matching posed tags from that rig.
pub(crate) struct SkeletalLights {
    bindings: Vec<Binding>,
    clips: BTreeMap<String, EmitterTimeline>,
}

impl SkeletalLights {
    pub(crate) fn load<'a>(
        assets: &mut Assets,
        model: &str,
        events: &Model,
        clips: impl IntoIterator<Item = (&'a str, f32, f32, bool)>,
    ) -> Result<Self> {
        let text = assets.read(&format!("models/{model}.tik"))?;
        let bindings = bindings(assets, &String::from_utf8_lossy(&text))?;
        let clips = if bindings.is_empty() {
            BTreeMap::new()
        } else {
            clips.into_iter().map(|(clip, duration, frame, loops)| {
                (clip.to_owned(), events.emitter_timeline(clip, duration, frame, loops))
            }).collect()
        };
        Ok(Self { bindings, clips })
    }

    pub(crate) fn append(
        &self,
        clip: &str,
        time: f32,
        style_time: f32,
        pose: Transform,
        scale: f32,
        tag_pose: impl Fn(&str) -> Transform,
        out: &mut Vec<Light>,
    ) {
        let Some(timeline) = self.clips.get(clip) else { return; };
        for binding in &self.bindings {
            if timeline.enabled(&binding.name, time, binding.initially_on) {
                let at = binding.tag.as_deref().map_or(pose, &tag_pose);
                let position = at.point(binding.axis_offset * scale) + binding.offset * scale;
                out.push(binding.sample(position, style_time));
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct ModelLights {
    bindings: Vec<Binding>,
    timeline: Option<EmitterTimeline>,
    tags: BTreeMap<String, Vec<Transform>>,
    frame: f32,
    duration: f32,
    scale: f32,
    looping: bool,
}
impl ModelLights {
    pub(crate) fn load(a: &mut Assets, name: &str, clip: &str, looping: bool) -> Result<Self> {
        let path = format!("models/{name}.tik");
        let text = String::from_utf8_lossy(&a.read(&path)?).into_owned();
        let bindings = bindings(a, &text)?;
        let mut out = Self { bindings, looping, scale: 1., frame: 0.05, duration: 1., ..Self::default() };
        if out.bindings.is_empty() { return Ok(out); }
        if let Ok((def, tan)) = crate::weapons::read_model_clip(a, name, Some(clip)) {
            out.scale = def.scale;
            out.frame = tan.frame_time;
            let frames = tan.surfaces.first().map(|s| s.frames.len())
                .or_else(|| tan.tags.values().next().map(Vec::len)).unwrap_or(1);
            out.duration = frames as f32 * out.frame;
            for tag in out.bindings.iter().filter_map(|b| b.tag.as_ref()) {
                if let (Some(points), Some(axes)) = (tan.tags.get(tag), tan.tag_rotations.get(tag)) {
                    out.tags.entry(tag.clone()).or_insert_with(|| points.iter().zip(axes).map(|(&translation, &rotation)| {
                        Transform { translation, rotation }
                    }).collect());
                }
            }
        }
        out.timeline = Some(Model::parse(&text)?.emitter_timeline(clip, out.duration, out.frame, looping));
        Ok(out)
    }

    fn tag_at(&self, name: &str, time: f32) -> Option<Transform> {
        let samples = self.tags.get(name).filter(|samples| !samples.is_empty())?;
        let frame = time / self.frame;
        let last = samples.len() - 1;
        let frame = if self.looping { frame.rem_euclid(samples.len() as f32) }
            else { frame.min(last as f32) };
        let a = frame as usize;
        let b = if self.looping { (a + 1) % samples.len() } else { (a + 1).min(last) };
        Some(Transform {
            translation: samples[a].translation.lerp(samples[b].translation, frame.fract()),
            rotation: samples[a].rotation.slerp(samples[b].rotation, frame.fract()),
        })
    }

    pub(crate) fn append(&self, pose: Transform, time: f32, out: &mut Vec<Light>) {
        if !time.is_finite() || time < 0. { return; }
        for b in &self.bindings {
            if !self.timeline.as_ref().map_or(b.initially_on, |t| t.enabled(&b.name, time, b.initially_on)) {
                continue;
            }
            let mut local = Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY };
            if let Some(tag) = &b.tag {
                let Some(at) = self.tag_at(tag, time) else { continue; };
                local = at;
            }
            // Model scale transforms the attachment, not the declared client light radius.
            let position = pose.point((local.translation + local.rotation * b.axis_offset) * self.scale)
                + b.offset * self.scale;
            out.push(b.sample(position, time));
        }
    }
}

pub(crate) struct PickupLights(BTreeMap<&'static str, ModelLights>);
impl PickupLights {
    pub(crate) fn load(a: &mut Assets) -> Result<Self> {
        let mut lights = BTreeMap::new();
        for name in ["w_me_small", "w_me_medium", "w_me_large", "w_me_super",
            "w_ragebox", "w_grasshopper_pickup", "w_lookingglass", "w_lookingglass_pickup"] {
            if a.contains(&format!("models/{name}.tik")) {
                lights.insert(name, ModelLights::load(a, name, "idle", true)?);
            }
        }
        Ok(Self(lights))
    }

    pub(crate) fn append(
        &self, items: &[crate::inventory::Pickup], stats: &crate::inventory::Stats,
        visit: &str, time: f32, out: &mut Vec<Light>,
    ) {
        for item in items {
            let Some(model) = self.0.get(item.model.as_str()) else { continue; };
            if stats.collected.contains(&item.id) { continue; }
            let pose = pickup_pose(item.origin, time, matches!(item.kind, crate::inventory::PickupKind::Essence));
            model.append(pose, time, out);
        }
        if let Some(loot) = stats.loot.get(visit) {
            for drop in &loot.drops {
                if let Some(model) = self.0.get(drop.grade.model()) {
                    model.append(pickup_pose(drop.origin, time, true), time, out);
                }
            }
        }
    }
}

fn pickup_pose(origin: Vec3, time: f32, essence: bool) -> Transform {
    let rotation = if essence { Quat::from_rotation_z(time * 0.4) } else { Quat::IDENTITY };
    Transform { translation: origin, rotation }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_tag_gate_and_model_scale_preserve_authored_light_radius() {
        let text = "animations\n{\nidle p.tan\n{\nclient\n{\n1 emitteron light\n2 emitteroff light\n}\n}\n}";
        let binding = Binding {
            name: "light".into(), initially_on: false, tag: Some("lamp".into()),
            light: EmitterLight { color: Vec3::ONE, radius: 150., flags: crate::lighting::ClientFlags::parse(["additive"]) },
            offset: Vec3::ZERO, axis_offset: Vec3::X, style: None,
        };
        let model = ModelLights {
            bindings: vec![binding],
            timeline: Some(Model::parse(text).unwrap().emitter_timeline("idle", 1., 0.25, false)),
            tags: BTreeMap::from([("lamp".into(), vec![Transform {
                translation: Vec3::Y, rotation: Quat::IDENTITY,
            }])]),
            frame: 0.25, duration: 1., scale: 2., looping: false,
        };
        let at = pickup_pose(Vec3::Z, 0., false);
        let mut out = Vec::new();
        model.append(at, 0., &mut out);
        assert!(out.is_empty());
        model.append(at, 0.25, &mut out);
        assert_eq!((out[0].position, out[0].radius), (vec3(2., 2., 1.), 150.));
        model.append(at, 0.5, &mut out);
        assert_eq!(out.len(), 1);
    }
}

/// The grenade's flight emitter is unrelated to the light-bearing model births
/// of the explosion. Owners pass only their actual grenade/impact records.
pub(crate) struct GrenadeLights {
    flight: ModelLights,
    impacts: Vec<super::ModelBurst>,
}
impl GrenadeLights {
    pub(crate) fn load(a: &mut Assets) -> Result<Self> {
        let flight = ModelLights::load(a, "prj_grenade", "idle", true)?;
        let bytes = a.read("models/fx_grenade_exp.tik")?;
        let impacts = super::ModelBurst::parse(&String::from_utf8_lossy(&bytes), 0.05);
        Ok(Self { flight, impacts })
    }
    pub(crate) fn append(&self, at: Vec3, age: f32, end: Option<f32>, seed: u32, out: &mut Vec<Light>) {
        if let Some(end) = end {
            for burst in &self.impacts {
                burst.add_lights(at, age - end, seed, out);
            }
        } else {
            self.flight.append(Transform { translation: at, rotation: Quat::IDENTITY }, age, out);
        }
    }
    pub(crate) fn ant(&self, ant: &crate::ant::Ant, out: &mut Vec<Light>) {
        for shot in ant.shots.iter().filter(|shot| shot.grenade) {
            self.append(shot.at, shot.age, None, 0, out);
        }
        for blast in &ant.blasts {
            self.append(blast.at, blast.time, Some(0.), blast.at.x.to_bits() ^ blast.at.y.to_bits(), out);
        }
    }
}

#[cfg(test)]
#[test]
fn owned_grenade_light_separates_flight_from_explosion() {
    let Some(base) = std::env::var_os("LG_TRACK_D_ASSET_BASE") else { return; };
    let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
    let grenade = GrenadeLights::load(&mut assets).unwrap();
    let mut out = Vec::new();
    grenade.append(Vec3::Z, 0.75, None, 1, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].position, out[0].color, out[0].radius), (Vec3::Z, vec3(1., 0.5, 0.), 150.));
    out.clear();
    grenade.append(Vec3::Z, 0.75, Some(0.75), 1, &mut out);
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|l| l.color == Vec3::ONE));
    out.clear();
    grenade.append(Vec3::Z, 2.75, Some(0.75), 1, &mut out);
    assert!(out.is_empty());
}

#[cfg(test)]
#[test]
fn owned_jabberwock_breath_projectile_is_not_the_commented_attachment() -> Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let actor = assets.read("models/c_jabberwock.tik")?;
    let commands = crate::materials::lines(std::str::from_utf8(&actor)?);
    assert!(commands.iter().any(|row| row.get(1..4).is_some_and(|tokens| {
        tokens == ["proj", "tag_breath", "prj_jabberwock_breath.tik"]
    })));
    assert!(!commands.iter().flatten().any(|token| token == "fx_jabberwock_breath.tik"));
    assert!(super::declared_lights(&mut assets, "prj_jabberwock_breath")?.is_empty());
    let fx = super::declared_lights(&mut assets, "fx_jabberwock_breath")?;
    assert_eq!(fx.len(), 1);
    assert_eq!((fx[0].color, fx[0].radius), (vec3(1., 1., 0.), 100.));
    Ok(())
}
