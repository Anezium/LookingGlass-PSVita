//! Heart and Spade guards: authored clips/contacts with bounded local steering.
use crate::{
    collision::World,
    combat::{self, DamageKind, Feedback, Hit, Opponents, Target},
    dismember,
    server_clock::{Cadence, ServerClock},
};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
#[cfg(test)]
mod tests;
pub const STEP: f32 = 1. / 120.;
pub trait Rig: crate::clockwork::Rig {
    fn sever(&self) -> Option<&dismember::Recipe>;
}
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Kind {
    Heart,
    Spade,
}
impl Kind {
    pub fn from_model(model: &str) -> Option<Self> {
        match model {
            "cardguard_heart" => Some(Self::Heart),
            "cardguard_spade" => Some(Self::Spade),
            _ => None,
        }
    }
    pub fn model(self) -> &'static str {
        match self {
            Self::Heart => "cardguard_heart",
            Self::Spade => "cardguard_spade",
        }
    }
    pub fn projectile(self) -> &'static str {
        match self {
            Self::Heart => "prj_heart",
            Self::Spade => "prj_spade",
        }
    }
    pub fn health(self) -> f32 {
        if self == Self::Heart {
            200.
        } else {
            160.
        }
    }
    pub fn clips(self) -> &'static [&'static str] {
        match self {
            Self::Heart => &[
                "idle1",
                "twitch",
                "alert1",
                "walk",
                "run",
                "attack1",
                "attack2",
                "attack3",
                "attack4",
                "attack_5_begin",
                "attack_5_mid",
                "attack_5_end",
                "fire_1_begin",
                "fire1",
                "fire2",
                "pain1",
                "pain2",
                "pain3",
                "death1",
                "death2",
                "death3",
                "death_frozen",
            ],
            Self::Spade => &[
                "idle",
                "idle_shift",
                "alert01",
                "alert02",
                "walk",
                "run",
                "pain01",
                "pain02",
                "attack_ranged",
                "attack_basic",
                "attack_spin",
                "death01",
                "death02",
                "death_top",
                "death_frozen",
                "death_gib",
                "death_gib2",
            ],
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Phase {
    Idle,
    Alert,
    Chase,
    Run,
    Flee,
    Melee,
    ComboStart,
    Combo,
    ComboEnd,
    Charge,
    Fire,
    Slam,
    Pain,
    Dead,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Shot {
    pub serial: u32,
    pub position: Vec3,
    pub direction: Vec3,
    pub age: f32,
    pub victim: usize,
}
impl Shot {
    pub(crate) fn light(&self) -> crate::lighting::Light {
        // Heart and Spade projectile TIKs declare the same server dlight.
        crate::lighting::Light::server_projectile(self.position, vec3(1., 0.2, 0.2), 150.)
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Impact {
    pub position: Vec3,
    pub age: f32,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Guard {
    pub kind: Kind,
    pub feet: Vec3,
    pub yaw: f32,
    pub scale: f32,
    pub health: f32,
    pub phase: Phase,
    pub time: f32,
    pub variant: usize,
    pub frozen: bool,
    pub cut: bool,
    pub dismember: dismember::State,
    pub opponents: Opponents,
    pub notarget: bool,
    pub shots: Vec<Shot>,
    pub impacts: Vec<Impact>,
    pub vision: f32,
    recoil: combat::Recoil,
    falling: f32,
    placed: bool,
    contacts: u8,
    cooldown: f32,
    pain: f32,
    // Legacy/script approach, independent of the authoritative sight track.
    memory: f32,
    #[serde(default)]
    perception: combat::perception::Perception,
    #[serde(default)]
    ordered: bool,
    last_seen: Vec3,
    random: u32,
    serial: u32,
    #[serde(default, skip_serializing_if = "combat::navigation::Detour::inactive")]
    detour: combat::navigation::Detour,
    /// The last move failed under the retail ground rule: hold position (idle clip) instead
    /// of running in place (NAV-05).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    held: bool,
    /// Server frames for the opt-in think cadence (`vita_sim.ai_server_clock`). Never
    /// advanced with the key off, so key-off saves keep their S22 bytes.
    #[serde(default, skip_serializing_if = "ServerClock::is_idle")]
    think_clock: ServerClock,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    legacy_clock_delta: i64,
    // Older pilot saves stored a modulo-50-ms offset without frame carries.
    #[serde(default, skip_serializing)]
    legacy_clock_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "combat::pain::Pending::is_empty")]
    pending_hits: combat::pain::Pending,
    // Older pilot saves reserved a successful pain roll at contact.
    #[serde(default, rename = "pending_pain", skip_serializing_if = "std::ops::Not::not")]
    reserved_pain: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_provocation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_order: Option<Vec3>,
}
fn is_zero_i64(value: &i64) -> bool { *value == 0 }

impl Guard {
    pub fn new(kind: Kind, feet: Vec3, yaw: f32, scale: f32, seed: usize) -> Self {
        Self {
            kind,
            feet,
            yaw,
            scale,
            health: kind.health(),
            phase: Phase::Idle,
            time: 0.,
            variant: 0,
            frozen: false,
            cut: false,
            dismember: Default::default(),
            opponents: Default::default(),
            notarget: false,
            shots: vec![],
            impacts: vec![],
            vision: if kind == Kind::Heart { 1200. } else { 1000. },
            recoil: Default::default(),
            falling: 0.,
            placed: false,
            contacts: 0,
            cooldown: 0.,
            pain: 0.,
            memory: 0.,
            perception: combat::perception::Perception::seeded(seed),
            ordered: false,
            last_seen: feet,
            random: seed as u32,
            serial: 0,
            detour: Default::default(),
            held: false,
            think_clock: Default::default(),
            legacy_clock_delta: 0,
            legacy_clock_offset: None,
            pending_hits: Default::default(),
            reserved_pain: false,
            pending_provocation: false,
            pending_order: None,
        }
    }
    pub(crate) fn hearing(&mut self) -> &mut combat::perception::Hearing {
        &mut self.perception.hearing
    }
    pub fn target(&self, id: usize) -> Target {
        let half = if self.kind == Kind::Heart {
            vec3(38., 38., 48.)
        } else {
            vec3(32., 32., 44.)
        } * self.scale;
        Target {
            id,
            center: self.feet + Vec3::Z * half.z,
            half,
        }
    }
    pub fn place(&mut self, world: &World) {
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        if self.placed {
            return;
        }
        let b = self.target(0);
        if let Some(feet) = world.actor_footing(self.feet, b.center - self.feet, b.half, 1024.) {
            self.feet = feet;
        }
        self.placed = true;
    }
    /// Explicit script attack orders supply a destination even before first sight.
    /// Shooting and movement still obey the normal collision and visibility checks.
    pub(crate) fn attack_player(&mut self, eye: Vec3) {
        self.attack_player_cadence(eye, Cadence::configured());
    }

    pub(crate) fn attack_player_cadence(&mut self, eye: Vec3, cadence: Cadence) {
        if self.health <= 0. || self.notarget {
            return;
        }
        if cadence == Cadence::Server {
            // A wave can issue this during spawn or flight. The last order wins,
            // and is applied at the next active boundary after landing.
            self.pending_order = Some(eye);
        } else {
            self.apply_order(eye);
        }
    }

    fn apply_order(&mut self, eye: Vec3) {
        self.last_seen = eye;
        self.memory = 6.;
        self.ordered = true;
        if self.phase == Phase::Idle {
            self.set(Phase::Chase);
        }
    }
    pub fn set(&mut self, phase: Phase) {
        self.phase = phase;
        self.time = 0.;
        self.contacts = 0;
        self.held = false;
    }
    fn random(&mut self) -> usize {
        self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.random >> 16) as usize
    }
    pub fn loops(&self) -> bool {
        matches!(
            self.phase,
            Phase::Idle | Phase::Chase | Phase::Run | Phase::Flee
        )
    }
    pub fn clip(&self) -> &'static str {
        if self.frozen {
            return "death_frozen";
        }
        if self.cut {
            return "death_gib";
        }
        match (self.kind, self.phase) {
            (Kind::Heart, Phase::Chase | Phase::Run | Phase::Flee) if self.held => "idle1",
            (Kind::Spade, Phase::Chase | Phase::Run | Phase::Flee) if self.held => "idle",
            (_, Phase::Chase) => "walk",
            (_, Phase::Run | Phase::Flee) => "run",
            (Kind::Heart, Phase::Alert) => "alert1",
            (Kind::Spade, Phase::Alert) => ["alert01", "alert02"][self.variant % 2],
            (Kind::Heart, Phase::Melee) => {
                ["attack1", "attack2", "attack3", "attack4"][self.variant % 4]
            }
            (Kind::Spade, Phase::Melee) => {
                if self.variant % 3 == 0 {
                    "attack_spin"
                } else {
                    "attack_basic"
                }
            }
            (_, Phase::ComboStart) => "attack_5_begin",
            (_, Phase::Combo) => "attack_5_mid",
            (_, Phase::ComboEnd) => "attack_5_end",
            (_, Phase::Charge) => "fire_1_begin",
            (Kind::Heart, Phase::Fire) => "fire1",
            (_, Phase::Slam) => "fire2",
            (Kind::Spade, Phase::Fire) => "attack_ranged",
            (Kind::Heart, Phase::Pain) => ["pain1", "pain2", "pain3"][self.variant % 3],
            (Kind::Spade, Phase::Pain) => ["pain01", "pain02"][self.variant % 2],
            (Kind::Heart, Phase::Dead) => ["death1", "death2", "death3"][self.variant % 3],
            (Kind::Spade, Phase::Dead) => ["death01", "death02"][self.variant % 2],
            (Kind::Heart, _) => "idle1",
            (Kind::Spade, _) => "idle",
        }
    }
    pub fn sample_time(&self, rig: &impl Rig) -> f32 {
        if self.frozen {
            self.time.min(
                rig.frame(self.kind.model(), self.clip())
                    * if self.kind == Kind::Heart { 9. } else { 6. },
            )
        } else {
            self.time
        }
    }
    pub fn fade(&self, rig: &impl Rig) -> f32 {
        if self.health > 0. {
            1.
        } else if self.frozen {
            (3. - self.time).clamp(0., 1.)
        } else {
            (1. - (self.time - rig.duration(self.kind.model(), self.clip())) / 2.).clamp(0., 1.)
        }
    }
    /// True when a draw would emit nothing: the body has faded out and no severed piece
    /// is left. The card draw then returns before sampling any pose.
    pub(crate) fn draws_nothing(&self, rig: &impl Rig) -> bool {
        !(self.fade(rig) > 0.) && self.dismember.fragment.is_none()
    }
    fn sound(&self) -> Option<&'static str> {
        match (self.kind, self.phase) {
            (Kind::Heart, Phase::Alert) => Some("sound/character/cardguard/heart/alert1.wav"),
            (Kind::Heart, Phase::Melee) => Some(
                [
                    "sound/character/cardguard/heart/attack1.wav",
                    "sound/character/cardguard/heart/attack2.wav",
                    "sound/character/cardguard/heart/attack3.wav",
                    "sound/character/cardguard/heart/attack4.wav",
                ][self.variant % 4],
            ),
            (Kind::Heart, Phase::ComboStart) => {
                Some("sound/character/cardguard/heart/attack_5_begin.wav")
            }
            (Kind::Heart, Phase::Combo) => Some("sound/character/cardguard/heart/attack_5_mid.wav"),
            (Kind::Heart, Phase::ComboEnd) => {
                Some("sound/character/cardguard/heart/attack_5_end.wav")
            }
            (Kind::Heart, Phase::Charge) => {
                Some("sound/character/cardguard/heart/fire_1_begin.wav")
            }
            (Kind::Heart, Phase::Fire) => Some("sound/character/cardguard/heart/fire1.wav"),
            (Kind::Heart, Phase::Slam) => Some("sound/character/cardguard/heart/fire2.wav"),
            (Kind::Heart, Phase::Pain) => Some(
                [
                    "sound/character/cardguard/heart/pain1.wav",
                    "sound/character/cardguard/heart/pain2.wav",
                    "sound/character/cardguard/heart/pain3.wav",
                ][self.variant % 3],
            ),
            (Kind::Heart, Phase::Dead) => Some(
                [
                    "sound/character/cardguard/heart/death1.wav",
                    "sound/character/cardguard/heart/death2.wav",
                    "sound/character/cardguard/heart/death3.wav",
                ][self.variant % 3],
            ),
            (Kind::Spade, Phase::Alert) => Some("sound/character/cardguard/spade/alert01.wav"),
            (Kind::Spade, Phase::Melee) => Some(if self.variant % 3 == 0 {
                "sound/character/cardguard/spade/attack_spin.wav"
            } else {
                "sound/character/cardguard/spade/attack_basic.wav"
            }),
            (Kind::Spade, Phase::Fire) => Some("sound/character/cardguard/spade/attack_ranged.wav"),
            (Kind::Spade, Phase::Pain) => Some(
                [
                    "sound/character/cardguard/spade/pain1.wav",
                    "sound/character/cardguard/spade/pain2.wav",
                ][self.variant % 2],
            ),
            (Kind::Spade, Phase::Dead) => Some(
                [
                    "sound/character/cardguard/spade/death1.wav",
                    "sound/character/cardguard/spade/death2.wav",
                ][self.variant % 2],
            ),
            _ => None,
        }
    }
    fn enter(&mut self, phase: Phase, out: &mut Feedback) {
        self.set(phase);
        if let Some(s) = self.sound() {
            out.sounds.push(s);
        }
    }
    pub fn hit(&mut self, hit: Hit) -> Option<&'static str> {
        self.hit_cadence(hit, Cadence::configured())
    }
    pub(crate) fn hit_cadence(&mut self, hit: Hit, cadence: Cadence) -> Option<&'static str> {
        if self.health <= 0. || !hit.damage.is_finite() || hit.damage <= 0. {
            return None;
        }
        self.health = (self.health - hit.damage).max(0.);
        if hit.kind.is_demon() {
            self.provoke_cadence(cadence);
        }
        self.recoil.hit(hit.knockback, 200.);
        if self.health == 0. {
            self.pending_hits.clear();
            self.reserved_pain = false;
            self.pending_provocation = false;
            self.pending_order = None;
            self.variant = self.random() % 12;
            self.frozen = hit.kind.means() == DamageKind::Ice;
            self.cut = self.kind == Kind::Spade && hit.kind.means() == DamageKind::Knife;
            self.set(Phase::Dead);
            return self.sound();
        }
        let at = self.target(0).center;
        if cadence == Cadence::Server {
            self.pending_hits.push(hit.damage, hit.kind, Some(at));
        } else {
            self.perception.pain_noise(at);
            let threshold = self.pain_threshold();
            if self.phase != Phase::Pain && combat::pain::roll(&mut self.random, hit.damage, threshold) {
                return self.enter_pain();
            }
        }
        None
    }

    pub(crate) fn provoke_summon(&mut self) {
        self.provoke_cadence(Cadence::configured());
    }

    pub(crate) fn provoke_cadence(&mut self, cadence: Cadence) {
        match cadence {
            Cadence::Step => self.opponents.demon = true,
            Cadence::Server if self.health > 0. => self.pending_provocation = true,
            Cadence::Server => {}
        }
    }

    fn pain_threshold(&self) -> f32 {
        if self.kind == Kind::Spade { 20. } else { 35. }
    }

    fn enter_pain(&mut self) -> Option<&'static str> {
        self.variant = self.random() % 12;
        self.start_pain()
    }

    fn start_pain(&mut self) -> Option<&'static str> {
        self.set(Phase::Pain);
        self.cooldown = 0.35;
        self.sound()
    }

    fn has_pilot_clock(&self) -> bool {
        !self.think_clock.is_idle()
            || self.legacy_clock_delta != 0
            || self.legacy_clock_offset.is_some()
    }

    fn resolved_legacy_delta(&self) -> Option<i64> {
        match self.legacy_clock_offset {
            Some(raw) if self.legacy_clock_delta == 0 => {
                self.think_clock.migrated_legacy_offset(raw)
            }
            Some(_) => None,
            None => Some(self.legacy_clock_delta),
        }
    }

    pub(crate) fn restore_cadence(&mut self, cadence: Cadence) {
        if let Some(raw) = self.legacy_clock_offset.take() {
            self.legacy_clock_delta = self
                .think_clock
                .migrated_legacy_offset(raw)
                .expect("validated legacy clock offset migrates to a signed delta");
        }
        if cadence == Cadence::Step {
            if self.has_pilot_clock() {
                let legacy = self.think_clock.legacy_with_offset(self.legacy_clock_delta)
                    .expect("validated pilot clock projects to a legacy timestamp");
                self.perception.set_clock(legacy);
                self.think_clock = ServerClock::default();
                self.legacy_clock_delta = 0;
            }
            self.pending_hits.clear();
            self.reserved_pain = false;
            self.pending_provocation = false;
            self.pending_order = None;
        } else if !self.has_pilot_clock() {
            let legacy = self.perception.clock();
            self.think_clock = legacy.aligned();
            self.legacy_clock_delta = self.think_clock.legacy_offset(legacy);
            self.perception.set_clock(self.think_clock.clone());
        }
    }
    fn fire(&mut self, rig: &impl Rig, aim: Vec3, frame: f32, victim: usize) {
        if self.shots.len() >= 12 {
            return;
        }
        let local = rig.tag(
            self.clip(),
            frame * rig.frame(self.kind.model(), self.clip()),
            "tag_barrel",
        );
        let position = self.feet + Quat::from_rotation_z(self.yaw) * local.translation * self.scale;
        let direction = (aim - position).normalize_or_zero();
        if direction.length_squared() < 0.5 {
            return;
        }
        self.serial = self.serial.wrapping_add(1);
        self.shots.push(Shot {
            serial: self.serial,
            position,
            direction,
            age: 0.,
            victim,
        });
    }
    fn projectiles(&mut self, world: &World, eye: Vec3, out: &mut Feedback) {
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
        self.impacts.retain_mut(|i| {
            i.age += STEP;
            i.age < 2.
        });
        crate::sim_maps::count("card_projectile_body_vec_allocations", u64::from(!crate::sim_maps::npc_target_stack()));
        let targets = self.opponents.think_bodies(eye);
        self.shots.retain_mut(|s| {
            if self.kind == Kind::Heart {
                if let Some(t) = targets.iter().find(|t| t.id == s.victim) {
                    let desired = (t.center - s.position).normalize_or_zero();
                    if desired.length_squared() > 0.5 {
                        let angle = s.direction.dot(desired).clamp(-1., 1.).acos();
                        let turn = Quat::IDENTITY.slerp(
                            Quat::from_rotation_arc(s.direction, desired),
                            (2. * STEP / angle.max(0.0001)).min(1.),
                        );
                        s.direction = (turn * s.direction).normalize_or_zero();
                    }
                }
            }
            let end = s.position + s.direction * 850. * STEP;
            let hit = combat::contact(
                &combat::Context {
                    world,
                    targets: &targets,
                },
                s.position,
                end,
                4.,
            );
            let wall = world.shot_sweep(s.position, end, Vec3::splat(4.));
            s.position = s.position.lerp(end, hit.map_or(wall.fraction, |(_, f)| f));
            s.age += STEP;
            let impact = hit.is_some() || wall.start_solid || wall.fraction < 1. || s.age >= 5.;
            if impact {
                if let Some((id, _)) = hit {
                    out.strike(
                        id,
                        if self.kind == Kind::Heart { 20. } else { 13. },
                        s.direction * 150.,
                        DamageKind::Other,
                    );
                }
                for t in targets.iter() {
                    if hit.is_some_and(|(id, _)| id == t.id) {
                        continue;
                    }
                    let delta = t.center - s.position;
                    let falloff = (1. - delta.length() / 110.).max(0.);
                    let trace = world.shot_sweep(s.position, t.center, Vec3::splat(0.5));
                    if falloff > 0. && !trace.start_solid && trace.fraction >= 1. {
                        out.strike(
                            t.id,
                            50. * falloff,
                            delta.normalize_or_zero() * 200. * falloff,
                            DamageKind::Other,
                        );
                    }
                }
                if self.impacts.len() < 12 {
                    self.impacts.push(Impact {
                        position: s.position,
                        age: 0.,
                    });
                }
                out.spatial_sounds
                    .push(("sound/weapon/shared/explode1.wav", s.position));
            }
            !impact
        });
    }
    pub fn step(&mut self, world: &World, eye: Vec3, rig: &impl Rig, out: &mut Feedback) {
        self.step_with_paths(world, eye, rig, out, None);
    }
    pub(crate) fn step_with_paths(
        &mut self, world: &World, eye: Vec3, rig: &impl Rig, out: &mut Feedback,
        paths: Option<combat::navigation::pth::Paths<'_>>,
    ) {
        self.step_inner(world, eye, rig, out, paths, None, Cadence::configured());
    }
    /// `step` with the movement sweeps answered through `nav`. The cache only narrows the
    /// static broad phase; every trace is bit-identical to the uncached one.
    pub(crate) fn step_with_navigation(
        &mut self, world: &World, eye: Vec3, rig: &impl Rig, out: &mut Feedback,
        nav: Option<&mut crate::collision::NavSweepCache>,
    ) {
        self.step_inner(world, eye, rig, out, None, nav, Cadence::configured());
    }
    /// `step` with an explicit think cadence, for tests of both key states.
    #[cfg(test)]
    pub(crate) fn step_cadence(
        &mut self, world: &World, eye: Vec3, rig: &impl Rig, out: &mut Feedback, cadence: Cadence,
    ) {
        self.step_inner(world, eye, rig, out, None, None, cadence);
    }
    /// `step_with_navigation` with the fixture's own cadence (bench tier 2), independent of
    /// the global `vita_sim` key.
    pub(crate) fn step_fixture(
        &mut self, world: &World, eye: Vec3, rig: &impl Rig, out: &mut Feedback,
        nav: Option<&mut crate::collision::NavSweepCache>, cadence: Cadence,
    ) {
        self.step_inner(world, eye, rig, out, None, nav, cadence);
    }
    /// Milliseconds of server time this guard has thought through (0 with the key off).
    #[cfg(test)]
    pub(crate) fn think_ms(&self) -> u64 {
        self.think_clock.now_ms()
    }
    /// True when `step` would leave this guard unchanged: dead and placed, no shot or impact
    /// left, any severed piece gone, and the death clock already at the cap `step` holds it to.
    pub(crate) fn settled_corpse(&self, rig: &impl Rig) -> bool {
        self.health <= 0.
            && self.placed
            && self.shots.is_empty()
            && self.impacts.is_empty()
            && (!self.cut
                || (self.dismember.severed
                    && self.dismember.age == dismember::LIFE
                    && self.dismember.fragment.is_none()))
            && self.time == rig.duration(self.kind.model(), self.clip()) + 6.
    }
    fn step_inner(
        &mut self, world: &World, eye: Vec3, rig: &impl Rig, out: &mut Feedback,
        paths: Option<combat::navigation::pth::Paths<'_>>,
        mut nav: Option<&mut crate::collision::NavSweepCache>,
        cadence: Cadence,
    ) {
        crate::sim_maps::count("card_steps", 1);
        crate::sim_maps::count("card_dead_steps", u64::from(self.health <= 0.));
        self.restore_cadence(cadence);
        self.projectiles(world, eye, out);
        self.place(world);
        if self.health <= 0. {
            self.time = (self.time + STEP).min(rig.duration(self.kind.model(), self.clip()) + 6.);
            if self.cut {
                let lift = rig.sever().map_or(0., dismember::card::birth_lift);
                self.dismember.update(
                    STEP,
                    self.time,
                    self.feet + Vec3::Z * lift * self.scale,
                    self.yaw,
                    self.scale,
                    world,
                    rig.sever(),
                );
            }
            return;
        }
        let _npc_gravity = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        let body = self.target(0);
        self.feet += self.recoil.step(STEP, world, body);
        let body = self.target(0);
        self.falling = (self.falling - 800. * STEP).max(-1000.);
        let trace = world.sweep_with_navigation(
            body.center,
            body.center + Vec3::Z * self.falling * STEP,
            body.half,
            nav.as_deref_mut(),
        );
        if !trace.start_solid {
            self.feet.z += self.falling * STEP * trace.fraction;
        }
        if trace.fraction < 1. || trace.start_solid {
            self.falling = 0.;
        }
        drop(_npc_gravity);
        self.time += STEP;
        if self.loops() && self.time > 3600. {
            self.time = 0.;
        }
        // Decisions and their countdowns run on think steps: every step with the key off,
        // each 50 ms server frame with it on. Movement below stays on every 120 Hz step.
        let think = self.think_clock.think(cadence, STEP);
        if think.due() {
            self.cooldown = think.debit(self.cooldown);
            self.memory = think.debit(self.memory);
        }
        let think = think.due();
        let from = self.feet
            + Vec3::Z
                * if self.kind == Kind::Heart {
                    88. * self.scale
                } else {
                    80. * self.scale
                };
        if think {
            self.opponents.demon |= std::mem::take(&mut self.pending_provocation);
            if let Some(eye) = self.pending_order.take().filter(|_| !self.notarget) {
                self.apply_order(eye);
            }
            self.ordered &= self.memory > 0. && !self.notarget;
        }
        let fov = if self.kind == Kind::Heart { 300. } else { 280. };
        let pilot = (cadence == Cadence::Server).then_some((&self.think_clock, think));
        let seen = self.perception.combat_sample(STEP, world, from, self.yaw,
            combat::perception::Vision::new(self.vision, fov),
            eye, self.notarget, &mut self.opponents, self.ordered, pilot);
        if think {
            let can_flinch = self.phase != Phase::Pain;
            let threshold = self.pain_threshold();
            let reserved = std::mem::take(&mut self.reserved_pain);
            let rolled = self.pending_hits.consume(|damage, at| {
                if let Some(at) = at {
                    self.perception.pain_noise(at);
                }
                can_flinch && combat::pain::roll(&mut self.random, damage, threshold)
            });
            if rolled || reserved {
                // A restored reservation already won. Reuse its saved variant
                // unless a newly queued hit won a normal reaction this frame.
                out.sounds.extend(if rolled { self.enter_pain() } else { self.start_pain() });
                return;
            }
        }
        let visible = seen.visible;
        let pursuing = seen.last_seen.is_some() || (self.memory > 0. && !self.notarget);
        if let Some(at) = seen.last_seen {
            self.last_seen = at;
        }
        let aim = seen.target.map_or(self.last_seen, |t| t.center);
        let victim = seen.target.map_or(crate::dice::ALICE, |t| t.id);
        let delta = if visible { aim } else { self.last_seen } - from;
        let distance = delta.truncate().length();
        let facing = vec2(self.yaw.cos(), self.yaw.sin()).dot(delta.truncate().normalize_or_zero());
        crate::sim_maps::count("card_visible", u64::from(visible));
        #[cfg(all(feature="sim_maps_probe", not(target_os="vita")))]
        crate::sim_maps::probe::npc_decision("card_sight", &(from, aim, self.notarget, victim, visible));
        let movement = if self.phase == Phase::Flee {
            self.feet - self.last_seen
        } else {
            self.last_seen - self.feet
        };
        if (visible || pursuing) && self.phase != Phase::Pain {
            let d = if self.loops() { movement } else { delta };
            let angle = (d.y.atan2(d.x) - self.yaw + std::f32::consts::PI)
                .rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            self.yaw += angle.clamp(-5. * STEP, 5. * STEP);
        }
        let duration = match (cadence, think) {
            (Cadence::Step, _) => crate::server_clock::ClipDeadline::legacy_only(rig.duration(self.kind.model(), self.clip())),
            (Cadence::Server, true) => rig.clip_deadline(self.kind.model(), self.clip()),
            (Cadence::Server, false) => crate::server_clock::ClipDeadline::legacy_only(0.),
        };
        match self.phase {
            Phase::Idle => {
                if think && visible {
                    self.variant = self.random() % 12;
                    self.enter(Phase::Alert, out);
                }
            }
            Phase::Alert => {
                if think && cadence.clip_done(self.time, duration) {
                    self.set(Phase::Chase);
                }
            }
            Phase::Chase | Phase::Run | Phase::Flee => {
                if !pursuing {
                    if think {
                        self.set(Phase::Idle);
                    }
                    return;
                }
                if think && visible && facing > 0.65 && self.cooldown == 0. && self.phase != Phase::Flee {
                    self.variant = self.random() % 12;
                    if distance < 120. * self.scale {
                        self.enter(
                            if self.kind == Kind::Heart && self.variant % 5 == 4 {
                                Phase::ComboStart
                            } else {
                                Phase::Melee
                            },
                            out,
                        );
                        return;
                    } else if distance < self.vision
                        && self.random() % 100 < if self.kind == Kind::Heart { 67 } else { 40 }
                    {
                        let phase = if self.kind == Kind::Spade {
                            Phase::Fire
                        } else if self.random() % 2 == 0 {
                            Phase::Charge
                        } else {
                            Phase::Slam
                        };
                        self.enter(phase, out);
                        return;
                    }
                    self.cooldown = 0.7;
                }
                if think {
                    let phase = if self.kind == Kind::Spade && self.health < 6. && distance < 400. {
                        Phase::Flee
                    } else if distance > 250. {
                        Phase::Run
                    } else {
                        Phase::Chase
                    };
                    if self.phase != phase {
                        self.set(phase);
                    }
                }
                if movement.truncate().length() > 50. {
                    let stride = rig.speed(self.kind.model(), self.clip()) * STEP * self.scale;
                    let half = self.target(0).half;
                    let dir = movement.with_z(0.).normalize_or_zero();
                    let mut blocked_body = false;
                    if self.phase != Phase::Flee {
                        if let Some(paths) = paths {
                            let direct = combat::walk_body_result(
                                world, self.feet, dir * stride, half, 0, None, world.npc_ground(),
                            );
                            blocked_body = direct.outcome == combat::MoveOutcome::BlockedBody;
                            if !blocked_body && (self.detour.has_waypoints() || direct.feet == self.feet) {
                                let approach = self.feet + movement;
                                let goal = world.actor_footing(approach, Vec3::Z * half.z, half, 128.);
                                if let Some(goal) = goal {
                                    let next = self.detour.authored_step(
                                        world, paths, self.feet, goal, half, stride, STEP,
                                    );
                                    if next != self.feet {
                                        self.feet = next;
                                        self.held = false;
                                        return;
                                    }
                                }
                            }
                            if direct.feet != self.feet {
                                self.feet = direct.feet;
                                self.held = false;
                                return;
                            }
                        }
                    } else {
                        self.detour.clear();
                    }
                    let mut moved = false;
                    for angle in [0., 0.65, -0.65, 1.1, -1.1] {
                        let step = combat::walk_body_result(
                            world, self.feet, Quat::from_rotation_z(angle) * dir * stride, half, 0,
                            nav.as_deref_mut(), world.npc_ground(),
                        );
                        if angle == 0. {
                            blocked_body |= step.outcome == combat::MoveOutcome::BlockedBody;
                        }
                        if (step.feet - self.feet).truncate().length_squared() > 0.0001 {
                            self.feet = step.feet;
                            moved = true;
                            break;
                        }
                    }
                    // NAV-05 (`NO_PATH` → `HOLD_POSITION` in `cardguard_*.st`): under the retail
                    // ground rule a guard with no step holds position instead of running in
                    // place, and a Spade that sees Alice falls back to its shot.
                    // A failed step while an authored route still has waypoints (its stagger
                    // wait, or the tick it found the route) is not `NO_PATH`.
                    self.held = !moved
                        && (blocked_body || !self.detour.has_waypoints())
                        && world.npc_ground() == crate::collision::NpcGround::Retail;
                    if think
                        && self.held
                        && self.kind == Kind::Spade
                        && visible
                        && self.cooldown == 0.
                        && distance < self.vision
                    {
                        self.enter(Phase::Fire, out);
                    }
                }
            }
            Phase::Melee | Phase::Combo => {
                let _npc_attack = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
                let events: &[(f32, f32)] = match self.clip() {
                    "attack1" => &[(8., 15.)],
                    "attack2" => &[(11., 15.)],
                    "attack3" => &[(6., 15.), (9., 15.)],
                    "attack4" => &[(25., 15.), (38., 15.)],
                    "attack_5_mid" => &[(2., 15.), (5., 15.), (9., 15.), (12., 15.)],
                    "attack_spin" => &[(9., 5.), (13., 15.)],
                    _ => &[(11., 15.)],
                };
                for (i, &(frame, damage)) in events.iter().enumerate() {
                    if self.contacts & (1 << i) == 0
                        && self.time >= frame * rig.frame(self.kind.model(), self.clip())
                    {
                        self.contacts |= 1 << i;
                        if visible
                            && facing > 0.5
                            && distance < 130. * self.scale
                            && delta.z.abs() < 96. * self.scale
                            && combat::perception::clear_shot(world, from, aim)
                        {
                            out.strike(
                                victim,
                                damage,
                                delta.normalize_or_zero() * 50.,
                                DamageKind::Other,
                            );
                        }
                    }
                }
                if think && cadence.clip_done(self.time, duration) {
                    if self.phase == Phase::Combo {
                        self.enter(Phase::ComboEnd, out);
                    } else {
                        self.set(Phase::Chase);
                        self.cooldown = 0.5;
                    }
                }
            }
            Phase::ComboStart => {
                if think && cadence.clip_done(self.time, duration) {
                    self.enter(Phase::Combo, out);
                }
            }
            Phase::ComboEnd | Phase::Pain => {
                if think && cadence.clip_done(self.time, duration) {
                    self.set(Phase::Chase);
                    self.cooldown = 0.5;
                }
            }
            Phase::Charge => {
                if think && cadence.clip_done(self.time, duration.max(crate::server_clock::ClipDeadline::HALF_SECOND)) {
                    self.enter(Phase::Fire, out);
                }
            }
            Phase::Fire | Phase::Slam => {
                // In-flight legacy windups have no saved perception track.
                // Do not discard a frame-zero release before their first think.
                if !self.perception.has_thought() { return; }
                let events: &[f32] = if self.kind == Kind::Spade {
                    &[16., 30.]
                } else if self.phase == Phase::Slam {
                    &[38.]
                } else {
                    &[0.]
                };
                for (i, &frame) in events.iter().enumerate() {
                    if self.contacts & (1 << i) == 0
                        && self.time >= frame * rig.frame(self.kind.model(), self.clip())
                    {
                        self.contacts |= 1 << i;
                        if visible && combat::perception::clear_shot(world, from, aim) {
                            self.fire(rig, aim, frame, victim);
                        }
                    }
                }
                if think && cadence.clip_done(self.time, duration) {
                    self.set(Phase::Chase);
                    self.cooldown = 1.;
                }
            }
            Phase::Dead => {}
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.detour.valid() && self.perception.valid() && self.perception.valid_guard_track()
                && (if self.has_pilot_clock() {
                    self.think_clock.valid_fixed() && self.perception.clock() == &self.think_clock
                        && self.resolved_legacy_delta()
                            .and_then(|delta| self.think_clock.legacy_with_offset(delta))
                            .is_some()
                } else {
                    self.perception.clock().valid_legacy()
                })
                && self.pending_hits.valid(self.health > 0., true)
                && (!self.reserved_pain || (self.health > 0. && self.phase != Phase::Pain))
                && (!self.pending_provocation || self.health > 0.)
                && self.pending_order.is_none_or(|at| self.health > 0. && at.is_finite())
                && self.feet.is_finite()
                && self.yaw.is_finite()
                && (0.01..=10.).contains(&self.scale)
                && (0. ..=self.kind.health()).contains(&self.health)
                && (0. ..=86400.).contains(&self.time)
                && self.variant < 12
                && (0. ..=1.).contains(&self.cooldown)
                && (0. ..=6.).contains(&self.memory)
                && self.last_seen.is_finite()
                && self.pain.is_finite()
                && self.pain >= 0.
                && self.recoil.valid()
                && (-1000. ..=0.).contains(&self.falling)
                && [1000., 1200., 4000.].contains(&self.vision),
            "Invalid card guard state"
        );
        ensure!(
            (self.health == 0.) == (self.phase == Phase::Dead)
                && (!self.frozen || self.health == 0.)
                && (!self.cut || (self.kind == Kind::Spade && self.health == 0. && !self.frozen))
                && (self.cut || !self.dismember.severed),
            "Invalid card death"
        );
        ensure!(
            self.kind == Kind::Heart
                || !matches!(
                    self.phase,
                    Phase::Charge
                        | Phase::Slam
                        | Phase::ComboStart
                        | Phase::Combo
                        | Phase::ComboEnd
                ),
            "Card phase/family mismatch"
        );
        self.dismember.validate(self.cut)?;
        let mut ids = std::collections::BTreeSet::new();
        ensure!(
            self.shots.len() <= 12 && self.impacts.len() <= 12,
            "Unbounded card projectiles"
        );
        for s in &self.shots {
            ensure!(
                ids.insert(s.serial)
                    && s.position.is_finite()
                    && s.direction.is_finite()
                    && (s.direction.length() - 1.).abs() < 0.01
                    && (0. ..=5.).contains(&s.age)
                    && [crate::dice::ALICE, crate::dice::SUMMON].contains(&s.victim),
                "Invalid card shot"
            );
        }
        for i in &self.impacts {
            ensure!(
                i.position.is_finite() && (0. ..=2.).contains(&i.age),
                "Invalid card impact"
            );
        }
        Ok(())
    }
}
