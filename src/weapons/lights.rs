//! Weapon-owned light causes. Sampling live simulation records avoids rendering
//! a light twice or restarting its style after restoring a save.
use super::{blast, jacks, Visuals};
use crate::{
    assets::Assets,
    lighting::Light,
    particles::{light_style::{End, Style}, model_lights::ModelLights},
    skeletal::Transform,
};
use anyhow::Result;
use macroquad::prelude::*;

#[derive(Default)]
pub(super) struct Data {
    croquet: ModelLights,
    staff: [ModelLights; 2],
    portal: ModelLights,
    portal_tags: [Vec3; 2],
    king: ModelLights,
    fuse_style: Option<Style>,
    jacks_additive: [bool; 3],
    fuse_additive: [bool; 2],
}

impl Data {
    pub(super) fn load(assets: &mut Assets) -> Result<Self> {
        let (rift, tan) = super::read_model_clip(assets, "fx_rift", Some("fullsize"))?;
        let portal_tags = ["tag_left", "tag_right"].map(|tag| {
            tan.tags.get(tag).and_then(|frames| frames.first())
                .map_or(Vec3::ZERO, |pos| *pos * rift.scale)
        });
        Ok(Self {
            croquet: ModelLights::load(assets, "croquetball", "idle", true)?,
            // ModelLights reads the declarations even when the carrier TAN
            // has no drawable surfaces. In particular, light2 is startoff
            // and neither of these two stock clips has an emitteron for it.
            staff: [
                ModelLights::load(assets, "fx_eyestaff_charge", "charge", true)?,
                ModelLights::load(assets, "fx_eyestaff_charge", "splash", true)?,
            ],
            portal_tags,
            portal: ModelLights::load(assets, "fx_demondice_lensflare", "idle", true)?,
            king: ModelLights::load(assets, "c_demon_king", "idle", true)?,
            fuse_style: Style::load(assets, "gfx/light/jackbomb_lighting.tga")?,
            jacks_additive: ["prj_jackball", "prj_jacks", "prj_jacks_nosound"]
                .map(|model| emitter_additive(assets, model, "light")),
            fuse_additive: [
                emitter_additive(assets, "prj_jackbomb", "light"),
                emitter_additive(assets, "prj_jackalt", "biglight"),
            ],
        })
    }

    pub(super) fn append(&self, toys: &Visuals, out: &mut Vec<Light>) {
        out.extend(toys.jacks.pieces.iter().filter(|p| !p.silent || !p.returning)
            .map(|p| {
                let mode = if p.kind == jacks::Kind::Ball { 0 } else { 1 + usize::from(p.silent) };
                jack_light(p.kind, p.silent, p.position).with_additive(self.jacks_additive[mode])
            }));
        for ball in toys.projectiles.iter().filter(|p| p.model == 11) {
            self.croquet.append(ball.pose(), ball.age as f32, out);
        }
        for b in &toys.bombs.bombs {
            let (stage, _, _) = toys.bomb_data.stage(b);
            let Some(radius) = fuse_radius(stage) else { continue; };
            let at = toys.bomb_data.tag(b, "tag_fuse").translation;
            let rgba = self.fuse_style.as_ref().map_or(vec4(1., 0.5, 0., 1.), |style| {
                style.rgba(b.age as f32, End::Wrap)
            });
            out.push(Light::client(at, rgba.truncate(), radius * rgba.w)
                .with_additive(self.fuse_additive[usize::from(stage == 3)]));
        }
        out.extend(toys.blasts.iter().filter_map(blast_light));
        if let Some(c) = &toys.heavy.charge {
            let splash = !c.alternate && c.age >= 2.15;
            self.staff[usize::from(splash)].append(c.pose, c.age as f32, out);
        }
        if let Some(d) = toys.dice.demon.as_ref() {
            if d.kind == 2 && d.health > 0. && d.phase != crate::dice::Phase::Vanish {
                self.king.append(origin(d.feet), d.time, out);
            }
        }
        if let Some((p, age)) = toys.dice.portal_light() {
            for offset in self.portal_tags {
                self.portal.append(origin(p + offset), age, out);
            }
        }
    }
}

fn emitter_additive(assets: &mut Assets, model: &str, name: &str) -> bool {
    crate::particles::model_lights::optional(format_args!("{model} {name} light"),
        crate::particles::attached_lights(assets, model))
        .into_iter()
        .find(|(emitter, _, _, _)| emitter == name)
        .is_some_and(|(_, _, _, light)| light.additive)
}

fn origin(at: Vec3) -> Transform {
    Transform { translation: at, rotation: Quat::IDENTITY }
}

fn jack_light(kind: jacks::Kind, silent: bool, at: Vec3) -> Light {
    let (rgb, radius) = if kind == jacks::Kind::Ball {
        (vec3(1., 1., 0.5), 100.)
    } else if silent {
        (vec3(1., 0.5, 0.5), 150.)
    } else {
        (vec3(0.25, 0.125, 0.125), 150.)
    };
    Light::client(at, rgb, radius)
}

fn fuse_radius(stage: usize) -> Option<f32> {
    match stage {
        0 => None,
        3 => Some(450.),
        _ => Some(250.),
    }
}

fn blast_light(b: &blast::Blast) -> Option<Light> {
    // fx_jackbombexp idle frame 2, life .5 and linear fade.
    (b.kind == blast::Kind::Jack && (0.1..0.6).contains(&b.age)).then(|| {
        Light::client(b.origin, vec3(1., 0.5, 0.) * (1. - (b.age - 0.1) / 0.5), 300.)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jack_ball_and_silent_jacks_keep_their_world_color() {
        let ball = jack_light(jacks::Kind::Ball, false, Vec3::X);
        assert_eq!((ball.color, ball.radius), (vec3(1., 1., 0.5), 100.));
        let silent = jack_light(jacks::Kind::Burst, true, Vec3::Y);
        assert_eq!((silent.color, silent.radius), (vec3(1., 0.5, 0.5), 150.));
        assert!(!ball.only_models && !silent.only_models);
    }

    #[test]
    fn jack_fuse_switches_tiers_and_explosion_has_an_independent_clock() {
        assert_eq!((0..4).map(fuse_radius).collect::<Vec<_>>(), [None, Some(250.), Some(250.), Some(450.)]);
        let mut b = blast::Blast::new(blast::Kind::Jack, Vec3::Y, 1);
        assert!(blast_light(&b).is_none());
        b.age = 0.1;
        let light = blast_light(&b).unwrap();
        assert_eq!((light.position, light.color, light.radius), (Vec3::Y, vec3(1., 0.5, 0.), 300.));
        b.age = 0.35;
        assert!((blast_light(&b).unwrap().color.x - 0.5).abs() < 1e-6);
        b.age = 0.6;
        assert!(blast_light(&b).is_none());
    }

    #[test]
    fn retail_light_carriers_load_without_drawable_tans() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return; };
        let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
        let data = Data::load(&mut assets).unwrap();
        assert_eq!(data.jacks_additive, [false, true, true]);
        assert_eq!(data.fuse_additive, [true, true]);
        for (model, expected) in [(&data.croquet, 125.), (&data.staff[0], 200.),
            (&data.staff[1], 200.), (&data.king, 300.)] {
            let mut out = Vec::new();
            model.append(origin(Vec3::Y), 0.1, &mut out);
            assert_eq!(out.len(), 1);
            assert_eq!((out[0].position, out[0].radius, out[0].only_models), (Vec3::Y, expected, false));
        }
        let mut out = Vec::new();
        data.portal.append(origin(Vec3::Z), 0.5, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].position, Vec3::Z);
        assert!(!out[0].only_models);
    }
}
