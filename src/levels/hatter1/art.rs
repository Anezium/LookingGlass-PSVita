use super::*;
use crate::npc::Puppet;
use crate::particles::light_style::{End, Style};
pub(super) struct Art {
    alice: Puppet,
    hare: Puppet,
    mouse: Puppet,
    gryphon: Puppet,
    hatter: Puppet,
    cat: Puppet,
    levers: Vec<crate::weapons::Prop>,
    machine: crate::weapons::Prop,
    dormouse_style: Option<Style>,
}
impl Art {
    pub fn load(a: &mut Assets) -> Result<Self> {
        let specs = crate::texture::read_materials(a)?;
        Ok(Self {
            alice: Puppet::load(a, "alice", &["idle_stand", "walk", "use_lever"], &specs)?,
            hare: Puppet::load(
                a,
                "c_marchhare",
                &[
                    "idle_base",
                    "idle_base_struggle",
                    "talk01",
                    "talk02",
                    "talk03",
                ],
                &specs,
            )?,
            mouse: Puppet::load(
                a,
                "c_dormouse",
                &["idle_base", "giveustea", "idle_base_twich"],
                &specs,
            )?,
            gryphon: Puppet::load(a, "c_gryphon", &[], &specs)?,
            hatter: Puppet::load(
                a,
                "c_madhatter",
                &["stand_base", "stand_alert02", "attack_cane"],
                &specs,
            )?,
            cat: Puppet::load(
                a,
                "c_cheshire",
                &["sit_idle1", "sit_talk1", "appear"],
                &specs,
            )?,
            levers: ["start", "move"]
                .iter()
                .map(|n| crate::weapons::Prop::load_animation(a, "lever", n, &specs))
                .collect::<Result<_>>()?,
            machine: crate::weapons::Prop::load_animation(a, "obj_door_machine01", "run", &specs)?,
            dormouse_style: crate::particles::model_lights::optional(
                "Dormouse beam light style", load_dormouse_style(a)),
        })
    }
}
fn load_dormouse_style(assets: &mut Assets) -> Result<Option<Style>> {
    let text = assets.read("maps/hatter1.scr")?;
    let text = std::str::from_utf8(&text)?;
    let samples = text.split_once("void Dormouse_Thread()")
        .and_then(|(_, tail)| tail.split_once("setlightstyle( 0,"))
        .and_then(|(_, tail)| tail.split_once(';'))
        .and_then(|(call, _)| call.split('"').nth(1));
    Ok(samples.and_then(Style::from_indexed))
}

fn dormouse_beam_age(hare: Option<f32>, clock: f32) -> Option<f32> {
    let elapsed = clock - hare? - 2.1; // 0.1 setup + 1.5 wait + 0.5 wand sweep.
    if elapsed < 0. { return None; }
    let phase = elapsed % 8.;
    (phase < 1.).then_some(phase)
}

fn dormouse_beam_light(at: Vec3, style: &Style, clock: f32) -> crate::lighting::Light {
    let rgba = style.rgba(clock, End::Wrap);
    // The style replaces packed RGB and scales the packed radius.
    let mut light = crate::lighting::Light::server_projectile(at, Vec3::ONE, 500.);
    light.color = rgba.truncate();
    light.radius *= rgba.w;
    light
}

impl LevelArt for Art {
    fn snapshot_effects_empty(&self)->bool {true}
    fn effect_lights(&self, level: &dyn LevelController, out: &mut Vec<crate::lighting::Light>) {
        let o = level.downcast_ref::<Clockwork>().unwrap();
        if dormouse_beam_age(o.saved.hare, o.saved.age).is_none() { return; }
        if let (Some(style), Some(at)) = (&self.dormouse_style, o.points.get("dormouse_beam_light")) {
            out.push(dormouse_beam_light(at.translation, style, o.saved.age));
        }
    }
    fn story_pose(&mut self, s: &Story) {
        self.alice.mouth(s.mouth(&["alice", "fakeplayer"]));
        self.hare.mouth(s.mouth(&["hare_actor1"]));
        self.mouse.mouth(s.mouth(&["mouse_actor1"]));
        self.gryphon.mouth(s.mouth(&["gryphon_actor1"]));
        self.cat.mouth(s.mouth(&["hatter_cat"]));
    }
    fn draw(
        &mut self,
        l: &dyn LevelController,
        atmo: &crate::environment::Atmosphere,
        camera: Vec3,
        bright: bool,
    ) {
        let o = l.downcast_ref::<Clockwork>().unwrap();
        let s = &o.saved;
        if let Some(pull) = &s.pull {
            self.alice.atmosphere(atmo, camera);
            self.alice.draw(if pull.started {"use_lever"} else {"walk"}, pull.time as f32,
                !pull.started, pull.pose, 1., bright);
        }
        for (k, at) in o.levers.iter().enumerate() {
            if let Some(t) = s.levers[k] {
                let time = s.pull.as_ref()
                    .filter(|pull| pull.lever == k && pull.started && pull.authored_motion)
                    .map_or(s.age - t, |pull| pull.time as f32);
                self.levers[1].draw_frame(*at, 1., bright, time, false);
            } else {
                self.levers[0].draw(*at, 1., bright);
            }
        }
        self.machine.draw_frame(
            o.point("da_machine"),
            1.,
            bright,
            s.levers[3].map_or(0., |t| (s.age - t - 2.).max(0.)),
            true,
        );
        if let Some(at) = o.alice_pose() {
            let sc = s.scene.as_ref().unwrap();
            let walking = sc.kind == Kind::Hare
                && ((1.5..4.).contains(&sc.time) || (16. ..18.).contains(&sc.time));
            self.alice.atmosphere(atmo, camera);
            self.alice.draw(
                if walking { "walk" } else { "idle_stand" },
                sc.time,
                true,
                at,
                1.,
                bright,
            );
        }
        let sc = s.scene.as_ref().filter(|s| s.kind == Kind::Hare);
        let line = sc.map(|s| s.line);
        let t = sc.map_or(s.age, |s| s.line_time);
        let mut hare = o.point("hare_actor1");
        if let Some(t) = s.hare {
            hare.translation.z -= motion::dunk(s.age - t);
        }
        self.hare.atmosphere(atmo, camera);
        let electric_consumer = self.hare.electric_consumer(o.saved.hare.map_or(0., |t| { let phase=(o.saved.age-t).rem_euclid(8.); if (3. ..4.).contains(&phase) { 4. - phase } else { 0. } }));
        self.hare.draw(
            if matches!(line, Some(0 | 5 | 7 | 10)) {
                "talk02"
            } else if line == Some(2) {
                "idle_base_struggle"
            } else {
                "idle_base"
            },
            t,
            true,
            hare,
            1.5,
            bright,
        );
        drop(electric_consumer);
        self.mouse.atmosphere(atmo, camera);
        let mouse_beam = dormouse_beam_age(s.hare, s.age);
        let electric_consumer = self.mouse.electric_consumer(mouse_beam.map_or(0., |age| 1. - age));
        self.mouse.draw(
            if matches!(line, Some(1 | 9)) {
                "giveustea"
            } else if line == Some(3) || mouse_beam.is_some() {
                "idle_base_twich"
            } else {
                "idle_base"
            },
            t,
            true,
            o.point("mouse_actor1"),
            1.,
            bright,
        );
        drop(electric_consumer);
        self.gryphon.atmosphere(atmo, camera);
        let idle = self.gryphon.idle_clip().to_owned();
        self.gryphon
            .draw(&idle, s.age, true, o.point("gryphon_actor1"), 1., bright);
        if let Some(sc) = s
            .scene
            .as_ref()
            .filter(|s| s.kind == Kind::Port && (6. ..14.75).contains(&s.time))
        {
            let (clip, epoch) = if sc.time < 9. {
                ("stand_base", 7.)
            } else if sc.time < 10.55 {
                ("stand_alert02", 9.)
            } else if sc.time < 11.65 {
                ("attack_cane", 10.55)
            } else {
                ("stand_base", 11.65)
            };
            self.hatter.atmosphere(atmo, camera);
            self.hatter.draw(
                clip,
                (sc.time - epoch).max(0.),
                false,
                o.point("loco_hatter"),
                1.,
                bright,
            );
        }
        if let Some(sc) = s.scene.as_ref().filter(|s| s.kind == Kind::Hint) {
            let alpha = (sc.time / 2.).min(1.)
                * sc.ending
                    .map_or(1., |t| (1. - (t - 1.).max(0.) / 2.).max(0.));
            self.cat.atmosphere(atmo, camera);
            self.cat.draw_dissolving(
                "sit_talk1",
                sc.time,
                true,
                o.point("hatter_cat"),
                1.,
                bright,
                1. - alpha,
            );
        }
    }
    fn effects(&mut self, l: &dyn LevelController, _: Vec3, _: &crate::environment::Atmosphere) {
        let o = l.downcast_ref::<Clockwork>().unwrap();
        if let Some(t) = o.saved.hare {
            let phase = (o.saved.age - t).rem_euclid(8.);
            if let Some(age) = dormouse_beam_age(Some(t), o.saved.age) {
                self.mouse.draw_electric(1. - age);
            }
            if (3. ..4.).contains(&phase) {
                self.hare.draw_electric(4. - phase);
            }
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
#[test]
fn owned_dormouse_style_is_gated_to_the_post_hare_pulse() -> Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let map = Bsp::parse(&assets.read("maps/hatter1.bsp")?)?;
    let script = assets.read("maps/cinematics/hatter1_cinematics.scr")?;
    let active = std::str::from_utf8(&script)?.lines()
        .filter(|l| l.trim() == "thread Dormouse_Thread();").count();
    assert_eq!(active, 2, "Both watched and skipped scenes must start the thread");
    let o = Clockwork::load(&mut assets, &map)?;
    let at = o.point("dormouse_beam_light").translation;
    assert_eq!(at, vec3(-7592., 4424., 152.));
    let style = load_dormouse_style(&mut assets)?.unwrap();
    assert!(dormouse_beam_age(None, 30.).is_none());
    for (time, on) in [(12.09, false), (12.11, true), (13.09, true), (13.11, false), (20.11, true)] {
        assert_eq!(dormouse_beam_age(Some(10.), time).is_some(), on);
    }
    let light = dormouse_beam_light(at, &style, 12.125);
    assert_eq!((light.position, light.radius), (at, 496.));
    assert_ne!(light.color, dormouse_beam_light(at, &style, 12.15).color);
    Ok(())
}

#[cfg(test)]
#[test]
fn unreadable_dormouse_script_drops_only_the_beam_style() -> Result<()> {
    use crate::particles::model_lights::{fixture_assets, optional};
    for (tag, files) in [("dormouse-missing", &[][..]), ("dormouse-bytes", &[("maps/hatter1.scr", &b"\xff\xfe\x00"[..])][..])] {
        let (mut assets, root) = fixture_assets(tag, files)?;
        assert!(load_dormouse_style(&mut assets).is_err());
        assert!(optional("Dormouse beam light style", load_dormouse_style(&mut assets)).is_none());
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}
