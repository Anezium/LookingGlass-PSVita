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

/// Optional cosmetic lights degrade to their empty default when an authored
/// asset is missing or malformed. Level entry and simulation never wait on them,
/// and the diagnostic names what was dropped.
pub(crate) fn optional<T: Default>(what: impl std::fmt::Display, loaded: Result<T>) -> T {
    loaded.unwrap_or_else(|e| {
        eprintln!("[lg/lights] {what} fallback: {e:#}");
        T::default()
    })
}

/// Skeletal producers already own their rig and clip clock. Compile only the
/// emitter timelines and sample the matching posed tags from that rig.
#[derive(Default)]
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
    /// A pickup whose light declaration cannot be read keeps its model and
    /// pickup behavior and only loses its light.
    pub(crate) fn load(a: &mut Assets) -> Self {
        let mut lights = BTreeMap::new();
        for name in ["w_me_small", "w_me_medium", "w_me_large", "w_me_super",
            "w_ragebox", "w_grasshopper_pickup", "w_lookingglass", "w_lookingglass_pickup"] {
            if a.contains(&format!("models/{name}.tik")) {
                let loaded = ModelLights::load(a, name, "idle", true);
                lights.insert(name, optional(format_args!("pickup {name} lights"), loaded));
            }
        }
        if a.contains(&format!("models/{RAGE_LIGHT}.tik")) {
            let loaded = ModelLights::load(a, RAGE_LIGHT, "lightemup", false);
            lights.insert(RAGE_LIGHT, optional(format_args!("{RAGE_LIGHT} lights"), loaded));
        }
        Self(lights)
    }

    /// The Rage Box flicker (AUDIT-04 #4): the rage-start routine (fgame `0x1008bc70`)
    /// spawns `fx_ragebox_light`, whose `lightemup` clip turns on `flare`, a red radius-150
    /// dlight with the `ragebox_lightning` style, for the whole Rage. The style runs from
    /// the Rage start. The `lightdown` fade at the end is not ported.
    pub(crate) fn append_rage(&self, stats: &crate::inventory::Stats, feet: Vec3, out: &mut Vec<Light>) {
        let Some(time) = rage_light_time(stats) else { return; };
        if !rage_box_light() { return; }
        if let Some(model) = self.0.get(RAGE_LIGHT) {
            model.append(Transform { translation: feet, rotation: Quat::IDENTITY }, time, out);
        }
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

const RAGE_LIGHT: &str = "fx_ragebox_light";

/// Seconds since Rage started, while it lasts.
fn rage_light_time(stats: &crate::inventory::Stats) -> Option<f32> {
    let remaining = stats.powers.rage;
    (remaining > 0. && remaining.is_finite()).then(|| {
        (stats.difficulty.power_countdown(crate::powerups::Kind::Rage) - remaining).max(0.)
    })
}

/// `rage_box_light`: the Vita renderer config enables the light, off by default until a
/// jlair2/wchess1 dlight cost check; other builds always draw it.
fn rage_box_light() -> bool {
    #[cfg(feature = "vita_renderer")]
    return crate::render::vita_renderer::config().rage_box_light;
    #[cfg(not(feature = "vita_renderer"))]
    true
}

fn pickup_pose(origin: Vec3, time: f32, essence: bool) -> Transform {
    let rotation = if essence { Quat::from_rotation_z(time * 0.4) } else { Quat::IDENTITY };
    Transform { translation: origin, rotation }
}

/// A throwaway archive holding only `files`, for malformed-asset fixtures.
#[cfg(test)]
pub(crate) fn fixture_assets(tag: &str, files: &[(&str, &[u8])]) -> Result<(Assets, std::path::PathBuf)> {
    use std::io::Write;
    let root = std::env::temp_dir().join(format!("lg-cosmetic-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    // These fixtures exercise retail definition parsing, not the optional-pack policy.
    let mut archive = zip::ZipWriter::new(std::fs::File::create(root.join("pak0.pk3"))?);
    for (name, bytes) in files {
        archive.start_file(*name, zip::write::FileOptions::default())?;
        archive.write_all(bytes)?;
    }
    archive.finish()?;
    Ok((Assets::open(&root)?, root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rage_light_lasts_the_rage_duration_per_difficulty() {
        use crate::powerups::{Difficulty, Kind};
        for difficulty in Difficulty::ALL {
            let mut stats = crate::inventory::Stats::default();
            stats.difficulty = difficulty;
            assert_eq!(rage_light_time(&stats), None);
            assert!(stats.powerup(Kind::Rage));
            let total = difficulty.power_countdown(Kind::Rage);
            assert_eq!(stats.powers.rage, total);
            assert_eq!(rage_light_time(&stats), Some(0.));
            stats.powers.rage = 0.5;
            assert_eq!(rage_light_time(&stats), Some(total - 0.5));
            stats.powers.rage = 0.;
            assert_eq!(rage_light_time(&stats), None, "{difficulty:?}");
        }
        // Off by default under the Vita renderer, and no ship profile turns it on yet.
        #[cfg(feature = "vita_renderer")]
        assert!(!crate::render::vita_renderer::Config::default().rage_box_light);
        for profile in ["PL-v12-ship.json", "PL-v13-ship.json", "PL-v13-ship-cap30.json"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("configs").join(profile);
            let text = std::fs::read_to_string(path).unwrap();
            assert!(!text.contains("rage_box_light"), "{profile}");
        }
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
        let lights = PickupLights::load(&mut assets);
        let mut stats = crate::inventory::Stats::default();
        assert!(stats.powerup(crate::powerups::Kind::Rage));
        let mut out = Vec::new();
        lights.append_rage(&stats, Vec3::Z * 10., &mut out);
        assert_eq!(out.len(), usize::from(rage_box_light()));
        for light in &out {
            assert!(light.radius <= 150. && light.color.y == 0. && light.color.z == 0., "{light:?}");
        }
        stats.powers.rage = 0.;
        out.clear();
        lights.append_rage(&stats, Vec3::Z * 10., &mut out);
        assert!(out.is_empty());
    }

    const GLOW: &[u8] = b"originemitter glow\n(\ndlight 1 0.5 0 200\n)\n";
    const BAD_STYLE: &[u8] = b"originemitter glow\n(\ndlight 1 0.5 0 200\nlightstyle gfx/bad.tga\n)\n";

    #[test]
    fn retail_model_lights_keep_additive_and_regular_flags() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let pose = Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY };
        for (model, expected) in [("altar_jacks", true), ("w_me_small", true),
            ("prj_jacks", true), ("prj_jackball", false)]
        {
            let mut out = Vec::new();
            ModelLights::load(&mut assets, model, "idle", true)?.append(pose, 0., &mut out);
            assert!(!out.is_empty(), "{model} did not publish");
            assert!(out.iter().all(|l| l.additive == expected), "{model}");
        }
        Ok(())
    }

    #[test]
    fn malformed_or_missing_cosmetic_lights_fall_back_to_empty() -> Result<()> {
        let (mut a, root) = fixture_assets("lights", &[
            ("models/bad_light.tik", BAD_STYLE),
            ("gfx/bad.tga", b"not a targa image"),
            ("models/w_me_small.tik", BAD_STYLE),
            ("models/w_ragebox.tik", GLOW),
        ])?;
        let pose = Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY };
        let mut out = Vec::new();
        // The strict loaders still reject the assets; only their owners degrade.
        assert!(ModelLights::load(&mut a, "bad_light", "idle", true).is_err());
        assert!(ModelLights::load(&mut a, "missing_light", "idle", true).is_err());
        let events = Model::parse("")?;
        assert!(SkeletalLights::load(&mut a, "bad_light", &events, [("idle", 1., 0.05, true)]).is_err());
        let model = optional("bad model", ModelLights::load(&mut a, "bad_light", "idle", true));
        model.append(pose, 0.5, &mut out);
        let skeletal = optional("bad rig", SkeletalLights::load(&mut a, "bad_light", &events, [("idle", 1., 0.05, true)]));
        skeletal.append("idle", 0.5, 0.5, pose, 1., |_| pose, &mut out);
        let grenade = GrenadeLights::load(&mut a);
        grenade.append(Vec3::Z, 0.5, None, 1, &mut out);
        grenade.append(Vec3::Z, 0.5, Some(0.25), 1, &mut out);
        assert!(out.is_empty());
        // One bad pickup declaration drops only that pickup's light.
        let pickups = PickupLights::load(&mut a);
        assert!(pickups.0["w_me_small"].bindings.is_empty());
        assert_eq!(pickups.0["w_ragebox"].bindings.len(), 1);
        pickups.0["w_ragebox"].append(pose, 0.5, &mut out);
        assert_eq!((out.len(), out[0].radius), (1, 200.));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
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
#[derive(Default)]
pub(crate) struct GrenadeLights {
    flight: ModelLights,
    impacts: Vec<super::ModelBurst>,
}
impl GrenadeLights {
    /// Flight and impact lights fall back independently; grenades still fly and explode.
    pub(crate) fn load(a: &mut Assets) -> Self {
        let flight = optional("grenade flight lights", ModelLights::load(a, "prj_grenade", "idle", true));
        let impacts = optional("grenade impact lights", a.read("models/fx_grenade_exp.tik")
            .map(|bytes| super::ModelBurst::parse(&String::from_utf8_lossy(&bytes), 0.05)));
        Self { flight, impacts }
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
    let grenade = GrenadeLights::load(&mut assets);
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
