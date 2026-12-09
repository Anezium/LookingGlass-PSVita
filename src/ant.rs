//! Shared soldier/Corporal combat. Scene controllers retain ownership and stable hit IDs.
use crate::collision::World;
use crate::combat::{DamageKind, Feedback, Hit, Opponents, Recoil, Target};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
pub trait Timing {
    fn duration(&self, model: &str, clip: &str) -> f32;
    fn clip_deadline(&self, model: &str, clip: &str) -> crate::server_clock::ClipDeadline {
        self.duration(model, clip).into()
    }
    fn frame(&self, model: &str, clip: &str) -> f32;
    fn speed(&self, model: &str, clip: &str) -> f32;
}
fn unit_scale() -> f32 {
    1.
}
pub fn is_ant(model: &str) -> bool {
    matches!(model, "c_armyant" | "c_armyantcorp")
}
const ANT_SOUNDS: [&str; 7] = [
    "sound/character/army_ant/pain1.wav",
    "sound/character/army_ant/pain2.wav",
    "sound/character/army_ant/pain3.wav",
    "sound/character/army_ant/death1.wav",
    "sound/character/army_ant/death2.wav",
    "sound/character/army_ant/death3.wav",
    "sound/character/army_ant/gunshot2.wav",
];
const CORPORAL_SOUNDS: [&str; 7] = [
    "sound/character/army_ant_corp/pain1.wav",
    "sound/character/army_ant_corp/pain2.wav",
    "sound/character/army_ant_corp/pain3.wav",
    "sound/character/army_ant_corp/death1.wav",
    "sound/character/army_ant_corp/death2.wav",
    "sound/character/army_ant_corp/death3.wav",
    "sound/character/army_ant_corp/grenade.wav",
];
/// Every sound an Ant can request: three pain cries, three death cries, then its attack (a rifle
/// shot, or the corporal's grenade).
pub fn sounds(corporal: bool) -> &'static [&'static str; 7] {
    if corporal { &CORPORAL_SOUNDS } else { &ANT_SOUNDS }
}
/// Placed actors whose source scene owns AI activation. They remain damageable.
pub fn script_wait(map: &str, name: &str) -> bool {
    match map {
        "garden1" => matches!(
            name,
            "ant_nearstart1" | "ant_corner1" | "ant_run1" | "ant_run2" | "ant_run10" | "ant_run11"
        ),
        "centipede1" => matches!(name, "ant_runner1" | "ant_runner2" | "ant_runner3"),
        "centipede2" => matches!(
            name,
            "ant_guard1" | "ant_guard2" | "ant_guard3" | "ant_guard4" | "ant1" | "ant2"
        ),
        _ => false,
    }
}

pub const CORPORAL: &[&str] = &[
    "idle",
    "walk_medium",
    "retreat_1",
    "attack_1",
    "attack_2",
    "attack_3",
    "pain1",
    "pain2",
    "pain3",
    "death_11",
    "death_12",
    "death_13",
    "death_frozen",
];
pub const REGULAR: &[&str] = &[
    "idle",
    "push",
    "walk_medium",
    "walk_fast",
    "retreat_1",
    "attack_1",
    "attack_3_idle_2fire",
    "attack_3_fire",
    "attack_3_fire_2idle",
    "pain1",
    "pain2",
    "pain3",
    "death_11",
    "death_12",
    "death_13",
    "death_frozen",
];
const HALF: Vec3 = Vec3::new(36., 36., 36.);
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Phase {
    Idle,
    Chase,
    Retreat,
    Melee,
    Saber,
    Ready,
    Fire,
    Recover,
    Pain,
    Dead,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Bullet {
    pub at: Vec3,
    #[serde(default)]
    pub grenade: bool,
    pub direction: Vec3,
    pub age: f32,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Blast {
    pub at: Vec3,
    pub time: f32,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Ant {
    #[serde(default, skip_serializing_if = "crate::electric::inactive")]
    pub electric: f32,
    #[serde(default)]
    pub script_wait: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sight_range: Option<f32>,
    #[serde(default)]
    pub blasts: Vec<Blast>,
    #[serde(default)]
    pub variant: usize,
    #[serde(default = "unit_scale")]
    pub scale: f32,
    #[serde(default)]
    last_seen: Option<Vec3>,
    #[serde(default)]
    memory: f32,
    #[serde(default)]
    perception: crate::combat::perception::Perception,
    #[serde(default)]
    idle_look: crate::combat::perception::Perception,
    #[serde(default)]
    detour: crate::combat::navigation::Detour,
    /// The last chase step failed under the retail ground rule: hold position (idle clip)
    /// and shoot when Alice is in sight instead of running in place (NAV-05).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    held: bool,
    #[serde(skip)]
    pub notarget: bool,
    #[serde(default)]
    pub id: usize,
    #[serde(default)]
    pub corporal: bool,
    pub enabled: bool,
    pub feet: Vec3,
    pub yaw: f32,
    pub health: f32,
    pub phase: Phase,
    pub time: f32,
    pub fired: bool,
    pub frozen: bool,
    pub shots: Vec<Bullet>,
    pub opponents: Opponents,
    recoil: Recoil,
    falling: f32,
    accumulator: f32,
    random: u32,
}
impl Ant {
    pub fn new(id: usize, corporal: bool, feet: Vec3, yaw: f32) -> Self {
        Self {
            script_wait: false,
            sight_range: None,
            blasts: Vec::new(),
            variant: 0,
            scale: 1.,
            last_seen: None,
            memory: 0.,
            perception: crate::combat::perception::Perception::seeded(id),
            idle_look: crate::combat::perception::Perception::seeded(id),
            detour: Default::default(),
            held: false,
            notarget: false,
            id,
            corporal,
            enabled: true,
            feet,
            yaw,
            health: if corporal { 160. } else { 100. },
            phase: Phase::Idle,
            time: 0.,
            fired: false,
            frozen: false,
            shots: Vec::new(),
            opponents: Opponents::default(),
            recoil: Recoil::default(),
            electric: 0.,
            falling: 0.,
            accumulator: 0.,
            random: id as u32,
        }
    }
    pub fn pusher(feet: Vec3, yaw: f32, seed: u32) -> Self {
        let mut ant = Self::new(seed as usize, false, feet, yaw);
        ant.enabled = false;
        ant
    }
    pub fn loops(&self) -> bool {
        matches!(self.phase, Phase::Idle | Phase::Chase | Phase::Retreat)
    }
    pub fn visual_scale(&self, timing: &impl Timing) -> f32 {
        if self.health > 0. {
            return self.scale;
        }
        let settle = timing.duration(self.model(), self.clip());
        self.scale * (1. - (self.time - settle - 5.).max(0.) / 2.).clamp(0., 1.)
    }
    pub fn grade(&self) -> crate::loot::Grade {
        if self.corporal {
            crate::loot::Grade::Large
        } else {
            crate::loot::Grade::Medium
        }
    }
    pub fn model(&self) -> &'static str {
        if self.corporal {
            "c_armyantcorp"
        } else {
            "c_armyant"
        }
    }
    pub(crate) fn hearing(&mut self) -> &mut crate::combat::perception::Hearing {
        &mut self.perception.hearing
    }
    pub fn target(&self, id: usize) -> Target {
        Target {
            id,
            center: self.feet + Vec3::Z * HALF.z * self.scale,
            half: HALF * self.scale,
        }
    }
    pub fn clip(&self) -> &'static str {
        match self.phase {
            Phase::Idle => "idle",
            Phase::Chase if self.held => "idle",
            Phase::Chase => "walk_medium",
            Phase::Retreat => "retreat_1",
            Phase::Melee => "attack_1",
            Phase::Saber => "attack_2",
            Phase::Ready if self.corporal => "attack_3",
            Phase::Ready => "attack_3_idle_2fire",
            Phase::Fire if self.corporal => "attack_3",
            Phase::Fire => "attack_3_fire",
            Phase::Recover if self.corporal => "idle",
            Phase::Recover => "attack_3_fire_2idle",
            Phase::Pain => ["pain1", "pain2", "pain3"][self.variant.min(2)],
            Phase::Dead if self.frozen => "death_frozen",
            Phase::Dead => ["death_11", "death_12", "death_13"][self.variant.min(2)],
        }
    }
    fn set(&mut self, phase: Phase) {
        self.phase = phase;
        self.time = 0.;
        self.fired = false;
        self.held = false;
    }
    pub fn hit(&mut self, hit: Hit) -> Option<&'static str> {
        if !self.enabled || self.health <= 0. || !hit.damage.is_finite() || hit.damage <= 0. {
            return None;
        }
        self.opponents.demon |= hit.kind.is_demon();
        self.health = (self.health - hit.damage).max(0.);
        self.recoil.hit(hit.knockback, 100.);
        crate::electric::hit(&mut self.electric, hit);
        let lethal = self.health == 0.;
        if !lethal {
            self.perception.pain_noise(self.target(0).center);
        }
        let stagger = !lethal && self.phase != Phase::Pain
            && crate::combat::pain::roll(&mut self.random, hit.damage, 20.);
        if lethal || stagger {
            self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
            self.variant = self.random as usize % 3;
        }
        if self.health == 0. {
            self.frozen = hit.kind.means() == DamageKind::Ice;
            self.set(Phase::Dead);
            Some(self.sound(true))
        } else if stagger {
            self.set(Phase::Pain);
            Some(self.sound(false))
        } else {
            None
        }
    }
    fn sound(&self, death: bool) -> &'static str {
        let sounds = sounds(self.corporal);
        sounds[usize::from(death) * 3 + self.variant.min(2)]
    }
    fn retreat_health(&self) -> bool {
        self.health < if self.corporal { 25. } else { 45. }
    }
    fn chance(&mut self) -> bool {
        self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
        self.random % 10 < 4
    }
    pub fn advance(
        &mut self,
        ctx: &crate::level::Combat<'_>,
        data: &impl Timing,
        out: &mut Feedback,
    ) {
        self.opponents.summon = ctx.summon;
        self.notarget = ctx.notarget;
        self.update(ctx.dt, ctx.world, ctx.player.eye(), data, out);
    }
    pub fn update(
        &mut self,
        dt: f32,
        world: &World,
        eye: Vec3,
        data: &impl Timing,
        out: &mut Feedback,
    ) {
        if !self.enabled || !dt.is_finite() || dt <= 0. {
            return;
        }
        let mut diagnostic_steps=0u64;
        self.accumulator += dt.min(0.1);
        // `world` stays shared-borrowed across every substep, so identical sight
        // traces inside this update are reused exactly (sim_sight_query_reuse).
        world.with_sight_reuse(|| {
            while self.accumulator + 0.000001 >= 1. / 120. {
                self.accumulator = (self.accumulator - 1. / 120.).max(0.);
                self.step(world, eye, data, out);
                diagnostic_steps+=1;
            }
        });
        crate::phase_census::path_count(crate::phase_census::Counter::AntUpdates,1);
        crate::phase_census::path_count(crate::phase_census::Counter::AntSubsteps,diagnostic_steps);
    }
    fn step(&mut self, world: &World, player_eye: Vec3, data: &impl Timing, out: &mut Feedback) {
        self.electric = (self.electric - 1. / 120.).max(0.);
        let dt = 1. / 120.;
        let _npc_gravity = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        let _gravity_category=crate::phase_census::query_category(crate::phase_census::QueryCategory::GravityRecoil);
        let half = HALF * self.scale;
        self.feet += self.recoil.step(dt, world, self.target(0));
        let before = self.time;
        self.time += dt;
        self.falling = (self.falling + 800. * dt).min(800.);
        let body = self.target(0);
        let down = world.sweep(body.center, body.center - Vec3::Z * self.falling * dt, half);
        if !down.start_solid {
            self.feet.z -= self.falling * dt * down.fraction;
        }
        if down.start_solid || down.fraction < 1. {
            self.falling = 0.;
        }
        drop(_npc_gravity);
        drop(_gravity_category);
        let _npc_section = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
        let bodies = self.opponents.bodies(player_eye);
        self.blasts.retain_mut(|b| {
            b.time += dt;
            b.time < 0.6
        });
        self.shots.retain_mut(|b| {
            b.age += dt;
            if b.grenade {
                b.direction.z -= 800. * dt;
            }
            let end = b.at + b.direction * (if b.grenade { dt } else { 1500. * dt });
            let hit = crate::combat::contact(
                &crate::combat::Context {
                    world,
                    targets: &bodies,
                },
                b.at,
                end,
                if b.grenade { 8. } else { 1. },
            );
            if let Some((id, _)) = hit {
                out.strike(
                    id,
                    if b.grenade { 5. } else { 10. },
                    b.direction.normalize_or_zero() * 25.,
                    DamageKind::Other,
                );
                if !b.grenade {
                    return false;
                }
            }
            let wall = world.shot_sweep(b.at, end, Vec3::splat(if b.grenade { 8. } else { 1. }));
            if b.grenade && (hit.is_some() || b.age >= 2.) {
                if self.blasts.len() < 32 {
                    self.blasts.push(Blast { at: b.at, time: 0. });
                }
                out.spatial_sounds.push((CORPORAL_SOUNDS[6], b.at));
                for body in &bodies {
                    // Reference convention: the direct victim takes 5 only, and the
                    // explosion excludes it with radius `radiusdamage + 60` = 140
                    // (`src/levels/funhouse/battle.rs`, `src/levels/qlair/projectile.rs`,
                    // `docs/MALLET_JACKBOMB.md`).
                    if Some(body.id) == hit.map(|(id, _)| id) {
                        continue;
                    }
                    let distance = body.center.distance(b.at);
                    let _sight_category=crate::phase_census::query_category(crate::phase_census::QueryCategory::Sight);
                    let sight = world.sight_sweep(b.at, body.center, Vec3::splat(0.5));
                    if distance < 140. && !sight.start_solid && sight.fraction == 1. {
                        let direction = (body.center - b.at).normalize_or_zero();
                        out.strike(
                            body.id,
                            80. * (1. - distance / 140.),
                            direction * 100.,
                            DamageKind::Other,
                        );
                    }
                }
                return false;
            }
            if b.grenade && wall.fraction < 1. {
                b.at = b.at.lerp(end, wall.fraction) + wall.normal * 0.1;
                b.direction = (b.direction - 2. * b.direction.dot(wall.normal) * wall.normal) * 0.5;
            } else {
                b.at = end;
            }
            !wall.start_solid && (b.grenade || wall.fraction == 1.) && b.age < 5.
        });
        drop(_npc_section);
        if self.phase == Phase::Dead {
            self.time = self.time.min(data.duration(self.model(), self.clip()) + 7.);
            return;
        }
        if self.script_wait {
            if self.phase == Phase::Pain && self.time >= data.duration(self.model(), self.clip()) {
                self.set(Phase::Idle);
            }
            // Keep the existing ambient look response without starting an encounter.
            let center = self.target(0).center;
            // A script gate blocks acquisition, not the clock that debounces pain.
            self.perception.update(dt, world, center, self.yaw,
                crate::combat::perception::Vision::default(), &[], None);
            let delta = player_eye - center;
            let alice = Target { id: crate::dice::ALICE, center: player_eye, half: Vec3::ZERO };
            let sight = self.idle_look.update(dt, world, center, self.yaw,
                crate::combat::perception::Vision::new(400., 360.),
                &std::slice::from_ref(&alice)[..usize::from(!self.notarget)], None);
            if self.phase == Phase::Idle && sight.visible {
                let turn = (delta.y.atan2(delta.x) - self.yaw + std::f32::consts::PI)
                    .rem_euclid(std::f32::consts::TAU)
                    - std::f32::consts::PI;
                self.yaw += turn.clamp(-dt * 1.8, dt * 1.8);
            }
            return;
        }
        let center = self.target(0).center;
        // The two soldier models override the Actor default.
        let range = self.sight_range.unwrap_or(if self.corporal { 1200. } else { 1000. });
        let seen = self.perception.combat_update(dt, world, center, self.yaw,
            crate::combat::perception::Vision::new(range, 150.),
            player_eye, self.notarget, &mut self.opponents, false);
        let eye = seen.target.map_or(player_eye, |t| t.center);
        let victim = seen.target.map_or(crate::dice::ALICE, |t| t.id);
        let visible = seen.visible;
        self.memory = if self.notarget { 0. } else { (self.memory - dt).max(0.) };
        if let Some(at) = seen.last_seen {
            self.last_seen = Some(at);
        }
        let retained = seen.last_seen.or(self.last_seen.filter(|_| self.memory > 0.));
        let pursuing = visible || retained.is_some();
        let delta = if visible { eye } else { retained.unwrap_or(center) } - center;
        let distance = delta.truncate().length();
        if pursuing && !matches!(self.phase, Phase::Melee | Phase::Saber | Phase::Fire | Phase::Pain) {
            let difference = (delta.y.atan2(delta.x) - self.yaw + std::f32::consts::PI)
                .rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            self.yaw += difference.clamp(-dt * 10., dt * 10.);
        }
        let facing =
            vec2(self.yaw.cos(), self.yaw.sin()).dot(delta.truncate().normalize_or_zero()) > 0.7;
        let duration = data.duration(self.model(), self.clip());
        match self.phase {
            Phase::Melee | Phase::Saber => {
                let _npc_attack = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
                let saber = self.phase == Phase::Saber;
                let frames: &[f32] = if saber { &[9.] } else if self.corporal { &[13., 14., 15.] } else { &[15.] };
                let frame_time = data.frame(self.model(), self.clip());
                if !self.fired && frames.iter().any(|frame| before < frame * frame_time && self.time >= frame * frame_time) {
                    if visible
                        && distance < 120. * self.scale
                        && delta.z.abs() < 72. * self.scale
                        && crate::combat::perception::clear_shot(world, center, eye)
                        && vec2(self.yaw.cos(), self.yaw.sin())
                            .dot(delta.truncate().normalize_or_zero())
                            > 0.5
                    {
                        self.fired = true;
                        out.strike(
                            victim,
                            if saber { 15. } else { 20. },
                            delta.normalize_or_zero() * if self.corporal && !saber { 150. } else { 50. },
                            if self.corporal { DamageKind::Impale } else { DamageKind::Other },
                        );
                    }
                }
                if self.time >= duration {
                    self.set(Phase::Chase);
                }
            }
            Phase::Ready if self.time >= duration => self.set(Phase::Fire),
            Phase::Fire => {
                let _npc_attack = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
                if !self.fired
                    && self.time
                        >= data.frame(self.model(), self.clip())
                            * if self.corporal { 25. } else { 2. }
                {
                    self.fired = true;
                    if visible && self.shots.len() < 32 {
                        let at = self.feet + Vec3::Z * 54. * self.scale;
                        self.shots.push(Bullet {
                            at,
                            grenade: self.corporal,
                            direction: if self.corporal {
                                (eye - at).normalize_or_zero() * 500. + Vec3::Z * 180.
                            } else {
                                (eye - at).normalize_or_zero()
                            },
                            age: 0.,
                        });
                        if !self.corporal {
                            out.spatial_sounds.push((ANT_SOUNDS[6], at));
                        }
                    }
                }
                if self.time >= duration {
                    self.set(Phase::Recover);
                }
            }
            Phase::Recover | Phase::Pain if self.time >= duration => self.set(Phase::Chase),
            Phase::Retreat => {
                if pursuing {
                    self.walk(world, -delta, data.speed(self.model(), "walk_medium") * dt);
                }
                if self.time >= 2. || distance >= 400. {
                    self.set(Phase::Chase);
                }
            }
            Phase::Idle | Phase::Chase if pursuing => {
                if visible && self.retreat_health() && distance < 400. && self.time > 0.5 {
                    self.set(Phase::Retreat);
                } else if visible
                    && facing
                    && distance < 110. * self.scale
                    && delta.z.abs() < 72. * self.scale
                {
                    let attack = if self.corporal {
                        self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
                        if self.random < (1 << 31) { Phase::Melee } else { Phase::Saber }
                    } else { Phase::Melee };
                    self.set(attack);
                } else if visible
                    && facing
                    // NAV-05: `NO_PATH` with `CAN_SHOOT_ENEMY` holds and shoots at once.
                    && (self.held || (self.phase == Phase::Idle || self.time >= duration) && self.chance())
                {
                    self.set(if self.corporal {
                        Phase::Fire
                    } else {
                        Phase::Ready
                    });
                } else {
                    if self.phase == Phase::Idle || self.time >= duration {
                        self.set(Phase::Chase);
                    }
                    if delta.truncate().length() > 24. {
                        self.walk(world, delta, data.speed(self.model(), "walk_medium") * dt);
                    } else if !visible {
                        self.memory = 0.;
                    }
                }
            }
            Phase::Chase if !pursuing => self.set(Phase::Idle),
            _ => {}
        }
    }
    fn walk(&mut self, world: &World, delta: Vec3, step: f32) {
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        let before = self.feet;
        let step = self.detour.walk_result(world, self.feet, self.feet + delta.with_z(0.),
            HALF * self.scale, step * self.scale, 1. / 120.);
        self.feet = step.feet;
        // NAV-05 holds on `NO_PATH`, not on one failed step: `Detour::walk` returns the feet
        // unchanged on the tick it plans a route, and a route found then is not a hold.
        self.held = self.feet == before
            && delta.truncate().length_squared() >= 0.001
            && (step.outcome == crate::combat::MoveOutcome::BlockedBody || !self.detour.has_waypoints())
            && world.npc_ground() == crate::collision::NpcGround::Retail;
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.detour.valid() && self.perception.valid() && self.idle_look.valid() && self.variant < 3
                && self.scale.is_finite()
                && self.sight_range.is_none_or(|r| r.is_finite() && (1. ..=10000.).contains(&r))
                && (self.corporal || self.phase != Phase::Saber)
                && (0.01..=10.).contains(&self.scale)
                && self.memory.is_finite()
                && (0. ..=3.).contains(&self.memory)
                && self
                    .last_seen
                    .is_none_or(|p| p.is_finite() && p.abs().max_element() < 100_000.)
                && self.feet.is_finite()
                && self.feet.abs().max_element() < 100_000.
                && self.yaw.is_finite()
                && (0. ..=if self.corporal { 160. } else { 100. }).contains(&self.health)
                && (self.health == 0.) == (self.phase == Phase::Dead)
                && [self.time, self.falling, self.accumulator]
                    .iter()
                    .all(|t| t.is_finite() && (0. ..=1e6).contains(t))
                && self.recoil.valid()
                && (0. ..=crate::electric::LIFE).contains(&self.electric)
                && self.blasts.len() <= 32
                && self
                    .blasts
                    .iter()
                    .all(|b| b.at.is_finite() && (0. ..=0.6).contains(&b.time))
                && self.shots.len() <= 32
                && self.shots.iter().all(|b| b.grenade == self.corporal
                    && b.at.is_finite()
                    && b.direction.is_finite()
                    && if b.grenade {
                        b.direction.length() <= 2000.
                    } else {
                        (b.direction.length_squared() - 1.).abs() < 0.01
                    }
                    && (0. ..=5.).contains(&b.age)),
            "Invalid Ant save"
        );
        Ok(())
    }
}

pub fn draw_shot(props: &mut [crate::weapons::Prop; 2], shot: &Bullet, fullbright: bool) {
    let rotation = if shot.grenade {
        Quat::from_euler(
            EulerRot::XYZ,
            (100. * shot.age).to_radians(),
            (200. * shot.age).to_radians(),
            (300. * shot.age).to_radians(),
        )
    } else {
        Quat::from_rotation_arc(Vec3::X, shot.direction)
    };
    props[usize::from(shot.grenade)].draw_frame(
        crate::skeletal::Transform {
            translation: shot.at,
            rotation,
        },
        1.,
        fullbright,
        shot.age,
        true,
    );
}

/// A bounded, depth-tested flash marks grenade damage while the original nested
/// explosion emitters await shared projectile-event support.
pub fn draw_blasts(ant: &Ant) {
    draw_blast_inputs(&ant.blasts);
}

pub(crate) fn draw_blast_inputs(blasts: &[Blast]) {
    if blasts.is_empty() {
        return;
    }
    crate::render::depth_read_only(|| {
        gl_use_default_material();
        for b in blasts {
            let f = b.time / 0.6;
            crate::render_fx::legacy_sphere(
                b.at,
                6. + 50. * f,
                None,
                Color::new(1., 0.5, 0.12, (1. - f) * 0.65),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Clips;
    impl Timing for Clips {
        fn duration(&self, _: &str, _: &str) -> f32 {
            1.
        }
        fn frame(&self, _: &str, _: &str) -> f32 {
            0.03
        }
        fn speed(&self, _: &str, _: &str) -> f32 {
            100.
        }
    }
    fn floor() -> World {
        World::fixture(&[(vec3(-2000., -2000., -20.), vec3(2000., 2000., 0.))])
    }
    /// Isolate one real projectile from AI spawning another attack. Dead owners
    /// still advance their existing shots through the same production path.
    fn damage_review_shot(grenade: bool, at: Vec3, age: f32) -> Ant {
        let mut ant = Ant::new(1, grenade, vec3(500., 0., 0.1), 0.);
        ant.health = 0.;
        ant.phase = Phase::Dead;
        ant.shots.push(Bullet {
            at, grenade, direction: if grenade { Vec3::ZERO } else { Vec3::X }, age,
        });
        ant
    }
    #[test]
    fn ant_damage_review_musket_contact_is_single_across_substeps_and_frames() {
        for fps in [10, 30, 60, 144] {
            let mut ant = damage_review_shot(false, vec3(-40., 0., 28.), 0.);
            let mut total = 0.;
            let mut hit_frames = 0;
            for _ in 0..fps {
                let mut feedback = Feedback::default();
                ant.update(1. / fps as f32, &floor(), vec3(0., 0., 48.), &Clips, &mut feedback);
                total += feedback.damage;
                hit_frames += usize::from(feedback.damage > 0.);
            }
            assert_eq!((total, hit_frames), (10., 1), "{fps}Hz");
            assert!(ant.shots.is_empty() && ant.blasts.is_empty());
        }
    }
    #[test]
    fn ant_damage_review_grenade_contact_and_radius_happen_once_with_cover() {
        for fps in [10, 30, 60, 144] {
            for (at, age, expected) in [(vec3(0., 0., 28.), 0., 5.), (vec3(40., 0., 28.), 1.999, 57.142856)] {
                let mut ant = damage_review_shot(true, at, age);
                let mut total = 0.;
                let mut hit_frames = 0;
                let mut explosions = 0;
                for _ in 0..fps {
                    let mut feedback = Feedback::default();
                    ant.update(1. / fps as f32, &floor(), vec3(0., 0., 48.), &Clips, &mut feedback);
                    total += feedback.damage;
                    hit_frames += usize::from(feedback.damage > 0.);
                    explosions += feedback.spatial_sounds.len();
                }
                assert_eq!((hit_frames, explosions), (1, 1), "{fps}Hz at {at:?}");
                assert!((total - expected).abs() < 0.0001, "{fps}Hz at {at:?}: {total}");
                assert!(ant.shots.is_empty() && ant.blasts.is_empty());
            }
        }
        let wall = World::fixture(&[
            (vec3(-2000., -2000., -20.), vec3(2000., 2000., 0.)),
            (vec3(20., -100., 0.), vec3(25., 100., 100.)),
        ]);
        let mut ant = damage_review_shot(true, vec3(40., 0., 28.), 1.999);
        let mut feedback = Feedback::default();
        ant.update(0.1, &wall, vec3(0., 0., 48.), &Clips, &mut feedback);
        assert_eq!(feedback.damage, 0.);
        assert_eq!(feedback.spatial_sounds.len(), 1);
        assert!(ant.shots.is_empty());
    }
    #[test]
    fn ant_damage_review_grenade_radius_edge_and_cover() {
        // 139 units is inside the reference 140 radius, 141 is outside.
        for fps in [10, 60, 144] {
            for (x, inside) in [(139., true), (141., false)] {
                let mut ant = damage_review_shot(true, vec3(x, 0., 28.), 1.999);
                let mut total = 0.;
                let mut explosions = 0;
                for _ in 0..fps {
                    let mut feedback = Feedback::default();
                    ant.update(1. / fps as f32, &floor(), vec3(0., 0., 48.), &Clips, &mut feedback);
                    total += feedback.damage;
                    explosions += feedback.spatial_sounds.len();
                }
                let expected = if inside { 80. * (1. - 139. / 140.) } else { 0. };
                assert!((total - expected).abs() < 0.0001, "{fps}Hz at {x}: {total}");
                assert_eq!(explosions, 1, "{fps}Hz at {x}");
                assert!(ant.shots.is_empty() && ant.blasts.is_empty());
            }
        }
        let wall = World::fixture(&[
            (vec3(-2000., -2000., -20.), vec3(2000., 2000., 0.)),
            (vec3(60., -100., 0.), vec3(65., 100., 100.)),
        ]);
        let mut ant = damage_review_shot(true, vec3(139., 0., 28.), 1.999);
        let mut feedback = Feedback::default();
        ant.update(0.1, &wall, vec3(0., 0., 48.), &Clips, &mut feedback);
        assert_eq!(feedback.damage, 0.);
        assert_eq!(feedback.spatial_sounds.len(), 1);
        assert!(ant.shots.is_empty());
    }
    #[test]
    fn ant_damage_review_attended_sequence_matches_hard_without_hit_immunity() {
        use crate::{inventory::Stats, powerups::Difficulty};
        for (difficulty, expected) in [
            (Difficulty::Normal, [90., 80., 60., 30.030235, 20.030235]),
            (Difficulty::Hard, [86., 72., 44., 2.0423317, 0.]),
        ] {
            let mut stats = Stats::for_level("potears2", None);
            stats.difficulty = difficulty;
            assert_eq!(stats.sanity(), 100.);
            for (damage, sanity) in [10., 10., 20., 29.969765, 10.].into_iter().zip(expected) {
                stats.damage(damage);
                assert!((stats.sanity() - sanity).abs() < 0.0001);
            }
            let mut stats = Stats::for_level("potears2", None);
            stats.difficulty = difficulty;
            stats.damage(10.);
            stats.damage(65.83009);
            assert_eq!(stats.alive(), difficulty == Difficulty::Normal);
        }
        // Ordinary damage does not arm a cooldown. Only explicit scripted
        // protection suppresses it, until Stats' gameplay clock consumes it.
        let mut stats = Stats::default();
        stats.damage(10.);
        stats.damage(10.);
        assert_eq!(stats.sanity(), 80.);
        stats.scripted_immunity = 1.;
        stats.damage(10.);
        stats.update(0.5);
        stats.damage(10.);
        assert_eq!(stats.sanity(), 80.);
        stats.update(0.5);
        stats.damage(10.);
        assert_eq!(stats.sanity(), 70.);
    }
    #[test]
    fn ant_detours_without_oscillating_at_obstacle_corners() {
        let world=World::fixture(&[(vec3(-500.,-500.,-20.),vec3(500.,500.,0.)),(vec3(90.,-65.,0.),vec3(150.,65.,120.))]);
        let mut a=Ant::new(1,false,Vec3::Z*0.1,0.);
        let goal=vec3(330.,0.,0.1);
        for _ in 0..900 { a.walk(&world,goal-a.feet,1.); }
        assert!(a.feet.distance(goal)<3.,"{:?}",a.feet);
        a.validate().unwrap();
        let mut old=serde_json::to_value(a).unwrap();old.as_object_mut().unwrap().remove("detour");
        serde_json::from_value::<Ant>(old).unwrap().validate().unwrap();
    }
    /// NAV-05: a ledge over a 60-unit drop stops the chase. Under the retail ground rule the
    /// ant holds (idle clip) and shoots; the legacy rule leaves it running in place.
    #[test]
    fn retail_ants_hold_and_shoot_instead_of_running_in_place_at_a_ledge() {
        use crate::collision::NpcGround;
        for ground in [NpcGround::Legacy, NpcGround::Retail] {
            let mut world = World::fixture(&[
                (vec3(-500., -500., -50.), vec3(100., 500., 0.)),
                (vec3(-500., -500., -300.), vec3(2000., 500., -60.)),
            ]);
            world.set_npc_ground(ground);
            let eye = vec3(420., 0., -12.);
            let mut a = Ant::new(1, false, Vec3::Z * 0.1, 0.);
            let mut out = Feedback::default();
            let (mut ran, mut shots) = (0, 0);
            for _ in 0..120 * 8 {
                let (before, chasing) = (a.feet, a.phase == Phase::Chase);
                a.update(1. / 120., &world, eye, &Clips, &mut out);
                if chasing && a.phase == Phase::Chase && a.feet == before && a.clip() == "walk_medium" {
                    ran += 1;
                }
                shots += usize::from(a.phase == Phase::Fire && !a.fired);
            }
            assert!(a.feet.x > 20. && a.feet.x < 100., "{ground:?}: {}", a.feet);
            if ground == NpcGround::Retail {
                assert_eq!(ran, 0);
                assert!(shots > 0);
            } else {
                assert!(ran > 0, "the legacy rule runs in place");
            }
        }
    }
    #[test]
    fn corporal_retreats_below_25_and_musket_ant_below_45() {
        for (corporal, boundary) in [(true, 25.), (false, 45.)] {
            let mut a = Ant::new(1, corporal, Vec3::ZERO, 0.);
            a.health = boundary;
            assert!(!a.retreat_health());
            a.health = boundary - 1.;
            assert!(a.retreat_health());
        }
    }

    #[test]
    fn chip_damage_can_leave_the_ant_in_its_windup() {
        let mut a = Ant::new(57, false, Vec3::ZERO, 0.);
        a.set(Phase::Fire);
        assert!(a.hit(hit(10., DamageKind::Other)).is_none());
        assert!(a.hit(hit(10., DamageKind::Other)).is_none());
        assert_eq!(a.phase, Phase::Fire);
        assert!(a.hit(hit(20., DamageKind::Other)).is_some());
        assert_eq!(a.phase, Phase::Pain);
    }

    #[test]
    fn scripted_ants_take_damage_without_starting_their_encounter() {
        let mut a = Ant::new(1, false, Vec3::Z * 0.1, 0.);
        a.script_wait = script_wait("centipede1", "ant_runner1");
        assert!(a.script_wait);
        assert_eq!(tick(&mut a, &floor(), vec3(75., 0., 48.), 5, 60).damage, 0.);
        assert!(a.hit(hit(20., DamageKind::Other)).is_some());
        assert_eq!(a.phase, Phase::Pain);
        let mut restored: Ant = serde_json::from_value(serde_json::to_value(&a).unwrap()).unwrap();
        assert_eq!(
            tick(&mut restored, &floor(), vec3(75., 0., 48.), 5, 60).damage,
            0.
        );
        assert_eq!(restored.phase, Phase::Idle);
        restored.hit(hit(1000., DamageKind::Other));
        tick(&mut restored, &floor(), vec3(75., 0., 48.), 10, 60);
        assert_eq!(restored.visual_scale(&Clips), 0.);
        assert!(script_wait("centipede2", "ant_guard2"));
        assert!(script_wait("garden1", "ant_nearstart1"));
        assert!(!script_wait("potears2", "antguards"));
    }
    /// Centipede1-like run: idle scripted runners and chasing ants stepping at
    /// 1/120 s under uneven frame times, a door sliding through their lines of
    /// sight, a destructible obstacle, a mid-run wave spawn and a removal.
    fn centipede_run(reuse: bool) -> (Vec<crate::collision::sight_log::Record>, Vec<String>, u64) {
        crate::sim_maps::with_sight_query_reuse(reuse, || {
            let mut world = World::fixture(&[
                (vec3(-2000., -2000., -20.), vec3(2000., 2000., 0.)),
                (vec3(300., -400., 0.), vec3(320., -40., 200.)),
            ]);
            let mut ants = Vec::new();
            for (n, y) in [-300., -150., 150.].into_iter().enumerate() {
                let mut a = Ant::new(n, false, vec3(600., y, 0.1), std::f32::consts::PI);
                a.script_wait = true;
                ants.push(a);
            }
            for (n, y) in [(3, -250.), (4, 250.)] {
                let mut a = Ant::new(n, n == 4, vec3(900., y, 0.1), std::f32::consts::PI);
                a.phase = Phase::Chase;
                ants.push(a);
            }
            let frames = [1. / 20., 1. / 17., 0.07, 1. / 60., 0.12, 1. / 30., 0.051];
            let mut states = Vec::new();
            let (_, log) = crate::collision::sight_log::capture(|| {
                for frame in 0..240usize {
                    let t = frame as f32 / 20.;
                    // A mover crossing the ants' sight lines, published like a door.
                    let door = vec3(450., -350. + 140. * (t * 0.8).sin().abs() * 5., 0.);
                    world.set_dynamic(vec![crate::collision::Collider::box_bounds(door, door + vec3(20., 60., 160.))]);
                    // The LOS scheduler no longer emits a duplicate trace on
                    // each physics substep. Keep a repeated contact query in
                    // this fixture so the scope memo is still exercised.
                    world.with_sight_reuse(|| {
                        for _ in 0..4 {
                            world.sight_sweep(vec3(550., 0., 48.), vec3(350., 0., 48.), Vec3::splat(0.5));
                        }
                    });
                    // A destructible crate that appears and breaks, as weapon obstacles do.
                    world.set_weapon_obstacles(if (frame / 25) % 3 == 1 {
                        vec![Target { id: 77, center: vec3(500., 120., 50.), half: Vec3::splat(40.) }]
                    } else { vec![] });
                    if frame == 90 {
                        let mut a = Ant::new(1000, false, vec3(700., 0., 0.1), std::f32::consts::PI);
                        a.phase = Phase::Chase;
                        ants.push(a);
                    }
                    if frame == 160 { ants[0].script_wait = false; }
                    // Alice stands still for stretches (exact repeats), then strafes.
                    let eye = if (frame / 40) % 2 == 0 { vec3(0., 0., 48.) }
                        else { vec3(40. * (t * 1.3).cos(), 120. * (t * 0.7).sin(), 48.) };
                    let mut out = Feedback::default();
                    let dt = frames[frame % frames.len()];
                    for a in &mut ants { a.update(dt, &world, eye, &Clips, &mut out); }
                    if frame == 200 { ants.retain(|a| a.id != 3); }
                    states.push(serde_json::to_string(&(&ants, &out)).unwrap());
                }
            });
            (log, states, world.sight_memo_state().2)
        })
    }
    #[test]
    fn sight_reuse_matches_uncached_traces_and_game_state_exactly() {
        let (off_log, off_states, off_hits) = centipede_run(false);
        let (on_log, on_states, on_hits) = centipede_run(true);
        assert_eq!(off_hits, 0);
        assert_eq!(off_log.len(), on_log.len());
        for (n, (a, b)) in off_log.iter().zip(&on_log).enumerate() {
            assert_eq!(a, b, "sight query {n}");
            assert_eq!(b.returned, b.fresh, "reused trace {n} differs from an uncached sweep");
        }
        for (frame, (a, b)) in off_states.iter().zip(&on_states).enumerate() {
            assert_eq!(a, b, "game state after frame {frame}");
        }
        // The fixture must exercise the reuse, and repeat keys whose answer
        // changes between frames, or it would not catch stale reuse.
        assert!(on_hits * 2 > on_log.len() as u64, "{on_hits} hits of {}", on_log.len());
        let mut answers = std::collections::HashMap::new();
        let changed = on_log.iter().filter(|r| *answers.entry(r.key).or_insert(r.returned) != r.returned).count();
        assert!(changed > 0, "no repeated key changed its answer across frames");
        for phase in ["\"Ready\"", "\"Fire\"", "\"Chase\""] {
            assert!(on_states.iter().any(|s| s.contains(phase)), "no ant reached {phase}");
        }
        assert!(on_states.iter().any(|s| s.contains("\"grenade\":true")), "no grenade in flight");
    }
    #[test]
    fn identical_sight_query_in_the_next_scope_runs_a_fresh_sweep() {
        crate::sim_maps::with_sight_query_reuse(true, || {
            let world = World::fixture(&[]);
            let query = || {
                let before = world.sight_memo_counts();
                world.with_sight_reuse(|| {
                    for _ in 0..3 {
                        world.sight_sweep(Vec3::ZERO, Vec3::X, Vec3::splat(0.5));
                    }
                });
                let after = world.sight_memo_counts();
                (after.0 - before.0, after.1 - before.1)
            };
            assert_eq!(query(), (2, 1));
            assert_eq!(query(), (2, 1));
        });
    }

    #[test]
    fn scripted_ambient_look_starts_on_the_first_server_boundary() {
        let world = floor();
        let mut ant = Ant::new(1, false, Vec3::Z * 0.1, 0.);
        ant.script_wait = true;
        let eye = vec3(100., 100., 48.);
        let mut out = Feedback::default();
        for _ in 0..5 { ant.update(1. / 120., &world, eye, &Clips, &mut out); }
        assert_eq!(ant.yaw, 0.);
        ant.update(1. / 120., &world, eye, &Clips, &mut out);
        assert!(ant.yaw > 0.);
        assert_eq!(ant.phase, Phase::Idle);
    }
    fn hit(damage: f32, kind: DamageKind) -> Hit {
        Hit {
            id: 0,
            damage,
            kind,
            knockback: Vec3::ZERO,
        }
    }
    fn tick(a: &mut Ant, world: &World, eye: Vec3, seconds: u32, fps: u32) -> Feedback {
        let mut out = Feedback::default();
        for _ in 0..seconds * fps {
            a.update(1. / fps as f32, world, eye, &Clips, &mut out);
        }
        out
    }
    #[test]
    fn melee_uses_authored_frame_once_and_pause_is_exact() {
        for corporal in [false, true] {
            let mut a = Ant::new(7, corporal, Vec3::Z * 0.1, 0.);
            let eye = vec3(75., 0., 48.);
            a.set(Phase::Melee);
            let mut out = Feedback::default();
            for _ in 0..20 {
                a.update(1. / 120., &floor(), eye, &Clips, &mut out);
            }
            assert_eq!(out.damage, 0.);
            let saved = serde_json::to_value(&a).unwrap();
            for dt in [0., -1., f32::NAN] {
                a.update(dt, &floor(), eye, &Clips, &mut out);
            }
            assert_eq!(saved, serde_json::to_value(&a).unwrap());
            for _ in 0..85 {
                a.update(1. / 120., &floor(), eye, &Clips, &mut out);
            }
            assert_eq!(out.damage, 20.);
            a.validate().unwrap();
        }
    }
    #[test]
    fn corporal_late_mandible_contact_and_saber_have_distinct_cues() {
        let mut ant = Ant::new(1, true, Vec3::Z * 0.1, 0.);
        ant.set(Phase::Melee);
        let world = floor();
        let mut out = Feedback::default();
        let step = 1. / 120.;
        let frame = Clips.frame(ant.model(), ant.clip());
        while ant.time < 13. * frame {
            ant.update(step, &world, vec3(500., 0., 48.), &Clips, &mut out);
        }
        assert_eq!(out.damage, 0.);
        while ant.time < 15. * frame + step {
            ant.update(step, &world, vec3(75., 0., 48.), &Clips, &mut out);
        }
        assert_eq!(out.damage, 20.);
        assert!(out.impulse.x > 140.);
        let mut out = Feedback::default();
        ant.set(Phase::Saber);
        while ant.time < 9. * frame {
            ant.update(step, &world, vec3(75., 0., 48.), &Clips, &mut out);
        }
        assert_eq!(out.damage, 15.);
        assert!(out.impulse.x < 51.);
    }
    #[test]
    fn pursuit_and_attacks_match_at_30_60_144_hz() {
        for corporal in [false, true] {
            let mut values = Vec::new();
            for fps in [30, 60, 144] {
                let mut a = Ant::new(11, corporal, Vec3::Z * 0.1, 0.);
                let out = tick(&mut a, &floor(), vec3(500., 0., 48.), 12, fps);
                assert!(a.feet.x > 100. && out.damage > 0.);
                a.validate().unwrap();
                values.push((a.feet, out.damage));
            }
            for pair in values.windows(2) {
                assert!(pair[0].0.distance(pair[1].0) < 0.1);
                assert!((pair[0].1 - pair[1].1).abs() < 0.1);
            }
        }
    }
    /// Wave 3 review N2: a failed step on the tick `Detour::walk` finds a route is not a hold,
    /// so the Ant neither flashes `idle` nor skips its fire roll at every replan. A wall with
    /// no way round is.
    #[test]
    fn ants_hold_only_without_a_route() {
        let floor = (vec3(-2000., -2000., -20.), vec3(2000., 2000., 0.));
        for (name, wall, routed) in [
            ("short wall", (vec3(60., -50., 0.), vec3(70., 50., 300.)), true),
            ("sealed wall", (vec3(60., -2000., 0.), vec3(70., 2000., 300.)), false),
        ] {
            let mut world = World::fixture(&[floor, wall]);
            world.set_npc_ground(crate::collision::NpcGround::Retail);
            let mut a = Ant::new(1, false, vec3(60. - HALF.x - 1., 0., 0.1), 0.);
            a.phase = Phase::Chase;
            let mut held = 0;
            let mut replans = 0;
            for _ in 0..120 {
                let before = a.feet;
                a.walk(&world, vec3(400., 0., 0.), 2.);
                if a.feet == before && a.detour.has_waypoints() {
                    replans += 1;
                }
                held += usize::from(a.held);
                assert_eq!(a.held, a.clip() == "idle", "{name}");
            }
            if routed {
                assert!(replans > 0, "{name}: the Ant planned round the wall");
                assert_eq!(held, 0, "{name}: a found route never holds");
                assert!(a.feet.x > 70. || a.feet.y.abs() > 50., "{name}: walks round: {}", a.feet);
            } else {
                assert_eq!(held, 120, "{name}: no route holds every tick");
            }
        }
        // Standing on the goal is not a hold either.
        let mut world = World::fixture(&[floor]);
        world.set_npc_ground(crate::collision::NpcGround::Retail);
        let mut a = Ant::new(1, false, Vec3::Z * 0.1, 0.);
        a.walk(&world, Vec3::ZERO, 2.);
        assert!(!a.held);
    }
    #[test]
    fn walls_notarget_and_ledge_support_prevent_unfair_attacks_or_falls() {
        let wall = World::fixture(&[
            (vec3(-2000., -2000., -20.), vec3(2000., 2000., 0.)),
            (vec3(200., -2000., 0.), vec3(220., 2000., 300.)),
        ]);
        let mut a = Ant::new(1, false, Vec3::Z * 0.1, 0.);
        assert_eq!(tick(&mut a, &wall, vec3(300., 0., 48.), 5, 60).damage, 0.);
        assert_eq!(a.phase, Phase::Idle);
        a.notarget = true;
        assert_eq!(tick(&mut a, &floor(), vec3(75., 0., 48.), 5, 60).damage, 0.);
        let ledge = World::fixture(&[(vec3(-100., -100., -20.), vec3(100., 100., 0.))]);
        for _ in 0..400 {
            a.walk(&ledge, Vec3::X, 2.);
        }
        assert!(a.feet.x < 66. && a.feet.z >= 0.);
    }
    #[test]
    fn damage_death_cleanup_loot_and_saved_continuation_are_one_shot() {
        for corporal in [false, true] {
            for kind in [DamageKind::Other, DamageKind::Ice] {
                let mut a = Ant::new(1, corporal, Vec3::Z * 0.1, 0.);
                assert!(a.hit(hit(20., DamageKind::Other)).is_some());
                a.time = 0.5;
                a.hit(hit(10., DamageKind::Other));
                assert_eq!(a.time, 0.5);
                let before = [crate::loot::Source {
                    id: 1,
                    feet: a.feet,
                    grade: a.grade(),
                    dead: false,
                }];
                assert!(a.hit(hit(1000., kind)).is_some());
                assert_eq!(a.phase, Phase::Dead);
                assert_eq!(a.frozen, kind == DamageKind::Ice);
                assert!(a.hit(hit(1., kind)).is_none());
                let mut b: Ant = serde_json::from_value(serde_json::to_value(&a).unwrap()).unwrap();
                let after = [crate::loot::Source {
                    dead: true,
                    ..before[0]
                }];
                let mut loot = crate::loot::Loot::default();
                loot.defeated(&before, &after, &floor());
                loot.defeated(&before, &after, &floor());
                assert_eq!(loot.drops.len(), 1);
                assert_eq!(loot.drops[0].grade, a.grade());
                assert_eq!(
                    tick(&mut a, &floor(), vec3(75., 0., 48.), 10, 60).damage,
                    0.
                );
                tick(&mut b, &floor(), vec3(75., 0., 48.), 10, 60);
                assert_eq!(
                    serde_json::to_value(&a).unwrap(),
                    serde_json::to_value(&b).unwrap()
                );
                assert_eq!(a.visual_scale(&Clips), 0.);
                assert!(a.shots.is_empty());
                a.validate().unwrap();
            }
        }
    }
    #[test]
    fn old_scene_saves_migrate_and_projectiles_expire_after_death() {
        let mut a = Ant::pusher(Vec3::Z * 0.1, 0., 634);
        let mut old = serde_json::to_value(&a).unwrap();
        for key in [
            "id",
            "corporal",
            "variant",
            "scale",
            "memory",
            "last_seen",
            "blasts",
        ] {
            old.as_object_mut().unwrap().remove(key);
        }
        let b: Ant = serde_json::from_value(old).unwrap();
        b.validate().unwrap();
        assert!(!b.enabled);
        a.enabled = true;
        a.shots.push(Bullet {
            at: vec3(0., 0., 80.),
            grenade: false,
            direction: Vec3::Y,
            age: 0.,
        });
        a.hit(hit(1000., DamageKind::Other));
        tick(&mut a, &floor(), vec3(-1000., 0., 48.), 6, 60);
        assert!(a.shots.is_empty());
        a.variant = 3;
        assert!(a.validate().is_err());
    }
    #[test]
    fn grenades_bounce_expire_and_preserve_mid_flight_saves() {
        let mut a = Ant::new(1, true, Vec3::Z * 0.1, 0.);
        a.notarget = true;
        a.shots.push(Bullet {
            at: vec3(0., 0., 20.),
            grenade: true,
            direction: vec3(30., 0., -100.),
            age: 0.,
        });
        let mut out = Feedback::default();
        for _ in 0..60 {
            a.update(1. / 120., &floor(), vec3(1000., 0., 48.), &Clips, &mut out);
            if a.shots[0].direction.z > 0. {
                break;
            }
        }
        assert!(a.shots[0].direction.z > 0.);
        let mut b: Ant = serde_json::from_value(serde_json::to_value(&a).unwrap()).unwrap();
        b.notarget = true;
        tick(&mut a, &floor(), vec3(1000., 0., 48.), 3, 60);
        tick(&mut b, &floor(), vec3(1000., 0., 48.), 3, 60);
        assert!(a.shots.is_empty() && a.blasts.is_empty());
        assert_eq!(
            serde_json::to_value(a).unwrap(),
            serde_json::to_value(b).unwrap()
        );
    }
}
