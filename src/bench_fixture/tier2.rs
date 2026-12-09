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
use super::{Digest, Sha256};
use crate::{
    cards,
    collision::{BodyObstacle, Collider, NavSweepCache, World},
    combat::{self, DamageKind, Feedback, Hit},
    server_clock::Cadence,
};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
use std::collections::BTreeMap;

pub(crate) const VERSION: u32 = 1;
pub(crate) const SNAPSHOT_VERSION: u32 = 1;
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
        ensure!(self.version == VERSION, "tier 2 manifest version {}", self.version);
        ensure!((1..=1_000_000).contains(&self.steps), "steps must be 1..=1000000");
        ensure!(!self.arena.boxes.is_empty() && self.arena.boxes.len() <= 4096, "arena needs 1..=4096 boxes");
        for [min, max] in &self.arena.boxes {
            let (min, max) = (Vec3::from(*min), Vec3::from(*max));
            ensure!(min.is_finite() && max.is_finite() && min.cmplt(max).all(), "arena box must be finite, min < max");
        }
        ensure!((1..=64).contains(&self.guards.len()), "fixture needs 1..=64 guards");
        ensure!(self.guards.iter().all(|g| Vec3::from(g.feet).is_finite() && g.yaw.is_finite()), "guard placement");
        if let Some(m) = &self.mover {
            ensure!(Vec3::from(m.min).cmplt(Vec3::from(m.max)).all() && Vec3::from(m.travel).is_finite()
                && m.period.is_finite() && m.period >= 0.1, "mover box, travel or period");
        }
        ensure!(Vec3::from(self.bot.feet).is_finite() && self.bot.goals.len() <= 256, "bot spec");
        for goal in &self.bot.goals {
            let ok = match *goal {
                Goal::MoveTo { at, within } => Vec3::from(at).is_finite() && within > 0.,
                Goal::Engage { guard, range, swing, damage, seconds } => guard < self.guards.len()
                    && range > 0. && swing >= STEP && (0. ..=1000.).contains(&damage) && seconds > 0.,
                Goal::Wait { seconds } => seconds >= 0. && seconds.is_finite(),
            };
            ensure!(ok, "invalid bot goal {goal:?}");
        }
        Ok(())
    }

    fn cadence(&self) -> Cadence {
        if self.ai_server_clock { Cadence::Server } else { Cadence::Step }
    }

    fn world(&self) -> World {
        let boxes: Vec<_> = self.arena.boxes.iter().map(|[a, b]| (Vec3::from(*a), Vec3::from(*b))).collect();
        World::fixture(&boxes)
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
    combat::Timing { sever: None, alert: 0.3, attack: 0.8, hit: 0.4, pain: 0.3, death: 1. }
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
            Actor::Combat(g) => g.target(id),
        }
    }
    fn hit(&mut self, hit: Hit) {
        match self {
            Actor::Card(g) => {
                g.hit(hit);
            }
            Actor::Combat(g) => {
                g.hit(hit);
            }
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
    pub step: u32,
    pub rng: Rng,
    pub bot: Bot,
    pub guards: Vec<Actor>,
    /// Running digest of steps `0..step`.
    pub chain: String,
}

impl Snapshot {
    pub(crate) fn fresh(m: &Manifest) -> Self {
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
        Self {
            version: SNAPSHOT_VERSION,
            fixture: m.name.clone(),
            step: 0,
            rng: Rng(m.seed),
            bot: Bot { feet: Vec3::from(m.bot.feet), health: BOT_HEALTH, goal: 0, goal_time: 0., swing: 0.,
                strafe: 0., dealt: 0., blocked: 0 },
            guards,
            chain: String::new(),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))] // Resume support; the CLI always starts fresh.
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn decode(m: &Manifest, bytes: &[u8]) -> Result<Self> {
        let s: Self = serde_json::from_slice(bytes)?;
        ensure!(s.version == SNAPSHOT_VERSION, "snapshot version {}, expected {SNAPSHOT_VERSION}", s.version);
        ensure!(s.fixture == m.name && s.step <= m.steps, "snapshot belongs to another fixture or run");
        ensure!(s.guards.len() == m.guards.len() && s.bot.goal <= m.bot.goals.len(), "snapshot shape");
        ensure!(s.bot.feet.is_finite() && s.chain.len() <= 64, "snapshot bot or chain");
        for g in &s.guards {
            match g {
                Actor::Card(g) => g.validate()?,
                Actor::Combat(g) => g.validate_save()?,
            }
        }
        Ok(s)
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
        Self::resume(manifest, Snapshot::fresh(manifest))
    }

    pub(crate) fn resume(manifest: &'a Manifest, state: Snapshot) -> Result<Self> {
        manifest.validate()?;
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

    fn mover_box(&self, step: u32) -> Option<(Vec3, Vec3)> {
        let m = self.manifest.mover.as_ref()?;
        let phase = (step as f32 * STEP / m.period).fract();
        let along = 1. - (2. * phase - 1.).abs();
        let offset = Vec3::from(m.travel) * along;
        Some((Vec3::from(m.min) + offset, Vec3::from(m.max) + offset))
    }

    fn place_mover(&mut self) {
        if let Some((min, max)) = self.mover_box(self.state.step) {
            self.world.set_dynamic(vec![Collider::box_bounds(min, max)]);
        }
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
            crowd += u32::from(self.world.body_trace(feet, feet + dir * reach).fraction < 1.);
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
        let rider = self.mover_box(self.state.step + 1).zip(self.mover_box(self.state.step)).map(|(next, now)| {
            self.world.set_dynamic(vec![Collider::box_bounds(next.0, next.1)]);
            let center = (now.0 + now.1) * 0.5;
            let half = (now.1 - now.0) * 0.5;
            self.world.mover_sweep(center, center + (next.0 - now.0), half).fraction
        });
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
        tick(1, clock);

        // encounters
        let bot = self.state.bot.clone();
        let eye = bot.feet + Vec3::Z * EYE;
        let mut damage = 0.;
        let mut feedback = Vec::with_capacity(self.state.guards.len());
        for g in &mut self.state.guards {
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
            damage += out.damage;
            feedback.push(out);
        }
        self.strike();
        tick(0, clock);

        let bot = &mut self.state.bot;
        bot.health = (bot.health - damage).max(0.);
        self.state.step += 1;
        let mut h = Sha256::new();
        h.update(self.state.chain.as_bytes());
        h.update(serde_json::to_vec(&self.state.guards).unwrap());
        h.update(serde_json::to_vec(&self.state.bot).unwrap());
        for out in &feedback {
            hash_feedback(&mut h, out);
        }
        h.update(crowd.to_le_bytes());
        h.update(rider.unwrap_or(-1.).to_bits().to_le_bytes());
        self.state.chain = format!("{:x}", h.finalize());

        for (slot, ns) in lap.iter().enumerate() {
            self.samples[slot].push(*ns);
        }
        self.totals.push((self.state.step - 1, lap.iter().map(|n| u64::from(*n)).sum()));
    }

    /// Advance the goal script and land the bot's swing.
    fn strike(&mut self) {
        let goals = &self.manifest.bot.goals;
        let bot = &mut self.state.bot;
        if bot.health <= 0. {
            return;
        }
        bot.goal_time += STEP;
        bot.swing = (bot.swing - STEP).max(0.);
        let Some(goal) = goals.get(bot.goal) else { return };
        let finished = match *goal {
            Goal::MoveTo { at, within } => bot.feet.truncate().distance(Vec3::from(at).truncate()) <= within,
            Goal::Wait { seconds } => bot.goal_time >= seconds,
            Goal::Engage { guard, range, swing, damage, seconds } => {
                let g = &mut self.state.guards[guard];
                if g.alive() && bot.swing <= 0. && g.feet().truncate().distance(bot.feet.truncate()) <= range + 8. {
                    let roll = 0.85 + 0.15 * self.state.rng.signed().abs();
                    let push = (g.feet() - bot.feet).truncate().normalize_or_zero().extend(0.) * 30.;
                    g.hit(Hit { id: crate::dice::ALICE, damage: damage * roll, kind: DamageKind::Other, knockback: push });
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

/// `Feedback` serializes only in test and probe builds, so hash its fields directly.
fn hash_feedback(h: &mut Sha256, out: &Feedback) {
    for v in [out.will_drain, out.damage, out.impulse.x, out.impulse.y, out.impulse.z] {
        h.update(v.to_bits().to_le_bytes());
    }
    let hits = |h: &mut Sha256, hits: &[Hit]| {
        h.update((hits.len() as u32).to_le_bytes());
        for hit in hits {
            h.update(format!("{hit:?}").as_bytes());
        }
    };
    hits(h, &out.summon_hits);
    hits(h, &out.actor_hits);
    hits(h, &out.player_hits);
    h.update((out.cue_sounds.len() as u32).to_le_bytes());
    for (name, at) in &out.cue_sounds {
        h.update(name.as_bytes());
        h.update(format!("{at:?}").as_bytes());
    }
    for name in &out.sounds {
        h.update(name.as_bytes());
    }
    for (name, at) in &out.spatial_sounds {
        h.update(name.as_bytes());
        h.update(format!("{at:?}").as_bytes());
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
