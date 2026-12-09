//! Remaining shared creatures. Clip timing and damage cues come from supplied data.
//! Native PhantasmAttack/SlingWeb internals are absent; see docs/wildlife.md.
use crate::{
    clockwork::Rig,
    collision::World,
    combat::{self, DamageKind, Feedback, Hit, Opponents, Target},
    powerups::Difficulty,
};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
pub const DT: f32 = 1. / 120.;
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Phantom,
    Spider,
    WallSpider,
    Jabber,
    Jabber2,
    Jabber3,
    Sleeping,
    Sleeping2,
    Sleeping3,
    Rock,
    SmallRock,
}
impl Kind {
    pub const ALL: [Self; 11] = [
        Self::Phantom,
        Self::Spider,
        Self::WallSpider,
        Self::Jabber,
        Self::Jabber2,
        Self::Jabber3,
        Self::Sleeping,
        Self::Sleeping2,
        Self::Sleeping3,
        Self::Rock,
        Self::SmallRock,
    ];
    pub fn from_model(model: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.model() == model)
    }
    pub fn model(self) -> &'static str {
        match self {
            Self::Phantom => "c_phantasm",
            Self::Spider => "c_spider",
            Self::WallSpider => "c_spider_wall",
            Self::Jabber => "c_jabberspawn",
            Self::Jabber2 => "c_jabberspawn2",
            Self::Jabber3 => "c_jabberspawn3",
            Self::Sleeping => "c_jabberspawn-asleep",
            Self::Sleeping2 => "c_jabberspawn-asleep2",
            Self::Sleeping3 => "c_jabberspawn-asleep3",
            Self::Rock => "c_walkrock_large",
            Self::SmallRock => "c_walkrock_small",
        }
    }
    pub fn rock(self) -> bool {
        matches!(self, Self::Rock | Self::SmallRock)
    }
    pub fn spider(self) -> bool {
        matches!(self, Self::Spider | Self::WallSpider)
    }
    pub fn sleeping(self) -> bool {
        matches!(self, Self::Sleeping | Self::Sleeping2 | Self::Sleeping3)
    }
    pub fn jabber(self) -> bool {
        !self.rock() && !self.spider() && self != Self::Phantom
    }
    pub fn health(self) -> f32 {
        if self.rock() {
            10000.
        } else if self.spider() {
            150.
        } else if matches!(self, Self::Sleeping2 | Self::Sleeping3) {
            250.
        } else {
            200.
        }
    }
    pub fn clips(self) -> &'static [&'static str] {
        if self.rock() {
            &["idle", "getting_up", "walk", "run", "getting_down"]
        } else if self == Self::Phantom {
            &[
                "idle",
                "fly",
                "fly_fast",
                "alert1",
                "attack_1",
                "attack_2",
                "attack_3",
                "pain1",
                "pain2",
                "pain3",
                "death_loop",
                "death2_enda",
                "death2_endb",
            ]
        } else if self.spider() {
            &[
                "idle",
                "idle_onwall",
                "alert_right",
                "walk",
                "run",
                "jump_offwall_jump",
                "jump_offwall_air",
                "jump_offwall_land",
                "attack_impale",
                "attack_poison_spray",
                "jump",
                "fall",
                "land",
                "attack_pounce_land",
                "web_spinning_start",
                "web_spinning_middle",
                "web_spinning_swing_leap",
                "pain_normal",
                "pain_strong",
                "pain_shakeoff",
                "death_regular",
                "death_stagger",
                "death_frozen",
            ]
        } else {
            &[
                "idle_base",
                "idle_sleep",
                "alert_sleep",
                "idle_base_2_ready",
                "idle_sleep_2_ready",
                "ready",
                "walk",
                "run",
                "attack_tail",
                "attack_claw",
                "attack_snap",
                "attack_head_charge",
                "attack_head_fire",
                "jump",
                "fall",
                "land",
                "attack_pounce_land",
                "pain_left",
                "pain_strong",
                "pain_right",
                "death01",
                "death_flip",
                "death_decap",
                "death_frozen",
            ]
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Phase {
    Idle,
    Wake,
    Walk,
    Run,
    Windup,
    Melee,
    Ranged,
    Recover,
    Leap,
    Air,
    Land,
    Pain,
    DeathLoop,
    Dead,
    Wall,
    WallJump,
    WallAir,
    WallLand,
    Settle,
    WebStart,
    Web,
    SleepAlert,
    Ready,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Creature {
    pub kind: Kind,
    pub feet: Vec3,
    pub yaw: f32,
    pub scale: f32,
    pub health: f32,
    pub phase: Phase,
    pub time: f32,
    pub variant: usize,
    pub frozen: bool,
    pub opponents: Opponents,
    pub notarget: bool,
    /// Phantasm endpoint. Legacy saves may also have a Jabberspawn endpoint.
    pub beam: Option<Vec3>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jabber_beam: Option<(Vec3, Vec3)>,
    pub web: Option<Vec3>,
    velocity: Vec3,
    placed: bool,
    contacts: u8,
    cues: u8,
    cooldown: f32,
    pain: f32,
    charge: f32,
    random: u32,
    airborne: f32,
    recoil: combat::Recoil,
    #[serde(default)]
    detour: combat::navigation::Detour,
    #[serde(default)]
    last_seen: Option<Vec3>,
    #[serde(default)]
    memory: f32,
    #[serde(default)]
    perception: combat::perception::Perception,
    /// A sleeping Jabberspawn that has woken idles in `IDLE_AWAKE`, not `IDLE_SLEEP`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    awake: bool,
}
impl Creature {
    pub fn new(kind: Kind, feet: Vec3, yaw: f32, scale: f32, seed: usize) -> Self {
        Self {
            kind,
            feet,
            yaw,
            scale,
            health: kind.health(),
            phase: if kind == Kind::WallSpider {
                Phase::Wall
            } else {
                Phase::Idle
            },
            time: 0.,
            variant: 0,
            frozen: false,
            opponents: Default::default(),
            notarget: false,
            beam: None,
            jabber_beam: None,
            web: None,
            velocity: Vec3::ZERO,
            placed: false,
            contacts: 0,
            cues: 0,
            cooldown: 0.,
            pain: 0.,
            charge: 0.6,
            random: seed as u32,
            airborne: 0.,
            recoil: Default::default(),
            detour: Default::default(),
            last_seen: None,
            memory: 0.,
            perception: combat::perception::Perception::seeded(seed),
            awake: false,
        }
    }
    pub(crate) fn hearing(&mut self) -> &mut combat::perception::Hearing {
        &mut self.perception.hearing
    }
    pub fn target(&self, id: usize) -> Target {
        let half = if self.kind == Kind::Phantom {
            vec3(32., 32., 64.)
        } else if self.kind.spider() {
            vec3(44., 44., 23.)
        } else if self.kind == Kind::Rock {
            vec3(18., 18., 16.)
        } else if self.kind == Kind::SmallRock {
            vec3(16., 16., 12.)
        } else {
            vec3(52., 52., 37.)
        } * self.scale;
        Target {
            id,
            center: self.feet + Vec3::Z * half.z,
            half,
        }
    }
    pub fn vulnerable(&self) -> bool {
        self.health > 0. && !self.kind.rock() && self.phase != Phase::Wall
    }
    pub fn place(&mut self, world: &World) {
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        if self.placed {
            return;
        }
        self.placed = true;
        if self.kind == Kind::Phantom || self.kind == Kind::WallSpider {
            return;
        }
        let b = self.target(0);
        if let Some(p) = world.actor_footing(self.feet, Vec3::Z * b.half.z, b.half, 1024.) {
            self.feet = p;
        }
    }
    pub fn loops(&self) -> bool {
        matches!(
            self.phase,
            Phase::Idle | Phase::Ready | Phase::Walk | Phase::Run | Phase::Wall | Phase::Air | Phase::WallAir
        )
    }
    pub fn clip(&self) -> &'static str {
        if self.frozen && self.kind != Kind::Phantom {
            return "death_frozen";
        }
        if self.kind.rock() {
            return match self.phase {
                Phase::Wake => "getting_up",
                Phase::Walk => "walk",
                Phase::Run => "run",
                Phase::Settle => "getting_down",
                _ => "idle",
            };
        }
        if self.kind == Kind::Phantom {
            return match self.phase {
                Phase::Walk => "fly",
                Phase::Run => "fly_fast",
                Phase::Wake => "alert1",
                Phase::Windup => "attack_1",
                Phase::Melee | Phase::Ranged => "attack_2",
                Phase::Recover => "attack_3",
                Phase::Pain => ["pain1", "pain2", "pain3"][self.variant],
                Phase::DeathLoop => "death_loop",
                Phase::Dead => ["death2_enda", "death2_endb"][self.variant % 2],
                _ => "idle",
            };
        }
        if self.kind.spider() {
            return match self.phase {
                Phase::WebStart => "web_spinning_start",
                Phase::Web => "web_spinning_middle",
                Phase::Wall => "idle_onwall",
                Phase::WallJump => "jump_offwall_jump",
                Phase::WallAir => "jump_offwall_air",
                Phase::WallLand => "jump_offwall_land",
                Phase::Wake => "alert_right",
                Phase::Walk => "walk",
                Phase::Run => "run",
                Phase::Melee => "attack_impale",
                Phase::Ranged => "attack_poison_spray",
                Phase::Leap => "jump",
                Phase::Air => "fall",
                Phase::Land => "land",
                Phase::Recover => "attack_pounce_land",
                Phase::Pain => ["pain_normal", "pain_strong", "pain_shakeoff"][self.variant],
                Phase::Dead => ["death_regular", "death_stagger"][self.variant % 2],
                _ => "idle",
            };
        }
        match self.phase {
            Phase::Idle => {
                if self.asleep() {
                    "idle_sleep"
                } else {
                    "idle_base"
                }
            }
            Phase::SleepAlert => "alert_sleep",
            Phase::Wake => {
                if self.asleep() {
                    "idle_sleep_2_ready"
                } else {
                    "idle_base_2_ready"
                }
            }
            Phase::Walk => "walk",
            Phase::Run => "run",
            Phase::Windup => "attack_head_charge",
            Phase::Ranged => "attack_head_fire",
            Phase::Melee => ["attack_tail", "attack_claw", "attack_snap"][self.variant],
            Phase::Leap => "jump",
            Phase::Air => "fall",
            Phase::Land => "land",
            Phase::Recover => "attack_pounce_land",
            Phase::Pain => ["pain_left", "pain_strong", "pain_right"][self.variant],
            Phase::Dead => ["death01", "death_flip", "death_decap"][self.variant],
            _ => "ready",
        }
    }
    pub fn sample_time(&self, data: &impl Rig) -> f32 {
        if self.frozen {
            self.time.min(if self.kind.jabber() {
                5. * data.frame(self.kind.model(), self.clip())
            } else {
                0.
            })
        } else {
            self.time
        }
    }
    pub fn visual_scale(&self, data: &impl Rig) -> f32 {
        self.scale
            * if self.phase == Phase::Dead || self.frozen {
                (1. - (self.time
                    - if self.frozen {
                        1.5
                    } else {
                        data.duration(self.kind.model(), self.clip())
                    })
                    / 1.5)
                    .clamp(0., 1.)
            } else {
                1.
            }
    }
    pub fn alpha(&self, data: &impl Rig) -> f32 {
        if self.kind != Kind::Phantom {
            return 1.;
        }
        let frame = (self.time / data.frame(self.kind.model(), self.clip())).floor() as usize;
        match self.phase {
            Phase::Windup => [0.12, 0.2, 0.3, 0.4, 0.5, 1., 0.7, 0.75][frame.min(7)],
            Phase::Melee | Phase::Ranged => 0.75,
            Phase::Recover => {
                if frame < 12 {
                    0.75
                } else {
                    [0.7, 1., 0.5, 0.4, 0.3, 0.2, 0.12][(frame - 12).min(6)]
                }
            }
            Phase::DeathLoop | Phase::Dead => 0.75,
            _ => 0.12,
        }
    }
    pub fn set(&mut self, phase: Phase) {
        // A sleeping variant only reaches these phases after waking. Saves from before
        // `awake` existed record only the phase, so keep that fact before leaving it.
        if self.kind.sleeping() && matches!(self.phase, Phase::Ready | Phase::Walk | Phase::Run
            | Phase::Windup | Phase::Melee | Phase::Ranged | Phase::Leap | Phase::Air | Phase::Land)
        {
            self.awake = true;
        }
        self.phase = phase;
        self.time = 0.;
        self.contacts = 0;
        self.cues = 0;
        self.beam = None;
        self.jabber_beam = None;
        if !matches!(phase, Phase::WebStart | Phase::Web) {
            self.web = None;
        }
    }
    fn random(&mut self) -> usize {
        self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.random >> 16) as usize
    }
    /// A state-map `CHANCE`: one draw, uniform in [0, 1).
    fn chance(&mut self, p: f32) -> bool {
        (self.random() as f32 / 65536.) < p
    }
    /// Still in the authored sleep states, before the first wake-up completes.
    fn asleep(&self) -> bool {
        self.kind.sleeping() && !self.awake
    }
    /// `ATTACK_MELEE`: tail at 0.333, else claw at 0.666, else snap (`ai/c_jabberspawn.st:195-203`).
    fn jabber_melee(&mut self) {
        self.variant = if self.chance(0.333) {
            0
        } else if self.chance(0.666) {
            1
        } else {
            2
        };
        self.set(Phase::Melee);
    }
    pub fn hit(&mut self, hit: Hit) -> Option<&'static str> {
        if !self.vulnerable() || !hit.damage.is_finite() || hit.damage <= 0. {
            return None;
        }
        self.opponents.demon |= hit.kind.is_demon();
        self.health = (self.health - hit.damage).max(0.);
        self.recoil.hit(hit.knockback, 200.);
        if self.health > 0. {
            self.perception.pain_noise(self.target(0).center);
        }
        // A Jabberspawn's variant selects its active melee clip and damage frame. Stock
        // tail, claw and snap states run to completion, so only a pain or death
        // transition picks a new one.
        let jabber = self.kind.jabber();
        if !jabber {
            self.variant = self.random() % 3;
        }
        if self.health == 0. {
            if jabber {
                self.variant = self.random() % 3;
            }
            self.frozen = hit.kind.means() == DamageKind::Ice;
            self.velocity = Vec3::ZERO;
            self.set(if self.kind == Kind::Phantom && !self.frozen {
                Phase::DeathLoop
            } else {
                Phase::Dead
            });
        } else if self.pain == 0.
            && (!self.kind.jabber() || matches!(self.phase, Phase::Idle | Phase::Ready | Phase::Walk | Phase::Run))
            && hit.damage
                >= if self.kind == Kind::Phantom {
                    50.
                } else if self.kind.spider() {
                    25.
                } else {
                    30.
                }
        {
            if jabber {
                self.variant = self.random() % 3;
            }
            self.pain = 0.4;
            self.set(Phase::Pain);
        } else {
            return None;
        }
        // All clip sounds are dispatched through the per-actor cue reader in npc::wildlife_art.
        None
    }
    fn move_ground(&mut self, world: &World, delta: Vec3) {
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        self.feet = combat::walk_body(world, self.feet, delta, self.target(0).half);
    }
    fn move_fly(&mut self, world: &World, delta: Vec3) {
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        let b = self.target(0);
        let tr = world.mover_sweep(b.center, b.center + delta, b.half);
        if !tr.start_solid {
            self.feet += delta * tr.fraction;
        }
    }
    fn leap(&mut self, delta: Vec3, wall: bool) {
        let speed = if self.kind.spider() { 450. } else { 550. };
        self.velocity =
            delta.with_z(0.).normalize_or_zero() * speed + Vec3::Z * if wall { 80. } else { 280. };
        self.airborne = 0.;
        self.set(if wall { Phase::WallJump } else { Phase::Leap });
    }
    fn flight(&mut self, world: &World) {
        self.airborne = (self.airborne + DT).min(10.);
        self.velocity.z = (self.velocity.z - 800. * DT).max(-800.);
        let b = self.target(0);
        let delta = self.velocity * DT;
        let tr = world.sweep(b.center, b.center + delta, b.half);
        if !tr.start_solid {
            self.feet += delta * tr.fraction;
        }
        if tr.start_solid || (tr.fraction < 1. && tr.normal.z > 0.65) {
            self.velocity = Vec3::ZERO;
            self.set(if matches!(self.phase, Phase::WallAir | Phase::WallJump) {
                Phase::WallLand
            } else {
                Phase::Land
            });
        } else if tr.fraction < 1. {
            self.velocity -= tr.normal * self.velocity.dot(tr.normal).min(0.);
        }
        if self.airborne >= 10. {
            self.velocity = Vec3::ZERO;
            self.set(Phase::Walk);
            self.cooldown = 2.;
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn strike(
        &mut self,
        world: &World,
        eye: Vec3,
        range: f32,
        width: f32,
        height: f32,
        damage: f32,
        kind: DamageKind,
        out: &mut Feedback,
    ) {
        let start = self.target(0).center;
        let forward = vec3(self.yaw.cos(), self.yaw.sin(), 0.);
        let targets = self.opponents.think_bodies(eye);
        if let Some((id, _)) = combat::contact_box(
            &combat::Context {
                world,
                targets: &targets,
            },
            start,
            start + forward * range * self.scale,
            vec3(width, width, height) * self.scale,
        ) {
            let bit = if id == crate::dice::SUMMON { 2 } else { 1 };
            if self.contacts & bit == 0 {
                self.contacts |= bit;
                out.strike(id, damage, forward * 35., kind);
            }
        }
    }
    fn jabber_approach(
        &mut self, world: &World, target_feet: Vec3, range: f32, visible: bool, duration: f32,
    ) {
        let clip_done = self.time >= duration;
        if clip_done {
            // Run can loop without transitioning. Consume this ANIM_DONE even
            // if the roll fails or current cover disqualifies the shot.
            self.time = self.time.rem_euclid(duration);
        }
        // Predicates run in authored order and stop at the first failure, so a
        // CHANCE is drawn exactly when every predicate before it has passed
        // (`ai/c_jabberspawn.st:170-173,190-191`). `visible` is the cached
        // CAN_SEE_ENEMY, which includes FOV.
        let walk = self.phase == Phase::Walk;
        if walk && range < 130. && self.chance(0.2) && visible {
            self.jabber_melee();
        } else if clip_done && self.chance(0.5) && (!walk || range >= 250.) && visible {
            if range < 600. && self.jabber_can_pounce(world, target_feet) {
                self.leap(target_feet - self.feet, false);
            } else {
                self.charge = 0.6 + (self.random() % 901) as f32 / 1000.;
                self.set(Phase::Windup);
            }
        } else if walk && range >= 500. {
            self.set(Phase::Run);
        } else if !walk && clip_done && range < 450. {
            self.set(Phase::Walk);
        } else if walk && clip_done && range < 120. {
            self.set(Phase::Ready);
        }
    }

    fn jabber_can_pounce(&self, world: &World, target: Vec3) -> bool {
        // CAN_JUMP_TO_ENEMY uses a ground reachability query, not a ballistic trace.
        let delta = (target - self.feet).with_z(0.);
        let half = self.target(0).half;
        let steps = (delta.length() / (half.x * 0.5).clamp(8., 26.)).ceil() as u32;
        if steps == 0 { return false; }
        let step = delta / steps as f32;
        let mut feet = self.feet;
        for _ in 0..steps {
            let walk = combat::walk_body_result(world, feet, step, half, 0, None, world.npc_ground());
            if !walk.moved() { return false; }
            feet = walk.feet;
        }
        (feet.z - target.z).abs() <= combat::retail_walk::STEP
    }

    #[allow(clippy::too_many_arguments)]
    fn jabber_release(
        &mut self, world: &World, eye: Vec3, aim: Option<Vec3>, muzzle: Vec3,
        difficulty: Difficulty, bodies: &[Target], own: Option<usize>, out: &mut Feedback,
    ) {
        // The frame event is spent even with no enemy, a miss or a solid muzzle.
        self.cues = 1;
        self.beam = None;
        let Some(aim) = aim else { return };
        let (sin, cos) = self.yaw.sin_cos();
        let forward = vec3(cos, sin, 0.);
        let to = aim - muzzle;
        let mut direction = (forward * to.length()).with_z(to.z).normalize_or_zero();
        if matches!(difficulty, Difficulty::Hard | Difficulty::Nightmare) {
            // Stock skill > 1 adds signed right/up offsets after normalization.
            // The alternate Easy/Normal branch skips spread on the registered cvar.
            let mut spread = || ((self.random() & 0x7fff) as f32 / 32768. * 2. - 1.) * 0.01;
            direction += vec3(sin, -cos, 0.) * spread() + Vec3::Z * spread();
        }
        let end = muzzle + direction * 1000.;
        let wall = world.jabberspawn_beam_trace(muzzle, end);
        if wall.start_solid { return; }
        let alice = (!self.notarget).then_some(Target {
            id: crate::dice::ALICE,
            center: eye - Vec3::Z * crate::movement::STANDING_EYE_HEIGHT + crate::collision::PLAYER_CENTER,
            half: crate::collision::PLAYER_HALF,
        });
        // The retail trace passes its owner and stops on the first body, before the
        // damage call checks whether that entity can take damage. Another actor's hull
        // therefore shields Alice. Damage to that actor is not applied: the victim side
        // of actor-on-actor beam damage was not recovered (S71 report).
        let others = bodies.iter().copied().filter(|t| Some(t.id) != own);
        let hit = [alice, self.opponents.summon].into_iter().flatten().chain(others).filter_map(|target| {
            let at = combat::segment_box(muzzle, end, target.center, target.half)?;
            (at < wall.fraction).then_some((target.id, at))
        }).min_by(|a, b| a.1.total_cmp(&b.1));
        let impact = hit.map_or(wall.fraction, |(_, at)| at);
        self.jabber_beam = Some((muzzle, muzzle.lerp(end, impact)));
        if let Some((id, _)) = hit.filter(|&(id, _)| id == crate::dice::ALICE || id == crate::dice::SUMMON) {
            out.strike(id, 5., Vec3::ZERO, DamageKind::Other);
        }
    }

    pub fn step(&mut self, world: &World, eye: Vec3, data: &impl Rig, out: &mut Feedback) {
        self.step_with_difficulty(world, eye, data, Difficulty::Normal, out);
    }

    pub(crate) fn step_with_difficulty(
        &mut self, world: &World, eye: Vec3, data: &impl Rig, difficulty: Difficulty, out: &mut Feedback,
    ) {
        self.step_with_bodies(world, eye, data, difficulty, &[], None, out);
    }

    /// `bodies` are the other live actor hulls a Jabberspawn beam can stop on. The
    /// entry whose id is `own` is this actor and is skipped.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step_with_bodies(
        &mut self, world: &World, eye: Vec3, data: &impl Rig, difficulty: Difficulty,
        bodies: &[Target], own: Option<usize>, out: &mut Feedback,
    ) {
        crate::sim_maps::count("wildlife_steps", 1);
        crate::sim_maps::count("wildlife_dead_steps", u64::from(self.health == 0.));
        let model = self.kind.model();
        if self.health == 0. {
            self.time = (self.time + DT).min(data.duration(model, self.clip()) + 3.);
            if self.phase == Phase::DeathLoop && self.time >= data.duration(model, self.clip()) {
                self.set(Phase::Dead);
            }
            return;
        }
        let before = self.time;
        self.time = (self.time + DT).min(3600.);
        if self.loops() && self.time >= 3600. {
            self.time = self.time.rem_euclid(data.duration(model, self.clip()));
        }
        self.cooldown = (self.cooldown - DT).max(0.);
        self.pain = (self.pain - DT).max(0.);
        let b = self.target(0);
        let recoil = self.recoil.step(DT, world, b);
        if self.kind == Kind::Phantom {
            self.move_fly(world, recoil);
        } else if !matches!(
            self.phase,
            Phase::Wall
                | Phase::Leap
                | Phase::Air
                | Phase::WallJump
                | Phase::WallAir
                | Phase::WebStart
                | Phase::Web
        ) {
            self.move_ground(world, recoil);
        }
        let vision = if self.kind.jabber() { combat::perception::Vision::new(1000., 220.) }
            else if self.kind.spider() { combat::perception::Vision::new(1200., 150.) }
            else if self.kind.rock() { combat::perception::Vision::new(1000., 360.) }
            else { combat::perception::Vision::new(700., 150.) };
        let jabber = self.kind.jabber();
        let before_think = if jabber { self.perception.think_time() } else { 0. };
        let seen = self.perception.combat_update(DT, world, b.center, self.yaw, vision,
            eye, self.notarget, &mut self.opponents, false);
        let jabber_think = jabber && self.perception.think_time() != before_think;
        let jabber_enemy = seen.target.filter(|_| jabber).map(|t| {
            let feet = if t.id == crate::dice::ALICE {
                eye - Vec3::Z * crate::movement::STANDING_EYE_HEIGHT
            } else {
                t.center - Vec3::Z * t.half.z
            };
            let center = if t.id == crate::dice::ALICE { feet + crate::collision::PLAYER_CENTER } else { t.center };
            (feet, center)
        });
        let aim = seen.target.map_or(eye, |t| t.center);
        let victim = seen.target.map_or(crate::dice::ALICE, |t| t.id);
        let visible = seen.visible;
        if let Some(at) = seen.last_seen {
            self.last_seen = Some(at);
        }
        self.memory = if self.notarget { 0. } else { (self.memory - DT).max(0.) };
        if self.notarget { self.detour.clear(); }
        let retained = seen.last_seen.or(self.last_seen.filter(|_| self.memory > 0.));
        // A Jabberspawn's APPROACH and APPROACH_FAST run GetCloseToEnemy, which chases the
        // held enemy's current origin even while cached FOV sight is false
        // (`ai/c_jabberspawn.st:164,184`; `fgamex86.dll 0x10036318`, `0x10036369-0x1003637c`,
        // `0x100ede13-0x100ede53`). Only attack entry waits for cached sight.
        let chase = jabber_enemy.filter(|_| matches!(self.phase, Phase::Walk | Phase::Run))
            .map(|(_, point)| point);
        let delta = chase.unwrap_or(if visible { aim } else { retained.unwrap_or(b.center) }) - b.center;
        let distance = delta.length();
        crate::sim_maps::count("wildlife_visible", u64::from(visible));
        #[cfg(all(feature="sim_maps_probe", not(target_os="vita")))]
        crate::sim_maps::probe::npc_decision("wildlife_sight", &(b.center, aim, self.notarget, victim, visible));
        let pursuing = visible || (self.kind.spider() && retained.is_some());
        if self.kind.rock() {
            self.rock_step(world, delta, visible, data);
            return;
        }
        if jabber && matches!(self.phase, Phase::Windup | Phase::Ranged | Phase::Melee) {
            // Head charge, head fire, tail, claw and snap all run argumentless Watch,
            // which can turn up to 360 degrees per actor evaluation.
            if let Some((_, point)) = jabber_enemy.filter(|_| jabber_think) {
                let to = point - self.feet;
                if to.truncate() != Vec2::ZERO {
                    self.yaw = to.y.atan2(to.x).rem_euclid(std::f32::consts::TAU);
                }
            }
        } else if (pursuing
            // GetCloseToEnemy steers toward a held enemy even while it is outside the FOV.
            || (jabber && jabber_enemy.is_some() && matches!(self.phase, Phase::Walk | Phase::Run)))
            && matches!(
                self.phase,
                Phase::Idle | Phase::Wake | Phase::Walk | Phase::Run | Phase::Windup
            )
        {
            let angle = (delta.y.atan2(delta.x) - self.yaw + std::f32::consts::PI)
                .rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            self.yaw =
                (self.yaw + angle.clamp(-2.5 * DT, 2.5 * DT)).rem_euclid(std::f32::consts::TAU);
        }
        let facing = delta.truncate().length_squared() < 1.
            || vec2(self.yaw.cos(), self.yaw.sin()).dot(delta.truncate().normalize_or_zero()) > 0.8;
        let duration = data.duration(model, self.clip());
        let frame = data.frame(model, self.clip());
        match self.phase {
            Phase::Idle => {
                if visible {
                    self.set(Phase::Wake);
                } else if self.asleep() && seen.noise.is_some() {
                    self.set(Phase::SleepAlert);
                }
            }
            Phase::SleepAlert => {
                if visible {
                    self.set(Phase::Wake);
                } else if self.time >= duration {
                    self.set(Phase::Idle);
                }
            }
            Phase::Wall => {
                if visible {
                    // Authored facing controls departure. A blocked hull stays hanging, rather than teleporting out.
                    let forward = vec3(self.yaw.cos(), self.yaw.sin(), 0.);
                    let tr = world.sweep(b.center, b.center + forward * 12., b.half);
                    if !tr.start_solid && tr.fraction >= 1. {
                        self.leap(forward, true);
                    }
                }
            }
            Phase::Ready if jabber_think => {
                if let Some((_, point)) = jabber_enemy {
                    let range = b.center.distance(point);
                    // READY: CHANCE, then RANGE, then cached CAN_SEE_ENEMY
                    // (`ai/c_jabberspawn.st:151`).
                    if self.chance(0.333) && range < 130. && visible {
                        self.jabber_melee();
                    } else if !vision.in_fov(point - b.center, self.yaw) || range >= 130. {
                        self.set(Phase::Walk);
                    } else if self.time >= duration {
                        self.time = self.time.rem_euclid(duration);
                    }
                } else {
                    self.set(Phase::Idle);
                }
            }
            Phase::Wake | Phase::Pain if jabber => {
                if self.time >= duration {
                    // Enemy loss now returns to IDLE_AWAKE (`ai/c_jabberspawn.st:150,169,189`).
                    self.awake = true;
                    self.set(Phase::Ready);
                }
            }
            Phase::Wake | Phase::Pain | Phase::WallLand => {
                if self.time >= duration {
                    self.set(Phase::Walk);
                    self.cooldown = 0.35;
                }
            }
            Phase::Walk | Phase::Run if jabber => {
                if jabber_think {
                    if let Some((feet, point)) = jabber_enemy {
                        let range = b.center.distance(point);
                        self.jabber_approach(world, feet, range, visible, duration);
                    } else {
                        self.set(Phase::Idle);
                    }
                }
                if matches!(self.phase, Phase::Walk | Phase::Run) && jabber_enemy.is_some() {
                    let motion = delta.with_z(0.).normalize_or_zero()
                        * data.speed(model, self.clip()).clamp(20., 320.) * self.scale * DT;
                    self.move_ground(world, motion);
                }
            }
            Phase::Walk | Phase::Run => {
                if !pursuing {
                    if !self.perception.has_thought() { return; }
                    if self.kind.sleeping() {
                        self.time = self.time.min(duration);
                    } else {
                        self.set(Phase::Idle);
                    }
                    return;
                }
                if visible && facing && self.cooldown == 0. {
                    if self.kind == Kind::Phantom
                        && (distance < 110. || (distance > 150. && self.time >= duration))
                    {
                        self.variant = usize::from(distance >= 110.);
                        self.set(Phase::Windup);
                        return;
                    }
                    if self.kind != Kind::Phantom {
                        if distance < if self.kind.spider() { 110. } else { 130. } * self.scale {
                            self.variant = self.random() % 3;
                            self.set(Phase::Melee);
                            return;
                        }
                        if self.kind.spider() && distance < 275. {
                            self.set(Phase::Ranged);
                            return;
                        }
                        if distance > 200. && distance < 600. && self.time >= duration {
                            if self.kind.spider() && distance > 300. && self.random() % 2 == 0 {
                                let top = b.center + Vec3::Z * 400.;
                                let ceiling = world.sweep(b.center, top, Vec3::splat(1.));
                                if !ceiling.start_solid
                                    && ceiling.fraction < 1.
                                    && ceiling.fraction > 0.15
                                {
                                    self.web = Some(b.center.lerp(top, ceiling.fraction));
                                    self.set(Phase::WebStart);
                                    return;
                                }
                            }
                            self.leap(delta, false);
                            return;
                        }
                    }
                }
                let run = distance > 500.;
                if self.kind != Kind::Phantom && run != (self.phase == Phase::Run) {
                    self.set(if run { Phase::Run } else { Phase::Walk });
                }
                let motion = if self.kind == Kind::Phantom {
                    delta.normalize_or_zero()
                } else {
                    delta.with_z(0.).normalize_or_zero()
                } * data.speed(model, self.clip()).clamp(20., 320.)
                    * self.scale
                    * DT;
                if self.kind == Kind::Phantom {
                    self.move_fly(world, motion);
                } else if self.kind.spider() {
                    self.feet = self.detour.walk(world, self.feet, self.feet + delta.with_z(0.),
                        self.target(0).half, motion.length(), DT);
                    if !visible && delta.truncate().length() < 12. { self.memory = 0.; }
                } else {
                    self.move_ground(world, motion);
                }
            }
            Phase::Windup if jabber => {
                if jabber_think && self.time >= self.charge {
                    self.set(Phase::Ranged);
                }
            }
            Phase::Windup => {
                if !self.perception.has_thought() { return; }
                if !visible || (self.kind == Kind::Phantom && self.variant == 0 && distance > 125.)
                {
                    self.set(Phase::Recover);
                } else if self.time
                    >= if self.kind == Kind::Phantom {
                        duration
                    } else {
                        self.charge
                    }
                {
                    self.set(if self.kind == Kind::Phantom && self.variant == 0 {
                        Phase::Melee
                    } else {
                        Phase::Ranged
                    });
                }
            }
            Phase::Melee => {
                let _npc_attack = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
                if self.kind == Kind::Phantom {
                    if self.cues == 0 && self.time >= duration * 0.5 {
                        self.cues = 1;
                        if visible && distance <= 125. {
                            if victim == crate::dice::ALICE {
                                out.will_drain += 10.;
                            } else {
                                out.strike(victim, 10., Vec3::ZERO, DamageKind::Other);
                            }
                            self.beam = Some(aim);
                        }
                    }
                } else {
                    let (cue, damage) = if self.kind.spider() {
                        (8., 10.)
                    } else {
                        [(10., 10.), (7., 20.), (9., 10.)][self.variant]
                    };
                    if self.cues == 0 && self.time >= cue * frame {
                        self.cues = 1;
                        self.strike(
                            world,
                            eye,
                            if self.kind.spider() {
                                if self.kind == Kind::WallSpider {
                                    110.
                                } else {
                                    100.
                                }
                            } else {
                                130.
                            },
                            if self.kind.spider() { 4. } else { 24. },
                            if self.kind.spider() { 2. } else { 32. },
                            damage,
                            if self.kind.spider() { DamageKind::Poison } else { DamageKind::Other },
                            out,
                        );
                    }
                }
                if self.time >= duration {
                    self.set(if self.kind == Kind::Phantom {
                        Phase::Recover
                    } else if jabber {
                        Phase::Ready
                    } else {
                        Phase::Walk
                    });
                    if !jabber { self.cooldown = 0.6; }
                }
            }
            Phase::Ranged if jabber => {
                if self.cues == 0 && before < frame && self.time >= frame {
                    let muzzle = self.feet + Quat::from_rotation_z(self.yaw)
                        * data.tag(self.clip(), frame, "tag_beam").translation * self.scale;
                    self.jabber_release(world, eye, jabber_enemy.map(|(_, center)| center), muzzle,
                        difficulty, bodies, own, out);
                }
                if self.time >= frame + 0.5 {
                    self.jabber_beam = None;
                    self.beam = None;
                }
                if self.time >= duration {
                    self.set(Phase::Ready);
                }
            }
            Phase::Ranged => {
                let _npc_attack = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
                if self.kind.spider() {
                    let cues: &[usize] = if self.kind == Kind::WallSpider {
                        &[9, 11, 13, 16, 19, 22]
                    } else {
                        &[9, 12, 15, 18, 21, 24, 27]
                    };
                    for (i, cue) in cues.iter().enumerate() {
                        if self.cues & (1 << i) == 0 && self.time >= *cue as f32 * frame {
                            self.cues |= 1 << i;
                            // The authored spray deals gas, despite the animation's name.
                            self.strike(world, eye, 270., 8., 4., 10., DamageKind::Other, out);
                        }
                    }
                } else if self.kind == Kind::Phantom {
                    if visible && self.time <= duration.min(0.75)
                        && combat::perception::clear_shot(world, b.center, aim) {
                        self.beam = Some(aim);
                        out.strike(
                            victim,
                            0.,
                            -delta.normalize_or_zero() * 160. * DT,
                            DamageKind::Other,
                        );
                    } else {
                        self.beam = None;
                    }
                }
                if self.time >= duration {
                    self.set(if self.kind == Kind::Phantom {
                        Phase::Recover
                    } else {
                        Phase::Walk
                    });
                    self.cooldown = 0.8;
                }
            }
            Phase::WebStart | Phase::Web => {
                if !self.perception.has_thought() { return; }
                if !visible {
                    self.leap(Vec3::ZERO, false);
                } else if self.phase == Phase::WebStart && self.time >= duration {
                    self.set(Phase::Web);
                } else if self.phase == Phase::Web {
                    if let Some(anchor) = self.web {
                        if anchor.z - self.target(0).center.z > self.target(0).half.z + 12. {
                            self.move_fly(world, Vec3::Z * 80. * DT);
                        }
                    }
                    if self.time >= duration.min(0.75) {
                        self.leap(delta, false);
                    }
                }
            }
            Phase::Leap | Phase::Air | Phase::WallJump | Phase::WallAir => {
                self.flight(world);
                if matches!(self.phase, Phase::Leap | Phase::WallJump) && self.time >= duration {
                    self.set(if self.phase == Phase::Leap {
                        Phase::Air
                    } else {
                        Phase::WallAir
                    });
                }
            }
            Phase::Land => {
                if self.kind.spider() {
                    self.strike(world, eye, 110., 4., 2., 10., DamageKind::Poison, out);
                } else if self.cues == 0 && self.time >= 2. * frame {
                    self.cues = 1;
                    self.strike(world, eye, 130., 24., 32., 20., DamageKind::Other, out);
                }
                if self.time >= duration {
                    self.set(Phase::Recover);
                }
            }
            Phase::Recover if self.time >= duration => {
                self.set(if jabber { Phase::Ready } else { Phase::Walk });
                if !jabber { self.cooldown = 0.8; }
            }
            _ => {}
        }
    }
    fn rock_step(&mut self, world: &World, delta: Vec3, visible: bool, data: &impl Rig) {
        let distance = delta.length();
        let duration = data.duration(self.kind.model(), self.clip());
        match self.phase {
            Phase::Idle => {
                if visible && distance < 150. {
                    self.set(Phase::Wake);
                }
            }
            Phase::Wake => {
                if self.time >= duration {
                    self.set(Phase::Walk);
                }
            }
            Phase::Walk | Phase::Run => {
                if !visible || distance > 180. {
                    self.set(Phase::Settle);
                    return;
                }
                let run = distance < 100.;
                if run != (self.phase == Phase::Run) {
                    self.set(if run { Phase::Run } else { Phase::Walk });
                }
                let dir = -delta.with_z(0.).normalize_or_zero();
                self.yaw = dir.y.atan2(dir.x);
                self.move_ground(
                    world,
                    dir * data.speed(self.kind.model(), self.clip()).clamp(10., 240.)
                        * self.scale
                        * DT,
                );
            }
            Phase::Settle if self.time >= duration => {
                self.set(Phase::Idle);
            }
            _ => {}
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.detour.valid() && self.perception.valid()
                && (self.asleep() || self.phase != Phase::SleepAlert)
                && (!self.awake || self.kind.jabber())
                && self.memory.is_finite() && (0. ..=3.).contains(&self.memory)
                && self.last_seen.is_none_or(|p| p.is_finite() && p.abs().max_element() < 100_000.)
                && self.feet.is_finite()
                && self.yaw.is_finite()
                && (0.01..=10.).contains(&self.scale)
                && (0. ..=self.kind.health()).contains(&self.health)
                && (0. ..=3600.).contains(&self.time)
                && self.variant < 3
                && self.velocity.is_finite()
                && self.velocity.length() < 2000.
                && (0. ..=2.).contains(&self.cooldown)
                && (0. ..=0.4).contains(&self.pain)
                && (0.6..=1.5).contains(&self.charge)
                && (0. ..=10.).contains(&self.airborne)
                && self.contacts < 4
                && self.recoil.valid()
                && self.beam.is_none_or(|b| b.is_finite())
                && (self.kind.jabber() || self.phase != Phase::Ready)
                && self.jabber_beam.is_none_or(|(from, to)| self.kind.jabber()
                    && self.phase == Phase::Ranged && self.cues == 1
                    && from.is_finite() && to.is_finite() && from.distance(to) <= 1020.),
            "Invalid creature state"
        );
        ensure!(
            (self.health == 0.) == matches!(self.phase, Phase::Dead | Phase::DeathLoop)
                && (!self.frozen || self.health == 0.),
            "Invalid creature death"
        );
        ensure!(
            !self.kind.rock()
                || (self.health == self.kind.health()
                    && matches!(
                        self.phase,
                        Phase::Idle | Phase::Wake | Phase::Walk | Phase::Run | Phase::Settle
                    )),
            "Invalid Walkrock state"
        );
        ensure!(
            !matches!(
                self.phase,
                Phase::Wall | Phase::WallJump | Phase::WallAir | Phase::WallLand
            ) || self.kind == Kind::WallSpider,
            "Invalid wall state"
        );
        ensure!(
            !matches!(self.phase, Phase::DeathLoop) || self.kind == Kind::Phantom,
            "Invalid ghost death"
        );
        ensure!(
            self.web.is_none_or(|p| p.is_finite()
                && self.kind.spider()
                && matches!(self.phase, Phase::WebStart | Phase::Web)),
            "Invalid web anchor"
        );
        ensure!(
            self.beam.is_none() || matches!(self.phase, Phase::Melee | Phase::Ranged),
            "Stale beam"
        );
        Ok(())
    }
}
#[cfg(test)]
mod tests;
#[cfg(test)]
mod retail_ai_tests;

#[cfg(test)]
mod hearing_tests {
    use super::*;
    use crate::combat::perception::PainNoise;

    struct RigFixture;
    impl crate::ant::Timing for RigFixture {
        fn duration(&self, _: &str, _: &str) -> f32 { 0.3 }
        fn frame(&self, _: &str, _: &str) -> f32 { 0.05 }
        fn speed(&self, _: &str, _: &str) -> f32 { 0. }
    }
    impl Rig for RigFixture {
        fn tag(&self, _: &str, _: f32, _: &str) -> crate::skeletal::Transform {
            crate::skeletal::Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY }
        }
    }

    #[test]
    fn sleeping_jabberspawn_reloads_pending_noise_and_returns_to_sleep_without_sight() {
        let world = World::fixture(&[
            (vec3(-800., -800., -20.), vec3(800., 800., 0.)),
            (vec3(60., -100., 0.), vec3(65., 100., 150.)),
        ]);
        let mut sleeper = Creature::new(Kind::Sleeping, Vec3::ZERO, 0., 1., 19);
        let eye = vec3(100., 0., 48.);
        let at = sleeper.target(1).center;
        sleeper.hearing().receive(PainNoise { source: 2, at: eye }, 1, true, at, &world);
        let encoded = serde_json::to_value(&sleeper).unwrap();
        let mut old = encoded.clone();
        old.as_object_mut().unwrap().remove("perception");
        assert!(serde_json::from_value::<Creature>(old).unwrap().validate().is_ok());
        let mut restored: Creature = serde_json::from_value(encoded).unwrap();
        for actor in [&mut sleeper, &mut restored] {
            let mut out = Feedback::default();
            for _ in 0..5 { actor.step(&world, eye, &RigFixture, &mut out); }
            assert_eq!(actor.phase, Phase::Idle);
            actor.step(&world, eye, &RigFixture, &mut out);
            assert_eq!((actor.phase, actor.clip()), (Phase::SleepAlert, "alert_sleep"));
            for _ in 0..50 { actor.step(&world, eye, &RigFixture, &mut out); }
            assert_eq!((actor.phase, actor.clip()), (Phase::Idle, "idle_sleep"));
            assert!(actor.last_seen.is_none() && out.damage == 0.);
        }
        assert_eq!(serde_json::to_value(sleeper).unwrap(), serde_json::to_value(restored).unwrap());
    }
}
