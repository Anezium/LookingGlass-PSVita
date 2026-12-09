//! Bounded card-guard encounters and swept weapon contacts; no original AI executes.
use crate::collision::{NpcGround, World};
use macroquad::prelude::*;
pub(crate) mod navigation;
pub(crate) mod pain;
pub(crate) mod perception;
pub(crate) mod projectile;

pub(crate) type TargetId = usize;

#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub id: TargetId,
    pub center: Vec3,
    pub half: Vec3,
}
#[derive(Clone, Copy, Debug)]
#[cfg_attr(any(test, all(feature="sim_maps_probe", not(target_os="vita"))), derive(serde::Serialize))]
pub struct Hit {
    pub id: usize,
    pub damage: f32,
    pub kind: DamageKind,
    /// Authored knockback amount along the impact direction, before target mass.
    pub knockback: Vec3,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DamageKind {
    Other,
    Blunderbuss,
    EyeStaff,
    Knife,
    Cards,
    Electric,
    Poison,
    Acid,
    Impale,
    Fire,
    FireSword,
    Ice,
    Jacks,
    DemonMelee,
    DemonElectric,
    DemonFire,
    DemonIce,
    /// Periodic burn status, distinct from direct fire and Fire Sword damage.
    OnFire,
}
impl DamageKind {
    pub fn is_demon(self) -> bool {
        matches!(
            self,
            Self::DemonMelee | Self::DemonElectric | Self::DemonFire | Self::DemonIce
        )
    }
    pub fn means(self) -> Self {
        match self {
            Self::DemonMelee | Self::EyeStaff => Self::Other,
            Self::DemonElectric => Self::Electric,
            Self::DemonFire => Self::FireSword,
            Self::DemonIce => Self::Ice,
            k => k,
        }
    }
}
/// `com_blood`. Retail defaults it on; with it off nothing catches fire.
static BLOOD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub fn blood_enabled() -> bool {
    BLOOD.load(std::sync::atomic::Ordering::Relaxed)
}
/// The preference owner binds this to the `com_blood` setting.
#[cfg_attr(not(test), allow(dead_code))]
pub fn set_blood(on: bool) {
    BLOOD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Who a contact is credited to. Retail keeps the attacker apart from the
/// entity that delivered the damage: a summoned demon's strike is not the
/// Player's, even though Alice threw the dice. Actor and world attackers
/// join when their producers publish contacts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attacker {
    Alice,
    Summon,
}

/// The entity class that delivered a contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inflictor {
    /// A swing, bite or touch by the attacker's own body.
    Body,
    /// A launched projectile, including fragments and thrown blades.
    Projectile,
    /// Radius damage from an explosion or burst.
    Blast,
    /// Older producers that flattened the contact before this contract.
    Unknown,
}

/// C3 contact: one delivery of damage to one victim, as the attacker's
/// simulation published it. It is independent of any receiver's sound.
#[derive(Clone, Copy, Debug)]
pub struct Contact {
    pub victim: usize,
    pub attacker: Attacker,
    /// Published for the C3 consumers still to land (marks, noise, AI);
    /// no shipping receiver reads it yet.
    #[cfg_attr(not(test), allow(dead_code))]
    pub inflictor: Inflictor,
    /// Means of damage as delivered, before summon kinds collapse to means of death.
    pub kind: DamageKind,
    /// Requested amount after skill scaling, before the receiver's gates.
    pub damage: f32,
    pub knockback: Vec3,
    /// World contact point and the surface normal facing the attacker, when known.
    pub point: Option<Vec3>,
    pub normal: Option<Vec3>,
    /// BSP surface flags at the contact. Zero for a body contact, and zero
    /// until a world-contact producer publishes them.
    #[cfg_attr(not(test), allow(dead_code))]
    pub surface_flags: u32,
}
impl Contact {
    /// Alice's weapons credit demon kinds to the summon and every other kind to Alice.
    pub fn from_alice(hit: Hit, inflictor: Inflictor) -> Self {
        Self {
            victim: hit.id,
            attacker: if hit.kind.is_demon() { Attacker::Summon } else { Attacker::Alice },
            inflictor,
            kind: hit.kind,
            damage: hit.damage,
            knockback: hit.knockback,
            point: None,
            normal: None,
            surface_flags: 0,
        }
    }
    pub fn at(mut self, point: Vec3, normal: Vec3) -> Self {
        if point.is_finite() {
            self.point = Some(point);
        }
        if let Some(n) = normal.try_normalize() {
            self.normal = Some(n);
        }
        self
    }
    /// The legacy receiver input. Receivers that predate the contract take this.
    pub fn hit(&self) -> Hit {
        Hit { id: self.victim, damage: self.damage, kind: self.kind, knockback: self.knockback }
    }
}

/// What the receiver did with a contact. Acceptance and sentient pain are
/// facts of the receiver's state, never inferred from a returned sound.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HitOutcome {
    /// Health actually removed.
    pub accepted: f32,
    /// A living sentient receiver took positive damage through its pain handler.
    pub pain: bool,
    /// A shield, armour or immunity refused the damage.
    pub blocked: bool,
    pub sound: Option<&'static str>,
}
impl HitOutcome {
    /// Receivers that report only a sound: before C3 a sound meant accepted pain.
    /// Kept for controllers that have no silent or audible-but-blocked branch.
    pub fn from_sound(damage: f32, sound: Option<&'static str>) -> Self {
        Self {
            accepted: if sound.is_some() { damage } else { 0. },
            pain: sound.is_some(),
            blocked: false,
            sound,
        }
    }
    /// Health removal with a measured before/after pair.
    pub fn debit(before: f32, after: f32, sound: Option<&'static str>) -> Self {
        let accepted = (before - after).max(0.);
        Self { accepted, pain: accepted > 0., blocked: false, sound }
    }
    pub fn blocked(sound: Option<&'static str>) -> Self {
        Self { accepted: 0., pain: false, blocked: true, sound }
    }
    /// fgame `10021f20`: positive Actor pain adds a quarter of the damage to
    /// the Player attacker's combat score. Summons, blocks and refused hits add nothing.
    pub fn music_score(&self, contact: &Contact) -> f32 {
        if self.pain
            && !self.blocked
            && contact.attacker == Attacker::Alice
            && !contact.kind.is_demon()
            && contact.damage.is_finite()
            && contact.damage > 0.
        {
            contact.damage * 0.25
        } else {
            0.
        }
    }
}

/// Velocity imparted by damage, kept independently of AI steering and saved.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Recoil {
    velocity: Vec3,
}
impl Recoil {
    pub fn valid(&self) -> bool {
        self.velocity.is_finite() && self.velocity.length_squared() <= 4000_f32.powi(2)
    }
    pub fn hit(&mut self, impulse: Vec3, mass: f32) {
        if impulse.is_finite() {
            // Sentient damage: 500 * authored knockback / max(mass, 50).
            self.velocity =
                (self.velocity + impulse * (500. / mass.max(50.))).clamp_length_max(4000.);
        }
    }
    pub fn step(&mut self, dt: f32, world: &World, body: Target) -> Vec3 {
        let _category=crate::phase_census::query_category(crate::phase_census::QueryCategory::GravityRecoil);
    let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        if dt <= 0. { return Vec3::ZERO; }
        for push in &world.traversal.actor_pushes {
            if push.enabled && push.volume.touches(body.center, body.center + self.velocity * dt, body.half) {
                self.velocity += push.direction * (push.speed - self.velocity.dot(push.direction));
            }
        }
        if self.velocity.length_squared() < 0.01 {
            self.velocity = Vec3::ZERO;
            return Vec3::ZERO;
        }
        let delta = self.velocity * dt;
        let trace = world.mover_sweep(body.center, body.center + delta, body.half);
        if trace.start_solid {
            self.velocity = Vec3::ZERO;
            return Vec3::ZERO;
        }
        if trace.fraction < 1. {
            self.velocity -= trace.normal * self.velocity.dot(trace.normal).min(0.);
        }
        self.velocity *= (-6. * dt).exp();
        delta * trace.fraction
    }
}
pub struct Context<'a> {
    pub world: &'a World,
    pub targets: &'a [Target],
}
/// First contact on the actual swept segment, strictly before any solid world hit.
pub fn contact(ctx: &Context<'_>, start: Vec3, end: Vec3, radius: f32) -> Option<(usize, f32)> {
    contact_box(ctx, start, end, Vec3::splat(radius))
}
pub fn contact_box(ctx: &Context<'_>, start: Vec3, end: Vec3, half: Vec3) -> Option<(usize, f32)> {
    let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
    let candidate = ctx
        .targets
        .iter()
        .filter_map(|t| segment_box(start, end, t.center, t.half + half).map(|f| (t.id, f)))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let wall = ctx.world.shot_sweep_except(start, end, half, Some(candidate.0));
    (!wall.start_solid && candidate.1 < wall.fraction).then_some(candidate)
}
/// Radius contact is independent of the direct hit. The inner region uses the
/// native unconditional visibility gate, with a different fraction for Alice.
pub(crate) fn splash(
    ctx: &Context<'_>,
    origin: Vec3,
    direct: Option<usize>,
    radius: f32,
    damage: f32,
    impulse: f32,
    kind: DamageKind,
    out: &mut Feedback,
) {
    if radius <= 0. || damage <= 0. { return; }
    for body in ctx.targets {
        if Some(body.id) == direct { continue; }
        let delta = body.center - origin;
        let distance = delta.length();
        if distance >= radius { continue; }
        let inner = if body.id == crate::dice::ALICE { 0.25 } else { 0.5 };
        if distance >= radius * inner {
            let wall = ctx.world.shot_sweep_except(origin, body.center, Vec3::ZERO, Some(body.id));
            if wall.start_solid || wall.fraction < 1. { continue; }
        }
        let falloff = 1. - distance / radius;
        out.strike(body.id, damage * falloff, delta.normalize_or_zero() * impulse * falloff, kind);
    }
}
pub(crate) fn segment_box(start: Vec3, end: Vec3, center: Vec3, half: Vec3) -> Option<f32> {
    let delta = end - start;
    let mut near: f32 = 0.;
    let mut far: f32 = 1.;
    for i in 0..3 {
        let low = center[i] - half[i];
        let high = center[i] + half[i];
        if delta[i].abs() < 0.00001 {
            if start[i] < low || start[i] > high {
                return None;
            }
        } else {
            let a = (low - start[i]) / delta[i];
            let b = (high - start[i]) / delta[i];
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return None;
            }
        }
    }
    Some(near)
}
pub fn will_cost(weapon: usize, alternate: bool) -> f32 {
    match (weapon, alternate) {
        (0..=9, _) => crate::weapon_rules::rule(weapon, alternate, 0).cost,
        _ => 0.,
    }
}
pub fn weapon_damage(weapon: usize, alternate: bool) -> f32 {
    match (weapon, alternate) {
        (0, false) => 25.,
        (0, true) => 45.,
        (1, false) => 7.,
        (1, true) => 15., // Carrier only; each of its eight fragments deals seven.
        (2, false) => 24.,
        (2, true) => 30.,
        _ => 0.,
    }
}
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum State {
    Idle,
    Alert,
    Chase,
    Attack,
    Pain,
    Dead,
}
impl State {
    pub fn clip(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Alert => "alert1",
            Self::Chase => "walk",
            Self::Attack => "attack1",
            Self::Pain => "pain1",
            Self::Dead => "death_1",
        }
    }
    pub fn loops(self) -> bool {
        matches!(self, Self::Idle | Self::Chase)
    }
}
#[derive(Clone, Copy)]
pub struct Timing {
    pub sever: Option<&'static [crate::dismember::Recipe; 3]>,
    pub alert: crate::server_clock::ClipDeadline,
    pub attack: crate::server_clock::ClipDeadline,
    pub hit: crate::server_clock::ClipDeadline,
    pub pain: crate::server_clock::ClipDeadline,
    pub death: f32,
}
/// The target chosen by an owner for one fixed step.
pub(crate) struct GuardAim {
    pub eye: Vec3,
    pub notarget: bool,
    pub damage_alice: bool,
}

#[derive(Default)]
#[cfg_attr(any(test, all(feature="sim_maps_probe", not(target_os="vita"))), derive(serde::Serialize))]
pub struct Feedback {
    pub will_drain: f32,
    pub cue_sounds: Vec<(String, Vec3)>,
    pub damage: f32,
    pub impulse: Vec3,
    pub summon_hits: Vec<Hit>,
    #[cfg_attr(any(test, all(feature="sim_maps_probe", not(target_os="vita"))), serde(skip_serializing_if = "Vec::is_empty"))]
    pub(crate) actor_hits: Vec<Hit>,
    pub sounds: Vec<&'static str>,
    pub spatial_sounds: Vec<(&'static str, Vec3)>,
    /// Typed strikes on Alice whose means can ignite or poison her. Their amounts are
    /// also in `damage`, so a merge that predates this field debits the same total.
    #[cfg_attr(any(test, all(feature="sim_maps_probe", not(target_os="vita"))), serde(skip_serializing_if = "Vec::is_empty"))]
    pub(crate) player_hits: Vec<Hit>,
}
impl Feedback {
    /// Merge another owner's feedback, keeping every typed field.
    pub(crate) fn absorb(&mut self, f: Feedback) {
        self.will_drain += f.will_drain;
        self.cue_sounds.extend(f.cue_sounds);
        self.damage += f.damage;
        self.impulse += f.impulse;
        self.summon_hits.extend(f.summon_hits);
        self.actor_hits.extend(f.actor_hits);
        self.sounds.extend(f.sounds);
        self.spatial_sounds.extend(f.spatial_sounds);
        self.player_hits.extend(f.player_hits);
    }
    pub fn strike(&mut self, id: usize, damage: f32, impulse: Vec3, kind: DamageKind) {
        if id == crate::dice::SUMMON {
            self.summon_hits.push(Hit {
                id,
                damage,
                kind,
                knockback: impulse / 2.5,
            });
        } else if id == crate::dice::ALICE {
            self.damage += damage;
            self.impulse += impulse;
            if damage.is_finite() && damage > 0. && (kind == DamageKind::Poison
                || crate::powerups::reaction::FireMeans::from_hit(kind).is_some())
            {
                self.player_hits.push(Hit { id, damage, kind, knockback: impulse });
            }
        } else {
            self.actor_hits.push(Hit { id, damage, kind, knockback: impulse });
        }
    }
}

/// Saved hostility, with live bodies supplied by the owning scene each frame.
/// Projectiles always collide with both bodies, independently of current aim.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Opponents {
    #[serde(skip)]
    pub summon: Option<Target>,
    pub demon: bool,
}
/// Same Alice-then-summon order as `bodies`, with no heap work in the opt-in arm.
pub(crate) enum ThinkBodies {
    Heap(Vec<Target>),
    Stack([Target; 2], usize),
}
impl std::ops::Deref for ThinkBodies {
    type Target = [Target];
    fn deref(&self) -> &[Target] {
        match self { Self::Heap(v) => v, Self::Stack(v, n) => &v[..*n] }
    }
}
impl Opponents {
    pub(crate) fn think_bodies(&self, eye: Vec3) -> ThinkBodies {
        if !crate::sim_maps::npc_target_stack() { return ThinkBodies::Heap(self.bodies(eye)); }
        let alice = Target {
            id: crate::dice::ALICE,
            center: eye - Vec3::Z * 20.,
            half: crate::collision::PLAYER_HALF,
        };
        crate::sim_maps::count("opponent_body_stack_calls", 1);
        ThinkBodies::Stack([alice, self.summon.unwrap_or(alice)], 1 + usize::from(self.summon.is_some()))
    }
    pub fn bodies(&self, eye: Vec3) -> Vec<Target> {
        crate::sim_maps::count("opponent_body_vec_allocations", 1);
        crate::sim_maps::count("opponent_body_vec_reallocations", u64::from(self.summon.is_some()));
        let mut bodies = vec![Target {
            id: crate::dice::ALICE,
            center: eye - Vec3::Z * 20.,
            half: crate::collision::PLAYER_HALF,
        }];
        bodies.extend(self.summon);
        bodies
    }
    pub fn aim(
        &mut self,
        world: &World,
        from: Vec3,
        eye: Vec3,
        notarget: bool,
        committed: bool,
    ) -> (Vec3, bool, usize) {
        crate::sim_maps::count("opponent_aim_calls", 1);
        if self.summon.is_none() {
            self.demon = false;
        }
        if !committed && !self.demon {
            if let Some(d) = self.summon {
                crate::sim_maps::count("opponent_summon_sight_requests", 1);
                let distance = from.distance_squared(d.center);
                let candidate = distance < 1200_f32.powi(2)
                    && (notarget || distance < from.distance_squared(eye));
                let sight = if !crate::sim_maps::npc_sight_candidates() || candidate {
                    world.npc_sight(from, d.center)
                } else { crate::collision::Trace::default() };
                if distance < 1200_f32.powi(2)
                    && (notarget || distance < from.distance_squared(eye))
                    && !sight.start_solid
                    && sight.fraction >= 1.
                {
                    self.demon = true;
                }
            }
        }
        if self.demon {
            if let Some(d) = self.summon {
                return (d.center, false, d.id);
            }
        }
        (eye, notarget, crate::dice::ALICE)
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Guard {
    #[serde(default)]
    pub opponents: Opponents,
    #[serde(default)]
    pub frozen: bool,
    #[serde(default)]
    pub cut: bool,
    #[serde(default, skip_serializing_if = "crate::dismember::Variant::is_default")]
    pub cut_variant: crate::dismember::Variant,
    #[serde(default)]
    pub recoil: Recoil,
    #[serde(default)]
    pub dismember: crate::dismember::State,
    #[serde(default)]
    pub electric: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst: Option<crate::dismember::burst::State>,
    pub notarget: bool,
    pub ranged: bool,
    pub shots: Vec<Bolt>,
    pub attacks: u32,
    pub feet: Vec3,
    pub yaw: f32,
    pub state: State,
    pub time: f32,
    pub health: f32,
    pub scale: f32,
    home: Vec3,
    cooldown: f32,
    hit: bool,
    accumulator: f64,
    falling: f32,
    #[serde(default)]
    placed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pain_rng: Option<u32>,
    #[serde(default)]
    diamond_melee: bool,
    #[serde(default)]
    charging: bool,
    /// The last chase step failed under the retail ground rule: the guard holds position
    /// (idle clip) instead of running in place (NAV-05).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    held: bool,
    /// Opt-in server-frame think (`vita_sim.ai_server_clock`). Stays idle and out of the
    /// save with the key off.
    #[serde(default, skip_serializing_if = "ServerThink::is_idle")]
    server_think: ServerThink,
}
/// The last server-frame sight decision, reused by the 120 Hz steps until the next frame.
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct ServerThink {
    clock: crate::server_clock::ServerClock,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    victim: Option<TargetId>,
    aware: bool,
    visible: bool,
    // Older pilot saves used S22 remainder arithmetic and did not store victim.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact_clock: bool,
    #[serde(default, skip_serializing_if = "pain::Pending::is_empty")]
    pending_hits: pain::Pending,
    // An older pilot already rolled successfully for this boundary event.
    #[serde(default, rename = "pending_pain", skip_serializing_if = "std::ops::Not::not")]
    reserved_pain: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_provocation: bool,
}
impl ServerThink {
    fn is_idle(&self) -> bool {
        *self == Self::default()
    }
}
impl Guard {
    pub fn validate_save(&self) -> anyhow::Result<()> {
        let pilot = &self.server_think;
        anyhow::ensure!(
            (pilot.clock.valid_fixed() || (!pilot.exact_clock && pilot.clock.valid_legacy_actor()))
                && pilot.aware == pilot.visible
                && (!pilot.visible || (pilot.clock.elapsed_secs() > 0.
                    && (pilot.victim.is_some() || !pilot.exact_clock)))
                && pilot.victim.is_none_or(|id| matches!(id, crate::dice::ALICE | crate::dice::SUMMON)
                    && pilot.clock.elapsed_secs() > 0.)
                && pilot.pending_hits.valid(self.health > 0., false)
                && (!pilot.reserved_pain || (self.health > 0. && self.state != State::Pain))
                && (!pilot.pending_provocation || self.health > 0.)
                && (pilot.exact_clock || (pilot.pending_hits.is_empty() && !pilot.pending_provocation)),
            "Invalid saved guard server think"
        );
        anyhow::ensure!(
            (0. ..=crate::electric::LIFE).contains(&self.electric),
            "Invalid saved electric hit"
        );
        if let Some(burst) = &self.burst {
            anyhow::ensure!(
                self.health == 0. && !self.frozen && !self.cut,
                "Invalid burst death"
            );
            burst.validate()?;
        }
        self.dismember.validate(self.health == 0.)?;
        anyhow::ensure!(
            (!self.cut || (!self.ranged && !self.frozen && self.health == 0.))
                && (self.cut || self.cut_variant.is_default()),
            "Invalid saved severed guard"
        );
        anyhow::ensure!(
            self.cut || !self.dismember.severed,
            "Detached piece without death recipe"
        );
        anyhow::ensure!(
            (0.0..=1000.).contains(&self.health)
                && (0.01..=10.).contains(&self.scale)
                && self.time >= 0.
                && self.cooldown >= 0.
                && self.accumulator.abs() < 0.01
                && self.shots.len() <= 256
                && self.feet.is_finite()
                && (!self.diamond_melee || self.ranged && self.state == State::Attack)
                && (!self.charging || !self.ranged && self.state == State::Chase)
                && self.recoil.valid()
                && (!self.frozen || self.health == 0.)
                && self.home.is_finite()
                && ((self.state == State::Dead) == (self.health == 0.)),
            "Invalid saved guard"
        );
        anyhow::ensure!(
            self.shots.iter().all(|s| (0.0..=5.).contains(&s.age)
                && s.position.is_finite()
                && s.direction.is_finite()
                && s.direction.length_squared() <= 1.01),
            "Invalid saved Diamond projectile"
        );
        Ok(())
    }
    pub fn new(feet: Vec3, yaw: f32, scale: f32) -> Self {
        Self {
            opponents: Default::default(),
            cut: false,
            cut_variant: Default::default(),
            frozen: false,
            recoil: Recoil::default(),
            dismember: Default::default(),
            electric: 0.,
            burst: None,
            notarget: false,
            ranged: false,
            shots: Vec::new(),
            attacks: 0,
            feet,
            yaw,
            scale,
            home: feet,
            state: State::Idle,
            time: 0.,
            health: 55.,
            cooldown: 0.,
            hit: false,
            accumulator: 0.,
            falling: 0.,
            placed: false,
            pain_rng: None,
            diamond_melee: false,
            charging: false,
            held: false,
            server_think: ServerThink::default(),
        }
    }
    pub fn target(&self, id: usize) -> Target {
        self.target_for_rule(id, crate::collision::BodyRule::configured().solid)
    }
    pub(crate) fn target_for_rule(&self, id: usize, retail: bool) -> Target {
        let width = if retail { 32. } else { 24. };
        Target {
            id,
            center: self.feet + Vec3::Z * 40. * self.scale,
            half: vec3(width, width, 40.) * self.scale,
        }
    }
    pub fn diamond(feet: Vec3, yaw: f32, scale: f32) -> Self {
        Self {
            ranged: true,
            ..Self::new(feet, yaw, scale)
        }
    }
    pub fn clip(&self) -> &'static str {
        if self.frozen {
            "death_frozen"
        } else if self.cut {
            self.cut_variant.clip()
        } else if self.ranged && self.state == State::Attack {
            // The currently loaded resident/keep rigs only have this attack clip.
            // Melee owns its own contact cue and never emits a bolt.
            "stand_attack"
        } else if self.state == State::Chase && self.held {
            "idle"
        } else {
            self.state.clip()
        }
    }
    fn set_state(&mut self, state: State) {
        self.diamond_melee = false;
        self.charging = false;
        self.held = false;
        if self.state != state {
            self.state = state;
            self.time = 0.;
            self.hit = false;
        }
    }
    pub fn hit(&mut self, hit: Hit) -> Option<&'static str> {
        self.hit_cadence(hit, crate::server_clock::Cadence::configured())
    }
    pub(crate) fn hit_cadence(&mut self, hit: Hit, cadence: crate::server_clock::Cadence) -> Option<&'static str> {
        if self.health > 0. && hit.damage.is_finite() && hit.damage > 0. {
            self.recoil.hit(hit.knockback, 200.);
        }
        self.hurt_cadence(hit.damage, hit.kind, cadence)
    }
    pub fn hurt(&mut self, damage: f32) -> Option<&'static str> {
        self.hurt_kind(damage, DamageKind::Other)
    }
    pub fn hurt_kind(&mut self, damage: f32, kind: DamageKind) -> Option<&'static str> {
        self.hurt_cadence(damage, kind, crate::server_clock::Cadence::configured())
    }
    fn hurt_cadence(&mut self, damage: f32, kind: DamageKind, cadence: crate::server_clock::Cadence) -> Option<&'static str> {
        if self.health <= 0. || !damage.is_finite() || damage <= 0. {
            return None;
        }
        if cadence == crate::server_clock::Cadence::Server && kind.is_demon() {
            self.provoke_cadence(cadence);
        }
        self.health = (self.health - damage).max(0.);
        if kind.means() == DamageKind::Electric {
            self.electric = crate::electric::LIFE;
        }
        if self.health == 0. {
            self.server_think.pending_hits.clear();
            self.server_think.reserved_pain = false;
            self.server_think.pending_provocation = false;
            let means = if cadence == crate::server_clock::Cadence::Server { kind.means() } else { kind };
            self.frozen = means == DamageKind::Ice;
            self.cut = !self.ranged && means == DamageKind::Knife;
            if self.cut {
                self.cut_variant = crate::dismember::Variant::choose(self.home, self.attacks);
            }
            let seed = crate::dismember::burst::seed(self.home, self.attacks);
            if !matches!(kind.means(), DamageKind::Knife | DamageKind::Ice) && seed % 10 == 0 {
                self.burst = Some(crate::dismember::burst::State::new(
                    self.feet, self.yaw, self.scale, seed,
                ));
            }
            self.set_state(State::Dead);
            if self.frozen {
                return Some("sound/character/shared/freeze_death.wav");
            }
            if self.cut {
                return None;
            }
            Some(if self.ranged {
                "sound/character/cardguard/diamond/death1.wav"
            } else {
                "sound/character/cardguard/club/death1.wav"
            })
        } else if self.state != State::Pain {
            if cadence == crate::server_clock::Cadence::Server {
                self.server_think.exact_clock = true;
                self.server_think.pending_hits.push(damage, kind, None);
                None
            } else {
                let threshold = self.pain_threshold();
                pain::roll(self.pain_rng.get_or_insert_with(|| pain::placement_seed(self.home)),
                    damage, threshold).then(|| self.enter_pain())
            }
        } else {
            None
        }
    }

    fn pain_threshold(&self) -> f32 {
        if self.ranged { 35. } else { 25. }
    }

    pub(crate) fn provoke_summon(&mut self) {
        self.provoke_cadence(crate::server_clock::Cadence::configured());
    }

    pub(crate) fn provoke_cadence(&mut self, cadence: crate::server_clock::Cadence) {
        use crate::server_clock::Cadence;
        match cadence {
            Cadence::Step => self.opponents.demon = true,
            Cadence::Server if self.health > 0. => {
                self.server_think.exact_clock = true;
                self.server_think.pending_provocation = true;
            }
            Cadence::Server => {}
        }
    }

    fn enter_pain(&mut self) -> &'static str {
        self.set_state(State::Pain);
        if self.ranged {
            "sound/character/cardguard/diamond/pain1.wav"
        } else {
            "sound/character/cardguard/club/pain1.wav"
        }
    }

    pub(crate) fn restore_cadence(&mut self, cadence: crate::server_clock::Cadence) {
        use crate::server_clock::Cadence;
        let pilot = &mut self.server_think;
        if cadence == Cadence::Step {
            if !pilot.is_idle() {
                *pilot = ServerThink::default();
            }
        } else if !pilot.exact_clock && !pilot.is_idle() {
            pilot.clock = pilot.clock.aligned();
            if pilot.victim.is_none() {
                // Older saves cannot identify the sampled body. Reacquire on
                // the next think rather than redirecting a committed contact.
                pilot.aware = false;
                pilot.visible = false;
            }
            pilot.exact_clock = true;
        }
    }
    pub fn advance(&mut self, dt: f32, world: &World, eye: Vec3, timing: Timing) -> Feedback {
        self.advance_aimed(dt, world, eye, eye - Vec3::Z * crate::movement::STANDING_EYE_HEIGHT, timing)
    }

    /// Some owners aim lower than Alice's eye, or at a scene marker. Keep that
    /// aim for perception/steering, but test Club contact against the real victim.
    pub(crate) fn advance_aimed(
        &mut self, dt: f32, world: &World, aim: Vec3, alice_feet: Vec3, timing: Timing,
    ) -> Feedback {
        self.advance_cadence(dt, world, aim, alice_feet, timing, crate::server_clock::Cadence::configured())
    }

    pub(crate) fn advance_cadence(
        &mut self, dt: f32, world: &World, aim: Vec3, alice_feet: Vec3, timing: Timing,
        cadence: crate::server_clock::Cadence,
    ) -> Feedback {
        let notarget = self.notarget;
        self.advance_with_aim(dt, world, alice_feet, timing, cadence, |_| GuardAim {
            eye: aim, notarget, damage_alice: true,
        })
    }

    pub(crate) fn advance_with_aim(
        &mut self, dt: f32, world: &World, alice_feet: Vec3, timing: Timing,
        cadence: crate::server_clock::Cadence, mut aim: impl FnMut(bool) -> GuardAim,
    ) -> Feedback {
        self.restore_cadence(cadence);
        self.place(world);
        let mut out = Feedback::default();
        if !dt.is_finite() || dt <= 0. {
            return out;
        }
        self.accumulator += dt.min(0.1) as f64;
        while self.accumulator + 1e-9 >= 1. / 120. {
            self.accumulator -= 1. / 120.;
            let think = cadence == crate::server_clock::Cadence::Step || self.server_think.clock.next_step_thinks();
            let aim = aim(think);
            self.notarget = aim.notarget;
            let (damage, impulse, hits) = (out.damage, out.impulse, out.player_hits.len());
            self.step(1. / 120., world, aim.eye, alice_feet, timing, cadence, &mut out);
            if !aim.damage_alice {
                // Scripted captive contacts must not hurt Alice. Keep feedback
                // already emitted by earlier fixed steps in this update.
                out.damage = damage;
                out.impulse = impulse;
                out.player_hits.truncate(hits);
            }
        }
        out
    }
    /// Settle newly spawned/restored editor placements before their first draw,
    /// even if a conversation has paused combat. Later falls retain gravity.
    pub fn place(&mut self, world: &World) {
        if self.placed {
            return;
        }
        let body = self.target_for_rule(0, world.solid_actor_bodies());
        if let Some(feet) =
            world.actor_footing(self.feet, body.center - self.feet, body.half, 1024.)
        {
            if self.home.distance_squared(self.feet) < 0.01 {
                self.home = feet;
            }
            self.feet = feet;
            self.falling = 0.;
        }
        self.placed = true;
    }
    /// Server-time think milliseconds (0 with the key off).
    #[cfg(test)]
    pub(crate) fn think_ms(&self) -> u64 {
        self.server_think.clock.now_ms()
    }
    fn step(
        &mut self, dt: f32, world: &World, eye: Vec3, alice_feet: Vec3, timing: Timing,
        cadence: crate::server_clock::Cadence, out: &mut Feedback,
    ) {
        self.electric = (self.electric - dt).max(0.);
        if let Some(burst) = &mut self.burst {
            burst.step(dt, world);
        }
        self.feet += self.recoil.step(dt, world, self.target_for_rule(0, world.solid_actor_bodies()));
        self.time += dt;
        // Sight, decisions and the attack cooldown run on think steps: every step with the
        // key off, each 50 ms server frame with it on. Gravity, recoil, bolts, turning,
        // walking and attack contacts stay on every 120 Hz step.
        if cadence == crate::server_clock::Cadence::Server {
            self.server_think.exact_clock = true;
        }
        let think = self.server_think.clock.think(cadence, dt);
        if think.due() {
            self.cooldown = think.debit(self.cooldown);
        }
        let server = cadence == crate::server_clock::Cadence::Server;
        let think = think.due();
        let bodies = self.opponents.bodies(eye);
        self.shots
            .retain_mut(|s| s.advance(dt, world, &bodies, out));
        // Authored actor starts can sit above the floor; settle with a swept body,
        // including after a platform moves away, instead of firing while suspended.
        let _gravity_category=crate::phase_census::query_category(crate::phase_census::QueryCategory::GravityRecoil);
        let _npc_gravity = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        self.falling = (self.falling + 800. * dt).min(800.);
        let body = self.target_for_rule(0, world.solid_actor_bodies());
        let down = world.sweep(
            body.center,
            body.center - Vec3::Z * self.falling * dt,
            body.half,
        );
        if !down.start_solid {
            self.feet.z -= self.falling * dt * down.fraction;
        }
        if down.start_solid || down.fraction < 1. {
            self.falling = 0.;
        }
        drop(_npc_gravity);
        drop(_gravity_category);
        if self.state == State::Dead {
            if self.cut {
                let recipe = timing
                    .sever
                    .map(|recipes| &recipes[self.cut_variant as usize]);
                if let Some(recipe) = recipe {
                    for command in recipe.events.between(
                        self.clip(),
                        crate::animation_events::Span {
                            start: self.time - dt,
                            end: self.time,
                            duration: recipe.duration,
                            frame_time: recipe.frame_time,
                            looping: false,
                            entered: false,
                        },
                    ) {
                        if let crate::animation_events::Command::Sound { path, .. } = command {
                            out.spatial_sounds.push((path.as_str(), self.feet));
                        }
                    }
                }
                self.dismember.update(
                    dt, self.time, self.feet, self.yaw, self.scale, world, recipe,
                );
            }
            self.time = self.time.min(if self.frozen {
                2.5
            } else if self.cut {
                crate::dismember::LIFE + crate::dismember::CUT_FRAME_TIME
            } else {
                timing.death
            });
            return;
        }
        if think {
            let provoked = std::mem::take(&mut self.server_think.pending_provocation);
            self.opponents.demon |= provoked && self.opponents.summon.is_some();
            let threshold = self.pain_threshold();
            let reserved = std::mem::take(&mut self.server_think.reserved_pain);
            let rolled = self.server_think.pending_hits.consume(|damage, _| {
                pain::roll(self.pain_rng.get_or_insert_with(|| pain::placement_seed(self.home)), damage, threshold)
            });
            if reserved || rolled {
                out.sounds.push(self.enter_pain());
                return;
            }
        }
        let (eye, notarget, victim) = if think {
            self.opponents.aim(world, self.target(0).center, eye, self.notarget, self.state == State::Attack)
        } else {
            // Resolve only the sampled identity at its current position. Never
            // acquire or redirect a committed contact on an intervening substep.
            match self.server_think.victim {
                Some(crate::dice::ALICE) => (eye, self.notarget, crate::dice::ALICE),
                Some(id) => self.opponents.summon.filter(|t| t.id == id)
                    .map_or((eye, true, id), |t| (t.center, false, t.id)),
                None => (eye, true, crate::dice::ALICE),
            }
        };
        let delta = eye - self.target(0).center;
        let reach = if victim == crate::dice::SUMMON {
            self.opponents.summon.map_or(Vec3::ZERO, |t| {
                (t.half - crate::collision::PLAYER_HALF).max(Vec3::ZERO)
            })
        } else {
            Vec3::ZERO
        };
        let distance = delta.truncate().length();
        let retail_club = !self.ranged && world.solid_actor_bodies();
        let victim_body = if !retail_club {
            None
        } else if victim == crate::dice::ALICE {
            Some(Target { id: victim, center: alice_feet + crate::collision::PLAYER_CENTER,
                half: crate::collision::PLAYER_HALF })
        } else {
            self.opponents.summon.filter(|t| t.id == victim)
        };
        let within_club_range = |target: Target| {
            self.target(0).center.distance_squared(target.center) < (100. * self.scale).powi(2)
        };
        let club_in_range = victim_body.is_some_and(within_club_range);
        let aware = think && !notarget
            && delta.length_squared()
                < if self.ranged {
                    900. * 900.
                } else {
                    420. * 420.
                }
            && eye.distance_squared(self.home)
                < if self.ranged {
                    1000. * 1000.
                } else {
                    700. * 700.
                };
        // Distant actors should not trace across the entire level at 120 Hz.
        let visible = aware && {
            let _category=crate::phase_census::query_category(crate::phase_census::QueryCategory::Sight);
            let sight = world.shot_sweep(self.target(0).center, eye, Vec3::splat(0.5));
            !sight.start_solid && sight.fraction >= 1.
        };
        let aware = aware && visible;
        let (aware, visible) = if think {
            if server {
                self.server_think.victim = (!notarget).then_some(victim);
                self.server_think.aware = aware;
                self.server_think.visible = visible;
            }
            (aware, visible)
        } else {
            // Between server frames reuse the last sight; a notarget change still cancels.
            let valid = !notarget && self.server_think.victim == Some(victim);
            (self.server_think.aware && valid, self.server_think.visible && valid)
        };
        if !matches!(self.state, State::Attack | State::Pain) && aware {
            let angle = delta.y.atan2(delta.x);
            let difference = (angle - self.yaw + std::f32::consts::PI)
                .rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            self.yaw += difference.clamp(-dt * 4., dt * 4.);
        }
        match self.state {
            State::Idle if think && aware => {
                self.set_state(State::Alert);
                out.sounds.push(if self.ranged {
                    "sound/character/cardguard/diamond/alert1.wav"
                } else {
                    "sound/character/cardguard/club/alert1.wav"
                });
            }
            State::Alert if think && cadence.clip_done(self.time, timing.alert) => self.set_state(State::Chase),
            State::Pain if think && cadence.clip_done(self.time, timing.pain) => self.set_state(State::Chase),
            State::Attack => {
                let _npc_attack = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
                let contact = if self.diamond_melee { 0.7.into() } else { timing.hit };
                let contact_time = contact.legacy();
                if !self.hit && self.time + 1e-6 >= contact_time {
                    self.hit = true;
                    if self.ranged && !self.diamond_melee && visible {
                        let position = self.target(0).center;
                        self.shots.push(Bolt {
                            position,
                            direction: (eye - Vec3::Z * 16. - position).normalize_or_zero(),
                            age: 0.,
                        });
                        self.attacks += 1;
                    }
                    let melee_contact = if retail_club {
                        let start = self.target(0).center;
                        let forward = vec3(self.yaw.cos(), self.yaw.sin(), 0.);
                        victim_body.is_some_and(|target| {
                            // Retail's melee event checks the target box along the
                            // facing segment, independent of the RANGE state gate.
                            let end = start + forward * (100. * self.scale);
                            let wall = world.shot_sweep(start, end, Vec3::ZERO);
                            !wall.start_solid &&
                                segment_box(start, start.lerp(end, wall.fraction), target.center, target.half).is_some()
                        })
                    } else {
                        distance <= (if self.diamond_melee { 110. } else { 78. }) * self.scale + reach.x
                            && delta.z.abs() < 55. * self.scale + reach.z
                            && delta.truncate().normalize_or_zero().dot(vec2(self.yaw.cos(), self.yaw.sin())) > 0.5
                    };
                    if (!self.ranged || self.diamond_melee) && visible && melee_contact
                        && (!server || retail_club || {
                            let wall = world.shot_sweep(self.target(0).center, eye, Vec3::splat(0.5));
                            !wall.start_solid && wall.fraction >= 1.
                        })
                    {
                        out.strike(victim, if self.diamond_melee { 15. } else { 12. }, Vec3::ZERO, DamageKind::Other);
                    }
                }
                if think && cadence.clip_done(self.time, timing.attack.max(contact)) {
                    self.cooldown = 0.65;
                    self.set_state(State::Chase);
                }
            }
            State::Chase => {
                if !aware {
                    if think {
                        self.set_state(State::Idle);
                    }
                } else if (self.ranged && distance < 600.)
                    || if retail_club {
                        club_in_range && delta.z.abs() < 55. * self.scale + reach.z
                    } else {
                        distance < 60. * self.scale + reach.x && delta.z.abs() < 55. * self.scale + reach.z
                    }
                {
                    if think && self.cooldown <= 0. {
                        self.set_state(State::Attack);
                        self.diamond_melee = self.ranged
                            && distance < 100. * self.scale + reach.x
                            && delta.z.abs() < 55. * self.scale + reach.z;
                        if !self.diamond_melee {
                            out.sounds.push(if self.ranged {
                                "sound/character/cardguard/diamond/stand_attack.wav"
                            } else {
                                "sound/character/cardguard/club/attack1.wav"
                            });
                        }
                    }
                } else if self.feet.distance(self.home) < 500. {
                    if think && !self.ranged && distance > 150. {
                        self.charging = true;
                    }
                    let speed = if self.charging { 224.2 } else { 95. };
                    let wish = delta.truncate().normalize_or_zero().extend(0.) * speed * dt;
                    let step = walk(world, self.feet, wish, self.scale);
                    self.feet = step.feet;
                    // NAV-05: under the retail ground rule a failed step is a typed result.
                    // The Club holds position instead of running in place; the Diamond falls
                    // back to its bolt when it sees Alice (`cardguard_diamond.st` STUCK branch).
                    self.held = world.npc_ground() == NpcGround::Retail
                        && !step.moved()
                        && wish != Vec3::ZERO;
                    if think && self.held && self.ranged && visible && self.cooldown <= 0. {
                        self.set_state(State::Attack);
                        out.sounds.push("sound/character/cardguard/diamond/stand_attack.wav");
                    }
                }
            }
            _ => (),
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Bolt {
    pub position: Vec3,
    pub direction: Vec3,
    pub age: f32,
}
impl Bolt {
    fn advance(&mut self, dt: f32, world: &World, targets: &[Target], out: &mut Feedback) -> bool {
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Combat);
        let next = self.position + self.direction * 700. * dt;
        if let Some((id, _)) = contact(&Context { world, targets }, self.position, next, 8.) {
            out.strike(id, 7., self.direction * 150., DamageKind::Electric);
            out.sounds
                .push("sound/character/cardguard/diamond/prj_hit_flesh1.wav");
            return false;
        }
        let t = world.shot_sweep(self.position, next, Vec3::splat(8.));
        self.position = self.position.lerp(next, t.fraction);
        self.age += dt;
        !t.start_solid && t.fraction >= 1. && self.age < 5.
    }
}
/// Local steering only: checked headroom, body clearance and floor support.
fn walk(world: &World, feet: Vec3, delta: Vec3, scale: f32) -> Walk {
    let width = if world.solid_actor_bodies() { 32. } else { 24. };
    steer_body(world, feet, delta, vec3(width, width, 40.) * scale)
}
/// Keep the usual all-or-nothing world move. Only an actor obstruction
/// gets the short sidestep fan already used by the Heart and Spade.
fn steer_body(world: &World, feet: Vec3, delta: Vec3, half: Vec3) -> Walk {
    let step = |delta| walk_body_result(world, feet, delta, half, 0, None, world.npc_ground());
    let direct = step(delta);
    if direct.outcome == MoveOutcome::BlockedBody {
        for angle in [0.65, -0.65, 1.1, -1.1] {
            let alternative = step(Quat::from_rotation_z(angle) * delta);
            if alternative.moved() { return alternative; }
        }
    }
    direct
}
/// One ground step for a resident family, under the world's ground rule (`World::npc_ground`).
pub(crate) fn walk_body(world: &World, feet: Vec3, delta: Vec3, half: Vec3) -> Vec3 {
    walk_body_liquids(world, feet, delta, half, 0)
}
/// One ground step for a boss owner. Bosses keep the legacy rule until their route checks are
/// re-qualified under the retail one (plan Wave 3): enemies that follow Alice down ramps change
/// the fights and the route timings those checks were tuned on.
pub(crate) fn walk_body_boss(world: &World, feet: Vec3, delta: Vec3, half: Vec3) -> Vec3 {
    walk_body_result(world, feet, delta, half, 0, None, NpcGround::Legacy).feet
}
/// Supported liquid bits only; solid support and cliff checks still apply.
pub(crate) fn walk_body_liquids(
    world: &World,
    feet: Vec3,
    delta: Vec3,
    half: Vec3,
    allowed: i32,
) -> Vec3 {
    walk_body_with_navigation(world, feet, delta, half, allowed, None)
}

/// Every static sweep here uses the actor mask (solid and monster clip, not the player's
/// clips). Bodies and mutable geometry are the same as for Alice.
pub(crate) fn walk_body_with_navigation(
    world: &World, feet: Vec3, delta: Vec3, half: Vec3, allowed: i32,
    nav: Option<&mut crate::collision::NavSweepCache>,
) -> Vec3 {
    walk_body_result(world, feet, delta, half, allowed, nav, world.npc_ground()).feet
}

/// What one ground step did. The retail walk mover stores a result code per move, and the
/// state maps read it through `MOVE_BLOCKED`, `MOVE_BLOCKED_FALL` and `STUCK`
/// (AUDIT-02 §1.1). A failed step leaves the feet where they were.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoveOutcome {
    Moved,
    /// Something solid in the way of the horizontal move.
    Blocked,
    /// No walkable floor: a drop deeper than one step, a floor too steep, or a ledge the
    /// bottom check refuses.
    BlockedFall,
    /// Lava or slime the actor is not immune to, or water deep enough to submerge it.
    Liquid,
    /// The body starts inside solid.
    Stuck,
    /// A living body blocks this step, not a navigation obstacle.
    BlockedBody,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Walk {
    pub feet: Vec3,
    pub outcome: MoveOutcome,
}
impl Walk {
    fn stay(feet: Vec3, outcome: MoveOutcome) -> Self {
        Self { feet, outcome }
    }
    pub(crate) fn moved(&self) -> bool {
        self.outcome == MoveOutcome::Moved
    }
}

/// Retail walk mover constants (`fgamex86.dll`, AUDIT-02 §1.2 and §1.3).
pub(crate) mod retail_walk {
    /// Step height: lift before the move, and the most the feet may drop in one step.
    pub const STEP: f32 = 31.;
    /// A floor is walkable when its normal's z is strictly above this (45.57 degrees).
    pub const WALK_NORMAL: f32 = 0.7;
    /// Length of the bottom check's point probes.
    pub const PROBE: f32 = 93.;
    /// Half extent of the bottom-check probes. Retail probes are points; a point that sits
    /// exactly on the shared face of two abutting brushes passes through both in this
    /// clipper, and stock path nodes sit on whole units, so the probes are a box 1/4 unit wide.
    /// It stays well under the 0.01 x half-width margin of the ledge gate (0.16 on a 16 hull).
    pub const PROBE_HALF: f32 = 0.125;
    /// Water at this fraction of the hull height submerges a walker (retail water level 3).
    /// Assumed: AUDIT-02 gives "water level above 2", and the sample height behind level 3
    /// was not recovered from the binary.
    pub const SUBMERGED: f32 = 0.75;
    pub const LAVA: i32 = 0x08;
    pub const SLIME: i32 = 0x10;
    pub const WATER: i32 = 0x20;
}

/// One ground step of `half`-sized body from `feet` by the horizontal `delta`, under `ground`.
/// `allowed` holds the liquid bits the body is immune to (Magma passes lava).
pub(crate) fn walk_body_result(
    world: &World, feet: Vec3, delta: Vec3, half: Vec3, allowed: i32,
    nav: Option<&mut crate::collision::NavSweepCache>, ground: NpcGround,
) -> Walk {
    let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
    match ground {
        NpcGround::Legacy => walk_legacy(world, feet, delta, half, allowed, nav),
        NpcGround::Retail => walk_retail(world, feet, delta, half, allowed, nav),
    }
}

/// The rule before Wave 3: lift 16, all-or-nothing sweep, down 34 (18 below the start), floor
/// normal 0.65, support within 16 under all four outer corners, no liquid outside `allowed`.
/// Ramps steeper than 8 to 28 degrees (hull dependent) fail under it (AUDIT-02 NAV-01).
fn walk_legacy(
    world: &World, feet: Vec3, delta: Vec3, half: Vec3, allowed: i32,
    mut nav: Option<&mut crate::collision::NavSweepCache>,
) -> Walk {
    let lift = Vec3::Z * 16.;
    let center = feet + Vec3::Z * (half.z + 0.1);
    let mut up = world.actor_sweep_with_navigation(center, center + lift, half, nav.as_deref_mut());
    if up.start_solid {
        return Walk::stay(feet, MoveOutcome::Stuck);
    }
    world.clip_mover_bodies(center, center + lift, half, &mut up);
    let raised = center.lerp(center + lift, up.fraction);
    if world.actor_sweep_blocked_with_navigation(raised, raised + delta, half, nav.as_deref_mut()) {
        return Walk::stay(feet, MoveOutcome::Blocked);
    }
    if world.clip_mover_bodies(raised, raised + delta, half, &mut Default::default()) {
        return Walk::stay(feet, MoveOutcome::BlockedBody);
    }
    let (from, to) = (raised + delta, raised + delta - Vec3::Z * 34.);
    let down = world.actor_sweep_with_navigation(from, to, half, nav.as_deref_mut());
    if down.start_solid || down.fraction >= 1. || down.normal.z < 0.65 {
        return Walk::stay(feet, MoveOutcome::BlockedFall);
    }
    let mut body_down = down;
    if world.clip_mover_bodies(from, to, half, &mut body_down) {
        return Walk::stay(feet, MoveOutcome::BlockedBody);
    }
    let next = from.lerp(to, down.fraction) - Vec3::Z * half.z;
    for x in [-half.x + 1., half.x - 1.] {
        for y in [-half.y + 1., half.y - 1.] {
            let p = next + vec3(x, y, 2.);
            // A hull straddling a legal step still needs support on its lower side.
            let support = world.actor_sweep_with_navigation(
                p, p - Vec3::Z * 18., Vec3::ZERO, nav.as_deref_mut(),
            );
            if support.start_solid || support.fraction >= 1. || support.normal.z < 0.65 {
                return Walk::stay(feet, MoveOutcome::BlockedFall);
            }
        }
    }
    if world.liquid_at(next + Vec3::Z * 4.) & !allowed != 0 {
        return Walk::stay(feet, MoveOutcome::Liquid);
    }
    Walk { feet: next, outcome: MoveOutcome::Moved }
}

/// The retail walk mover (AUDIT-02 §1.2, §2.3): lift up to 31, an all-or-nothing horizontal
/// sweep (retail accepts partial progress; that changes detour bookkeeping and is a later
/// change), a down sweep that lets the feet drop at most 31 below the start, a floor normal z
/// strictly above 0.7, the liquid rule, then the bottom check.
fn walk_retail(
    world: &World, feet: Vec3, delta: Vec3, half: Vec3, allowed: i32,
    mut nav: Option<&mut crate::collision::NavSweepCache>,
) -> Walk {
    use retail_walk::*;
    let center = feet + Vec3::Z * (half.z + 0.1);
    let lift = Vec3::Z * STEP;
    let mut up = world.actor_sweep_with_navigation(center, center + lift, half, nav.as_deref_mut());
    let strict = world.solid_actor_bodies();
    let mut raised = if up.start_solid {
        if !strict {
            return Walk::stay(feet, MoveOutcome::Stuck);
        }
        // Retail starts the walk trace above the unlifted origin. No collider
        // is exempted from this trace, the unlifted retry or the drop.
        center + lift
    } else {
        world.clip_mover_bodies(center, center + lift, half, &mut up);
        center.lerp(center + lift, up.fraction)
    };
    if world.actor_sweep_blocked_with_navigation(raised, raised + delta, half, nav.as_deref_mut()) {
        let lifted_start_solid = strict
            && world.actor_sweep_with_navigation(raised, raised, half, nav.as_deref_mut()).start_solid;
        if lifted_start_solid {
            let retry = world.actor_sweep_with_navigation(center, center + delta, half, nav.as_deref_mut());
            // Actor::TryMove returns 9 when the unlifted trace also starts
            // solid. Stuck feeds the normal blocked-move AI, not body steering.
            if retry.start_solid {
                return Walk::stay(feet, MoveOutcome::Stuck);
            }
            if retry.fraction < 1. {
                return Walk::stay(feet, MoveOutcome::Blocked);
            }
        } else if up.start_solid || up.fraction >= 1.
            || world.actor_sweep_blocked_with_navigation(center, center + delta, half, nav.as_deref_mut())
        {
            // Keep the existing partial-lift retry under a low lintel.
            return Walk::stay(feet, MoveOutcome::Blocked);
        }
        raised = center;
    }
    // Down by the lift taken plus one step, from the box bottom 0.1 above the feet, with a
    // quarter unit for the trace skin both floors carry: the feet may end up STEP below the
    // start, and a 32-unit drop still fails.
    let drop = Vec3::Z * ((raised.z - center.z) + STEP + 0.1 + 0.25);
    if world.clip_mover_bodies(raised, raised + delta, half, &mut Default::default()) {
        return Walk::stay(feet, MoveOutcome::BlockedBody);
    }
    let (from, to) = (raised + delta, raised + delta - drop);
    let down = world.actor_sweep_with_navigation(from, to, half, nav.as_deref_mut());
    if down.start_solid {
        return Walk::stay(feet, MoveOutcome::Stuck);
    }
    if down.fraction >= 1. || down.normal.z <= WALK_NORMAL {
        return Walk::stay(feet, MoveOutcome::BlockedFall);
    }
    let mut body_down = down;
    if world.clip_mover_bodies(from, to, half, &mut body_down) {
        return Walk::stay(feet, MoveOutcome::BlockedBody);
    }
    let next = from.lerp(to, down.fraction) - Vec3::Z * half.z;
    let liquid = world.liquid_at(next + Vec3::Z) & !allowed;
    if liquid & (LAVA | SLIME) != 0
        || world.liquid_at(next + Vec3::Z * (2. * half.z * SUBMERGED)) & WATER & !allowed != 0
    {
        return Walk::stay(feet, MoveOutcome::Liquid);
    }
    if !retail_bottom(world, next, half, nav) {
        return Walk::stay(feet, MoveOutcome::BlockedFall);
    }
    Walk { feet: next, outcome: MoveOutcome::Moved }
}

/// Retail `M_CheckBottom`: four points at half the hull extent. Supported at once when all
/// four sit just inside solid under the feet; otherwise each must find a floor within the
/// probe and no more than one step below the floor under the centre. A hull may overhang an
/// edge by up to half its half-width; a real drop-off under any probe refuses the step.
fn retail_bottom(
    world: &World, feet: Vec3, half: Vec3, mut nav: Option<&mut crate::collision::NavSweepCache>,
) -> bool {
    use retail_walk::*;
    let probes = [
        vec3(-0.5 * half.x, -0.5 * half.y, 0.),
        vec3(0.5 * half.x, -0.5 * half.y, 0.),
        vec3(-0.5 * half.x, 0.5 * half.y, 0.),
        vec3(0.5 * half.x, 0.5 * half.y, 0.),
    ];
    let probe = vec3(PROBE_HALF, PROBE_HALF, 0.);
    if probes.iter().all(|o| {
        let p = feet + *o - Vec3::Z;
        world.actor_sweep_with_navigation(p, p, probe, nav.as_deref_mut()).start_solid
    }) {
        return true;
    }
    // Probes start at the hull bottom, as retail's do. One that starts inside solid stands on
    // that point.
    let mut floor = |o: Vec3| {
        let p = feet + o;
        let t = world.actor_sweep_with_navigation(p, p - Vec3::Z * PROBE, probe, nav.as_deref_mut());
        if t.start_solid {
            Some(p.z)
        } else {
            (t.fraction < 1.).then(|| p.z - PROBE * t.fraction)
        }
    };
    let Some(mid) = floor(Vec3::ZERO) else { return false };
    probes.iter().all(|o| floor(*o).is_some_and(|z| mid - z <= STEP))
}

#[cfg(test)]
pub(crate) mod walk_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn club_retail_box_and_attack_cover_axis_and_diagonal_contact() {
        let mut world = floor();
        world.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        for angle in [0_f32, std::f32::consts::FRAC_PI_4, std::f32::consts::FRAC_PI_2] {
            let mut guard = Guard::new(Vec3::Z * 0.1, angle, 1.);
            let dir = vec3(angle.cos(), angle.sin(), 0.);
            let body = guard.target_for_rule(7, true);
            assert_eq!(body.half, vec3(32., 32., 40.));
            guard.state = State::Chase;
            let distance = 48. / dir.x.abs().max(dir.y.abs());
            let eye = Vec3::Z * 52. + dir * distance;
            let mut damage = 0.;
            for _ in 0..120 {
                damage += guard.advance(1. / 120., &world, eye, timing()).damage;
            }
            assert!(damage > 0., "no Club hit at {angle}");
            let alice = eye - Vec3::Z * 20.;
            assert!(segment_box(alice, alice - dir * 40., body.center, body.half + vec3(15., 15., 15.)).is_some());
        }
    }

    #[test]
    fn sentient_bodies_block_npc_sides_and_cannot_be_used_as_steps() {
        use crate::collision::{BodyObstacle, BodyRule};
        let mut world = floor();
        world.set_body_rule(BodyRule { solid: true, tops: true });
        let half = Vec3::splat(12.);
        let feet = Vec3::Z * 0.1;
        let delta = Vec3::X * 30.;
        for rule in [NpcGround::Legacy, NpcGround::Retail] {
            for height in [10., 80.] {
                let other = BodyObstacle { id: 2, min: vec3(25., -12., 0.), max: vec3(48., 12., height) };
                world.set_actor_bodies([other]);
                let _mover = world.body_mover_scope(1);
                let result = walk_body_result(&world, feet, delta, half, 0, None, rule);
                assert_eq!(result.outcome, MoveOutcome::BlockedBody, "height {height} {rule:?}");
                let _plan = world.without_body_mover();
                assert!(walk_body_result(&world, feet, delta, half, 0, None, rule).moved());
            }
        }
    }

    #[test]
    fn guards_retaliate_at_demons_without_redirecting_old_shots_to_alice() {
        let world = floor();
        for ranged in [false, true] {
            let mut g = Guard::new(Vec3::Z * 0.1, 0., 1.);
            g.ranged = ranged;
            g.notarget = true;
            g.opponents.summon = Some(Target {
                id: crate::dice::SUMMON,
                center: vec3(if ranged { 300. } else { 55. }, 0., 40.),
                half: vec3(32., 32., 40.),
            });
            let mut damage = 0.;
            for _ in 0..120 * 5 {
                let f = g.advance(1. / 120., &world, vec3(-800., 0., 48.), timing());
                assert_eq!(f.damage, 0.);
                damage += f.summon_hits.iter().map(|h| h.damage).sum::<f32>();
            }
            assert!(damage > 0., "ranged={ranged}");
            let saved = serde_json::to_value(&g).unwrap();
            let restored: Guard = serde_json::from_value(saved).unwrap();
            assert!(restored.opponents.demon);
            assert!(restored.opponents.summon.is_none());
        }
        let opponents = Opponents {
            summon: Some(Target {
                id: crate::dice::SUMMON,
                center: vec3(100., 0., 40.),
                half: Vec3::splat(20.),
            }),
            demon: false,
        };
        let mut bolt = Bolt {
            position: vec3(0., 0., 40.),
            direction: Vec3::X,
            age: 0.,
        };
        let mut f = Feedback::default();
        assert!(!bolt.advance(0.3, &world, &opponents.bodies(vec3(180., 0., 60.)), &mut f));
        assert_eq!(f.damage, 0.);
        assert_eq!(f.summon_hits[0].damage, 7.);
    }
    fn timing() -> Timing {
        Timing {
            sever: None,
            alert: 0.3.into(),
            attack: 0.8.into(),
            hit: 0.4.into(),
            pain: 0.3.into(),
            death: 1.,
        }
    }
    fn floor() -> World {
        World::fixture(&[(vec3(-1000., -1000., -20.), vec3(1000., 1000., 0.))])
    }
    #[test]
    fn cards_recoil_uses_mass_persists_and_cannot_push_through_solid_walls() {
        let world = World::fixture(&[(vec3(30., -100., -100.), vec3(35., 100., 100.))]);
        let mut light = Recoil::default();
        let mut heavy = Recoil::default();
        light.hit(Vec3::X * 60., 150.);
        heavy.hit(Vec3::X * 60., 200.);
        assert_eq!(light.velocity.x, 200.);
        assert_eq!(heavy.velocity.x, 150.);
        let mut restored: Recoil =
            serde_json::from_value(serde_json::to_value(&heavy).unwrap()).unwrap();
        let mut center = Vec3::ZERO;
        for _ in 0..120 {
            let body = Target {
                id: 0,
                center,
                half: Vec3::splat(8.),
            };
            let delta = heavy.step(1. / 120., &world, body);
            assert_eq!(delta, restored.step(1. / 120., &world, body));
            center += delta;
        }
        assert!(center.x > 10. && center.x <= 22.);
        assert!(heavy.valid());
    }
    #[test]
    fn spawn_settles_while_combat_pauses_then_later_falls_use_gravity() {
        let mut g = Guard::new(Vec3::Z * 90., 0., 1.);
        g.advance(0., &floor(), Vec3::X * 100., timing());
        assert!(g.feet.z >= 0. && g.feet.z < 0.04);
        assert_eq!((g.time, g.attacks, g.health), (0., 0, 55.));
        let before = g.feet;
        g.advance(0., &World::fixture(&[]), Vec3::X * 100., timing());
        assert_eq!(g.feet, before);
        g.advance(
            1. / 60.,
            &World::fixture(&[]),
            Vec3::splat(10000.),
            timing(),
        );
        assert!(g.feet.z < before.z && g.feet.z > before.z - 1.);
        let mut old = serde_json::to_value(&g).unwrap();
        old.as_object_mut().unwrap().remove("placed");
        let mut old: Guard = serde_json::from_value(old).unwrap();
        old.place(&floor());
        assert!(old.feet.z >= 0. && old.feet.z < 0.04);
    }
    #[test]
    fn swept_contacts_choose_nearest_and_never_cross_walls() {
        let targets = [
            Target {
                id: 7,
                center: vec3(150., 0., 40.),
                half: Vec3::splat(10.),
            },
            Target {
                id: 2,
                center: vec3(80., 0., 40.),
                half: Vec3::splat(10.),
            },
        ];
        let wall = World::fixture(&[(vec3(100., -50., 0.), vec3(105., 50., 100.))]);
        let ctx = Context {
            world: &wall,
            targets: &targets,
        };
        assert_eq!(
            contact(&ctx, vec3(0., 0., 40.), vec3(500., 0., 40.), 1.)
                .unwrap()
                .0,
            2
        );
        assert!(contact(
            &Context {
                world: &wall,
                targets: &targets[..1]
            },
            vec3(0., 0., 40.),
            vec3(500., 0., 40.),
            1.
        )
        .is_none());
        assert!(contact(&ctx, vec3(102., 0., 40.), vec3(500., 0., 40.), 1.).is_none());
        assert!(contact(&ctx, vec3(0., 80., 40.), vec3(500., 80., 40.), 1.).is_none());
    }
    #[test]
    fn pursuit_attack_and_pause_agree_across_frame_rates() {
        let mut results = vec![];
        for fps in [30, 60, 144] {
            let mut g = Guard::new(Vec3::ZERO, 0., 1.);
            let mut damage = 0.;
            for _ in 0..fps * 5 {
                damage += g
                    .advance(1. / fps as f32, &floor(), vec3(200., 0., 48.), timing())
                    .damage;
            }
            results.push((g.feet, damage));
            let before = (g.time, g.feet, g.health);
            g.advance(0., &floor(), Vec3::ZERO, timing());
            assert_eq!(before, (g.time, g.feet, g.health));
        }
        assert!(results[0].1 > 0.);
        for r in &results[1..] {
            assert!((r.0 - results[0].0).length() < 0.1);
            assert_eq!(r.1, results[0].1);
        }
    }
    #[test]
    fn attack_contact_is_once_and_can_be_dodged_or_blocked() {
        let mut g = Guard::new(Vec3::ZERO, 0., 1.);
        g.set_state(State::Attack);
        let mut damage = 0.;
        for _ in 0..70 {
            damage += g
                .advance(1. / 120., &floor(), vec3(50., 0., 48.), timing())
                .damage;
        }
        assert_eq!(damage, 12.);
        for eye in [
            vec3(-50., 0., 48.),
            vec3(150., 0., 48.),
            vec3(50., 0., 200.),
        ] {
            let mut g = Guard::new(Vec3::ZERO, 0., 1.);
            g.set_state(State::Attack);
            let mut damage = 0.;
            for _ in 0..70 {
                damage += g.advance(1. / 120., &floor(), eye, timing()).damage;
            }
            assert_eq!(damage, 0.);
        }
        let wall = World::fixture(&[(vec3(20., -50., 0.), vec3(25., 50., 100.))]);
        let mut g = Guard::new(Vec3::ZERO, 0., 1.);
        g.set_state(State::Attack);
        for _ in 0..70 {
            assert_eq!(
                g.advance(1. / 120., &wall, vec3(50., 0., 48.), timing())
                    .damage,
                0.
            );
        }
    }
    #[test]
    fn guard_does_not_walk_through_wall_or_off_ledge() {
        let world = World::fixture(&[(vec3(-100., -100., -20.), vec3(60., 100., 0.))]);
        let mut feet = Vec3::ZERO;
        for _ in 0..300 {
            feet = walk(&world, feet, Vec3::X, 1.).feet;
        }
        assert!(feet.x < 38. && feet.x > 25.);
        let wall = World::fixture(&[
            (vec3(-100., -100., -20.), vec3(200., 100., 0.)),
            (vec3(60., -100., 0.), vec3(65., 100., 100.)),
        ]);
        let mut feet = Vec3::ZERO;
        for _ in 0..300 {
            feet = walk(&wall, feet, Vec3::X, 1.).feet;
        }
        assert!(feet.x < 37.);
    }
    #[test]
    fn death_cancels_attack_and_remains_dead_until_reset() {
        let mut g = Guard::new(Vec3::ZERO, 0., 1.);
        g.set_state(State::Attack);
        g.hurt(25.);
        assert_eq!(g.health, 30.);
        assert_eq!(g.state, State::Pain);
        g.hurt(30.);
        assert_eq!(g.state, State::Dead);
        assert!(g.hurt(20.).is_none());
        for _ in 0..600 {
            assert_eq!(
                g.advance(1. / 60., &floor(), vec3(50., 0., 48.), timing())
                    .damage,
                0.
            );
        }
        assert_eq!(g.time, 1.);
    }
    #[test]
    fn light_guard_pain_is_per_hit_and_seed_survives_restore() {
        for ranged in [false, true] {
            let mut g = Guard::new(Vec3::ZERO, 0., 1.);
            g.ranged = ranged;
            g.pain_rng = Some(0x5041_494e); // First two draws are above 0.5.
            g.set_state(State::Attack);
            let threshold = if ranged { 35. } else { 25. };
            assert!(g.hurt(threshold / 2.).is_none());
            let mut restored: Guard = serde_json::from_value(serde_json::to_value(&g).unwrap()).unwrap();
            assert!(g.hurt(threshold / 2.).is_none());
            assert!(restored.hurt(threshold / 2.).is_none());
            assert_eq!(g.state, State::Attack);
            assert_eq!(restored.pain_rng, g.pain_rng);
            restored.health = 55.;
            assert!(restored.hurt(threshold).is_some());
            assert_eq!(restored.state, State::Pain);
        }
    }

    #[test]
    fn diamond_melee_has_no_bolt_and_club_charges_from_approach() {
        let w = floor();
        let mut diamond = Guard::diamond(Vec3::ZERO, 0., 1.);
        diamond.set_state(State::Chase);
        let mut damage = 0.;
        for _ in 0..100 {
            damage += diamond.advance(1. / 120., &w, vec3(90., 0., 48.), timing()).damage;
        }
        assert_eq!(damage, 15.);
        assert_eq!(diamond.attacks, 0);
        assert!(diamond.shots.is_empty());

        let mut club = Guard::new(Vec3::ZERO, 0., 1.);
        club.set_state(State::Chase);
        for _ in 0..36 {
            club.advance(1. / 120., &w, vec3(330., 0., 48.), timing());
        }
        assert!(club.charging && club.feet.x > 63.);
    }

    #[test]
    fn diamond_shots_agree_across_frame_rates_and_need_sight() {
        let world = floor();
        let mut results = Vec::new();
        for fps in [30, 60, 144] {
            let mut g = Guard::diamond(Vec3::ZERO, 0., 1.);
            let mut damage = 0.;
            for _ in 0..fps * 5 {
                damage += g
                    .advance(1. / fps as f32, &world, vec3(300., 0., 48.), timing())
                    .damage;
            }
            assert!(g.attacks >= 2 && damage >= 14.);
            results.push((g.attacks, damage));
        }
        assert!(results.iter().all(|r| *r == results[0]));
        let wall = World::fixture(&[
            (vec3(-1000., -1000., -20.), vec3(1000., 1000., 0.)),
            (vec3(120., -100., 0.), vec3(125., 100., 120.)),
        ]);
        let mut g = Guard::diamond(Vec3::ZERO, 0., 1.);
        for _ in 0..600 {
            assert_eq!(
                g.advance(1. / 120., &wall, vec3(300., 0., 48.), timing())
                    .damage,
                0.
            );
        }
        assert_eq!(g.attacks, 0);
    }
    #[test]
    fn diamond_projectile_is_swept_and_can_be_dodged() {
        let shot = Bolt {
            position: vec3(0., 0., 40.),
            direction: Vec3::X,
            age: 0.,
        };
        let mut hit = shot.clone();
        let mut out = Feedback::default();
        assert!(!hit.advance(
            0.5,
            &floor(),
            &Opponents::default().bodies(vec3(250., 0., 48.)),
            &mut out
        ));
        assert_eq!(out.damage, 7.);
        let mut dodge = shot.clone();
        let mut out = Feedback::default();
        assert!(dodge.advance(
            0.5,
            &floor(),
            &Opponents::default().bodies(vec3(250., 100., 48.)),
            &mut out
        ));
        assert_eq!(out.damage, 0.);
        let wall = World::fixture(&[(vec3(120., -100., 0.), vec3(125., 100., 120.))]);
        let mut blocked = shot;
        assert!(!blocked.advance(
            0.5,
            &wall,
            &Opponents::default().bodies(vec3(250., 0., 48.)),
            &mut out
        ));
        assert_eq!(out.damage, 0.);
    }
    #[test]
    fn invisibility_prevents_new_guard_attacks_but_is_not_invulnerability() {
        for ranged in [false, true] {
            let mut g = Guard::new(Vec3::ZERO, 0., 1.);
            g.ranged = ranged;
            g.notarget = true;
            for _ in 0..240 {
                assert_eq!(
                    g.advance(1. / 120., &floor(), vec3(50., 0., 48.), timing())
                        .damage,
                    0.
                );
            }
            assert_eq!(g.state, State::Idle);
            assert_eq!(g.attacks, 0);
            g.notarget = false;
            let mut damage = 0.;
            for _ in 0..240 {
                damage += g
                    .advance(1. / 120., &floor(), vec3(50., 0., 48.), timing())
                    .damage;
            }
            assert!(damage > 0.);
        }
        let mut g = Guard::diamond(Vec3::ZERO, 0., 1.);
        g.notarget = true;
        g.shots.push(Bolt {
            position: vec3(40., 0., 40.),
            direction: Vec3::X,
            age: 0.,
        });
        assert_eq!(
            g.advance(0.05, &floor(), vec3(70., 0., 48.), timing())
                .damage,
            7.
        );
    }
}
