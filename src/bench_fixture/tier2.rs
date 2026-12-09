//! Tier 2: seeded live-sim combat fixture.
//!
//! A box arena built from the manifest, live Card Guards, one moving platform and a
//! goal-scripted bot standing in for Alice. Every fixed 120 Hz step runs five timed stages:
//!
//! * `body_queries`: publish actor bodies, then the bot's body traces against them.
//! * `nav`: the bot's sight probes toward its goal through a `NavSweepCache`.
//! * `movers`: advance the platform (dynamic collider) and sweep it against bodies.
//! * `collision`: the bot's slide move through the world.
//! * `encounters`: every guard's step (think, movement, attacks, shots).
//!
//! Guards use a fixed synthetic rig (constant clip timings), so the fixture needs no retail
//! asset. The digest covers guard, bot and platform state at every step and never timings,
//! so it pins behavior while the subclocks measure cost. [`Snapshot`] captures the whole
//! arena state at a step boundary; resuming one reproduces the uninterrupted digest.
use super::{digest_text, hash_bytes, Digest, Sha256};
use crate::{
    cards,
    collision::{BodyObstacle, BodyRule, Collider, NavSweepCache, Trace, World},
    combat::{self, DamageKind, Feedback, Hit},
    server_clock::Cadence,
};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
use std::collections::BTreeMap;

pub(crate) const VERSION: u32 = 1;
pub(crate) const SNAPSHOT_VERSION: u32 = 3;
const MOVER_ID: usize = usize::MAX;
const DIGEST_VERSION: &[u8] = b"lg-tier-2-step-v3";
const STEP: f32 = 1. / 120.;
pub(crate) const SUBCLOCKS: [&str; 5] = ["encounters", "movers", "collision", "nav", "body_queries"];
const BOT_SPEED: f32 = 260.;
const BOT_HEALTH: f32 = 400.;
const EYE: f32 = 48.;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub version: u32,
    pub name: String,
    pub seed: u64,
    pub steps: u32,
    /// Think cadence for every guard: the opt-in 50 ms server clock or the 120 Hz step.
    #[serde(default)]
    pub ai_server_clock: bool,
    pub arena: Arena,
    pub guards: Vec<GuardSpec>,
    #[serde(default)]
    pub mover: Option<MoverSpec>,
    pub bot: BotSpec,
    /// Fails the run when the digest moves.
    #[serde(default)]
    pub expect_digest: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Arena {
    /// Static solid boxes `[min, max]`. The first is usually the floor.
    pub boxes: Vec<[[f32; 3]; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GuardKind {
    Heart,
    Spade,
    Club,
    Diamond,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GuardSpec {
    pub kind: GuardKind,
    pub feet: [f32; 3],
    #[serde(default)]
    pub yaw: f32,
}

/// A platform box sliding back and forth along `travel` over `period` seconds.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoverSpec {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub travel: [f32; 3],
    pub period: f32,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BotSpec {
    pub feet: [f32; 3],
    pub goals: Vec<Goal>,
}

/// Bot goals run in order; the bot waits in place after the last one.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "goal", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Goal {
    MoveTo { at: [f32; 3], within: f32 },
    /// Close to `range` of a guard and strike it every `swing` seconds, until it dies or
    /// `seconds` pass.
    Engage { guard: usize, range: f32, swing: f32, damage: f32, seconds: f32 },
    Wait { seconds: f32 },
}

impl Manifest {
    pub(crate) fn validate(&self) -> Result<()> {
        super::validate_name(&self.name)?;
        ensure!(self.version == VERSION, "tier 2 manifest version {}", self.version);
        ensure!(self.expect_digest.as_deref().is_none_or(digest_text), "invalid expected digest");
        ensure!((1..=1_000_000).contains(&self.steps), "steps must be 1..=1000000");
        ensure!(!self.arena.boxes.is_empty() && self.arena.boxes.len() <= 4096, "arena needs 1..=4096 boxes");
        for [min, max] in &self.arena.boxes {
            let (min, max) = (Vec3::from(*min), Vec3::from(*max));
            ensure!(min.is_finite() && max.is_finite() && min.cmplt(max).all(), "arena box must be finite, min < max");
        }
        ensure!((1..=64).contains(&self.guards.len()), "fixture needs 1..=64 guards");
        ensure!(self.guards.iter().all(|g| Vec3::from(g.feet).is_finite() && g.yaw.is_finite()), "guard placement");
        if let Some(m) = &self.mover {
            let (min, max, travel) = (Vec3::from(m.min), Vec3::from(m.max), Vec3::from(m.travel));
            let valid_bounds = |min: Vec3, max: Vec3| {
                min.is_finite() && max.is_finite() && min.cmplt(max).all()
                    && (min + max).is_finite() && (max - min).is_finite()
            };
            ensure!(travel.is_finite() && valid_bounds(min, max)
                && valid_bounds(min + travel, max + travel)
                && m.period.is_finite() && m.period >= 0.1, "mover box, travel or period");
        }
        ensure!(Vec3::from(self.bot.feet).is_finite() && self.bot.goals.len() <= 256, "bot spec");
        for goal in &self.bot.goals {
            let ok = match *goal {
                Goal::MoveTo { at, within } => Vec3::from(at).is_finite() && within.is_finite() && within > 0.,
                Goal::Engage { guard, range, swing, damage, seconds } => guard < self.guards.len()
                    && range.is_finite() && range > 0. && swing.is_finite() && swing >= STEP
                    && (0. ..=1000.).contains(&damage) && seconds.is_finite() && seconds > 0.,
                Goal::Wait { seconds } => seconds >= 0. && seconds.is_finite(),
            };
            ensure!(ok, "invalid bot goal {goal:?}");
        }
        Ok(())
    }

    /// Ordered, typed fields serialized by schema, independent of manifest JSON key order
    /// and presentation-only pins. Include the run length and every behavioral input.
    fn fingerprint(&self) -> Result<String> {
        let bytes = serde_json::to_vec(&(
            "lg-tier-2-manifest-v2", self.version, &self.name, self.seed, self.steps,
            self.ai_server_clock, &self.arena, &self.guards, &self.mover, &self.bot,
        ))?;
        Ok(super::sha256_hex(&bytes))
    }

    fn cadence(&self) -> Cadence {
        if self.ai_server_clock { Cadence::Server } else { Cadence::Step }
    }

    fn world(&self) -> World {
        let boxes: Vec<_> = self.arena.boxes.iter().map(|[a, b]| (Vec3::from(*a), Vec3::from(*b))).collect();
        let mut world = World::fixture(&boxes);
        world.set_body_rule(BodyRule { solid: true, tops: true });
        world
    }
}

/// Constant clip timings for every guard model: no retail asset needed.
struct FixtureRig;
impl crate::ant::Timing for FixtureRig {
    fn duration(&self, _: &str, _: &str) -> f32 {
        1.25
    }
    fn frame(&self, _: &str, _: &str) -> f32 {
        0.05
    }
    fn speed(&self, _: &str, _: &str) -> f32 {
        150.
    }
}
impl crate::clockwork::Rig for FixtureRig {
    fn tag(&self, _: &str, _: f32, _: &str) -> crate::skeletal::Transform {
        crate::skeletal::Transform { translation: vec3(30., 0., 70.), rotation: Quat::IDENTITY }
    }
}
impl cards::Rig for FixtureRig {
    fn sever(&self) -> Option<&crate::dismember::Recipe> {
        None
    }
}

fn timing() -> combat::Timing {
    combat::Timing { sever: None, alert: 0.3.into(), attack: 0.8.into(), hit: 0.4.into(), pain: 0.3.into(), death: 1. }
}

/// SplitMix64: tiny, stable across crate versions, serializable as one word.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// Uniform in [-1, 1).
    fn signed(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 23) as f32 - 1.
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "actor", rename_all = "snake_case")]
pub(crate) enum Actor {
    Card(Box<cards::Guard>),
    Combat(Box<combat::Guard>),
}

impl Actor {
    fn feet(&self) -> Vec3 {
        match self {
            Actor::Card(g) => g.feet,
            Actor::Combat(g) => g.feet,
        }
    }
    fn alive(&self) -> bool {
        match self {
            Actor::Card(g) => g.health > 0.,
            Actor::Combat(g) => g.health > 0.,
        }
    }
    fn target(&self, id: usize) -> combat::Target {
        match self {
            Actor::Card(g) => g.target(id),
            Actor::Combat(g) => g.target_for_rule(id, true),
        }
    }
    fn hit(&mut self, hit: Hit, cadence: Cadence) -> Option<&'static str> {
        match self {
            Actor::Card(g) => g.hit_cadence(hit, cadence),
            Actor::Combat(g) => g.hit_cadence(hit, cadence),
        }
    }

    fn kind(&self) -> GuardKind {
        match self {
            Actor::Card(g) if g.kind == cards::Kind::Heart => GuardKind::Heart,
            Actor::Card(_) => GuardKind::Spade,
            Actor::Combat(g) if g.ranged => GuardKind::Diamond,
            Actor::Combat(_) => GuardKind::Club,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bot {
    pub feet: Vec3,
    pub health: f32,
    pub goal: usize,
    pub goal_time: f32,
    pub swing: f32,
    pub strafe: f32,
    pub dealt: f32,
    pub blocked: u32,
}

/// Whole arena state at a step boundary. The world rebuilds from the manifest.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub version: u32,
    pub fixture: String,
    pub fingerprint: String,
    pub step: u32,
    pub rng: Rng,
    pub bot: Bot,
    pub guards: Vec<Actor>,
    mover_position: Option<f32>,
    /// Running digest of steps `0..step`.
    pub chain: String,
}

impl Snapshot {
    fn fresh(m: &Manifest) -> Result<Self> {
        let guards = m.guards.iter().enumerate().map(|(i, g)| {
            let feet = Vec3::from(g.feet);
            match g.kind {
                GuardKind::Heart | GuardKind::Spade => {
                    let kind = if g.kind == GuardKind::Heart { cards::Kind::Heart } else { cards::Kind::Spade };
                    let seed = (m.seed as usize).wrapping_add(i * 7919);
                    Actor::Card(Box::new(cards::Guard::new(kind, feet, g.yaw, 1., seed)))
                }
                GuardKind::Club => Actor::Combat(Box::new(combat::Guard::new(feet, g.yaw, 1.))),
                GuardKind::Diamond => Actor::Combat(Box::new(combat::Guard::diamond(feet, g.yaw, 1.))),
            }
        }).collect();
        Ok(Self {
            version: SNAPSHOT_VERSION,
            fixture: m.name.clone(),
            fingerprint: m.fingerprint()?,
            step: 0,
            rng: Rng(m.seed),
            bot: Bot { feet: Vec3::from(m.bot.feet), health: BOT_HEALTH, goal: 0, goal_time: 0., swing: 0.,
                strafe: 0., dealt: 0., blocked: 0 },
            guards,
            mover_position: m.mover.as_ref().map(|_| 0.),
            chain: String::new(),
        })
    }

    #[cfg_attr(not(test), allow(dead_code))] // Resume support; the CLI always starts fresh.
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn decode(m: &Manifest, bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= super::MAX_SNAPSHOT_BYTES, "snapshot byte limit");
        m.validate()?;
        let s: Self = serde_json::from_slice(bytes)?;
        s.validate(m)?;
        Ok(s)
    }

    fn validate(&self, m: &Manifest) -> Result<()> {
        ensure!(self.version == SNAPSHOT_VERSION, "snapshot version {}, expected {SNAPSHOT_VERSION}", self.version);
        ensure!(self.fixture == m.name && self.fingerprint == m.fingerprint()? && self.step <= m.steps,
            "snapshot belongs to another fixture or run");
        ensure!(self.guards.len() == m.guards.len() && self.bot.goal <= m.bot.goals.len(), "snapshot shape");
        let valid_chain = if self.step == 0 { self.chain.is_empty() } else { digest_text(&self.chain) };
        let b = &self.bot;
        ensure!(valid_chain && b.feet.is_finite() && (0. ..=BOT_HEALTH).contains(&b.health)
            && [b.goal_time, b.swing, b.dealt].into_iter().all(|v| v.is_finite() && v >= 0.)
            && (-0.35..=0.35).contains(&b.strafe), "snapshot bot or chain");
        ensure!(self.mover_position.is_some() == m.mover.is_some()
            && self.mover_position.is_none_or(|position| (0. ..=1.).contains(&position)),
            "snapshot mover position");
        for (g, spec) in self.guards.iter().zip(&m.guards) {
            ensure!(g.kind() == spec.kind, "snapshot guard kind changed");
            match g {
                Actor::Card(g) => g.validate()?,
                Actor::Combat(g) => g.validate_save()?,
            }
        }
        Ok(())
    }
}

/// Time source for subclocks. Tests use [`CountingClock`] so reports are deterministic.
pub(crate) trait Clock {
    fn now_ns(&mut self) -> u64;
}

pub(crate) struct WallClock(std::time::Instant);
impl Default for WallClock {
    fn default() -> Self {
        Self(std::time::Instant::now())
    }
}
impl Clock for WallClock {
    fn now_ns(&mut self) -> u64 {
        self.0.elapsed().as_nanos() as u64
    }
}

/// Advances a fixed amount per read.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct CountingClock {
    pub now: u64,
}
#[cfg(test)]
impl Clock for CountingClock {
    fn now_ns(&mut self) -> u64 {
        self.now += 1000;
        self.now
    }
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub(crate) struct Subclock {
    pub samples: usize,
    pub total_us: f64,
    pub p50_us: f64,
    pub p95_us: f64,
    pub p99_us: f64,
    pub max_us: f64,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub(crate) struct Tail {
    pub step: u32,
    pub total_us: f64,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub(crate) struct Report {
    pub tier: &'static str,
    pub name: String,
    pub seed: u64,
    pub steps: u32,
    pub ai_server_clock: bool,
    pub subclocks: BTreeMap<&'static str, Subclock>,
    /// The slowest steps by summed subclock time, slowest first.
    pub tails: Vec<Tail>,
    pub bot_health: f32,
    pub bot_dealt: f32,
    pub guards_alive: usize,
    pub digest: String,
}

/// The live arena: rebuilt world plus a [`Snapshot`] it advances.
pub(crate) struct Fixture<'a> {
    manifest: &'a Manifest,
    world: World,
    nav: NavSweepCache,
    cadence: Cadence,
    pub state: Snapshot,
    samples: [Vec<u32>; 5],
    totals: Vec<(u32, u64)>,
}

impl<'a> Fixture<'a> {
    pub(crate) fn new(manifest: &'a Manifest) -> Result<Self> {
        manifest.validate()?;
        Self::resume(manifest, Snapshot::fresh(manifest)?)
    }

    pub(crate) fn resume(manifest: &'a Manifest, state: Snapshot) -> Result<Self> {
        manifest.validate()?;
        state.validate(manifest)?;
        let mut fixture = Self {
            manifest,
            world: manifest.world(),
            nav: NavSweepCache::default(),
            cadence: manifest.cadence(),
            state,
            samples: Default::default(),
            totals: Vec::new(),
        };
        fixture.place_mover();
        Ok(fixture)
    }

    fn mover_box(&self, position: f32) -> Option<(Vec3, Vec3)> {
        let m = self.manifest.mover.as_ref()?;
        let offset = Vec3::from(m.travel) * position;
        Some((Vec3::from(m.min) + offset, Vec3::from(m.max) + offset))
    }

    fn place_mover(&mut self) {
        if let Some((min, max)) = self.state.mover_position.and_then(|position| self.mover_box(position)) {
            self.world.set_dynamic(vec![Collider::box_bounds(min, max)]);
        }
    }

    fn bot_trace(&self, start: Vec3, end: Vec3) -> Trace {
        let _scope = self.world.player_body_scope();
        self.world.body_trace(start, end)
    }

    fn advance_mover(&mut self) -> Option<((Vec3, Vec3), Trace)> {
        let position = self.state.mover_position?;
        let spec = self.manifest.mover.as_ref()?;
        let now = self.mover_box(position)?;
        let phase = ((self.state.step + 1) as f32 * STEP / spec.period).fract();
        let desired = 1. - (2. * phase - 1.).abs();
        let delta = Vec3::from(spec.travel) * (desired - position);
        // Exclude the old hull, sweep against static geometry and live bodies,
        // then publish and save the actual position for the next sweep or resume.
        self.world.set_dynamic(Vec::new());
        let center = (now.0 + now.1) * 0.5;
        let half = (now.1 - now.0) * 0.5;
        let tr = {
            let _scope = self.world.body_mover_scope(MOVER_ID);
            self.world.mover_sweep(center, center + delta, half)
        };
        let reached = if tr.start_solid || tr.all_solid {
            position
        } else if tr.fraction >= 1. {
            desired
        } else {
            position + (desired - position) * tr.fraction
        };
        let bounds = self.mover_box(reached)?;
        self.state.mover_position = Some(reached);
        self.world.set_dynamic(vec![Collider::box_bounds(bounds.0, bounds.1)]);
        Some((bounds, tr))
    }

    fn goal_point(&self) -> Option<Vec3> {
        match self.manifest.bot.goals.get(self.state.bot.goal)? {
            Goal::MoveTo { at, .. } => Some(Vec3::from(*at)),
            Goal::Engage { guard, .. } => Some(self.state.guards[*guard].feet()),
            Goal::Wait { .. } => None,
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.state.step >= self.manifest.steps
    }

    /// One fixed step with every stage timed; folds the step's state into the digest chain.
    pub(crate) fn step(&mut self, clock: &mut impl Clock) {
        let mut lap = [0u32; 5];
        let mut mark = clock.now_ns();
        let mut tick = |slot: usize, clock: &mut dyn Clock| {
            let now = clock.now_ns();
            lap[slot] = now.saturating_sub(mark).min(u64::from(u32::MAX)) as u32;
            mark = now;
        };

        // body_queries
        let feet = self.state.bot.feet;
        let bodies: Vec<_> = self.state.guards.iter().enumerate().filter(|(_, g)| g.alive())
            .map(|(i, g)| BodyObstacle::from_target(g.target(i + 1)))
            .chain(std::iter::once(BodyObstacle::alice(feet))).collect();
        self.world.set_actor_bodies(bodies);
        let mut crowd = 0u32;
        for g in self.state.guards.iter().filter(|g| g.alive()) {
            let to = g.feet() - feet;
            let reach = to.truncate().length().min(BOT_SPEED * 0.5);
            let dir = to.truncate().normalize_or_zero().extend(0.);
            crowd += u32::from(self.bot_trace(feet, feet + dir * reach).fraction < 1.);
        }
        tick(4, clock);

        // nav
        let goal = self.goal_point();
        let eye = feet + Vec3::Z * EYE;
        let mut heading = Vec3::ZERO;
        if let Some(goal) = goal {
            let to = (goal - feet).truncate();
            let base = to.y.atan2(to.x);
            let mut best = (f32::MIN, Vec3::ZERO);
            for k in [0., -0.5, 0.5, -1.0, 1.0] {
                let dir = vec3((base + k).cos(), (base + k).sin(), 0.);
                let probe = eye + dir * 96.;
                let clear = self.world.actor_sweep_with_navigation(eye, probe, Vec3::splat(8.), Some(&mut self.nav))
                    .fraction;
                let score = clear * 2. - f32::abs(k);
                if score > best.0 {
                    best = (score, dir);
                }
            }
            heading = best.1;
        }
        tick(3, clock);

        // movers
        let mover = self.advance_mover();
        tick(2, clock);

        // collision
        let bot = &mut self.state.bot;
        let mut out_of_reach = true;
        if let Some(Goal::Engage { guard, range, .. }) = self.manifest.bot.goals.get(bot.goal) {
            out_of_reach = self.state.guards[*guard].feet().truncate().distance(feet.truncate()) > *range;
        }
        if heading != Vec3::ZERO && out_of_reach && bot.health > 0. {
            if (self.state.step % 60) == 0 {
                bot.strafe = self.state.rng.signed() * 0.35;
            }
            let side = vec3(-heading.y, heading.x, 0.) * bot.strafe;
            let delta = (heading + side).normalize_or_zero() * BOT_SPEED * STEP;
            let _scope = self.world.player_body_scope();
            let mut at = feet;
            for axis in [delta, vec3(delta.x, 0., 0.), vec3(0., delta.y, 0.)] {
                let t = self.world.body_trace(at, at + axis);
                if t.fraction > 0. && !t.start_solid {
                    at += axis * t.fraction;
                    break;
                }
            }
            bot.blocked += u32::from(at == feet);
            bot.feet = at;
        }
        self.world.sync_actor_body(crate::dice::ALICE, Some(BodyObstacle::alice(bot.feet)));
        tick(1, clock);

        // encounters
        let bot = self.state.bot.clone();
        let eye = bot.feet + Vec3::Z * EYE;
        let mut damage = 0.;
        let mut feedback = Vec::with_capacity(self.state.guards.len());
        for (i, g) in self.state.guards.iter_mut().enumerate() {
            let id = i + 1;
            let scope = self.world.body_mover_scope(id);
            let mut out = Feedback::default();
            match g {
                Actor::Card(g) => {
                    g.notarget = bot.health <= 0.;
                    g.step_fixture(&self.world, eye, &FixtureRig, &mut out, Some(&mut self.nav), self.cadence);
                }
                Actor::Combat(g) => {
                    g.notarget = bot.health <= 0.;
                    out = g.advance_cadence(STEP, &self.world, eye, bot.feet, timing(), self.cadence);
                }
            }
            drop(scope);
            self.world.sync_target_body(id, || g.alive().then(|| g.target(id)));
            damage += out.damage;
            feedback.push(out);
        }
        if let Some((guard, sound)) = self.strike() {
            feedback[guard].sounds.push(sound);
        }
        tick(0, clock);

        let bot = &mut self.state.bot;
        bot.health = (bot.health - damage).max(0.);
        self.state.step += 1;
        let mut h = Sha256::new();
        h.update(DIGEST_VERSION);
        hash_bytes(&mut h, self.state.fingerprint.as_bytes());
        hash_bytes(&mut h, self.state.chain.as_bytes());
        h.update(self.state.step.to_le_bytes());
        h.update(self.state.rng.0.to_le_bytes());
        hash_bytes(&mut h, &serde_json::to_vec(&self.state.guards).unwrap());
        hash_bytes(&mut h, &serde_json::to_vec(&self.state.bot).unwrap());
        hash_len(&mut h, feedback.len());
        for out in &feedback { hash_feedback(&mut h, out); }
        h.update(crowd.to_le_bytes());
        h.update([u8::from(mover.is_some())]);
        if let Some(((min, max), sweep)) = mover {
            for at in [(min + max) * 0.5, min, max] { hash_vec(&mut h, at); }
            h.update(self.state.mover_position.unwrap().to_bits().to_le_bytes());
            h.update(sweep.fraction.to_bits().to_le_bytes());
            h.update([u8::from(sweep.start_solid), u8::from(sweep.all_solid)]);
        }
        self.state.chain = format!("{:x}", h.finalize());

        for (slot, ns) in lap.iter().enumerate() {
            self.samples[slot].push(*ns);
        }
        self.totals.push((self.state.step - 1, lap.iter().map(|n| u64::from(*n)).sum()));
    }

    /// Advance the goal script and land the bot's swing.
    fn strike(&mut self) -> Option<(usize, &'static str)> {
        let goals = &self.manifest.bot.goals;
        let bot = &mut self.state.bot;
        if bot.health <= 0. {
            return None;
        }
        let mut sound = None;
        bot.goal_time += STEP;
        bot.swing = (bot.swing - STEP).max(0.);
        let goal = goals.get(bot.goal)?;
        let finished = match *goal {
            Goal::MoveTo { at, within } => bot.feet.truncate().distance(Vec3::from(at).truncate()) <= within,
            Goal::Wait { seconds } => bot.goal_time >= seconds,
            Goal::Engage { guard, range, swing, damage, seconds } => {
                let g = &mut self.state.guards[guard];
                if g.alive() && bot.swing <= 0. && g.feet().truncate().distance(bot.feet.truncate()) <= range + 8. {
                    let roll = 0.85 + 0.15 * self.state.rng.signed().abs();
                    let push = (g.feet() - bot.feet).truncate().normalize_or_zero().extend(0.) * 30.;
                    let hit = Hit { id: guard + 1, damage: damage * roll, kind: DamageKind::Other, knockback: push };
                    sound = g.hit(hit, self.cadence).map(|name| (guard, name));
                    bot.dealt += damage * roll;
                    bot.swing = swing;
                }
                !g.alive() || bot.goal_time >= seconds
            }
        };
        if finished {
            bot.goal += 1;
            bot.goal_time = 0.;
            bot.swing = 0.;
        }
        sound
    }

    pub(crate) fn report(&self) -> Report {
        fn pct(sorted: &[u32], p: f64) -> f64 {
            if sorted.is_empty() {
                return 0.;
            }
            let at = ((sorted.len() - 1) as f64 * p).round() as usize;
            f64::from(sorted[at]) / 1000.
        }
        let subclocks = SUBCLOCKS.iter().zip(&self.samples).map(|(name, samples)| {
            let mut sorted = samples.clone();
            sorted.sort_unstable();
            (*name, Subclock {
                samples: sorted.len(),
                total_us: sorted.iter().map(|n| f64::from(*n)).sum::<f64>() / 1000.,
                p50_us: pct(&sorted, 0.5),
                p95_us: pct(&sorted, 0.95),
                p99_us: pct(&sorted, 0.99),
                max_us: sorted.last().map_or(0., |n| f64::from(*n) / 1000.),
            })
        }).collect();
        let mut tails = self.totals.clone();
        tails.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        tails.truncate(8);
        Report {
            tier: "live_sim",
            name: self.manifest.name.clone(),
            seed: self.manifest.seed,
            steps: self.state.step,
            ai_server_clock: self.manifest.ai_server_clock,
            subclocks,
            tails: tails.into_iter().map(|(step, ns)| Tail { step, total_us: ns as f64 / 1000. }).collect(),
            bot_health: self.state.bot.health,
            bot_dealt: self.state.bot.dealt,
            guards_alive: self.state.guards.iter().filter(|g| g.alive()).count(),
            digest: self.state.chain.clone(),
        }
    }
}

fn hash_len(h: &mut Sha256, n: usize) {
    h.update((n as u64).to_le_bytes());
}

fn hash_vec(h: &mut Sha256, at: Vec3) {
    for v in at.to_array() { h.update(v.to_bits().to_le_bytes()); }
}

fn damage_code(kind: DamageKind) -> u8 {
    match kind {
        DamageKind::Other => 0,
        DamageKind::Blunderbuss => 1,
        DamageKind::EyeStaff => 2,
        DamageKind::Knife => 3,
        DamageKind::Cards => 4,
        DamageKind::Electric => 5,
        DamageKind::Poison => 6,
        DamageKind::Acid => 7,
        DamageKind::Impale => 8,
        DamageKind::Fire => 9,
        DamageKind::FireSword => 10,
        DamageKind::Ice => 11,
        DamageKind::Jacks => 12,
        DamageKind::DemonMelee => 13,
        DamageKind::DemonElectric => 14,
        DamageKind::DemonFire => 15,
        DamageKind::DemonIce => 16,
        DamageKind::OnFire => 17,
    }
}

/// Encode feedback in field order using explicit counts and length-framed names.
fn hash_feedback(h: &mut Sha256, out: &Feedback) {
    for v in [out.will_drain, out.damage] { h.update(v.to_bits().to_le_bytes()); }
    hash_vec(h, out.impulse);
    for hits in [&out.summon_hits, &out.actor_hits, &out.player_hits] {
        hash_len(h, hits.len());
        for hit in hits {
            h.update((hit.id as u64).to_le_bytes());
            h.update(hit.damage.to_bits().to_le_bytes());
            h.update([damage_code(hit.kind)]);
            hash_vec(h, hit.knockback);
        }
    }
    hash_len(h, out.cue_sounds.len());
    for (name, at) in &out.cue_sounds {
        hash_bytes(h, name.as_bytes());
        hash_vec(h, *at);
    }
    hash_len(h, out.sounds.len());
    for name in &out.sounds { hash_bytes(h, name.as_bytes()); }
    hash_len(h, out.spatial_sounds.len());
    for (name, at) in &out.spatial_sounds {
        hash_bytes(h, name.as_bytes());
        hash_vec(h, *at);
    }
}

/// Run a fixture from its first step to the end and check `expect_digest`.
pub(crate) fn run(manifest: &Manifest, clock: &mut impl Clock) -> Result<Report> {
    let mut fixture = Fixture::new(manifest)?;
    while !fixture.done() {
        fixture.step(clock);
    }
    let report = fixture.report();
    if let Some(expect) = &manifest.expect_digest {
        ensure!(*expect == report.digest, "fixture {} digest {} but expected {expect}", manifest.name, report.digest);
    }
    Ok(report)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_fixture_tier2_sweeps_use_live_bodies_without_hitting_the_mover_itself() {
        let mut m = crate::bench_fixture::tests::arena(2, 120, true);
        m.bot.feet = [0.; 3];
        m.guards.truncate(1);
        m.bot.goals.clear();
        m.guards[0].feet = [90., 0., 0.];
        m.mover = Some(MoverSpec { min: [20., -10., 66.], max: [40., 10., 76.],
            travel: [3000., 0., 0.], period: 1. });
        let mut f = Fixture::new(&m).unwrap();
        let start = Vec3::Z * 0.1;
        let end = start + Vec3::X * 170.;
        let id = 1;
        let guard = f.state.guards[0].target(id);
        f.world.set_actor_bodies([BodyObstacle::alice(start)]);
        assert_eq!(f.bot_trace(start, end).fraction, 1.);
        f.world.sync_target_body(id, || Some(guard));
        assert!(f.bot_trace(start, end).fraction < 1.);
        let (stopped, blocked) = f.advance_mover().unwrap();
        assert!(!blocked.start_solid && blocked.fraction < 1., "guard must block the mover");
        assert!(stopped.1.x < 90., "blocked platform must not publish the scripted destination");
        assert_eq!(f.mover_box(f.state.mover_position.unwrap()).unwrap(), stopped);
        let mut f = Fixture::resume(&m, Snapshot::decode(&m, &f.state.encode().unwrap()).unwrap()).unwrap();
        assert_eq!(f.mover_box(f.state.mover_position.unwrap()).unwrap(), stopped);
        f.world.set_actor_bodies([]);
        let (bounds, clear) = f.advance_mover().unwrap();
        assert!(!clear.start_solid && clear.fraction == 1., "isolated mover cannot hit itself");
        assert_eq!(bounds, f.mover_box(1. - (2. * STEP - 1.).abs()).unwrap());
    }

    #[test]
    fn bench_fixture_bot_slide_cannot_walk_through_a_live_guard() {
        let mut m = crate::bench_fixture::tests::arena(2, 120, true);
        m.bot.feet = [0., 0., 0.1];
        m.guards.truncate(1);
        m.guards[0].feet = [75., 0., 0.1];
        m.guards[0].yaw = std::f32::consts::PI;
        m.bot.goals = vec![Goal::MoveTo { at: [170., 0., 0.1], within: 1. }];
        m.mover = None;
        let mut live = Fixture::new(&m).unwrap();
        let mut clear = Fixture::new(&m).unwrap();
        let Actor::Card(g) = &mut clear.state.guards[0] else { panic!("expected Heart") };
        g.health = 0.;
        let mut clock = CountingClock::default();
        for _ in 0..60 {
            // Hold the blocking body steady independently of its AI.
            let Actor::Card(g) = &mut live.state.guards[0] else { panic!("expected Heart") };
            g.feet = Vec3::from(m.guards[0].feet);
            g.set(cards::Phase::Pain);
            live.state.bot.strafe = 0.;
            clear.state.bot.strafe = 0.;
            live.step(&mut clock);
            clear.step(&mut clock);
        }
        let guard = BodyObstacle::from_target(live.state.guards[0].target(1));
        let bot = BodyObstacle::alice(live.state.bot.feet);
        assert!(live.state.bot.feet.x > 0. && bot.max.x <= guard.min.x + 0.001,
            "the bot's body crossed the guard: bot={:?}, guard={:?}", bot.max, guard.min);
        assert!(clear.state.bot.feet.x > guard.max.x, "unobstructed control did not pass the guard");
    }

    #[test]
    fn bench_fixture_rejects_mover_center_and_extent_overflow() {
        let mut m = crate::bench_fixture::tests::arena(2, 120, true);
        for (min, max, travel) in [
            (f32::MAX * 0.6, f32::MAX * 0.8, 0.),
            (-f32::MAX, f32::MAX, 0.),
            (0., f32::MAX * 0.1, f32::MAX * 0.6),
        ] {
            m.mover = Some(MoverSpec { min: [min, 0., 0.], max: [max, 1., 1.],
                travel: [travel, 0., 0.], period: 1. });
            assert!(m.validate().is_err(), "{min} {max} {travel}");
        }
    }

    #[test]
    fn bench_fixture_tier2_feedback_frames_adjacent_names() {
        let digest = |out| {
            let mut h = Sha256::new();
            hash_feedback(&mut h, &out);
            h.finalize()
        };
        let a = Feedback { sounds: vec!["ab", "c"], ..Default::default() };
        let b = Feedback { sounds: vec!["a", "bc"], ..Default::default() };
        assert_ne!(digest(a), digest(b));
    }
}
