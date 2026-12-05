use super::*;
use crate::{npc::Puppet, particles::Attached, weapons::Prop};
use std::collections::BTreeMap;
use crate::particles::ModelBurst;

/// Simulation causes only. The client reconstructs the light-bearing particle poses from
/// the impact ID and age, even after the projectile and its damaged targets are gone.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ImpactFx {
    id: u32,
    at: Vec3,
    age: f32,
    syringe: bool,
}
impl ImpactFx {
    const CAP: usize = 96;
    fn life(&self) -> f32 { if self.syringe { 1.5 } else { 2. } }

    pub(super) fn record(active: &mut Vec<Self>, shot: &battle::Shot) {
        if active.len() == Self::CAP {
            active.remove(0);
        }
        active.push(Self { id: shot.id, at: shot.at, age: 0., syringe: shot.syringe });
    }
    pub(super) fn advance(active: &mut Vec<Self>, dt: f32, stopped: bool) {
        active.retain_mut(|fx| {
            if !stopped || fx.syringe {
                fx.age += dt;
            }
            fx.age < fx.life()
        });
    }
    pub(super) fn validate(active: &[Self]) -> Result<()> {
        ensure!(active.len() <= Self::CAP, "Too many Hatter impact effects");
        let mut ids = std::collections::BTreeSet::new();
        for fx in active {
            ensure!(ids.insert(fx.id) && fx.at.is_finite() && fx.at.abs().max_element() < 100000.
                && (0. ..fx.life()).contains(&fx.age), "Invalid Hatter impact effect");
        }
        Ok(())
    }
}

fn is_empty_tan(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.to_string().contains("Empty TAN model"))
}

struct Explosion {
    bursts: Vec<ModelBurst>,
    props: BTreeMap<String, Prop>,
}
impl Explosion {
    fn load(a: &mut Assets, name: &str, specs: &BTreeMap<String, crate::texture::MaterialSpec>) -> Result<Self> {
        let text = a.read(&format!("models/{name}.tik"))?;
        let bursts = ModelBurst::parse(&String::from_utf8_lossy(&text), 0.05);
        let mut props = BTreeMap::new();
        for burst in &bursts {
            if !props.contains_key(burst.model()) {
                match Prop::load(a, burst.model(), specs) {
                    Ok(prop) => {
                        props.insert(burst.model().to_owned(), prop);
                    }
                    Err(err) if is_empty_tan(&err) => {
                        // Retail light-carrier particle models (e.g. fx/dummy/timer.tan)
                        // have no visible surfaces; keep the burst for its authored dlight.
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        Ok(Self { bursts, props })
    }
    fn lights(&self, fx: &ImpactFx, out: &mut Vec<crate::lighting::Light>) {
        for burst in &self.bursts {
            burst.add_lights(fx.at, fx.age, fx.id, out);
        }
    }
    fn draw(&mut self, fx: &ImpactFx) {
        for burst in &self.bursts {
            for p in burst.sample(fx.age, fx.id) {
                if p.scale > 0. && p.alpha > 0. {
                    if let Some(prop) = self.props.get_mut(&p.model) {
                        let pose = Transform { translation: fx.at + p.offset, rotation: Quat::IDENTITY };
                        for mesh in prop.meshes_at(pose, p.scale, true, p.age, false) {
                            crate::render_fx::skin_effect(mesh, p.age, p.alpha);
                        }
                    }
                }
            }
        }
    }
}

pub(super) struct Art {
    actors: BTreeMap<String, Puppet>,
    adds: Vec<Puppet>,
    essence: crate::loot_art::Art,
    blade: Prop,
    cup: Prop,
    syringe: Prop,
    fist: Prop,
    altar: Option<Attached>,
    cup_fx: Option<Attached>,
    syringe_fx: Option<Attached>,
    splash: Option<Attached>,
    drop: Prop,
    splash_mesh: Prop,
    shots: BTreeMap<u32, Attached>,
    impacts: [Explosion; 2],
    ui: std::rc::Rc<crate::ui::Ui>,
    boss_action: Option<battle::Action>,
    boss_time: f32,
}
impl Art {
    pub fn load(a: &mut Assets, o: &Encounter) -> Result<Self> {
        let specs = crate::texture::read_materials(a)?;
        let mut actors = BTreeMap::new();
        for (n, r) in &o.data.rigs {
            if n == "c_clockwork" {
                continue;
            }
            actors.insert(
                n.clone(),
                Puppet::load(
                    a,
                    n,
                    &r.clips.keys().map(String::as_str).collect::<Vec<_>>(),
                    &specs,
                )?,
            );
        }
        let mut adds = vec![];
        for _ in 0..2 {
            adds.push(Puppet::load(
                a,
                "c_clockwork",
                crate::clockwork::CLIPS,
                &specs,
            )?);
        }
        let mut altar = Attached::load(a, "altar_eyestaff_blade", &specs)?;
        if let Some(fx) = &mut altar {
            fx.attenuate(0.12);
        }
        // The source timer has 100 frames over five seconds and no render surfaces.
        Ok(Self {
            actors,
            adds,
            essence: crate::loot_art::Art::load(a, &specs)?,
            blade: Prop::load(a, "a_eyestaff_blade", &specs)?,
            cup: Prop::load(a, "prj_teacup", &specs)?,
            syringe: Prop::load(a, "prj_syringe", &specs)?,
            fist: Prop::load(a, "prj_hand", &specs)?,
            altar,
            cup_fx: Attached::load(a, "prj_teacup", &specs)?,
            syringe_fx: Attached::load(a, "prj_syringe", &specs)?,
            splash: Attached::load_clip_bursts(a, "fx_hatterexp", Some("splash"), 0.05, &specs)?,
            drop: Prop::load(a, "fx_hatterdrop", &specs)?,
            splash_mesh: Prop::load(a, "fx_hattersplash", &specs)?,
            shots: BTreeMap::new(),
            impacts: [Explosion::load(a, "fx_teacup_exp", &specs)?, Explosion::load(a, "fx_kingball_exp", &specs)?],
            ui: crate::ui::Ui::load(a)?,
            boss_action: None,
            boss_time: 0.,
        })
    }
}
impl LevelArt for Art {
    fn effect_lights(&self, level: &dyn LevelController, out: &mut Vec<crate::lighting::Light>) {
        for fx in &level.downcast_ref::<Encounter>().unwrap().saved.boss.impact_fx {
            self.impacts[usize::from(fx.syringe)].lights(fx, out);
        }
    }

    fn story_pose(&mut self, s: &Story) {
        for (m, n) in [
            ("c_gryphon", &["gryphon_actor1"][..]),
            ("c_cheshire", &["hatter_cat", "watch_cat"][..]),
            ("alice", &["fakeplayer", "alice"][..]),
        ] {
            self.actors.get_mut(m).unwrap().mouth(s.mouth(n));
        }
    }
    fn draw(
        &mut self,
        l: &dyn LevelController,
        atm: &crate::environment::Atmosphere,
        camera: Vec3,
        bright: bool,
    ) {
        let o = l.downcast_ref::<Encounter>().unwrap();
        let s = &o.saved;
        for a in self.actors.values_mut() {
            a.atmosphere(atm, camera);
        }
        for p in o.performances() {
            let actor = self.actors.get_mut(p.model).unwrap();
            if p.model == "c_cheshire" {
                let alpha = if s.talk_done {
                    (1. - (s.after_talk - 1.) / 2.).clamp(0., 1.)
                } else {
                    (s.time / 2.).min(1.)
                };
                actor.draw_dissolving(p.clip, p.time, p.loops, p.pose, p.scale, bright, 1. - alpha);
            } else {
                actor.draw(p.clip, p.time, p.loops, p.pose, p.scale, bright);
            }
        }
        for (i, w) in s.waves.iter().enumerate() {
            if let Some(p) = w.actor.visual(&o.data) {
                self.adds[i].atmosphere(atm, camera);
                self.adds[i].draw(w.actor.clip(), w.actor.time, w.actor.loops(), p, 1., bright);
            }
            for f in &w.actor.fists {
                self.fist.draw(
                    Transform {
                        translation: f.position,
                        rotation: Quat::from_rotation_arc(Vec3::X, f.direction),
                    },
                    1.,
                    bright,
                );
            }
        }
        if !s.blade {
            self.blade.draw_frame(
                Transform {
                    translation: o.data.blade,
                    rotation: Quat::from_rotation_z(s.clock),
                },
                1.,
                bright,
                s.clock,
                true,
            );
        }
        if s.essence_live {
            self.essence.draw(crate::loot::Grade::Medium, o.essence_position(), atm, camera, s.clock);
        }
        for (at, age) in &s.drops {
            let grade = if *age < 10. { crate::loot::Grade::Large } else if *age < 30. { crate::loot::Grade::Medium } else { crate::loot::Grade::Small };
            self.essence.draw(grade, *at, atm, camera, s.clock);
        }
        for shot in &s.boss.shots {
            if shot.ended.is_none() {
                let prop = if shot.syringe {
                    &mut self.syringe
                } else {
                    &mut self.cup
                };
                prop.draw(
                    Transform {
                        translation: shot.at,
                        rotation: if shot.syringe {
                            Quat::from_rotation_arc(Vec3::X, shot.velocity.normalize_or_zero())
                        } else {
                            Quat::from_rotation_z(shot.age * 200_f32.to_radians())
                        },
                    },
                    1.,
                    bright,
                );
            }
        }
        let t = s.cycle as f32 / 120. - 72.;
        if s.phase == Phase::Fight && (0. ..3.).contains(&t) && !s.boss.dying() {
            let mut p = o.data.points["hatter_splash"];
            if t < 2.5 {
                p.translation.z += if t < 1. {
                    350.
                } else {
                    300. - 150. * (t - 1.).powi(2)
                };
                self.drop
                    .draw_frame(p, if t < 1. { 0.1 + 2. * t } else { 1. }, bright, t, false);
            } else {
                self.splash_mesh.draw_frame(p, 5., bright, t - 2.5, false);
            }
        }
    }
    fn effects(
        &mut self,
        l: &dyn LevelController,
        camera: Vec3,
        atm: &crate::environment::Atmosphere,
    ) {
        let o = l.downcast_ref::<Encounter>().unwrap();
        let s = &o.saved;
        if self.boss_action != Some(s.boss.action) || s.boss.time < self.boss_time {
            self.actors.get_mut("c_madhatter").unwrap().reset_effects();
        }
        self.boss_action = Some(s.boss.action);
        self.boss_time = s.boss.time;
        for p in o.performances() {
            if p.model != "c_cheshire" {
                self.actors
                    .get_mut(p.model)
                    .unwrap()
                    .draw_effects(p.clip, p.time, p.loops, p.pose, p.scale, camera, atm);
            }
        }
        for (i, w) in s.waves.iter().enumerate() {
            if let Some(p) = w.actor.visual(&o.data) {
                self.adds[i].draw_effects(
                    w.actor.clip(),
                    w.actor.time,
                    w.actor.loops(),
                    p,
                    1.,
                    camera,
                    atm,
                );
            }
        }
        if !crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::Fx)
            && !crate::character::skinning::overlap::gathering()
        {
            for fx in &s.boss.impact_fx {
                self.impacts[usize::from(fx.syringe)].draw(fx);
            }
        }
        self.shots
            .retain(|id, _| s.boss.shots.iter().any(|s| s.id == *id));
        for shot in &s.boss.shots {
            let template = if shot.syringe {
                &self.syringe_fx
            } else {
                &self.cup_fx
            };
            if let Some(template) = template {
                let fx = self.shots.entry(shot.id).or_insert_with(|| template.fork());
                fx.draw(
                    shot.age,
                    1.,
                    |t, _| Transform {
                        translation: shot.at - shot.velocity * (shot.age - t).clamp(0., 0.1),
                        rotation: Quat::IDENTITY,
                    },
                    |_, t, on| on && shot.ended.is_none_or(|end| t < end),
                    camera,
                    atm,
                );
            }
        }
        if !s.blade {
            if let Some(fx) = &mut self.altar {
                fx.draw(
                    s.clock,
                    1.,
                    |_, _| Transform {
                        translation: o.data.blade,
                        rotation: Quat::IDENTITY,
                    },
                    |_, _, on| on,
                    camera,
                    atm,
                );
            }
        }
        let t = s.cycle as f32 / 120. - 72.;
        if s.phase == Phase::Fight && (0. ..5.).contains(&t) && !s.boss.dying() {
            if let Some(fx) = &mut self.splash {
                fx.draw(
                    t,
                    1.,
                    |_, _| o.data.points["hatter_splash"],
                    |_, _, on| on,
                    camera,
                    atm,
                );
            }
        }
    }
    fn hud_capture_source(&self) -> Option<crate::level::HudSource> {
        Some(crate::level::HudSource { resource: self.ui.resource_id(), capture: capture_hud })
    }
    fn hud(&mut self, l: &dyn LevelController) {
        let o = l.downcast_ref::<Encounter>().unwrap();
        if matches!(o.saved.phase, Phase::Arrival | Phase::Cat | Phase::Fight) {
            let w = 240.;
            let x = (screen_width() - w) * 0.5;
            self.ui.dialog(Rect::new(x - 22., 12., w + 44., 48.));
            self.ui.label("MAD HATTER", x, 30., 18., WHITE);
            draw_rectangle(
                x,
                39.,
                w * (o.saved.boss.health / 2600.),
                7.,
                Color::new(0.65, 0.16, 0.21, 0.9),
            );
        }
    }
    fn handoff_pose(&self) -> Option<&crate::cinematic::ActorPose> {
        self.actors["alice"].handoff_pose()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn capture_hud(
    l: &dyn LevelController,
    view: crate::level::HudCaptureView,
    paint: &mut crate::render_snapshot::Painter<'_>,
) {
    let o = l.downcast_ref::<Encounter>().unwrap();
    if matches!(o.saved.phase, Phase::Arrival | Phase::Cat | Phase::Fight) {
        let w = 240.;
        let x = (view.width - w) * 0.5;
        paint.dialog(Rect::new(x - 22., 12., w + 44., 48.));
        paint.label("MAD HATTER", x, 30., 18., WHITE);
        paint.rectangle(
            x,
            39.,
            w * (o.saved.boss.health / 2600.),
            7.,
            Color::new(0.65, 0.16, 0.21, 0.9),
        );
    }
}

#[cfg(test)]
mod impact_tests {
    use super::*;
    #[test]
    fn impacts_outlive_dead_shots_and_clock_independently_during_watch() {
        let mut boss = battle::Boss::new(Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY });
        let mut feedback = Feedback::default();
        let world = World::fixture(&[]);
        let eye = vec3(22., 0., 20.);
        for (id, syringe) in [(1, false), (2, true)] {
            boss.shots.push(battle::Shot { id, syringe, age: 0., at: Vec3::ZERO,
                velocity: Vec3::X * 500., ended: None });
        }
        boss.projectile_step(battle::STEP, &world, eye, true, &mut feedback);
        assert_eq!(feedback.damage, 20.);
        assert_eq!(boss.impact_fx.len(), 1);
        assert!(boss.shots[0].ended.is_none());
        boss.projectile_step(battle::STEP, &world, eye, false, &mut feedback);
        assert_eq!(feedback.damage, 30.);
        for _ in 0..60 {
            boss.projectile_step(battle::STEP, &world, eye, false, &mut feedback);
        }
        assert!(boss.shots.is_empty());
        assert_eq!(boss.impact_fx.len(), 2);
        let wire = serde_json::to_string(&boss).unwrap();
        let mut restored: battle::Boss = serde_json::from_str(&wire).unwrap();
        restored.validate().unwrap();
        let cup_age = restored.impact_fx.iter().find(|f| !f.syringe).unwrap().age;
        for _ in 0..130 {
            restored.projectile_step(battle::STEP, &world, eye, true, &mut feedback);
        }
        assert_eq!(restored.impact_fx.len(), 1);
        assert_eq!(restored.impact_fx[0].age, cup_age);
        for _ in 0..240 {
            restored.projectile_step(battle::STEP, &world, eye, false, &mut feedback);
        }
        assert!(restored.impact_fx.is_empty());
        assert_eq!(feedback.damage, 30.);
    }

    #[test]
    fn owned_hatter_tikis_resolve_the_checked_light_groups() {
        let Some(base) = std::env::var_os("LG_TRACK_D_ASSET_BASE").or_else(|| std::env::var_os("ALICE_BASE_DIR")) else { return; };
        let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
        let timer = assets.read("models/fx/dummy/timer.tan").unwrap();
        let err = crate::tan::Model::parse(&timer).with_context(|| "models/fx/dummy/timer.tan").err().expect("timer.tan must fail as empty");
        assert!(is_empty_tan(&err), "dummy light-carrier TAN must be recognized and skipped");
        for (model, count, life) in [("fx_teacup_exp", 3, 2.), ("fx_kingball_exp", 2, 1.5)] {
            let bytes = assets.read(&format!("models/{model}.tik")).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            let bursts = ModelBurst::parse(&text, 0.05);
            let mut out = Vec::new();
            for burst in &bursts { burst.add_lights(Vec3::ONE, 0., 1, &mut out); }
            assert_eq!(out.len(), count, "{model}");
            assert!(out.iter().all(|l| l.color == Vec3::ONE && l.radius == 150.));
            out.clear();
            for burst in &bursts { burst.add_lights(Vec3::ONE, life, 1, &mut out); }
            assert!(out.is_empty(), "{model}");
        }
    }

    #[test]
    fn explosion_light_is_born_white_then_follows_particle_and_expires() {
        for (count, life) in [(3, 2.), (2, 1.5)] {
            let text = format!("animations\n{{\nidle timer.tan\n{{\nclient\n{{\nfirst originspawn\n(\ncount {count}\nmodel models/bit.tik\nlife {life}\nfade\naccel 0 0 -200\ndlight 1 1 1 150\n)\n}}\n}}\n}}");
            let burst = &ModelBurst::parse(&text, 0.05)[0];
            let mut out = Vec::new();
            burst.add_lights(Vec3::Z, 0., 12, &mut out);
            assert_eq!(out.len(), count);
            assert!(out.iter().all(|l| l.color == Vec3::ONE && l.radius == 150. && l.position == Vec3::Z));
            out.clear();
            burst.add_lights(Vec3::Z, 0.5, 12, &mut out);
            assert_eq!(out[0].position, Vec3::Z * -24.);
            assert!(out[0].color.max_element() < 1.);
            out.clear();
            burst.add_lights(Vec3::Z, life, 12, &mut out);
            assert!(out.is_empty());
        }
    }
}
