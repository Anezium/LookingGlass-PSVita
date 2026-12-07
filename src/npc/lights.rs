//! CPU-side TIKI lights owned by the same live NPC as the animated tag.
use super::*;
use crate::{animation_events::EmitterTimeline, lighting::Light, particles::light_style::{End, Style}};

pub(super) struct ActorLight {
    name: String,
    initial: bool,
    bone: usize,
    light: Light,
    style: Option<Style>,
    clips: BTreeMap<String, EmitterTimeline>,
}

impl ActorLight {
    pub(super) fn load(
        assets: &mut Assets, model: &str, text: &str, skeleton: &Skeleton,
        clips: &BTreeMap<String, ModelClip>, events: &crate::animation_events::Model,
    ) -> Result<Option<Self>> {
        let (emitter, tag, actions): (&str, &str, &[&str]) = match model {
            "cardguard_heart" => ("powerup_light", "tag_barrel", &["fire_1_begin", "fire2"]),
            "c_torchgnome" | "c_torchgnome2" | "c_torchgnome3" | "c_torchgnome4" |
            "c_torchgnome5" | "c_torchgnome6" => ("torch", "tag_sphere", &[]),
            _ => return Ok(None),
        };
        let Some((name, _, initial, light)) = crate::particles::attached_lights(assets, model)?
            .into_iter().find(|(name, binding, _, _)| name == emitter && binding.as_deref() == Some(tag))
        else { return Ok(None); };
        let Some(bone) = skeleton.bones.iter().position(|b| b.name == tag) else { return Ok(None); };
        let style = crate::materials::lines(text).into_iter()
            .skip_while(|line| !matches!(line.as_slice(), [command, binding, name]
                if command == "tagemitter" && binding == tag && name == emitter))
            .take_while(|line| line[0] != ")")
            .find_map(|line| (line[0] == "lightstyle").then(|| line.get(1)).flatten()
                .and_then(|value| Style::from_indexed(value)));
        let clips = actions.iter().filter_map(|&name| {
            let clip = clips.get(name)?;
            Some((name.into(), events.emitter_timeline(name, clip.duration(), clip.frame_time, false)))
        }).collect();
        Ok(Some(Self { name, initial, bone, light, style, clips }))
    }

    fn enabled(&self, clip: &str, time: f32) -> bool {
        self.clips.get(clip).map_or(self.initial, |c| c.enabled(&self.name, time, self.initial))
    }

    fn emit(&self, data: &ModelData, local: &[Transform], pose: Transform, scale: f32, time: f32) -> Light {
        let tag = data.skeleton.global_pose(local)[self.bone];
        let mut light = self.light;
        light.position = pose.point((tag.translation + light.position) * (data.def.scale * scale));
        if let Some(style) = &self.style {
            let rgba = style.rgba(time, End::Wrap);
            light.color = rgba.truncate();
            light.radius *= rgba.w;
        }
        light
    }

    pub(super) fn card(&self, data: &ModelData, guard: &crate::cards::Guard) -> Option<Light> {
        let clip = guard.clip();
        if guard.health <= 0. || !self.enabled(clip, guard.time) {
            return None;
        }
        let local = data.clips.get(clip)?.sample(guard.time, guard.loops());
        Some(self.emit(data, &local, Transform {
            translation: guard.feet,
            rotation: Quat::from_rotation_z(guard.yaw),
        }, guard.scale, guard.time))
    }

    pub(super) fn torch(&self, data: &ModelData, actor: &Actor) -> Option<Light> {
        let idle = actor.spawn.animation.as_ref().filter(|n| data.clips.contains_key(*n)).unwrap_or(&data.idle);
        let idle = if actor.walk.is_some() && data.clips.contains_key("walk") { "walk" } else { idle };
        let (mut local, clip, at, _) = data.performance(idle, actor.greeting > 0. || actor.speaking,
            actor.ending_talk, actor.time);
        if !self.enabled(&clip, at) { return None; }
        actor.watch.apply(&data.skeleton, &mut local);
        Some(self.emit(data, &local, Transform {
            translation: actor.position(),
            rotation: Quat::from_rotation_z(actor.yaw),
        }, actor.spawn.scale, actor.time))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::{Guard, Kind, Phase, Shot};

    fn assets() -> Result<Option<Assets>> {
        std::env::var_os("ALICE_BASE_DIR")
            .map(|base| Assets::open(std::path::Path::new(&base))).transpose()
    }

    #[test]
    fn resident_bolts_use_server_radius_but_not_charge_color() {
        let shot = Shot { serial: 1, position: Vec3::Z, direction: Vec3::X, age: 0., victim: 0 };
        let light = shot.light();
        assert_eq!((light.position, light.color, light.radius), (Vec3::Z, vec3(1., 0.2, 0.2), 144.));
        assert!(!light.only_models && !light.flare && !light.additive);
    }

    #[test]
    fn heart_barrel_light_uses_retail_clip_gates_and_preserves_client_radius() -> Result<()> {
        let Some(mut assets) = assets()? else { return Ok(()); };
        let kind = Kind::Heart;
        let clips = kind.clips().iter().map(|&name| name.to_owned()).collect::<Vec<_>>();
        let data = ModelData::load(&mut assets, kind.model(), &clips)?;
        let light = data.actor_light.as_ref().context("missing Heart light")?;
        let mut guard = Guard::new(kind, vec3(20., 40., 80.), 0.7, 1.8, 1);
        assert!(light.card(&data, &guard).is_none());
        guard.set(Phase::Charge);
        let charge = light.card(&data, &guard).context("missing charge entry light")?;
        assert_eq!((charge.color, charge.radius), (vec3(1., 0.25, 0.25), 300.));
        let local = crate::clockwork::Rig::tag(&data, guard.clip(), 0., "tag_barrel");
        assert_eq!(charge.position,
            guard.feet + Quat::from_rotation_z(guard.yaw) * (local.translation * guard.scale));
        guard.time = data.clips[guard.clip()].duration();
        assert!(light.card(&data, &guard).is_none());
        guard.set(Phase::Fire);
        assert!(light.card(&data, &guard).is_none());
        guard.set(Phase::Slam);
        let frame = data.clips[guard.clip()].frame_time;
        guard.time = 43. * frame;
        assert!(light.card(&data, &guard).is_some());
        guard.time = 44. * frame;
        assert!(light.card(&data, &guard).is_none());
        Ok(())
    }

    #[test]
    fn torch_gnomes_bind_six_authored_tags_and_move_with_the_live_pose() -> Result<()> {
        let Some(mut assets) = assets()? else { return Ok(()); };
        for model in ["c_torchgnome", "c_torchgnome2", "c_torchgnome3",
            "c_torchgnome4", "c_torchgnome5", "c_torchgnome6"]
        {
            let data = ModelData::load(&mut assets, model, &[])?;
            let light = data.actor_light.as_ref().with_context(|| format!("missing {model} light"))?;
            assert_eq!(data.skeleton.bones[light.bone].name, "tag_sphere");
            assert_eq!((light.light.color, light.light.radius), (vec3(0.3, 0.2, 0.1), 150.));
            assert!(light.style.is_some());
            let mut actor = super::super::tests::actor();
            actor.greeting = 0.;
            actor.time = 0.085;
            actor.spawn.model = model.into();
            let start = light.torch(&data, &actor).context("torch should be active")?;
            actor.footing = Some(vec3(50., 100., 25.));
            let moved = light.torch(&data, &actor).unwrap();
            assert!(moved.position.distance(start.position + actor.footing.unwrap()) < 0.0001);
            actor.yaw = std::f32::consts::FRAC_PI_2;
            let turned = light.torch(&data, &actor).unwrap();
            assert!(turned.position.distance(actor.position()
                + Quat::from_rotation_z(actor.yaw) * start.position) < 0.0001);
            assert_eq!(turned.radius, 150.);
            assert!(!turned.only_models && turned.additive);
        }
        Ok(())
    }
}
