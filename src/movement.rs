//! Fixed-step movement with the PC dry-movement acceleration and step limits.
use crate::collision::{Trace, World, SURF_NO_DAMAGE};
use crate::water::{Immersion, Liquid};
use std::sync::Arc;
#[cfg(test)]
use macroquad::prelude::vec3;
use macroquad::prelude::{Vec2, Vec3};

/// Offset used solely by legacy entry coordinates, not by the view.
pub const EYE_HEIGHT: f32 = 48.;
pub const STANDING_EYE_HEIGHT: f32 = 58.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpawnFeet(pub Vec3);

impl SpawnFeet {
    pub(crate) fn legacy_entry(self) -> Vec3 {
        self.0 + Vec3::Z * EYE_HEIGHT
    }
}
pub const FIXED_DT: f32 = 1. / 120.;
// Brisk walk: about two authored strides per second (51.3-51.7 units each).
pub const WALK_SPEED: f32 = 104.;
const RUN_SPEED: f32 = 320.;
const STEP_HEIGHT: f32 = 31.;
// Separate from the step-up retry, despite using the same trace distance.
const DOWNHILL_SNAP: f32 = 31.;
const FOOTING_PROBE: f32 = 2.;
const RETAIL_FOOTING_PROBE: f32 = 0.25;
pub const GRAVITY: f32 = 800.;
// The PC animation event adds half gravity to the incoming vertical speed.
const JUMP_SPEED: f32 = GRAVITY * 0.5;
const GROUND_Z: f32 = 0.7;
const GROUND_FRICTION: f32 = 6.;
const STOP_SPEED: f32 = 50.;
const GROUND_ACCEL: f32 = 10.;
const AIR_ACCEL: f32 = 2.;
const AIR_SPEED: f32 = 200.;
/// Upright swimmer's shoulders are near 44 units; keep the eye just above water.
pub const FLOAT_DEPTH: f32 = 44.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GaitWeapon {
    #[default]
    None,
    Small,
    Large,
}

impl From<Option<usize>> for GaitWeapon {
    fn from(weapon: Option<usize>) -> Self {
        match weapon {
            None => Self::None,
            Some(4 | 7 | 8) => Self::Large,
            Some(_) => Self::Small,
        }
    }
}

#[derive(Clone, Copy)]
struct Gait {
    clip: usize,
    cap: f32,
}

fn gait(run: bool, back: bool, weapon: GaitWeapon, tea: bool) -> Gait {
    use GaitWeapon::*;
    // Header mean and the speed field are different. The fallback integer
    // caps below are truncation of 1.25 or 2.5 times the unrounded SKA mean.
    let (clip, ordinary, powered) = match (run, back, weapon) {
        (false, false, None) => (1, 64., 129.),
        (false, false, Small) => (7, 64., 129.),
        (false, false, Large) => (9, 64., 128.),
        (true, false, None) => (2, 216., 432.),
        (true, false, Small) => (8, 217., 434.),
        (true, false, Large) => (10, 218., 436.),
        (false, true, None | Small) => (32, 54., 108.),
        (false, true, Large) => (33, 54., 108.),
        (true, true, None) => (34, 196., 393.),
        (true, true, Small) => (35, 196., 393.),
        (true, true, Large) => (36, 191., 382.),
    };
    Gait { clip, cap: if tea { powered } else { ordinary } }
}

fn damage_kick(authored: Vec3, client_self_hit: bool, flags: u32) -> Vec3 {
    if !authored.is_finite() || flags & 0x8 != 0 { return Vec3::ZERO; }
    // The vector supplied by this bridge is direction times authored kick.
    // Alice's mass is 200 and her default knockback multiplier is 1.
    let factor = 500. / 200. * if client_self_hit { 0.25 } else { 1. };
    let mut velocity = authored * factor;
    if flags & 0x10 != 0 { velocity.z = velocity.z.min(75.); }
    velocity
}

fn default_air_speed() -> f32 {
    AIR_SPEED
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct JumpRequest {
    remaining: u8,
    running: bool,
    #[serde(serialize_with = "serialize_jump_support")]
    support: crate::collision::SupportKey,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    from_slide: bool,
}

// A pending jump on a live actor may be discarded after restore, but must
// not introduce a support variant that older save readers cannot load.
fn serialize_jump_support<S: serde::Serializer>(
    support: &crate::collision::SupportKey, serializer: S,
) -> Result<S::Ok, S::Error> {
    use crate::collision::SupportKey;
    use serde::Serialize as _;
    match support {
        SupportKey::Body(_) => SupportKey::World.serialize(serializer),
        other => other.serialize(serializer),
    }
}

fn jump_delay(run: bool) -> u8 {
    // At 120 Hz, the authored frame marks 1 and 7 are 6 and 42 slices.
    if run { 6 } else { 42 }
}

fn signed_command(yaw: f32, wish: Vec2, rise: f32) -> Vec3 {
    let (sin, cos) = yaw.sin_cos();
    let forward = Vec2::new(cos, sin);
    let right = Vec2::new(sin, -cos);
    let byte = |v: f32| (v.clamp(-1., 1.) * 127.).round();
    let cmd = Vec3::new(byte(wish.dot(forward)), byte(wish.dot(right)), byte(rise));
    cmd.normalize_or_zero() * (cmd.abs().max_element() / 127.)
}

/// Map a radial analog stick (length <= 1) onto the square that `signed_command`
/// expects, so a full push at 45 degrees gives full speed like two keys do.
/// Direction is kept; a gentle tilt keeps its proportional magnitude.
pub(crate) fn square_stick(stick: Vec2) -> Vec2 {
    let largest = stick.abs().max_element();
    if largest > f32::EPSILON && stick.is_finite() {
        stick * (stick.length().min(1.) / largest)
    } else {
        Vec2::ZERO
    }
}

fn signed_wish(yaw: f32, wish: Vec2, rise: f32) -> Vec2 {
    let (sin, cos) = yaw.sin_cos();
    let command = signed_command(yaw, wish, rise);
    Vec2::new(cos, sin) * command.x + Vec2::new(sin, -cos) * command.y
}

fn signed_swim(yaw: f32, pitch: f32, wish: Vec2, rise: f32) -> Vec3 {
    let (sin, cos) = yaw.sin_cos();
    let (slope, horizontal) = pitch.sin_cos();
    let command = signed_command(yaw, wish, rise);
    Vec3::new(cos * horizontal, sin * horizontal, slope) * command.x
        + Vec3::new(sin, -cos, 0.) * command.y + Vec3::Z * command.z
}


#[derive(Clone)]
struct RootClips(Arc<[crate::skeletal::Animation]>);
impl std::fmt::Debug for RootClips {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RootClips").field(&self.0.len()).finish()
    }
}

/// Integrate signed frame deltas, weighted by the fraction of each interval
/// covered. A one-shot action clamps at the last pose, while gait can wrap.
pub(crate) fn signed_root_interval<D>(
    frames: usize,
    frame_time: f32,
    start_time: f32,
    end_time: f32,
    looping: bool,
    mut frame_delta: impl FnMut(usize) -> D,
) -> D
where
    D: Default + std::ops::AddAssign + std::ops::Mul<f32, Output = D>,
{
    let start = start_time / frame_time;
    let end = end_time / frame_time;
    let mut delta = D::default();
    for frame in start.floor() as usize..end.ceil() as usize {
        let overlap = (end.min(frame as f32 + 1.) - start.max(frame as f32)).max(0.);
        let index = if looping { frame % frames } else { frame };
        // The terminal export sample is not a displacement interval. The
        // signed sum up to it matches the stock SKA total-delta header.
        if index + 1 < frames {
            delta += frame_delta(index) * overlap;
        }
    }
    delta
}

fn root_slice(clip: &crate::skeletal::Animation, phase: f32) -> Vec2 {
    signed_root_interval(clip.frames.len(), clip.frame_time, phase, phase + FIXED_DT, true,
        |frame| clip.frames[frame].delta.truncate())
}

#[derive(Clone, Copy, Default)]
pub struct Controls {
    pub use_pressed: bool,
    /// Current Use command, independent of the one-shot press.
    pub use_held: bool,
    pub wish: Vec2,
    /// Full look-relative direction, used only in water.
    pub swim: Vec3,
    /// Held ascent/descent input; unlike jumping this is not edge-triggered.
    pub rise: f32,
    pub jump: bool,
    pub run: bool,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Climb {
    start: Vec3,
    raised: Vec3,
    end: Vec3,
    elapsed: f32,
    #[serde(default = "legacy_climb_duration")]
    duration: f32,
}

fn legacy_climb_duration() -> f32 { 0.65 }

/// What `Player::migrate_to_retail_motion` did to a restored player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetailMigration {
    /// The save already used retail motion.
    Unchanged,
    /// Policy switched; no grip was in flight.
    Policy,
    /// Policy switched; the Cartesian grip is now an angular hold at the same pose.
    AngularGrip,
    /// Policy switched; the Cartesian grip finishes on its own controller.
    CartesianGrip,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RopeGrip {
    pub id: crate::entity::Id,
    pub length: f32,
    pub rise: f32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FallEvent {
    #[default]
    None,
    Soft,
    Light,
    Hard,
    Severe,
}
impl FallEvent {
    pub(crate) fn from_score(score: f32) -> Self {
        if !score.is_finite() {
            Self::None
        } else if score > 135. {
            Self::Severe
        } else if score > 95. {
            Self::Hard
        } else if score > 60. {
            Self::Light
        } else if score > 14. {
            Self::Soft
        } else {
            Self::None
        }
    }
}

#[derive(Clone, Copy)]
struct FallSample {
    feet_z: f32,
    velocity_z: f32,
    gravity: f32,
    water_level: u8,
}
impl FallSample {
    fn impact(self, contact_z: f32) -> Option<f32> {
        let acceleration = -self.gravity;
        let dz = contact_z - self.feet_z;
        let discriminant = self.velocity_z * self.velocity_z + 2. * acceleration * dz;
        if acceleration == 0. || !discriminant.is_finite() || discriminant < 0. {
            return None;
        }
        let time = (-self.velocity_z - discriminant.sqrt()) / acceleration;
        let impact = self.velocity_z + acceleration * time;
        impact.is_finite().then_some(impact)
    }

    fn landing(self, contact_z: f32, surface_flags: i32) -> (FallEvent, f32) {
        if surface_flags & SURF_NO_DAMAGE != 0 || self.water_level >= 3 {
            return (FallEvent::None, 0.);
        }
        let Some(impact) = self.impact(contact_z) else {
            return (FallEvent::None, 0.);
        };
        let attenuation: f32 = [1., 0.5, 0.25][self.water_level as usize];
        let score = 0.0001 * (impact * impact) * attenuation;
        (
            FallEvent::from_score(score),
            impact.abs() * attenuation.sqrt(),
        )
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Player {
    #[serde(default)]
    retail_motion: bool,
    #[serde(default = "default_air_speed")]
    air_speed: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jump_request: Option<JumpRequest>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) running_launch: bool,
    #[serde(default)]
    water_jump_ticks: u16,
    #[serde(default)]
    gait_phase: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gait_clip: Option<usize>,
    #[serde(skip)]
    gait_weapon: GaitWeapon,
    #[serde(skip)]
    gait_yaw: Option<f32>,
    /// User control mode and yaw are frame context, never part of a save or digest.
    #[serde(skip)]
    pub(crate) locked_view_yaw: Option<f32>,
    #[serde(skip)]
    gait_pitch: f32,
    #[serde(skip)]
    gait_clips: Option<RootClips>,
    #[serde(default, skip_serializing_if = "crate::traversal::ForceGates::is_empty")]
    force_gates: crate::traversal::ForceGates,
    #[serde(default, skip_serializing_if = "crate::water::HazardClock::is_idle")]
    hazard_clock: crate::water::HazardClock,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledge: Option<crate::ledge::Hang>,
    #[serde(default, skip_serializing_if = "zero")]
    ledge_cooldown: f32,
    #[serde(skip)]
    pub tea: bool,
    #[serde(default)]
    pub breath: crate::water::Breath,
    #[serde(default)]
    pub rope: Option<RopeGrip>,
    #[serde(default, skip_serializing_if = "crate::rope::Swings::empty")]
    pub(crate) swings: crate::rope::Swings,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) grip_impaired: bool,
    /// An accepted state transition waits for movement, even across a quicksave.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    grip_pain_release: bool,
    #[serde(skip)]
    grip_dead: bool,
    #[serde(default, skip_serializing_if = "crate::rope::RegrabLockouts::is_empty")]
    rope_lockouts: crate::rope::RegrabLockouts,
    #[serde(default, skip_serializing_if = "zero")]
    managed_rope_clock: f32,
    #[serde(default)]
    pub knockback_time: f32,
    #[serde(default)]
    pub updraft_time: f32,
    #[serde(default)]
    pub script_motion: u8,
    /// Per-frame presentation from a controller-owned rope; the grip itself is
    /// already saved by that controller. A resumed simulation recomputes this.
    #[serde(skip)]
    pub script_rope_rise: f32,
    #[serde(skip)]
    pub script_rope_length: Option<f32>,
    #[serde(default)]
    pub script_facing: f32,
    pub steam: bool,
    pub feet: Vec3,
    pub velocity: Vec3,
    pub grounded: bool,
    #[serde(skip)]
    pub(crate) sliding: bool,
    pub ground_normal: Vec3,
    pub jumps: u64,
    pub landings: u64,
    /// Dry-equivalent impact speed for existing route and diagnostic callers.
    pub landing_speed: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fatal_fall_age: Option<f32>,
    #[serde(skip)]
    pub(crate) landing_event: FallEvent,
    pub immersion: Immersion,
    pub swimming: bool,
    pub liquid_damage: f32,
    #[serde(default, skip_serializing_if = "crate::water::LiquidHits::empty")]
    liquid_hits: crate::water::LiquidHits,
    pub climbs: u64,
    pub climb_height: f32,
    pub climb_direction: Vec2,
    climb: Option<Climb>,
}
impl Player {
    pub fn validate_save(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (0. ..=0.5).contains(&self.ledge_cooldown),
            "Invalid ledge release timer"
        );
        if let Some(hang) = &self.ledge {
            hang.validate()?;
            anyhow::ensure!(
                self.rope.is_none()
                    && self.climb.is_none()
                    && self.script_motion == 0
                    && !self.grounded
                    && !self.swimming,
                "Conflicting saved ledge state"
            );
        }
        self.breath.validate()?;
        self.force_gates.validate()?;
        anyhow::ensure!(
            (AIR_SPEED..=AIR_SPEED * 2.).contains(&self.air_speed)
                && self.fatal_fall_age.is_none_or(|age| (0. ..=2.1).contains(&age))
                && self.water_jump_ticks <= 240
                && (0. ..=2.).contains(&self.gait_phase)
                && self.gait_clip.is_none_or(|clip| clip < 37)
                && self.jump_request.is_none_or(|r| (1..=jump_delay(r.running)).contains(&r.remaining)),
            "Invalid saved retail motion state"
        );
        self.rope_lockouts.validate()?;
        self.swings.validate()?;
        anyhow::ensure!(
            !self.grip_pain_release || self.swings.owner().is_some(),
            "Saved pain release has no angular rope grip"
        );
        anyhow::ensure!((0. ..FIXED_DT).contains(&self.managed_rope_clock), "Invalid managed rope clock");
        anyhow::ensure!(
            (0.0..=0.1).contains(&self.updraft_time)
                && (0.0..=0.25).contains(&self.knockback_time)
                && self.rope.as_ref().is_none_or(|r| r.length.is_finite()
                    && r.length >= 32.
                    && r.length <= 10000.
                    && (-1.0..=1.).contains(&r.rise)),
            "Invalid saved movement restraint"
        );
        anyhow::ensure!(
            self.script_motion <= 3
                && self.script_facing.is_finite()
                && self.velocity.length() <= 10000.
                && self.ground_normal.is_finite()
                && self.ground_normal.length_squared() <= 1.01
                && self.immersion.level <= 3
                && self.liquid_damage.is_finite() && self.liquid_damage >= 0.
                && self.liquid_hits.valid(),
            "Invalid saved movement state: velocity {:?}, ground {:?}, motion {}, facing {}, water {}, damage {}",
            self.velocity, self.ground_normal, self.script_motion, self.script_facing, self.immersion.level, self.liquid_damage
        );
        if let Some(c) = &self.climb {
            anyhow::ensure!(
                [0.65, 1.25, 1.65, 2.25].contains(&c.duration)
                    && (0.0..=c.duration).contains(&c.elapsed)
                    && c.start.is_finite()
                    && c.raised.is_finite()
                    && c.end.is_finite(),
                "Invalid saved climb"
            );
        }
        Ok(())
    }
    pub fn new(feet: Vec3) -> Self {
        Self {
            retail_motion: Self::shipped_retail_motion(),
            air_speed: AIR_SPEED,
            jump_request: None,
            running_launch: false,
            water_jump_ticks: 0,
            gait_phase: 0.,
            gait_clip: None,
            gait_weapon: GaitWeapon::default(),
            gait_yaw: None,
            locked_view_yaw: None,
            gait_pitch: 0.,
            gait_clips: None,
            hazard_clock: Default::default(),
            force_gates: Default::default(),
            ledge: None,
            ledge_cooldown: 0.,
            tea: false,
            breath: Default::default(),
            rope: None,
            swings: Default::default(),
            grip_impaired: false,
            grip_pain_release: false,
            grip_dead: false,
            rope_lockouts: Default::default(),
            managed_rope_clock: 0.,
            knockback_time: 0.,
            updraft_time: 0.,
            script_motion: 0,
            script_rope_rise: 0.,
            script_rope_length: None,
            script_facing: 0.,
            steam: false,
            feet,
            velocity: Vec3::ZERO,
            grounded: false,
            sliding: false,
            ground_normal: Vec3::Z,
            jumps: 0,
            landings: 0,
            landing_speed: 0.,
            fatal_fall_age: None,
            landing_event: FallEvent::None,
            immersion: Immersion::default(),
            swimming: false,
            liquid_damage: 0.,
            liquid_hits: Default::default(),
            climbs: 0,
            climb_height: 0.,
            climb_direction: Vec2::ZERO,
            climb: None,
        }
    }
    pub(crate) fn take_liquid_hits(&mut self) -> impl Iterator<Item = (crate::water::Liquid, f32)> {
        let amount = std::mem::take(&mut self.liquid_damage);
        let mut hits = std::mem::take(&mut self.liquid_hits);
        if amount == 0. { hits = Default::default(); }
        else if hits.empty() { hits.record(self.immersion.kind, amount); }
        hits.hits()
    }

    pub(crate) fn uses_retail_motion(&self) -> bool {
        self.retail_motion
    }

    /// The movement policy of a newly constructed player: retail 1:1
    /// locomotion on PS Vita, and on the host only when the environment opts in.
    /// Restored legacy saves move to it through `migrate_to_retail_motion`.
    pub(crate) fn shipped_retail_motion() -> bool {
        std::env::var_os("LOOKING_GLASS_RETAIL_MOVEMENT")
            .map_or(cfg!(target_os = "vita"), |v| v == "1")
    }

    /// Move a player restored from a legacy-policy save (v1.0 or an older
    /// v1.1 slot) onto retail motion, which owns the S15 angular rope. Call it
    /// after `validate_world` accepted the legacy state. A legacy Cartesian
    /// grip on an ordinary rope is held at the same body pose by the angular
    /// controller when that pose is representable; otherwise it stays on the
    /// Cartesian controller, which retail motion still steps and releases, and
    /// the next grab is angular. Managed (Pandemonium) grips belong to their
    /// owner and migrate there. Retail state the legacy policy never writes
    /// starts empty.
    pub(crate) fn migrate_to_retail_motion(&mut self, world: &World) -> RetailMigration {
        if self.retail_motion {
            return RetailMigration::Unchanged;
        }
        self.retail_motion = true;
        self.jump_request = None;
        self.running_launch = false;
        let Some(grip) = self.rope.clone() else {
            return RetailMigration::Policy;
        };
        let Some(r) = world.traversal.rope(grip.id).filter(|_| !world.traversal.managed_ropes) else {
            return RetailMigration::CartesianGrip;
        };
        match self.swings.adopt(world, r, self.feet, self.velocity) {
            Some(span) => {
                self.velocity = Vec3::ZERO;
                self.rope = Some(RopeGrip { id: grip.id, length: span, rise: 0. });
                self.script_rope_length = Some(span);
                RetailMigration::AngularGrip
            }
            None => RetailMigration::CartesianGrip,
        }
    }

    #[cfg(test)]
    pub(crate) fn retail(feet: Vec3) -> Self {
        let mut player = Self::new(feet);
        player.retail_motion = true;
        player
    }

    #[cfg(test)]
    pub(crate) fn legacy(feet: Vec3) -> Self {
        let mut player = Self::new(feet);
        player.retail_motion = false;
        player
    }

    /// Ticks scripted movement whose wish is already in world space. The
    /// camera yaw would otherwise quantize it as a stick and pick backpedal
    /// gaits; the presentation yaw is restored afterwards.
    pub(crate) fn tick_world_relative(&mut self, world: &World, input: Controls) {
        let yaw = self.gait_yaw.take();
        self.tick(world, input);
        self.gait_yaw = yaw;
    }

    fn sample_immersion(&self, world: &World, feet: Vec3) -> Immersion {
        if self.retail_motion { Immersion::sample(world, feet) }
        else { Immersion::sample_legacy(world, feet) }
    }

    pub(crate) fn gait_pose(&self) -> Option<(usize, f32)> {
        self.gait_clip.map(|clip| (clip, self.gait_phase))
    }

    pub(crate) fn locked_backpedal_clip(&self, running: bool) -> Option<usize> {
        let yaw = self.locked_view_yaw?;
        (self.velocity.truncate().dot(Vec2::from_angle(yaw)) < -1.)
            .then(|| gait(running, true, self.gait_weapon, self.tea).clip)
    }

    pub(crate) fn set_gait_context(
        &mut self,
        yaw: f32,
        pitch: f32,
        weapon: Option<usize>,
        clips: Arc<[crate::skeletal::Animation]>,
    ) {
        self.gait_yaw = Some(yaw);
        self.gait_pitch = pitch;
        self.gait_weapon = weapon.into();
        self.gait_clips = Some(RootClips(clips));
    }

    pub(crate) fn jump_pose(&self) -> Option<(bool, f32)> {
        self.jump_request.map(|request| (
            request.running,
            (jump_delay(request.running) - request.remaining) as f32 * FIXED_DT,
        ))
    }

    /// A grounded body with a floor contact whose support re-trace picks no owner
    /// (a tie at a seam) keeps its pending support, or stands on the world for a
    /// new request, so a jump press is not silently dropped.
    fn unresolved_support(&self, ground: crate::collision::Trace) -> Option<crate::collision::SupportKey> {
        (self.grounded && !ground.start_solid && ground.fraction < 1.)
            .then(|| self.jump_request.map_or(crate::collision::SupportKey::World, |r| r.support))
    }

    fn schedule_jump(
        &mut self, input: Controls, support: Option<crate::collision::SupportKey>,
    ) -> bool {
        if !self.retail_motion {
            return input.jump && self.grounded;
        }
        let Some(support) = support.filter(|_| (self.grounded || self.sliding) && self.knockback_time <= 0.) else {
            self.jump_request = None;
            return false;
        };
        if let Some(request) = &mut self.jump_request {
            if request.support != support || request.from_slide != self.sliding {
                self.jump_request = None;
                return false;
            }
            request.remaining -= 1;
            if request.remaining == 0 {
                self.running_launch = request.running;
                self.jump_request = None;
                crate::route::trace(|| format!("jump impulse at {:?}", self.feet));
                return true;
            }
        } else if input.jump {
            let running = !self.sliding && input.run && input.wish.length_squared() > 0.01;
            // The takeoff alias restarts the run file at frame zero.
            self.gait_clip = None;
            self.gait_phase = 0.;
            self.jump_request = Some(JumpRequest {
                remaining: jump_delay(running), running, support, from_slide: self.sliding,
            });
            crate::route::trace(|| format!("jump request: running={running} at {:?}", self.feet));
        }
        false
    }

    fn gait_delta(&mut self, clip: usize, forward: Vec2) -> Option<Vec2> {
        let animation = self.gait_clips.as_ref()?.0.get(clip)?;
        if self.gait_clip != Some(clip) {
            self.gait_phase = 0.;
            self.gait_clip = Some(clip);
        }
        let delta = root_slice(animation, self.gait_phase);
        self.gait_phase = (self.gait_phase + FIXED_DT).rem_euclid(animation.duration());
        Some(forward * delta.x + Vec2::new(-forward.y, forward.x) * delta.y)
    }

    pub fn cancel_climb(&mut self) {
        self.climb = None;
        if self.ledge.take().is_some() {
            self.ledge_cooldown = 0.5;
        }
    }
    pub fn release_rope(&mut self) {
        if let Some(grip) = self.rope.take() {
            self.finish_rope_release(grip.id, None);
        } else if let Some(id) = self.swings.owner() {
            self.finish_rope_release(id, None);
        } else if self.script_motion == 1 {
            self.script_motion = 0;
        }
    }

    pub(crate) fn rope_locked(&self, id: crate::entity::Id) -> bool {
        self.rope_lockouts.blocks(id)
    }

    pub(crate) fn tick_rope_lockouts(&mut self) {
        self.rope_lockouts.tick();
    }

    pub(crate) fn advance_managed_rope_lockouts(&mut self, dt: f32) {
        self.managed_rope_clock += dt.clamp(0., 0.1);
        while self.managed_rope_clock >= FIXED_DT {
            self.managed_rope_clock -= FIXED_DT;
            self.tick_rope_lockouts();
        }
        self.knockback_time = (self.knockback_time - dt.clamp(0., 0.1)).max(0.);
    }

    pub(crate) fn prepare_rope_damage(&mut self, stats: &mut crate::inventory::Stats) {
        self.grip_dead = !stats.alive();
        self.grip_impaired = stats.pain.current.is_some() || self.grip_dead;
        // Stock PAIN reads the damage signal at 0x100a6fc0, and the state
        // evaluator clears it at 0x100afe37 even if CHANCE misses (or Alice
        // isn't on a rope). The queued pain animation is independent.
        let hit = stats.pain.take_damage_signal();
        // Retail has already left the held state once CHANCE succeeds. Don't
        // reroll while our fixed clock is still waiting to apply that release.
        if hit && !self.grip_dead && !self.grip_pain_release && self.swings.owner().is_some() {
            let draw = stats.pain.rope_release_draw();
            self.grip_pain_release = draw < 0.1;
            crate::route::trace(|| format!(
                "rope pain grip={:?} draw={draw:.6} release={}", self.swings.owner(), self.grip_pain_release
            ));
        }
    }

    pub(crate) fn angular_pain_release(&self) -> bool {
        self.grip_dead || self.grip_pain_release
    }

    pub(crate) fn release_rope_with_controls(
        &mut self, world: &World, id: crate::entity::Id, length: f32, jump_off: bool, input: Controls,
    ) {
        let angular = self.swings.held(id);
        let supported = if angular {
            self.swings.import_held_velocity(&mut self.velocity);
            // Held motion deliberately clears `grounded`. Recheck the actual
            // footing, using the dry walk predicate, at the exact release pose.
            let end = self.feet - Vec3::Z * RETAIL_FOOTING_PROBE;
            let hit = world.body_trace(self.feet, end);
            walkable(hit, world.landing_surface_flags(self.feet, end, hit))
                && !leaving_plane(self.velocity, hit.normal)
        } else {
            self.grounded
        };
        let launch = (jump_off && !supported).then(|| {
            let (z, xy) = self.gait_yaw.map_or(0., |_| self.gait_pitch).sin_cos();
            ((self.facing_vector(input.wish) * xy).extend(z), length)
        });
        self.finish_rope_release(id, launch);
    }

    fn finish_rope_release(&mut self, id: crate::entity::Id, launch: Option<(Vec3, f32)>) {
        self.rope_lockouts.release(id);
        let angular_launch = self.swings.release(id, launch);
        self.grip_pain_release = false;
        if self.script_motion == 1 {
            self.script_motion = 0;
        }
        self.script_rope_length = None;
        self.script_rope_rise = 0.;
        if launch.is_some() {
            if let Some(velocity) = angular_launch {
                self.velocity += velocity;
            } else {
                crate::rope::jump_off(&mut self.velocity, self.script_facing);
            }
            // Suppress competing movement on the release slice.
            self.knockback_time = self.knockback_time.max(FIXED_DT);
        }
    }

    /// Apply an authored impulse once. Briefly protect it from input acceleration;
    /// collision still clips the resulting velocity on every fixed tick.
    pub fn knockback(&mut self, impulse: Vec3) {
        if !impulse.is_finite() || impulse.length_squared() < 0.01 {
            return;
        }
        self.cancel_climb();
        if self.swings.owner().is_some() {
            // Keep the new impulse live even when the previous saved
            // velocity was only the angular grip's swept displacement.
            self.swings.import_held_velocity(&mut self.velocity);
        } else {
            self.release_rope();
        }
        self.velocity = (self.velocity + impulse).clamp_length_max(10000.);
        self.knockback_time = 0.2;
        if self.velocity.z > 1. {
            self.grounded = false;
        }
    }
    pub(crate) fn apply_authored_damage_kick(&mut self, authored: Vec3, client_self_hit: bool, flags: u32) {
        if self.retail_motion {
            let impulse = damage_kick(authored, client_self_hit, flags);
            self.swings.import_held_velocity(&mut self.velocity);
            self.velocity = (self.velocity + impulse).clamp_length_max(10000.);
            if impulse.z > 1. {
                self.grounded = false;
            }
        } else {
            self.knockback(authored * 2.5);
        }
    }

    pub(crate) fn rope_hand(&self) -> Vec3 { self.swings.hand(self.feet) }

    /// Airborne retail motion mounts a rope on touch and camera facing; the
    /// use key does not grab there, so the prompt must not name it.
    pub(crate) const RETAIL_ROPE_PROMPT: &'static str = "Jump toward the rope";
    /// Grounded retail motion mounts only with Use (`ROPE_USE`).
    pub(crate) const GROUNDED_ROPE_PROMPT: &'static str = "E grab rope";

    /// Stock `global/alice_torso.st` enters `ROPE_HANG` on `!ONGROUND
    /// TOUCHED_ROPE` and `ROPE_USE` on `ONGROUND USE TOUCHED_ROPE`. A rope
    /// touch therefore mounts automatically in the air or water, while a
    /// grounded touch needs the current Use command.
    pub(crate) fn rope_touch_admitted(&self, use_active: bool) -> bool {
        !self.grounded || use_active
    }

    pub(crate) fn retail_rope_prompt(&self) -> &'static str {
        if self.grounded { Self::GROUNDED_ROPE_PROMPT } else { Self::RETAIL_ROPE_PROMPT }
    }

    pub fn rope_prompt(&self, world: &World) -> Option<&'static str> {
        if self.ledge.is_some() {
            Some("Forward or Space pull up / A-D move along edge / Back or Ctrl let go")
        } else if self.rope.is_some() {
            Some("E release rope / Space up / Ctrl down / WASD swing")
        } else if self.retail_motion {
            self.swings.available(world, self, self.facing_vector(Vec2::ZERO), false).map(|_| self.retail_rope_prompt())
        } else {
            crate::rope::nearest_available(world, self.eye(), 76., &self.rope_lockouts)
                .map(|_| "E grab rope")
        }
    }
    pub fn validate_world(&self, world: &World) -> anyhow::Result<()> {
        self.swings.validate_world(world, self)?;
        if let Some(hang) = &self.ledge {
            anyhow::ensure!(
                hang.valid_contact(world)
                    && hang.matches_position(world, self.feet)
                    && world.body_clear(self.feet),
                "Saved ledge is unavailable"
            );
        }
        if let Some(g) = &self.rope {
            let r = world
                .traversal
                .rope(g.id)
                .ok_or_else(|| anyhow::anyhow!("Saved rope is unavailable"))?;
            anyhow::ensure!(
                g.length <= r.length
                    && (self.rope_hand().distance(r.anchor) - g.length).abs() < 0.1
                    && self.script_motion == 1
                    && self.climb.is_none(),
                "Saved rope grip is detached"
            );
        }
        Ok(())
    }
    fn dry_wish(&self, input: Controls) -> Vec2 {
        self.gait_yaw.map_or(input.wish.clamp_length_max(1.), |yaw| signed_wish(yaw, input.wish, input.rise))
    }

    pub(crate) fn step_angular_rope(
        &mut self, world: &World, rope: &crate::traversal::Rope, span: &mut f32, input: Controls, dt: f32,
    ) {
        let wish = self.dry_wish(input);
        self.swings.step(world, rope, &mut self.feet, span, &mut self.velocity, input.rise, wish, self.air_speed, dt);
    }

    fn tick_rope(&mut self, world: &World, input: &mut Controls) -> bool {
        // Keep Space's existing climb binding. E while rising jumps off, as
        // does a jump-only edge from callers that expose a separate control.
        let jump_off = (input.jump && input.rise <= 0.) || (input.use_pressed && input.rise > 0.);
        let angular = self.swings.owner().is_some();
        let forced = if angular { self.angular_pain_release() } else { self.grip_impaired };
        if input.use_pressed || jump_off || forced {
            if let Some(grip) = self.rope.take() {
                let length = world.traversal.rope(grip.id).map_or(grip.length, |r| r.length);
                let boost = if angular { jump_off || forced } else { jump_off && !forced };
                let before = self.velocity;
                self.release_rope_with_controls(world, grip.id, length, boost, *input);
                if angular && forced {
                    crate::route::trace(|| format!(
                        "rope pain release grip={:?} at {:?} velocity {before:?} -> {:?}",
                        grip.id, self.feet, self.velocity
                    ));
                }
                input.jump = false;
                input.use_pressed = false;
                return false;
            }
        }
        if self.retail_motion && self.knockback_time <= 0. && self.ledge.is_none() && self.climb.is_none()
            && self.rope_touch_admitted(input.use_held || input.use_pressed)
        {
            if let Some(r) = self.swings.available(world, self, self.facing_vector(input.wish), false) {
                if let Some(length) = self.swings.mount(world, r, &mut self.feet, self.velocity) {
                    self.velocity = Vec3::ZERO;
                    self.rope = Some(RopeGrip { id: r.id, length, rise: 0. });
                }
            }
        } else if !self.retail_motion && self.rope.is_none() && self.knockback_time <= 0. && !self.grip_impaired {
            let automatic = !self.grounded && self.immersion.level < 2;
            if input.use_pressed || automatic {
                if let Some(r) = crate::rope::nearest_available(
                    world,
                    self.eye(),
                    if input.use_pressed { 76. } else { 28. },
                    &self.rope_lockouts,
                ) {
                    let hand = self.feet + Vec3::Z * 40.;
                    let length = hand.distance(r.anchor).clamp(32., r.length);
                    let end =
                        r.anchor + (hand - r.anchor).normalize_or_zero() * length - Vec3::Z * 40.;
                    let t = world.body_trace(self.feet, end);
                    if !t.start_solid && t.fraction >= 1. && world.body_clear(end) {
                        self.feet = end;
                        self.climb = None;
                        self.rope = Some(RopeGrip {
                            id: r.id,
                            length,
                            rise: 0.,
                        });
                    }
                }
            }
        }
        let Some(mut g) = self.rope.take() else {
            return false;
        };
        let Some(r) = world.traversal.rope(g.id) else {
            self.rope = Some(g);
            self.release_rope();
            return false;
        };
        let before = g.length;
        if self.swings.held(g.id) {
            self.step_angular_rope(world, r, &mut g.length, *input, FIXED_DT);
        } else {
            crate::rope::step_grip(
                world,
                r.anchor,
                r.length,
                &mut self.feet,
                &mut g.length,
                &mut self.velocity,
                *input,
                FIXED_DT,
            );
        }
        g.rise = if (before - g.length).abs() > 0.001 {
            (before - g.length).signum()
        } else {
            0.
        };
        self.rope = Some(g);
        self.script_facing =
            crate::rope::grip_facing(r.anchor, self.feet, self.script_facing, FIXED_DT);
        self.script_motion = 1;
        self.grounded = false;
        self.swimming = false;
        self.immersion = self.sample_immersion(world, self.feet);
        true
    }
    pub fn eye(&self) -> Vec3 {
        self.feet + Vec3::Z * STANDING_EYE_HEIGHT
    }
    /// A blocked spawn may be lifted slightly, never teleported sideways through geometry.
    pub fn spawn(world: &World, legacy_entry: Vec3) -> Option<Self> {
        Self::spawn_at_feet(world, SpawnFeet(legacy_entry - Vec3::Z * EYE_HEIGHT))
    }

    pub(crate) fn spawn_at_feet(world: &World, SpawnFeet(base): SpawnFeet) -> Option<Self> {
        (0..=16)
            .map(|i| base + Vec3::Z * (i * 8) as f32)
            .find(|&p| world.body_clear(p))
            .map(|feet| {
                let mut player = Self::new(feet);
                player.immersion = player.sample_immersion(world, feet);
                player.swimming = player.immersion.level >= 2;
                // The first rendered pose must already reflect actual support.
                // Elevated cinematic starts remain airborne until they land.
                let support = world.body_trace(feet, feet - Vec3::Z * 2.);
                player.grounded = !player.swimming
                    && !support.start_solid
                    && support.fraction < 1.
                    && support.normal.z >= GROUND_Z;
                if player.grounded {
                    player.ground_normal = support.normal;
                }
                player
            })
    }
    pub(crate) fn begin_fatal_fall(&mut self) {
        if self.fatal_fall_age.is_some() {
            return;
        }
        self.fatal_fall_age = Some(0.);
        self.cancel_climb();
        self.release_rope();
        self.jump_request = None;
        self.grounded = false;
        self.sliding = false;
        self.swimming = false;
        self.velocity.z *= 0.75;
    }

    pub(crate) fn in_fatal_fall(&self) -> bool {
        self.fatal_fall_age.is_some()
    }

    pub(crate) fn fatal_fall_frozen(&self) -> bool {
        self.fatal_fall_age.is_some_and(|age| age >= 0.1)
    }

    pub(crate) fn fatal_fall_scale(&self) -> f32 {
        self.fatal_fall_age.map_or(1., |age| {
            let shrink_steps = ((age * 10. + 0.00001).floor() - 1.).max(0.);
            (1. - shrink_steps * 0.05).max(0.)
        })
    }

    pub(crate) fn advance_fatal_fall(&mut self, world: &World, dt: f32) -> bool {
        let Some(age) = &mut self.fatal_fall_age else { return false };
        // The script captures a fake body after the initial .1-second fall.
        // Fade size in the twenty authored .1-second steps at that origin.
        let dt = dt.clamp(0., 0.05);
        let moving = dt.min((0.1 - *age).max(0.));
        *age = (*age + dt).min(2.1);
        if moving > 0. {
            const FALL_GRAVITY: f32 = GRAVITY * 0.01;
            let midpoint = self.velocity - Vec3::Z * (FALL_GRAVITY * moving * 0.5);
            let (feet, clipped) = slide(world, self.feet, midpoint, moving);
            self.feet = feet;
            self.velocity = clipped - Vec3::Z * (FALL_GRAVITY * moving * 0.5);
        }
        *age >= 2.1 - 0.000001
    }

    pub fn tick(&mut self, world: &World, mut input: Controls) {
        if self.fatal_fall_age.is_some() {
            self.advance_fatal_fall(world, FIXED_DT);
            return;
        }
        self.sliding = false;
        self.ledge_cooldown = (self.ledge_cooldown - FIXED_DT).max(0.);
        self.rope_lockouts.tick();
        self.swings.free_step(world, FIXED_DT);
        self.knockback_time = (self.knockback_time - FIXED_DT).max(0.);
        self.force_gates.tick();
        let thermal = if self.retail_motion {
            world.traversal.thermal_retail(self.feet, &mut self.velocity, &mut self.force_gates)
        } else {
            world.traversal.updraft(self.feet)
        };
        self.steam = thermal || world.traversal.updraft(self.feet);
        self.updraft_time = if thermal {
            0.1
        } else {
            (self.updraft_time - FIXED_DT).max(0.)
        };
        let gravity = if self.updraft_time > 0. {
            -GRAVITY * 0.25
        } else {
            GRAVITY
        };
        if thermal && !self.retail_motion {
            // The original damps rising/falling velocity above +/-50 per contact.
            if self.velocity.z > 50. {
                self.velocity.z *= 0.9_f32.powf(FIXED_DT * 20.);
            } else if self.velocity.z < -50. {
                self.velocity.z *= 0.95_f32.powf(FIXED_DT * 20.);
            }
        }
        if let Some(feet) = world.correct_footing(self.feet) {
            self.feet = feet;
            self.velocity = Vec3::ZERO;
            self.climb = None;
        }
        self.immersion = self.sample_immersion(world, self.feet);
        if self.liquid_damage == 0. {
            self.liquid_hits = Default::default();
        }
        if let Some((kind, amount)) = self.hazard_clock.hit(Immersion::sample(world, self.feet), &mut self.breath) {
            if self.liquid_damage > 0. && self.liquid_hits.empty() {
                self.liquid_hits.record(self.immersion.kind, self.liquid_damage);
            }
            self.liquid_hits.record(kind, amount);
            self.liquid_damage += amount;
        }
        if let Some(mut hang) = self.ledge.take() {
            if let Some((feet, complete)) = hang.tick(world, self.feet, input) {
                self.feet = feet;
                self.velocity = Vec3::ZERO;
                self.grounded = complete;
                self.swimming = false;
                self.climb_direction = hang.forward;
                self.immersion = self.sample_immersion(world, feet);
                if complete {
                    self.ledge_cooldown = 0.5;
                    self.climbs += 1;
                } else {
                    self.ledge = Some(hang);
                }
                return;
            }
            self.ledge_cooldown = 0.5;
            self.velocity = -Vec3::Z * 30.;
        }
        if self.tick_rope(world, &mut input) {
            return;
        }
        if self.climb.is_some() {
            self.tick_climb(world);
            return;
        }
        let fall = FallSample {
            feet_z: self.feet.z,
            velocity_z: self.velocity.z,
            gravity,
            water_level: self.immersion.level,
        };
        let previous_ground = self.grounded;
        let footing_depth = if self.retail_motion { RETAIL_FOOTING_PROBE } else { FOOTING_PROBE };
        let ground_end = self.feet - Vec3::Z * footing_depth;
        let ground = world.body_trace(self.feet, ground_end);
        let ground_flags = if self.retail_motion {
            world.landing_surface_flags(self.feet, ground_end, ground)
        } else {
            0
        };
        self.grounded = walkable(ground, ground_flags)
            && if self.retail_motion {
                !leaving_plane(self.velocity, ground.normal)
            } else {
                self.velocity.dot(ground.normal) <= 1.
            };
        if self.grounded {
            self.ground_normal = ground.normal;
        }
        self.sliding = self.retail_motion
            && self.updraft_time <= 0.
            && self.immersion.level < 2
            && steep_contact(world, self.feet, ground, ground_flags, self.velocity);
        if self.updraft_time > 0. {
            self.grounded = false;
        }
        let was_swimming = self.swimming;
        self.swimming = if self.retail_motion {
            self.immersion.level >= 2 && (!self.grounded
                || input.rise == 0. || input.wish.dot(ground.normal.truncate()) > 0.)
        } else {
            self.immersion.level == 3
                || (self.immersion.level >= 2 && !self.grounded
                    && (was_swimming || self.velocity.z <= 0.))
                || (was_swimming && self.immersion.level == 1 && !self.grounded)
        };
        if self.retail_motion && self.swimming && self.water_jump_ticks == 0 {
            self.try_water_jump(world, input.wish);
        }
        if self.water_jump_ticks > 0 {
            self.water_jump_ticks -= 1;
            self.swimming = false;
            self.jump_request = None;
            let swept = self.velocity - Vec3::Z * (GRAVITY * FIXED_DT * 0.5);
            let (feet, clipped) = slide(world, self.feet, swept, FIXED_DT);
            self.feet = feet;
            self.velocity = clipped - Vec3::Z * (GRAVITY * FIXED_DT * 1.5);
            self.immersion = self.sample_immersion(world, feet);
            if self.velocity.z < 0. || self.grounded {
                self.water_jump_ticks = 0;
            }
            return;
        }
        let landed_before_move = !previous_ground && self.grounded && !self.swimming;
        if landed_before_move {
            self.record_landing(world, fall, self.feet, ground_end, ground);
        }
        if self.retail_motion && self.grounded && self.ledge_cooldown == 0.
            && self.knockback_time == 0. && self.immersion.level < 2 && input.use_pressed
            && input.rise >= 0. && input.wish.dot(self.facing_vector(input.wish)) > 0.25
        {
            if let Some(hang) = crate::ledge::Hang::catch_profile(world, self.feet, self.feet,
                self.velocity, self.facing_vector(input.wish), input, true, true) {
                self.feet = hang.start;
                self.climb_direction = hang.forward;
                self.velocity = Vec3::ZERO;
                self.grounded = false;
                self.ledge = Some(hang);
                return;
            }
        }
        if ((self.swimming && input.rise > 0.)
            || (self.grounded && (input.jump || input.use_pressed)))
            && self.knockback_time <= 0.
            && self.immersion.level < 3
            && self.try_climb(world, input.wish)
        {
            self.tick_climb(world);
            return;
        }
        if self.swimming {
            self.grounded = false;
            if self.retail_motion {
                let direction = if self.knockback_time <= 0. {
                    self.gait_yaw.map_or(input.swim + Vec3::Z * input.rise, |yaw| {
                        signed_swim(yaw, self.gait_pitch, input.wish, input.rise)
                    })
                } else { Vec3::ZERO };
                self.velocity = crate::water::steer(
                    self.velocity, direction, self.immersion, self.breath.shell, FIXED_DT,
                );
                world.traversal.push_retail(self.feet, &mut self.velocity, &mut self.force_gates);
                crate::traversal::current::apply(
                    &world.traversal.currents, world, self.feet, &mut self.velocity,
                );
                (self.feet, self.velocity) = slide(world, self.feet, self.velocity, FIXED_DT);
                self.immersion = self.sample_immersion(world, self.feet);
                return;
            }
            if !was_swimming {
                // A deep pool arrests a fall before its bottom can create a hard landing.
                self.velocity = self.velocity.clamp_length_max(180.);
            }
            let wish = (input.swim + Vec3::Z * input.rise).clamp_length_max(1.);
            let target =
                wish * if self.immersion.level > 1 { 200. } else if input.run { 220. } else { 170. };
            if self.knockback_time <= 0. {
                self.velocity += (target - self.velocity).clamp_length_max(700. * FIXED_DT);
            }
            world.traversal.push(self.feet, &mut self.velocity);
            crate::traversal::current::apply(
                &world.traversal.currents,
                world,
                self.feet,
                &mut self.velocity,
            );
            let (mut next, mut velocity) = slide(world, self.feet, self.velocity, FIXED_DT);
            let bank = world.body_trace(next, next - Vec3::Z * 2.);
            let supported = !bank.start_solid
                && bank.fraction < 1.
                && bank.normal.z >= GROUND_Z
                && self.sample_immersion(world, next).level < 3;
            // Float at chest depth. Space at an edge attempts the checked climb above;
            // holding it in open water must not repeatedly launch Alice into the air.
            if !supported
                && world.liquid_at(next + Vec3::Z) != 0
                && world.liquid_at(next + Vec3::Z * FLOAT_DEPTH) == 0
            {
                let (mut low, mut high) = (1., FLOAT_DEPTH);
                for _ in 0..12 {
                    let mid = (low + high) * 0.5;
                    if world.liquid_at(next + Vec3::Z * mid) != 0 {
                        low = mid;
                    } else {
                        high = mid;
                    }
                }
                // Also settle a swimmer who entered above the float line. Merely
                // testing an upward crossing lets a shallow entry rise out of water.
                let capped = vec3_z(next, (next.z + low - FLOAT_DEPTH).max(self.feet.z - 2.));
                // Capping height changes the slide endpoint. Re-sweep: a sloping bank
                // can occupy the lowered endpoint even though the original slide was clear.
                let hit = world.body_trace(self.feet, capped);
                // Preserve the uncapped slide when it climbed a walkable bank.
                if hit.fraction >= 1. || hit.normal.z < GROUND_Z {
                    next = self.feet.lerp(capped, hit.fraction);
                    velocity.z = velocity.z.min(0.);
                }
            }
            self.feet = next;
            self.velocity = velocity;
            self.immersion = self.sample_immersion(world, self.feet);
            if supported {
                self.grounded = true;
                self.ground_normal = bank.normal;
            }
            if self.immersion.level == 0 || supported {
                self.swimming = false;
            }
            return;
        }
        let support = if self.retail_motion && (self.grounded || self.sliding) && (input.jump || self.jump_request.is_some()) {
            world.body_support(self.feet, ground_end, ground).or_else(|| self.unresolved_support(ground))
        } else {
            None
        };
        let jump = self.schedule_jump(input, support);
        let direction = input.wish.normalize_or_zero();
        let backward = self.gait_yaw.is_some_and(|yaw| {
            input.wish.dot(Vec2::new(yaw.cos(), yaw.sin())) < -0.5 / 127.
        });
        let wish = if self.retail_motion {
            self.dry_wish(input)
        } else {
            input.wish.clamp_length_max(1.)
        };
        let mut horizontal = self.velocity.truncate();
        let dry = self.immersion.level == 0 && self.updraft_time <= 0.;
        let power = if self.tea { 2. } else { 1. };
        let gait = gait(input.run, backward, self.gait_weapon, self.tea);
        // Stock legs route lateral inputs through the forward/back aliases,
        // so the Pmove fallback has no separate strafe cap. Use the same
        // caps on old saves in Original mode without changing their hull.
        let ground_speed = if self.retail_motion || (self.gait_yaw.is_some() && self.locked_view_yaw.is_some()) {
            if self.immersion.level >= 2 { AIR_SPEED } else { gait.cap }
        } else {
            (if input.run { RUN_SPEED } else { WALK_SPEED }) * power
        };
        if self.retail_motion && self.grounded {
            self.air_speed = if jump && self.tea { AIR_SPEED * 2. } else { AIR_SPEED };
        }
        let slick = ground_flags & crate::collision::SURF_SLICK != 0;
        let mut root = None;
        if self.knockback_time <= 0. {
            if self.retail_motion {
                if self.immersion.level > 0 {
                    horizontal = crate::water::drag(horizontal.extend(0.), self.immersion, FIXED_DT).truncate();
                }
                let cap = ground_speed * (1. - self.immersion.level as f32 / 6.);
                if self.grounded && !jump {
                    // Root displacement is not velocity carried into the next state.
                    let full_move = self.gait_yaw.map_or(input.wish.length_squared() >= 0.998, |yaw| {
                        signed_wish(yaw, input.wish, 0.).length_squared() >= 0.998
                    });
                    if !slick && !self.tea && self.immersion.level < 2
                        && self.velocity.length_squared() < 0.0001 && (full_move || self.jump_request.is_some())
                    {
                        let clip = self.jump_request.map_or(gait.clip, |r| if r.running { 2 } else { 3 });
                        let root_forward = if self.jump_request.is_some() && self.gait_yaw.is_some() {
                            let (sin, cos) = self.gait_yaw.unwrap().sin_cos();
                            Vec2::new(cos, sin)
                        } else if backward && clip == gait.clip {
                            -direction
                        } else { direction };
                        root = self.gait_delta(clip, root_forward);
                    }
                    if root.is_none() {
                        let (friction, rate) = retail_ground_coefficients(ground_flags);
                        horizontal = ground_friction_with(horizontal, wish.length() * cap, friction);
                        horizontal = accelerate(horizontal, wish, cap, rate);
                        if slick {
                            horizontal += (self.ground_normal * (GRAVITY * FIXED_DT * self.ground_normal.z)).truncate();
                        }
                    }
                } else {
                    horizontal = dry_air_accel(horizontal.extend(self.velocity.z), wish, self.air_speed, FIXED_DT).truncate();
                }
            } else if dry {
                if self.grounded && !jump {
                    horizontal = ground_friction(horizontal, wish.length() * ground_speed);
                    horizontal = accelerate(horizontal, wish, ground_speed, GROUND_ACCEL);
                } else {
                    horizontal = accelerate(horizontal, wish, AIR_SPEED * power, AIR_ACCEL);
                }
            } else if self.grounded || wish.length_squared() > 0. {
                let speed = ground_speed * if self.immersion.level > 0 { 0.7 } else { 1. };
                let acceleration = if self.grounded { 1800. } else { 420. };
                horizontal += (wish * speed - horizontal).clamp_length_max(acceleration * FIXED_DT);
            }
        }
        if root.is_none() {
            self.gait_clip = None;
            self.gait_phase = 0.;
        } else if let Some(delta) = root {
            horizontal = delta / FIXED_DT;
        }
        self.velocity.x = horizontal.x;
        self.velocity.y = horizontal.y;
        if jump {
            let impulse = JUMP_SPEED * if self.tea { 1.5 } else { 1. };
            if dry || self.retail_motion {
                self.velocity.z += impulse;
            } else {
                self.velocity.z = impulse;
            }
            self.grounded = false;
            self.sliding = false;
            self.jumps += 1;
        } else if self.grounded {
            self.velocity.z = -(self.ground_normal.x * self.velocity.x
                + self.ground_normal.y * self.velocity.y)
                / self.ground_normal.z;
        }
        if thermal && self.retail_motion && wish == Vec2::ZERO {
            self.velocity.x *= 0.95;
            self.velocity.y *= 0.95;
        }
        let before_push = self.velocity;
        let before_push_z = self.velocity.z;
        let launch = if self.retail_motion {
            world.traversal.push_retail(self.feet, &mut self.velocity, &mut self.force_gates)
        } else {
            world.traversal.push(self.feet, &mut self.velocity)
        };
        crate::traversal::current::apply(
            &world.traversal.currents,
            world,
            self.feet,
            &mut self.velocity,
        );
        if launch && !self.retail_motion {
            self.knockback_time = 0.2;
        }
        if launch || self.velocity.z > before_push_z + 1. {
            self.grounded = false;
        }
        let was_ground = self.grounded;
        let root_applied = root.is_some() && self.velocity == before_push && !launch;
        if !self.grounded {
            self.velocity.z -= gravity * FIXED_DT * 0.5;
        }
        if self.sliding && !launch {
            // Keep downhill gravity and steering, clipping only motion into
            // the contacted plane. A steep face is never standing support.
            self.velocity -= ground.normal * self.velocity.dot(ground.normal).min(0.);
        }
        let start = self.feet;
        let velocity = self.velocity;
        let (mut next, mut next_velocity) = slide(world, start, velocity, FIXED_DT);
        let intended = velocity.truncate() * FIXED_DT;
        if was_ground && (next - start).truncate().distance_squared(intended) > 0.0001 {
            let up = world.body_trace(start, start + Vec3::Z * STEP_HEIGHT);
            if !up.start_solid && !up.all_solid && up.fraction > 0. {
                let height = STEP_HEIGHT * up.fraction;
                let raised = start + Vec3::Z * height;
                let (step, step_velocity) = slide(world, raised, velocity, FIXED_DT);
                // Include the normal footing probe below the retry. A tangent
                // sweep can finish just outside the supporting plane's skin.
                let descent = height + 2.;
                let down = world.body_trace(step, step - Vec3::Z * descent);
                if !down.start_solid && down.fraction < 1. && down.normal.z >= GROUND_Z {
                    let step = step - Vec3::Z * descent * down.fraction;
                    if (step - start).truncate().length_squared()
                        > (next - start).truncate().length_squared() + 0.0001
                    {
                        next = step;
                        next_velocity = step_velocity;
                    }
                }
            }
        }
        self.feet = next;
        self.velocity = next_velocity;
        if !was_ground
            && self.ledge_cooldown <= 0.
            && self.knockback_time <= 0.
            && self.immersion.level < 2
            && self.updraft_time <= 0.
        {
            let direction = if input.wish.length_squared() > 0.1 {
                input.wish
            } else {
                velocity.truncate()
            };
            if let Some(hang) =
                crate::ledge::Hang::catch_profile(world, start, self.feet, velocity, direction, input, self.retail_motion, false)
            {
                self.feet = hang.start;
                self.velocity = Vec3::ZERO;
                self.climb_direction = hang.forward;
                self.grounded = false;
                self.ledge = Some(hang);
                return;
            }
        }
        if !was_ground {
            self.velocity.z -= gravity * FIXED_DT * 0.5;
        }
        let mut from = self.feet;
        let mut to = from - Vec3::Z * footing_depth;
        let mut down = world.body_trace(from, to);
        let is_support = |from: Vec3, to: Vec3, hit: Trace| {
            let flags = if self.retail_motion {
                world.landing_surface_flags(from, to, hit)
            } else {
                0
            };
            walkable(hit, flags) && !jump
                && if self.retail_motion {
                    !leaving_plane(self.velocity, hit.normal)
                } else {
                    was_ground || self.velocity.dot(hit.normal) <= 1.
                }
        };
        // Refresh ordinary footing first. Only dry walkers who lost support or
        // an airborne apex can follow the longer drop. Authored launches and
        // deliberate jumps must keep their trajectories.
        if !is_support(from, to, down)
            && !jump
            && !launch
            && self.updraft_time <= 0.
            && (was_ground || (fall.velocity_z >= 0. && self.velocity.z <= 0.))
            && self.sample_immersion(world, from).level == 0
        {
            if let Some(feet) = downhill_snap(world, from) {
                from = feet;
                to = from - Vec3::Z * footing_depth;
                down = world.body_trace(from, to);
            }
        }
        self.feet = from;
        self.grounded = is_support(from, to, down);
        if self.grounded {
            self.feet = from.lerp(to, down.fraction);
            self.ground_normal = down.normal;
            self.velocity -= self.ground_normal * self.velocity.dot(self.ground_normal);
            if !previous_ground && !landed_before_move {
                self.record_landing(world, fall, from, to, down);
            }
        }
        if root_applied {
            self.velocity = Vec3::ZERO;
        }
        self.sliding = self.retail_motion
            && !jump
            && !launch
            && self.updraft_time <= 0.
            && self.immersion.level < 2
            && if self.grounded {
                false
            } else {
                let flags = world.landing_surface_flags(from, to, down);
                steep_contact(world, from, down, flags, self.velocity)
            };
        if !self.grounded && !self.sliding {
            self.jump_request = None;
        }
        self.immersion = self.sample_immersion(world, self.feet);
    }

    fn try_water_jump(&mut self, world: &World, wish: Vec2) -> bool {
        if self.immersion.level < 2
            || (self.immersion.level == 3 && self.immersion.kind != Liquid::Slime)
        {
            return false;
        }
        let yaw = self.gait_yaw.unwrap_or_else(|| {
            if wish.length_squared() > 0. { wish.y.atan2(wish.x) } else { self.script_facing }
        });
        let (sin, cos) = yaw.sin_cos();
        let forward = Vec3::new(cos, sin, 0.);
        let bottom = self.eye() + forward * 80. - Vec3::Z * 16.;
        let top = bottom + Vec3::Z * 48.;
        if !world.sweep(bottom, bottom, Vec3::ZERO).start_solid
            || world.sweep(top, top, Vec3::ZERO).start_solid
            || world.liquid_at(top) != 0
        {
            return false;
        }
        self.velocity = forward * 150. + Vec3::Z * 600.;
        self.grounded = false;
        self.water_jump_ticks = 240;
        self.running_launch = false;
        self.jumps += 1;
        true
    }

    fn record_landing(
        &mut self,
        world: &World,
        fall: FallSample,
        from: Vec3,
        to: Vec3,
        hit: Trace,
    ) {
        self.landings += 1;
        let flags = world.landing_surface_flags(from, to, hit);
        (self.landing_event, self.landing_speed) =
            fall.landing(from.lerp(to, hit.fraction).z, flags);
    }
    pub(crate) fn facing_vector(&self, wish: Vec2) -> Vec2 {
        self.gait_yaw.map(Vec2::from_angle).unwrap_or_else(|| {
            if wish.length_squared() > 0.01 { wish.normalize() } else { Vec2::from_angle(self.script_facing) }
        })
    }

    pub fn climbing(&self) -> bool {
        self.climb.is_some()
    }
    pub fn climb_progress(&self) -> Option<f32> {
        self.climb
            .as_ref()
            .map(|c| (c.elapsed / c.duration).clamp(0., 1.))
    }
    fn try_climb(&mut self, world: &World, wish: Vec2) -> bool {
        if self.try_climb_direction(world, wish) {
            return true;
        }
        // At a corner, movement slides along the blocking face. Check that same
        // direction for a reachable bank rather than insisting on the tall wall.
        if self.swimming && wish.length_squared() > 0.1 {
            let hit = world.body_trace(self.feet, self.feet + wish.normalize().extend(0.) * 42.);
            let along = wish - hit.normal.truncate() * wish.dot(hit.normal.truncate());
            if hit.fraction < 1.
                && along.length_squared() > 0.1
                && along.normalize().distance(wish.normalize()) > 0.1
            {
                return self.try_climb_direction(world, along);
            }
        }
        false
    }
    fn try_climb_direction(&mut self, world: &World, wish: Vec2) -> bool {
        if wish.length_squared() < 0.1 {
            return false;
        }
        let forward = wish.normalize().extend(0.) * 42.;
        // There must be an actual low obstacle in front, not open water or a distant wall.
        let wall = world.body_trace(self.feet, self.feet + forward);
        if wall.start_solid || wall.fraction >= 1. || wall.normal.z > GROUND_Z {
            return false;
        }
        // Water puts the collider's feet deeper than the old waist-high float.
        // Preserve the same reach above the surface, with the same clearance tests.
        let reach = if self.swimming { 84. } else if self.retail_motion { 68. } else { 64. };
        let raised = self.feet + Vec3::Z * (reach + 2.);
        let up = world.body_trace(self.feet, raised);
        if up.start_solid || up.fraction < 1. {
            return false;
        }
        let over = world.body_trace(raised, raised + forward);
        if over.start_solid || over.fraction < 1. {
            return false;
        }
        let down = world.body_trace(raised + forward, self.feet + forward);
        if down.start_solid || down.fraction >= 1. || down.normal.z < GROUND_Z {
            return false;
        }
        let end = (raised + forward).lerp(self.feet + forward, down.fraction);
        let height = end.z - self.feet.z;
        if !(18.0..=reach + 0.1).contains(&height)
            || !world.body_clear(end)
            || Immersion::sample(world, end).level >= 2
        {
            return false;
        }
        let duration = if self.retail_motion && !self.swimming {
            // Trace contact includes the collision skin. Compare the support planes.
            let Some(time) = crate::ledge::short_climb_time((height * 16.).round() / 16.) else { return false };
            time
        } else { legacy_climb_duration() };
        self.climb_height = height;
        self.climb_direction = wish.normalize();
        self.climb = Some(Climb {
            start: self.feet,
            raised,
            end,
            elapsed: 0.,
            duration,
        });
        self.climbs += 1;
        self.velocity = Vec3::ZERO;
        self.grounded = false;
        self.swimming = false;
        true
    }
    fn tick_climb(&mut self, world: &World) {
        let climb = self.climb.as_mut().unwrap();
        climb.elapsed += FIXED_DT;
        let t = (climb.elapsed / climb.duration).min(1.);
        // Three checked segments, matching the preflight clearance tests.
        let corner = Vec3::new(climb.end.x, climb.end.y, climb.raised.z);
        let next = if t < 0.4 {
            climb.start.lerp(climb.raised, t / 0.4)
        } else if t < 0.8 {
            climb.raised.lerp(corner, (t - 0.4) / 0.4)
        } else {
            corner.lerp(climb.end, (t - 0.8) / 0.2)
        };
        let hit = world.body_trace(self.feet, next);
        // Recheck every tick so a moving door cannot trap Alice mid-climb.
        if hit.start_solid || hit.fraction < 1. {
            self.climb = None;
            self.velocity = Vec3::ZERO;
            return;
        }
        self.feet = next;
        self.immersion = self.sample_immersion(world, self.feet);
        if t >= 1. {
            self.climb = None;
            self.grounded = true;
            self.ground_normal = Vec3::Z;
            self.velocity = Vec3::ZERO;
        }
    }
}
fn zero(n: &f32) -> bool {
    *n == 0.
}
fn vec3_z(mut v: Vec3, z: f32) -> Vec3 {
    v.z = z;
    v
}

fn leaving_plane(velocity: Vec3, normal: Vec3) -> bool {
    velocity.z > 0. && velocity.dot(normal) > 10.
}

fn steep_contact(world: &World, feet: Vec3, trace: Trace, flags: i32, velocity: Vec3) -> bool {
    if trace.start_solid || trace.all_solid || trace.fraction >= 1. || trace.normal.z <= 0.
        || walkable(trace, flags) || leaving_plane(velocity, trace.normal)
    {
        return false;
    }
    // Trial one unit down, then check whether the multi-plane solve still
    // permits more than a tenth of a unit of residual motion. A wedge that
    // stops the trial is not a slide. Do not copy the trial into live feet.
    let (_, residual) = slide(world, feet, -Vec3::Z / FIXED_DT, FIXED_DT);
    residual.length_squared() * FIXED_DT * FIXED_DT > 0.01
}

fn walkable(trace: Trace, flags: i32) -> bool {
    let threshold = if flags & crate::collision::SURF_STRICT_GROUND != 0 { 0.98 } else { GROUND_Z };
    !trace.start_solid && !trace.all_solid && trace.fraction < 1. && trace.normal.z >= threshold
}

fn downhill_snap(world: &World, feet: Vec3) -> Option<Vec3> {
    let end = feet - Vec3::Z * DOWNHILL_SNAP;
    let trace = world.body_trace(feet, end);
    if trace.start_solid || trace.all_solid || trace.fraction >= 1. {
        return None;
    }
    // Sweep to the first plane, even if steep, then let the ordinary probe
    // decide whether we can stand. The endpoint guard protects patch seams.
    let contact = feet.lerp(end, trace.fraction);
    world.body_clear(contact).then_some(contact)
}

fn ground_friction(velocity: Vec2, requested_speed: f32) -> Vec2 {
    ground_friction_with(velocity, requested_speed, GROUND_FRICTION)
}

/// Retail ground friction and acceleration on a floor with these surface flags:
/// slick ice gives 0.25 and the air rate, every other floor the normal grip.
pub(crate) fn retail_ground_coefficients(flags: i32) -> (f32, f32) {
    if flags & crate::collision::SURF_SLICK != 0 { (0.25, AIR_ACCEL) } else { (GROUND_FRICTION, GROUND_ACCEL) }
}

fn ground_friction_with(velocity: Vec2, requested_speed: f32, coefficient: f32) -> Vec2 {
    let speed = velocity.length();
    if speed == 0. || (requested_speed == 0. && speed < 1.) {
        return Vec2::ZERO;
    }
    // Let a lightly tilted Vita stick move even when its speed cap is below
    // the PC keyboard's stop-speed floor. Full input and coasting use 50.
    // A fixed 50 floor would erase any wish slower than 30 every tick.
    let stop = if requested_speed > 0. {
        STOP_SPEED.min(requested_speed)
    } else {
        STOP_SPEED
    };
    let drop = speed.max(stop) * coefficient * FIXED_DT;
    velocity * ((speed - drop).max(0.) / speed)
}

pub(crate) fn dry_air_accel(velocity: Vec3, wish: Vec2, air_speed: f32, dt: f32) -> Vec3 {
    accelerate_dt(velocity.truncate(), wish, air_speed, AIR_ACCEL, dt).extend(velocity.z)
}

fn accelerate(velocity: Vec2, wish: Vec2, cap: f32, rate: f32) -> Vec2 {
    accelerate_dt(velocity, wish, cap, rate, FIXED_DT)
}

fn accelerate_dt(velocity: Vec2, wish: Vec2, cap: f32, rate: f32, dt: f32) -> Vec2 {
    let magnitude = wish.length();
    if magnitude == 0. {
        return velocity;
    }
    let direction = wish / magnitude;
    let speed = magnitude * cap;
    // Cap only the component the input asks for. Don't brake an existing
    // launch or erase velocity perpendicular to the requested direction.
    let available = (speed - velocity.dot(direction)).max(0.);
    velocity + direction * available.min(speed * rate * dt)
}

fn slide(world: &World, mut position: Vec3, mut velocity: Vec3, dt: f32) -> (Vec3, Vec3) {
    let mut remaining = dt;
    let mut normals = Vec::new();
    for _ in 0..5 {
        if velocity.length_squared() < 0.0001 {
            break;
        }
        let end = position + velocity * remaining;
        let hit = world.body_trace(position, end);
        if hit.all_solid {
            return (position, Vec3::ZERO);
        }
        position = position.lerp(end, hit.fraction);
        if hit.fraction >= 1. {
            break;
        }
        remaining *= 1. - hit.fraction;
        if !normals.iter().any(|n: &Vec3| n.dot(hit.normal) > 0.9999) {
            normals.push(hit.normal);
        }
        let tangent_stall = hit.fraction <= 0.000001
            && hit.normal.z.abs() < GROUND_Z
            && velocity.dot(hit.normal).abs() < 0.01;
        velocity = constrain(velocity, &normals);
        // A tangent slide at large map coordinates can round back onto the
        // same plane on every sweep. Merely retaining the tangent velocity
        // then pins Alice in mid-air while gravity accumulates indefinitely.
        // Separate by one collision skin, only along the hit normal and only
        // when the entire tiny move and its endpoint are unobstructed.
        if tangent_stall && velocity.length_squared() > 0.0001 {
            let separated = position + hit.normal * crate::collision::SKIN;
            let escape = world.body_trace(position, separated);
            if !escape.all_solid && escape.fraction >= 1. && world.body_clear(separated) {
                position = separated;
            }
        }
    }
    (position, velocity)
}

pub(crate) fn constrain(v: Vec3, normals: &[Vec3]) -> Vec3 {
    let legal = |candidate: Vec3| normals.iter().all(|n| candidate.dot(*n) >= -0.001);
    if legal(v) {
        return v;
    }
    let mut best = Vec3::ZERO;
    let mut cost = v.length_squared();
    for (i, &n) in normals.iter().enumerate() {
        let projected = v - n * v.dot(n).min(0.);
        if legal(projected) && (projected - v).length_squared() < cost {
            best = projected;
            cost = (best - v).length_squared();
        }
        for &other in &normals[i + 1..] {
            let crease = n.cross(other).normalize_or_zero();
            let candidate = crease * v.dot(crease);
            if legal(candidate) && (candidate - v).length_squared() < cost {
                best = candidate;
                cost = (best - v).length_squared();
            }
        }
    }
    best
}

#[derive(Default)]
pub struct FixedClock {
    accumulator: f64,
    jump_pending: bool,
    use_pending: bool,
    pub ticks: u64,
}
impl FixedClock {
    pub fn advance(&mut self, seconds: f64, world: &World, player: &mut Player, input: Controls) {
        let _player_bodies = world.player_body_scope();
        let _owner = crate::phase_census::owner(crate::phase_census::Owner::Player);
        let _census = crate::phase_census::span(crate::phase_census::Region::FixedPhysics);
        let _sweep_memo = world.sweep_memo_scope();
        #[cfg(target_os = "vita")]
        let _fixed_clock_profile = crate::frame_profile::span("fixed_clock");
        let ticks_before = self.ticks;
        self.accumulator += if seconds.is_finite() {
            seconds.clamp(0., 0.25)
        } else {
            0.
        };
        self.jump_pending |= input.jump;
        self.use_pending |= input.use_pressed;
        const STEP: f64 = 1. / 120.;
        while self.accumulator + 1e-10 >= STEP {
            let controls = Controls {
                jump: self.jump_pending,
                use_pressed: self.use_pending,
                ..input
            };
            self.jump_pending = false;
            self.use_pending = false;
            player.tick(world, controls);
            self.accumulator -= STEP;
            self.ticks += 1;
        }
        crate::phase_census::count_under(crate::phase_census::Region::PlayerMovement,crate::phase_census::Counter::PlayerTicks,self.ticks-ticks_before);
        #[cfg(target_os = "vita")]
        crate::frame_profile::counts(&[("fixed_clock_ticks", (self.ticks - ticks_before) as u64)]);
    }
    /// Diagnostic replay resolves timestamped controls at each ordinary physics tick.
    #[cfg(feature="vita_renderer")]
    pub fn advance_route(&mut self,seconds:f64,world:&World,player:&mut Player,mut input:impl FnMut(&Player)->Controls) {
        let _player_bodies = world.player_body_scope();
        let _owner = crate::phase_census::owner(crate::phase_census::Owner::Player);
        let _census = crate::phase_census::span(crate::phase_census::Region::FixedPhysics);
        #[cfg(target_os="vita")]
        let _span=crate::frame_profile::span("fixed_clock");
        let before=self.ticks;
        self.accumulator+=if seconds.is_finite(){seconds.clamp(0.,0.25)}else{0.};
        const STEP:f64=1./120.;
        while self.accumulator+1e-10>=STEP {
            let controls=input(player);player.tick(world,controls);
            self.accumulator-=STEP;self.ticks+=1;
        }
        crate::phase_census::count_under(crate::phase_census::Region::PlayerMovement,crate::phase_census::Counter::PlayerTicks,self.ticks-before);
        self.jump_pending=false;self.use_pending=false;
        #[cfg(target_os="vita")]
        crate::frame_profile::counts(&[("fixed_clock_ticks",self.ticks-before)]);
    }
    pub fn pause(&mut self) {
        self.accumulator = 0.;
        self.jump_pending = false;
        self.use_pending = false;
    }
}

/// A deterministic real-data route, intended for skool1. It checks invariants rather
/// than asserting parity with the original game. Other start scripts may need gameplay.
pub fn check_map(map: &crate::bsp::Bsp) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    let world = World::from_bsp(map)?;
    let (feet, yaw) = map.spawn_feet();
    let mut player = Player::spawn_at_feet(&world, feet).context("No clear player body at map spawn")?;
    let forward = Vec2::new(yaw.cos(), yaw.sin());
    let right = Vec2::new(yaw.sin(), -yaw.cos());
    let origin = player.feet;
    let mut maximum_z = f32::NEG_INFINITY;
    let phases = [
        ("settle", 120, Vec2::ZERO, false),
        ("walk", 360, forward, false),
        ("wall", 180, right, false),
        ("jump", 120, Vec2::ZERO, true),
        ("rest", 120, Vec2::ZERO, false),
    ];
    for (name, count, wish, jump) in phases {
        let before = player.feet;
        for tick in 0..count {
            player.tick(
                &world,
                Controls {
                    wish,
                    jump: jump && tick == 0,
                    run: false,
                    ..Default::default()
                },
            );
            ensure!(
                player.feet.is_finite() && player.velocity.is_finite(),
                "Non-finite state in {name}"
            );
            ensure!(
                world.body_clear(player.feet),
                "Body penetrated collision during {name} tick {tick}: {:?}",
                player.feet
            );
            ensure!(
                player.feet.z > world.min.z - 128.,
                "Fell out of world during {name}"
            );
            if jump {
                maximum_z = maximum_z.max(player.feet.z);
            }
        }
        println!(
            "{name}: feet={:?}, moved={:.2}, grounded={}, jumps={}, landings={}",
            player.feet,
            player.feet.distance(before),
            player.grounded,
            player.jumps,
            player.landings
        );
    }
    ensure!(
        (player.feet - origin).truncate().length() > 50.,
        "Player could not make meaningful progress"
    );
    ensure!(
        player.grounded && player.jumps == 1 && player.landings >= 2,
        "Jump/landing route incomplete"
    );
    println!("PASS: 900 fixed ticks, no solid overlap, jump apex {maximum_z:.2}, {} brush hulls + {} patch facets.",world.brush_count,world.patch_count);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_support_tokens_other_than_live_bodies_are_unchanged() {
        use crate::collision::SupportKey;
        for (key, json) in [
            (SupportKey::World, r#""World""#),
            (SupportKey::Settled(3), r#"{"Settled":3}"#),
            (SupportKey::Dynamic(3), r#"{"Dynamic":3}"#),
            (SupportKey::Weapon(7), r#"{"Weapon":7}"#),
        ] {
            assert_eq!(serde_json::from_str::<SupportKey>(json).unwrap(), key);
            let jump = JumpRequest { remaining: 3, running: false, support: key, from_slide: false };
            assert_eq!(serde_json::to_string(&serde_json::to_value(jump).unwrap()["support"]).unwrap(), json);
        }
    }

    #[test]
    fn alice_stands_and_jumps_on_hostile_bodies_only_when_enabled() {
        use crate::collision::{BodyObstacle, BodyRule, SupportKey};
        let body = BodyObstacle { id: 4, min: vec3(-32., -32., 0.), max: vec3(32., 32., 80.) };
        for tops in [false, true] {
            let mut world = World::fixture(&[]);
            world.set_body_rule(BodyRule { solid: true, tops });
            world.set_actor_bodies([body]);
            let feet = Vec3::Z * (body.max.z + crate::collision::SKIN);
            let mut p = Player::new(feet);
            p.retail_motion = true;
            let mut clock = FixedClock::default();
            let end = feet - Vec3::Z * 0.25;
            {
                let _scope = world.player_body_scope();
                let t = world.body_trace(feet, end);
                assert_eq!(world.body_support(feet, end, t), tops.then_some(SupportKey::Body(body.id)));
            }
            clock.advance(1. / 120., &world, &mut p, Controls { jump: true, ..Default::default() });
            assert_eq!(p.grounded, tops);
            if tops {
                let pending = p.jump_request.unwrap();
                assert_eq!(serde_json::to_value(pending).unwrap()["support"], "World");
                for _ in 0..42 { clock.advance(1. / 120., &world, &mut p, Controls::default()); }
                assert!(p.feet.z > feet.z && !p.grounded);
            } else {
                assert!(p.feet.z <= feet.z);
            }
        }
    }

    #[test]
    fn s8_fix_head_seam_restore_jump_and_killed_support() {
        use crate::collision::{BodyObstacle, BodyRule, SupportKey};
        use crate::combat::{DamageKind, Guard, Hit};
        for approach in [-1., 1.] {
            let mut guards = [Guard::new(-Vec3::X * 32., 0., 1.), Guard::new(Vec3::X * 32., 0., 1.)];
            // Store a standing player and the two living owner records, not the derived body list.
            let mut world = World::fixture(&[]);
            let rule = BodyRule { solid: true, tops: true };
            world.set_body_rule(rule);
            let targets = |guards: &[Guard; 2]| guards.iter().enumerate().map(|(i, g)| {
                // Raw hulls are published for this test independent of the host environment.
                let mut t = g.target(i + 10);
                t.half = vec3(32., 32., 40.);
                t.center = g.feet + Vec3::Z * t.half.z;
                BodyObstacle::from_target(t)
            }).collect::<Vec<_>>();
            world.set_actor_bodies(targets(&guards));
            let mut p = Player::new(vec3(-approach * 2., 0., 81.));
            p.retail_motion = true;
            p.velocity = vec3(approach * 60., 0., -160.);
            let mut clock = FixedClock::default();
            clock.advance(1. / 120., &world, &mut p, Controls::default());
            assert!(p.grounded);
            assert!(p.feet.x.abs() < 15.);
            let bytes = serde_json::to_vec(&(p, guards)).unwrap();
            let (mut p, restored): (Player, [Guard; 2]) = serde_json::from_slice(&bytes).unwrap();
            guards = restored;
            let mut fresh_world = World::fixture(&[]);
            fresh_world.set_body_rule(rule);
            fresh_world.set_actor_bodies(targets(&guards));
            let end = p.feet - Vec3::Z * 0.25;
            {
                let _scope = fresh_world.player_body_scope();
                assert_eq!(fresh_world.body_support(p.feet, end, fresh_world.body_trace(p.feet, end)), Some(SupportKey::Body(10)));
            }
            clock.advance(1. / 120., &fresh_world, &mut p, Controls { jump: true, ..Default::default() });
            let mut jumper = p.clone();
            for _ in 0..jump_delay(false) { clock.advance(1. / 120., &fresh_world, &mut jumper, Controls::default()); }
            assert!(jumper.feet.z > p.feet.z && !jumper.grounded);
            // Dispatch lethal actor hits, then publish the same-frame roster removals.
            for (i, g) in guards.iter_mut().enumerate() {
                g.hit(Hit { id: i + 10, damage: 200., kind: DamageKind::Other, knockback: Vec3::ZERO });
                assert_eq!(g.health, 0.);
                fresh_world.sync_target_body(i + 10, || (g.health > 0.).then(|| g.target(i + 10)));
            }
            let z = p.feet.z;
            for _ in 0..15 { clock.advance(1. / 120., &fresh_world, &mut p, Controls::default()); }
            assert!(p.feet.z < z && !p.grounded && p.jump_request.is_none());
        }
    }

    #[test]
    fn stock_bsp_seven_reported_jump_pairs_and_standing_crossings() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let mut worlds = std::collections::BTreeMap::new();
        for name in ["garden1", "garden2", "hedge3", "hatter1", "pandemonium", "skool1", "wchess1"] {
            let map = crate::bsp::Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
            let world = World::from_bsp(&map)?;
            assert!(Player::spawn_at_feet(&world, map.spawn_feet().0).is_some(), "{name}");
            worlds.insert(name, world);
        }

        // These are static, aligned geometry probes, not a played route. The
        // sampled arc keeps the authored XY goal once reached, like the audit.
        let mut old_clear = 0;
        for (map, line, from, to) in [
            ("garden1", 773, vec3(2536., -2950., 220.031), vec3(2728., -2672., 32.031)),
            ("garden1", 1250, vec3(-152., 1864., 1010.913), vec3(-104., 2184., 970.427)),
            ("garden2", 73, vec3(-1290., -2060., -703.969), vec3(-1270., -2300., -662.245)),
            ("hedge3", 51, vec3(5632., -7168., -95.173), vec3(5570., -6860., -333.173)),
            ("hedge3", 271, vec3(5192., -3835., -191.844), vec3(5235., -3540., -191.969)),
            ("hedge3", 1164, vec3(3808., -1950., 360.031), vec3(3808., -2240., 360.031)),
            ("hedge3", 1189, vec3(3808., -2460., 368.031), vec3(3808., -2680., 384.031)),
        ] {
            let world = &worlds[map];
            let distance = (to - from).truncate().length();
            let duration = (400. + (160000. - 1600. * (to.z - from.z)).sqrt()) / 800.;
            assert!(distance > 216. * duration && distance <= 320. * duration, "{map}:{line}");
            let xy = (to - from).truncate().normalize();
            let mut last = from;
            let mut old_hit = None;
            let steps = (duration / FIXED_DT).ceil() as usize;
            for step in 1..=steps {
                let t = (step as f32 * FIXED_DT).min(duration);
                let point = from + (xy * (320. * t).min(distance)).extend(400. * t - 400. * t * t);
                let trace = world.body_trace(last, point);
                if trace.start_solid || trace.fraction < 1. {
                    old_hit = Some(last.lerp(point, trace.fraction));
                    break;
                }
                last = point;
            }
            let clear = old_hit.is_none_or(|hit| hit.distance(to) < 1.);
            old_clear += usize::from(clear);
            println!("{map}:{line}: 216 reach {:.2}/{distance:.2}; 320 geometry {} {old_hit:?}",
                216. * duration, if clear { "clear or landing" } else { "early contact" });
            if map == "hedge3" && line == 1164 {
                assert_eq!(world.body_trace(from, to).fraction, 1.);
            }
        }
        assert!(old_clear > 0, "BSP probe no longer reproduces any 320-range witness");

        for (map, from, to) in [
            ("hatter1", vec3(-3152., 3064., -511.969), vec3(-3152., 3160., -511.969)),
            ("pandemonium", vec3(-4124., -65.6, -959.969), vec3(-3900., -65.6, -959.969)),
            ("pandemonium", vec3(-4124., -126.4, -959.969), vec3(-3900., -126.4, -959.969)),
            ("skool1", vec3(-2416., 3267.2, -575.969), vec3(-2192., 3267.2, -575.969)),
            ("wchess1", vec3(4208.804, 2223.196, -1023.969), vec3(4367.196, 2064.804, -1023.969)),
            ("wchess1", vec3(4208.804, 2242.396, -1023.969), vec3(4367.196, 2084.004, -1023.969)),
        ] {
            let hit = worlds[map].body_trace(from, to);
            assert!(!hit.start_solid && hit.fraction < 1., "{map} {from:?}: {hit:?}");
        }
        Ok(())
    }

    #[test]
    fn stock_ska_root_displacement_matches_the_signed_header_interval() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let definition = crate::skeletal::Definition::alice(&mut assets)?;
        let skeleton = crate::skeletal::Skeleton::parse(
            &assets.read(&format!("{}/{}", definition.path, definition.model))?,
        )?;
        for name in ["run_nowep", "walk_nowep", "run_back_bigwep", "jump_small_takeoff"] {
            let path = format!("{}/{name}.ska", definition.path);
            let clip = crate::skeletal::Animation::parse(&assets.read(&path)?, skeleton.bones.len())?;
            let slices = (clip.duration() / FIXED_DT).round() as u32;
            let root: Vec2 = (0..slices).map(|slice| root_slice(&clip, slice as f32 * FIXED_DT)).sum();
            assert!((root.length() - clip.distance).abs() < 0.002, "{name}: {root:?}");
            assert_eq!(root.x < 0., name.contains("_back_"));
            if name == "run_nowep" {
                assert!((root.x / clip.duration() - 172.995).abs() < 0.01);
            }
        }
        Ok(())
    }

    #[test]
    fn held_dry_air_uses_signed_wish_and_live_air_speed() {
        // Binary 0x10048a40..0x10048b65, 50 ms, projected acceleration 2.
        for (command, cap, start, expected) in [
            (Vec2::X, 200., Vec3::ZERO, vec3(20., 0., 0.)),
            (Vec2::Y, 400., vec3(30., 0., 27.), vec3(30., 40., 27.)),
            (Vec2::X, 200., vec3(195., 40., -7.), vec3(200., 40., -7.)),
            (Vec2::X, 200., vec3(250., 40., -7.), vec3(250., 40., -7.)),
            (Vec2::ZERO, 200., vec3(13., -24., 41.), vec3(13., -24., 41.)),
        ] {
            let wish = signed_wish(0., command, 0.);
            let mut v = start;
            for _ in 0..6 { v = dry_air_accel(v, wish, cap, FIXED_DT); }
            assert!(v.abs_diff_eq(expected, 1e-4), "{v:?} != {expected:?}");
        }
        let wish = signed_wish(0., Vec2::X * 0.5, 0.);
        assert!((dry_air_accel(Vec3::ZERO, wish, 200., 0.05).x - 20. * 64. / 127.).abs() < 1e-5);
    }

    #[test]
    fn angular_rope_release_adds_flat_or_pitched_forward_and_skips_actual_support() {
        let air = World::fixture(&[]);
        let floor = World::fixture(&[(vec3(-100., -100., -32.), vec3(100., 100., 0.))]);
        let id = crate::entity::Id(1);
        let rope = crate::traversal::Rope {
            id, model: 1, enabled: true, origin: Vec3::ZERO,
            anchor: vec3(0., 0., 192.), length: 600.,
        };
        let held = |supported| {
            let feet = if supported { Player::spawn_at_feet(&floor, SpawnFeet(Vec3::ZERO)).unwrap().feet }
                else { Vec3::Z * 40. };
            let mut p = Player::retail(feet);
            let v_in = Vec3::X * 200.;
            p.swings.mount(&air, &rope, &mut p.feet, v_in).unwrap();
            p.velocity = vec3(9., 12., -5.);
            p.grounded = false; // Both controllers clear this flag while held.
            p.gait_yaw = Some(std::f32::consts::FRAC_PI_2);
            p.script_motion = 1;
            p.script_rope_length = Some(120.);
            p
        };
        for (pitch, expected) in [(0., vec3(49., 112., 295.)),
            (std::f32::consts::FRAC_PI_6, vec3(49., 98.60254, 345.)),
            (-std::f32::consts::FRAC_PI_6, vec3(49., 98.60254, 245.))] {
            let mut p = held(false);
            p.gait_pitch = pitch;
            p.release_rope_with_controls(&air, id, rope.length, true, Controls::default());
            assert!(p.velocity.abs_diff_eq(expected, 1e-4), "{:?}", p.velocity);
            assert!(p.rope_locked(id) && p.script_motion == 0 && p.script_rope_length.is_none());
        }
        let mut p = held(true);
        // The hull trace skin is just above zero, like normal locomotion.
        p.feet.z = 0.03125;
        p.release_rope_with_controls(&floor, id, rope.length, true, Controls::default());
        assert_eq!(p.velocity, vec3(9., 12., -5.));
        assert!(p.rope_locked(id) && p.swings.owner().is_none());
    }

    #[test]
    fn retail_gait_caps_and_axial_scaling() {
        use GaitWeapon::*;
        for (run, back, equipment, caps) in [
            (false, false, None, [64., 129.]), (false, false, Small, [64., 129.]),
            (false, false, Large, [64., 128.]), (false, true, None, [54., 108.]),
            (false, true, Small, [54., 108.]), (false, true, Large, [54., 108.]),
            (true, false, None, [216., 432.]), (true, false, Small, [217., 434.]),
            (true, false, Large, [218., 436.]), (true, true, None, [196., 393.]),
            (true, true, Small, [196., 393.]), (true, true, Large, [191., 382.]),
        ] {
            assert_eq!(gait(run, back, equipment, false).cap, caps[0]);
            assert_eq!(gait(run, back, equipment, true).cap, caps[1]);
        }
        let diagonal = signed_wish(0., Vec2::ONE, 0.);
        assert!(diagonal.distance(Vec2::ONE.normalize()) < 1e-6);
        assert_eq!(signed_wish(0., Vec2::X, 0.).length(), 1.);
        assert!((signed_wish(0., Vec2::splat(0.5), 0.).length() - 64. / 127.).abs() < 1e-6);
        assert_eq!(signed_wish(0., Vec2::splat(0.003), 0.), Vec2::ZERO);
        assert!((signed_wish(0., Vec2::X, 1.).x - 1. / 2_f32.sqrt()).abs() < 1e-6);
        assert!(signed_swim(0., std::f32::consts::FRAC_PI_2, Vec2::X, 0.).distance(Vec3::Z) < 1e-6);
        assert_eq!(GaitWeapon::from(Some(4)), Large);
        assert_eq!(GaitWeapon::from(Some(2)), Small);
    }

    #[test]
    fn original_strafes_use_forward_gait_caps_and_keep_signed_axes() {
        // Forward legs aliases on lateral input in the stock state table.
        // Fgame 0x100bafc0–0x100bb006 supplies the fallback speed for those clips.
        let world = World::fixture(&[(Vec3::new(-2000., -2000., -16.), Vec3::new(2000., 2000., 0.))]);
        let yaw = std::f32::consts::FRAC_PI_2;
        for retail in [false, true] {
            for (wish, run, tea, speed) in [
                (Vec2::X, false, false, 64.), (-Vec2::X, true, false, 216.),
                (Vec2::X, true, true, 432.), (-Vec2::Y, true, false, 196.),
                (Vec2::new(1., -1.), true, false, 196.),
            ] {
                let mut player = if retail { Player::retail(Vec3::Z * crate::collision::SKIN) }
                    else { Player::legacy(Vec3::Z * crate::collision::SKIN) };
                player.gait_yaw = Some(yaw);
                player.locked_view_yaw = Some(yaw);
                player.tea = tea;
                let control = Controls { wish, run, ..Default::default() };
                for _ in 0..240 { player.tick(&world, control); }
                assert_eq!(player.locked_view_yaw, Some(yaw));
                assert!(player.grounded);
                assert!(player.velocity.truncate().distance(wish.normalize() * speed) < 0.03,
                    "{retail} {wish:?} {run} {tea}: {:?}", player.velocity);
                assert_eq!(player.locked_backpedal_clip(run), (wish.y < 0.).then_some(34));
            }
        }
    }

    #[test]
    fn modern_controls_keep_their_speeds_and_gait() {
        // Modern is the default: no locked view yaw, the legacy walk/run speeds, and
        // the same retail gait caps as Original, which changes only the heading.
        let world = World::fixture(&[(Vec3::new(-2000., -2000., -16.), Vec3::new(2000., 2000., 0.))]);
        let yaw = std::f32::consts::FRAC_PI_2;
        for (wish, run) in [(Vec2::Y, false), (Vec2::Y, true), (Vec2::X, true), (-Vec2::Y, true)] {
            let control = Controls { wish, run, ..Default::default() };
            let mut legacy = Player::legacy(Vec3::Z * crate::collision::SKIN);
            legacy.gait_yaw = Some(yaw);
            for _ in 0..240 { legacy.tick(&world, control); }
            let speed = if run { RUN_SPEED } else { WALK_SPEED };
            assert!(legacy.velocity.truncate().distance(wish * speed) < 0.03, "{wish:?} {run}: {:?}", legacy.velocity);
            let (mut modern, mut original) = (Player::retail(Vec3::Z * crate::collision::SKIN), Player::retail(Vec3::Z * crate::collision::SKIN));
            modern.gait_yaw = Some(yaw);
            original.gait_yaw = Some(yaw);
            original.locked_view_yaw = Some(yaw);
            for _ in 0..240 {
                modern.tick(&world, control);
                original.tick(&world, control);
            }
            assert!(modern.grounded && modern.velocity.truncate().length() > 50.);
            assert_eq!(modern.velocity, original.velocity, "{wish:?} {run}");
            for player in [&legacy, &modern] {
                assert_eq!(player.locked_view_yaw, None);
                assert_eq!(player.locked_backpedal_clip(run), None);
            }
        }
    }

    #[test]
    fn retail_root_slices_move_body_without_injecting_momentum() {
        use crate::skeletal::{Animation, Frame};
        let animation = || Animation {
            frames: [vec3(-2., 1., 0.), vec3(10., -4., 0.), Vec3::splat(900.)].into_iter().map(|delta| Frame {
                pose: vec![], delta, min: Vec3::ZERO, max: Vec3::ONE,
            }).collect(),
            frame_time: 0.05, distance: 8.,
        };
        let world = floor();
        let mut player = Player::retail(Vec3::Z * crate::collision::SKIN);
        player.set_gait_context(0., 0., None, (0..37).map(|_| animation()).collect());
        let control = Controls { wish: Vec2::X, run: true, ..Default::default() };
        for _ in 0..6 { player.tick(&world, control); }
        assert!(player.feet.truncate().distance(Vec2::new(-2., 1.)) < 1e-4);
        for _ in 0..6 { player.tick(&world, control); }
        assert!(player.feet.truncate().distance(Vec2::new(8., -3.)) < 1e-4);
        assert_eq!(player.velocity, Vec3::ZERO);
        for _ in 0..6 { player.tick(&world, control); }
        assert!(player.feet.truncate().distance(Vec2::new(8., -3.)) < 1e-4);
        let wall = World::fixture(&[
            (vec3(-100., -100., -10.), vec3(100., 100., 0.)),
            (vec3(19., -50., 0.), vec3(22., 50., 100.)),
        ]);
        let mut player = Player::retail(Vec3::Z * crate::collision::SKIN);
        player.set_gait_context(0., 0., None, (0..37).map(|_| animation()).collect());
        for _ in 0..20 { player.tick(&wall, control); }
        assert!(player.feet.x <= 4. && wall.body_clear(player.feet));
        assert_eq!(player.velocity, Vec3::ZERO);
    }

    #[test]
    fn retail_jump_event_is_delayed_once_and_air_cap_is_captured() {
        let world = floor();
        for run in [false, true] {
            let mut player = Player::retail(Vec3::Z * 0.04);
            player.tea = true;
            player.tick(&world, Controls { jump: true, wish: Vec2::X, run, ..Default::default() });
            assert!(player.grounded && player.jumps == 0);
            for _ in 1..jump_delay(run) {
                player.tick(&world, Controls::default());
                assert!(player.grounded && player.jumps == 0);
            }
            player = serde_json::from_value(serde_json::to_value(player).unwrap()).unwrap();
            player.tea = true;
            player.tick(&world, Controls::default());
            assert!(!player.grounded && player.jumps == 1 && player.velocity.z > 590.);
            player.tea = false;
            player.tick(&world, Controls { wish: Vec2::X, jump: true, ..Default::default() });
            assert_eq!(player.air_speed, 400.);
            assert_eq!(player.jumps, 1);
        }
        let mut player = Player::retail(Vec3::Z * 0.04);
        player.tick(&world, Controls { jump: true, ..Default::default() });
        player.feet.z = 100.;
        player.tick(&world, Controls::default());
        assert!(player.jump_pose().is_none());
        assert_eq!(player.air_speed, 200.);
    }

    #[test]
    fn pending_retail_jump_cannot_transfer_to_a_different_support() {
        let mut world = World::fixture(&[]);
        world.set_dynamic(vec![
            crate::collision::Collider::fixture(vec3(-70., -50., -10.), vec3(20., 50., 0.)),
            crate::collision::Collider::fixture(vec3(50., -50., -10.), vec3(160., 50., 0.)),
        ]);
        let mut player = Player::retail(Vec3::Z * 0.04);
        player.tick(&world, Controls { jump: true, ..Default::default() });
        assert!(player.jump_pose().is_some());
        player.feet.x = 80.;
        player.tick(&world, Controls::default());
        assert!(player.grounded && player.jumps == 0 && player.jump_pose().is_none());
    }

    #[test]
    fn retail_standing_trace_and_eye_use_independent_feet_origin() {
        for (height, clear) in [(56., false), (63.99, false), (64., true), (65., true)] {
            let world = World::fixture(&[(vec3(-60., -60., height), vec3(60., 60., 90.))]);
            assert_eq!(world.body_clear(Vec3::ZERO), clear, "ceiling {height}");
            assert_eq!(world.body_trace(vec3(-100., 0., 0.), Vec3::ZERO).fraction == 1., clear);
        }
        let world = World::fixture(&[]);
        let feet = SpawnFeet(vec3(5., -4., 100.));
        let p = Player::spawn_at_feet(&world, feet).unwrap();
        assert_eq!(p.feet, feet.0);
        assert_eq!(Player::spawn(&world, feet.legacy_entry()).unwrap().feet, feet.0);
        assert_eq!(p.eye() - p.feet, Vec3::Z * 58.);
        assert_eq!(crate::collision::PLAYER_HALF, vec3(15., 15., 32.));
    }

    #[test]
    fn retail_water_exit_probes_and_uses_double_gravity_without_a_button() {
        let ledge = (vec3(75., -50., 30.), vec3(90., 50., 50.));
        for (surface, contents, high_clear, can_jump) in [
            (55., 32, true, true), (65., 32, true, false),
            (65., 16, true, true), (55., 32, false, false),
        ] {
            let mut boxes = vec![ledge];
            if !high_clear {
                boxes.push((vec3(75., -50., 85.), vec3(90., 50., 95.)));
            }
            let mut world = World::fixture(&boxes);
            world.add_liquid(vec3(-150., -100., -80.), vec3(75., 100., surface), contents, None);
            let mut player = Player::retail(Vec3::ZERO);
            player.tick(&world, Controls::default());
            assert_eq!(player.jumps, u64::from(can_jump));
            if can_jump {
                assert_eq!(player.water_jump_ticks, 239);
                assert!((player.feet.z - (600. - GRAVITY * FIXED_DT * 0.5) * FIXED_DT).abs() < 1e-5);
                assert!((player.velocity.z - (600. - 2. * GRAVITY * FIXED_DT)).abs() < 1e-4);
                for _ in 0..12 { player.tick(&world, Controls::default()); }
                assert_eq!(player.water_jump_ticks, 227);
                assert!((player.feet.x - 16.25).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn retail_kick_scales_authored_damage_without_a_control_freeze() {
        let authored = vec3(40., 0., 80.);
        assert_eq!(damage_kick(authored, false, 0), vec3(100., 0., 200.));
        assert_eq!(damage_kick(authored, true, 0), vec3(25., 0., 50.));
        assert_eq!(damage_kick(authored, false, 0x8), Vec3::ZERO);
        assert_eq!(damage_kick(authored, false, 0x10), vec3(100., 0., 75.));
        let mut p = Player::retail(Vec3::ZERO);
        p.apply_authored_damage_kick(authored, true, 0);
        assert_eq!(p.velocity, vec3(25., 0., 50.));
        assert_eq!(p.knockback_time, 0.);
    }

    #[test]
    fn strict_surface_changes_footing_without_changing_normal_slope_gate() {
        let trace = |z| Trace { fraction: 0.5, normal: Vec3::Z * z, ..Default::default() };
        assert!(!walkable(trace(0.699), 0));
        assert!(walkable(trace(0.7), 0));
        assert!(!walkable(trace(0.979), crate::collision::SURF_STRICT_GROUND));
        assert!(walkable(trace(0.98), crate::collision::SURF_STRICT_GROUND));
    }

    #[test]
    fn retail_support_probe_does_not_snap_through_a_quarter_unit_gap() {
        let world = floor();
        let mut player = Player::retail(Vec3::Z * 0.6);
        player.velocity.z = -1.;
        player.tick(&world, Controls::default());
        assert!(!player.grounded && player.landings == 0);
        for _ in 0..15 {
            player.tick(&world, Controls::default());
        }
        assert!(player.grounded && player.landings == 1);
    }

    #[test]
    fn retail_steep_contact_slides_and_can_enter_small_takeoff() {
        let world = World::slope_fixture(2.);
        let start = downhill_snap(&world, Vec3::Z * 57.).unwrap();
        let mut player = Player::retail(start);
        let input = Controls { jump: true, run: true, wish: Vec2::X, ..Default::default() };
        player.tick(&world, input);
        assert!(player.sliding && !player.grounded);
        assert_eq!(player.jump_pose(), Some((false, 0.)));
        for _ in 0..jump_delay(false) {
            player.tick(&world, Controls::default());
        }
        assert_eq!(player.jumps, 1, "{player:?}");
        assert!(!player.sliding && !player.grounded);
    }

    #[test]
    fn retail_slick_friction_preserves_more_horizontal_velocity() {
        let v = Vec2::X * 100.;
        let normal = ground_friction_with(v, 0., GROUND_FRICTION);
        let ice = ground_friction_with(v, 0., 0.25);
        assert_eq!(normal, Vec2::X * 95.);
        assert!((ice.x - 99.79167).abs() < 1e-4);
    }

    #[test]
    fn walking_and_running_jumps_use_normal_height_without_self_damage() {
        let world = World::fixture(&[(vec3(-1000., -1000., -100.), vec3(1000., 1000., 0.))]);
        for (run, height) in [(false, 100.), (true, 100.)] {
            let mut p = Player::new(Vec3::Z * 0.04);
            p.tick(&world, Controls::default());
            let floor = p.feet.z;
            let mut apex = floor;
            let mut stats = crate::inventory::Stats::default();
            for tick in 0..240 {
                let landings = p.landings;
                p.tick(
                    &world,
                    Controls {
                        jump: tick == 0,
                        run,
                        ..Default::default()
                    },
                );
                apex = apex.max(p.feet.z);
                if p.landings > landings {
                    stats.fall(p.landing_speed);
                }
            }
            assert!((apex - floor - height).abs() < 2.);
            assert_eq!(stats.sanity(), 100.);
            assert!(p.grounded && p.jumps == 1);
        }
    }
    fn floor() -> World {
        World::fixture(&[(vec3(-1000., -1000., -100.), vec3(1000., 1000., 0.))])
    }
    #[test]
    fn dry_walker_snaps_to_drops_under_31_units_but_not_32() {
        for drop in [18., 20., 30., 31., 32.] {
            let world = World::fixture(&[
                (vec3(-100., -100., -10.), vec3(100., 100., 0.)),
                (vec3(-100., -100., 0.), vec3(0., 100., drop)),
            ]);
            let mut player =
                Player::spawn(&world, vec3(14.9, 0., EYE_HEIGHT + drop + 0.04)).unwrap();
            assert!(player.grounded);
            player.velocity.x = WALK_SPEED;
            player.tick(
                &world,
                Controls {
                    wish: Vec2::X,
                    ..Default::default()
                },
            );
            assert!(player.feet.x > 15. && world.body_clear(player.feet));
            // An exact endpoint is not a fractional hit (the 31u sweep ends
            // just outside the lower plane's skin in this fixture).
            assert_eq!(player.grounded, drop < DOWNHILL_SNAP, "{drop}u drop");
            assert_eq!(player.landings, 0);
            if player.grounded {
                assert!((player.feet.z - crate::collision::SKIN).abs() < 0.001);
            }
        }
        let world = floor();
        assert!(downhill_snap(&world, Vec3::Z * (30.99 + crate::collision::SKIN)).is_some());
        assert!(downhill_snap(&world, Vec3::Z * (31. + crate::collision::SKIN)).is_none());
        assert!(downhill_snap(&world, Vec3::Z * -1.).is_none());
    }

    #[test]
    fn fatal_fall_is_one_shot_and_shrinks_at_the_authored_ticks() {
        let world = World::fixture(&[]);
        let mut player = Player::retail(Vec3::Z * 128.);
        player.velocity.z = -120.;
        player.begin_fatal_fall();
        player.begin_fatal_fall();
        assert_eq!(player.velocity.z, -90.);
        let save = serde_json::to_string(&player).unwrap();
        let mut player: Player = serde_json::from_str(&save).unwrap();
        player.validate_save().unwrap();
        for _ in 0..2 {
            player.advance_fatal_fall(&world, 0.05);
        }
        assert!((player.feet.z - 118.96).abs() < 0.01);
        assert!((player.velocity.z + 90.8).abs() < 0.01);
        assert_eq!(player.fatal_fall_scale(), 1.);
        let held = player.feet;
        for _ in 0..2 {
            player.advance_fatal_fall(&world, 0.05);
        }
        assert_eq!(player.feet, held);
        assert!((player.fatal_fall_scale() - 0.95).abs() < 0.0001);
        for _ in 0..38 {
            player.advance_fatal_fall(&world, 0.05);
        }
        assert_eq!(player.fatal_fall_scale(), 0.);
    }

    #[test]
    fn downhill_snap_catches_only_a_dry_apex_and_does_not_require_a_walkable_hit() {
        let world = floor();
        for (vertical, snaps) in [(0., true), (3., true), (-1., false), (10., false)] {
            let mut player = Player::new(Vec3::Z * 30.);
            player.velocity.z = vertical;
            player.tick(&world, Controls::default());
            assert_eq!(player.grounded, snaps, "incoming vz={vertical}");
            assert_eq!(player.landings, u64::from(snaps));
        }

        let mut wet = floor();
        wet.set_dynamic_liquids(vec![crate::collision::Liquid {
            contents: 32,
            volume: crate::collision::Collider::box_bounds(
                vec3(-100., -100., 0.),
                vec3(100., 100., 40.),
            ),
        }]);
        let mut player = Player::new(Vec3::Z * 30.);
        player.tick(&wet, Controls::default());
        assert_eq!(player.immersion.level, 1);
        assert!(!player.grounded && player.feet.z > 29.);

        let steep = World::slope_fixture(2.);
        let from = Vec3::Z * 57.;
        let contact = downhill_snap(&steep, from).expect("steep hit can move the feet");
        let probe = steep.body_trace(contact, contact - Vec3::Z * FOOTING_PROBE);
        assert!(steep.body_clear(contact) && probe.normal.z < GROUND_Z);
        let mut player = Player::new(from);
        player.tick(&steep, Controls::default());
        assert!(!player.grounded && player.feet.z < 31.);
    }

    #[test]
    fn fall_impact_uses_the_downward_root_and_strict_score_thresholds() {
        use FallEvent::*;
        for incoming in [-760., 760.] {
            let fall = FallSample {
                feet_z: 16.,
                velocity_z: incoming,
                gravity: GRAVITY,
                water_level: 0,
            };
            assert!((fall.impact(0.).unwrap() + 603200_f32.sqrt()).abs() < 0.001);
            assert_eq!(fall.landing(0., 0).0, Light);
        }
        let rest = FallSample {
            feet_z: 0.,
            velocity_z: 0.,
            gravity: GRAVITY,
            water_level: 0,
        };
        assert_eq!(rest.impact(1.), Option::None);
        assert_eq!(
            FallSample {
                gravity: 0.,
                ..rest
            }
            .impact(-1.),
            Option::None
        );
        for (threshold, at, above) in [
            (14., None, Soft),
            (60., Soft, Light),
            (95., Light, Hard),
            (135., Hard, Severe),
        ] {
            assert_eq!(FallEvent::from_score(threshold), at);
            assert_eq!(FallEvent::from_score(threshold.next_up()), above);
        }
    }

    #[test]
    fn fall_damage_resolves_every_water_depth_and_scales_once() {
        use crate::{inventory::Stats, powerups::Difficulty};
        for (speed, by_depth) in [
            (500., [0., 0., 0., 0.]),
            (800., [5., 0., 0., 0.]),
            (1000., [20., 0., 0., 0.]),
            (1200., [1000., 5., 0., 0.]),
            (1600., [1000., 20., 5., 0.]),
            (2000., [1000., 1000., 20., 0.]),
            (2400., [1000., 1000., 1000., 0.]),
        ] {
            for (water_level, damage) in by_depth.into_iter().enumerate() {
                let fall = FallSample {
                    feet_z: 0.,
                    velocity_z: -speed,
                    gravity: GRAVITY,
                    water_level: water_level as u8,
                };
                assert_eq!(
                    fall.landing(0., SURF_NO_DAMAGE | 0x80),
                    (FallEvent::None, 0.)
                );
                let (event, effective_speed) = fall.landing(0., 0x80);
                for (difficulty, factor) in Difficulty::ALL.into_iter().zip([0.75, 1., 1.4, 1.75]) {
                    let mut stats = Stats::default();
                    stats.difficulty = difficulty;
                    stats.set_health(2000.).unwrap();
                    assert_eq!(stats.fall_event(event), damage * factor);
                    stats.set_health(2000.).unwrap();
                    assert_eq!(stats.fall(effective_speed), damage * factor);
                    stats.god = true;
                    assert_eq!(stats.fall_event(event), 0.);
                }
            }
        }
    }

    #[test]
    fn landing_scores_with_pre_step_immersion_before_entering_water() {
        let mut world = floor();
        world.set_dynamic_liquids(vec![crate::collision::Liquid {
            contents: 32,
            volume: crate::collision::Collider::box_bounds(
                vec3(-100., -100., 0.),
                vec3(100., 100., 5.),
            ),
        }]);
        let mut player = Player::new(Vec3::Z * 10.);
        player.velocity.z = -1200.;
        player.tick(&world, Controls::default());
        assert_eq!(player.immersion.level, 1);
        assert_eq!(
            (player.landings, player.landing_event),
            (1, FallEvent::Severe)
        );
    }

    fn rope_fixture() -> (World, Player) {
        use crate::{entity::Id, traversal::Rope};
        let mut world = World::fixture(&[]);
        world.traversal.ropes.push(Rope {
            id: Id(1),
            model: 1,
            enabled: true,
            origin: Vec3::ZERO,
            anchor: Vec3::Z * 200.,
            length: 240.,
        });
        let mut player = Player::new(Vec3::Z * 100.);
        player.tick(&world, Controls::default()); // airborne auto-grab
        assert_eq!(player.rope.as_ref().map(|g| g.id), Some(Id(1)));
        (world, player)
    }

    #[test]
    fn rope_jump_adds_to_the_existing_swing_and_preserves_climb_binding() {
        let (world, mut player) = rope_fixture();
        let initial_length = player.rope.as_ref().unwrap().length;
        player.tick(
            &world,
            Controls {
                jump: true,
                rise: 1.,
                ..Default::default()
            },
        );
        assert!(player.rope.as_ref().unwrap().length < initial_length);
        player.script_facing = std::f32::consts::FRAC_PI_2;
        player.velocity = vec3(27., 60., -145.);
        player.tick(
            &world,
            Controls {
                use_pressed: true,
                rise: 1.,
                ..Default::default()
            },
        );
        assert!(player.rope.is_none());
        assert!(player
            .velocity
            .abs_diff_eq(vec3(27., 160., 155. - GRAVITY * FIXED_DT), 0.001));

        let (world, mut grounded) = rope_fixture();
        grounded.grounded = true;
        let before = grounded.velocity;
        assert!(!grounded.tick_rope(
            &world,
            &mut Controls {
                jump: true,
                ..Default::default()
            }
        ));
        assert!(grounded.rope.is_none());
        assert_eq!(grounded.velocity, before);
    }

    #[test]
    fn rope_regrab_expires_after_exactly_120_ticks_and_survives_reload() {
        use crate::entity::Id;
        let (world, mut player) = rope_fixture();
        player.tick(
            &world,
            Controls {
                jump: true,
                ..Default::default()
            },
        );
        assert!(player.rope.is_none());
        for tick in 1..=120 {
            if tick == 61 {
                player = serde_json::from_value(serde_json::to_value(&player).unwrap()).unwrap();
                player.validate_save().unwrap();
            }
            player.feet = Vec3::Z * 100.;
            player.velocity = Vec3::ZERO;
            player.tick(
                &world,
                Controls {
                    use_pressed: tick % 2 == 0,
                    ..Default::default()
                },
            );
            assert_eq!(
                player.rope.as_ref().map(|g| g.id),
                (tick == 120).then_some(Id(1)),
                "tick {tick}"
            );
        }
    }

    #[test]
    fn retail_rope_prompt_names_the_jump_not_the_use_key() {
        use crate::{entity::Id, traversal::Rope};
        let mut world = World::fixture(&[]);
        world.traversal.ropes.push(Rope {
            id: Id(1), model: 1, enabled: true, origin: Vec3::ZERO, anchor: Vec3::Z * 200., length: 240.,
        });
        world.traversal.rope_bounds.insert(Id(1), (Vec2::splat(-8.), Vec2::splat(8.)));
        let feet = vec3(-20., 0., 100.);
        assert_eq!(Player::legacy(feet).rope_prompt(&world), Some("E grab rope"));
        let mut retail = Player::retail(feet);
        retail.script_facing = 0.;
        assert_eq!(retail.rope_prompt(&world), Some(Player::RETAIL_ROPE_PROMPT));
        assert!(!Player::RETAIL_ROPE_PROMPT.starts_with("E "));
        // Facing away from the rope: retail would not mount, so no prompt.
        retail.script_facing = std::f32::consts::PI;
        assert_eq!(retail.rope_prompt(&world), None);
    }

    /// A retail rope standing on a floor (top at z=0), touched from 20 u west.
    fn grounded_retail_rope_fixture() -> (World, Player) {
        use crate::{entity::Id, traversal::Rope};
        let mut world = floor();
        world.traversal.ropes.push(Rope {
            id: Id(1), model: 1, enabled: true, origin: Vec3::ZERO, anchor: Vec3::Z * 200., length: 240.,
        });
        world.traversal.rope_bounds.insert(Id(1), (Vec2::splat(-8.), Vec2::splat(8.)));
        let mut player = Player::spawn(&world, vec3(-20., 0., EYE_HEIGHT + 0.04)).unwrap();
        player.retail_motion = true;
        player.script_facing = 0.;
        assert!(player.grounded);
        (world, player)
    }

    #[test]
    fn grounded_retail_rope_touch_without_use_does_not_mount() {
        let (world, mut player) = grounded_retail_rope_fixture();
        assert!(player.swings.available(&world, &player, Vec2::X, false).is_some());
        for _ in 0..24 {
            player.tick(&world, Controls { wish: Vec2::X, ..Default::default() });
            assert!(player.rope.is_none() && player.swings.owner().is_none());
            assert!(player.grounded);
        }
    }

    #[test]
    fn grounded_retail_rope_touch_with_use_mounts() {
        use crate::entity::Id;
        let (world, mut player) = grounded_retail_rope_fixture();
        assert_eq!(player.rope_prompt(&world), Some(Player::GROUNDED_ROPE_PROMPT));
        player.tick(&world, Controls { wish: Vec2::X, use_pressed: true, ..Default::default() });
        assert_eq!(player.rope.as_ref().map(|g| g.id), Some(Id(1)));
        assert!(player.swings.held(Id(1)));
        // The press that mounted must not also count as a release.
        player.tick(&world, Controls { wish: Vec2::X, ..Default::default() });
        assert!(player.swings.held(Id(1)));
    }

    #[test]
    fn held_use_admits_a_later_ground_contact_without_releasing() {
        use crate::entity::Id;
        let (world, mut player) = grounded_retail_rope_fixture();
        player.feet.x = -44.;
        let mut clock = FixedClock::default();
        let held = Controls { wish: Vec2::X, use_held: true, ..Default::default() };
        clock.advance(1. / 120., &world, &mut player, Controls { use_pressed: true, ..held });
        assert!(player.grounded && player.swings.owner().is_none());
        for _ in 0..60 {
            clock.advance(1. / 120., &world, &mut player, held);
        }
        assert!(player.swings.held(Id(1)));
        assert!(!player.rope_locked(Id(1)));
        clock.advance(1. / 120., &world, &mut player, Controls { use_pressed: true, ..held });
        assert!(!player.swings.held(Id(1)) && player.rope_locked(Id(1)));
    }

    #[test]
    fn airborne_retail_rope_touch_without_use_still_mounts() {
        use crate::entity::Id;
        let (world, mut player) = grounded_retail_rope_fixture();
        player.feet.z += 60.;
        player.grounded = false;
        assert_eq!(player.rope_prompt(&world), Some(Player::RETAIL_ROPE_PROMPT));
        player.tick(&world, Controls { wish: Vec2::X, ..Default::default() });
        assert_eq!(player.rope.as_ref().map(|g| g.id), Some(Id(1)));
        assert!(player.swings.held(Id(1)));
    }

    #[test]
    fn rope_lockout_does_not_hide_another_grab_candidate() {
        use crate::entity::Id;
        let (mut world, mut player) = rope_fixture();
        player.release_rope();
        let r = &world.traversal.ropes[0];
        world.traversal.ropes.push(crate::traversal::Rope {
            id: Id(2),
            model: 2,
            enabled: true,
            origin: Vec3::ZERO,
            anchor: r.anchor + Vec3::Y * 12.,
            length: r.length,
        });
        player.tick(&world, Controls::default());
        assert_eq!(player.rope.as_ref().map(|g| g.id), Some(Id(2)));
        player.release_rope();
        player.tick(
            &world,
            Controls {
                use_pressed: true,
                ..Default::default()
            },
        );
        assert!(player.rope.is_none());
    }

    #[test]
    fn dry_jump_arc_and_run_momentum_survive_releasing_the_run_modifier() {
        let world = floor();
        for (initial_x, wish, expected_reach) in
            [(0., Vec2::ZERO, 0.), (RUN_SPEED, Vec2::X, 320.)]
        {
            let mut player = Player::spawn(&world, Vec3::Z * (EYE_HEIGHT + 0.04)).unwrap();
            player.velocity.x = initial_x;
            let start = player.feet;
            let mut apex = 0_f32;
            let mut landing_tick = 0;
            for tick in 1..=130 {
                player.tick(
                    &world,
                    Controls {
                        wish,
                        jump: tick == 1,
                        ..Default::default()
                    },
                );
                apex = apex.max(player.feet.z - start.z);
                if player.grounded {
                    landing_tick = tick;
                    break;
                }
            }
            assert!((apex - 100.).abs() < 0.05, "{apex}");
            assert_eq!(landing_tick, 120);
            assert!((player.feet.x - start.x - expected_reach).abs() < 0.05);
            assert_eq!((player.jumps, player.landings), (1, 1));
        }
    }

    #[test]
    fn dry_takeoff_adds_impulse_and_air_acceleration_preserves_lateral_velocity() {
        let world = floor();
        let mut player = Player::spawn(&world, Vec3::Z * (EYE_HEIGHT + 0.04)).unwrap();
        player.velocity = vec3(0., 80., -30.);
        player.tick(
            &world,
            Controls {
                wish: Vec2::X,
                jump: true,
                ..Default::default()
            },
        );
        assert!((player.velocity.x - 400. * FIXED_DT).abs() < 0.001);
        assert_eq!(player.velocity.y, 80.);
        assert!((player.velocity.z - (370. - 800. * FIXED_DT)).abs() < 0.001);
        // A second input edge in midair is not a double jump.
        player.tick(
            &world,
            Controls {
                jump: true,
                ..Default::default()
            },
        );
        assert_eq!(player.jumps, 1);
    }

    #[test]
    fn dry_ground_friction_matches_full_input_and_coasting_without_a_stick_dead_zone() {
        assert_eq!(ground_friction(Vec2::X * 100., 104.), Vec2::X * 95.);
        assert_eq!(ground_friction(Vec2::X * 20., 0.), Vec2::X * 17.5);
        assert_eq!(ground_friction(Vec2::X * 0.5, 0.), Vec2::ZERO);
        let world = floor();
        let mut player = Player::spawn(&world, Vec3::Z * (EYE_HEIGHT + 0.04)).unwrap();
        for _ in 0..120 {
            player.tick(
                &world,
                Controls {
                    wish: Vec2::X * 0.01,
                    ..Default::default()
                },
            );
        }
        assert!((player.velocity.x - 1.04).abs() < 0.001);
    }

    #[test]
    fn retail_gentle_input_moves_while_coasting_keeps_full_stop_speed() {
        // Coasting still brakes against the full 50-unit stop floor.
        assert_eq!(ground_friction_with(Vec2::X * 20., 0., GROUND_FRICTION), Vec2::X * 17.5);
        assert_eq!(ground_friction_with(Vec2::X * 0.5, 0., GROUND_FRICTION), Vec2::ZERO);
        // A slow request only brakes against its own speed.
        assert_eq!(ground_friction_with(Vec2::X * 10., 20., GROUND_FRICTION), Vec2::X * 9.);
        let world = floor();
        for (wish, run) in [(0.05, false), (0.2, false), (0.45, false), (0.1, true)] {
            let mut player = Player::retail(Vec3::Z * 0.04);
            player.tick(&world, Controls::default());
            assert!(player.grounded);
            let start = player.feet;
            let cap = if run { 216. } else { 64. };
            assert!(wish * cap <= 30.);
            for _ in 0..120 {
                player.tick(&world, Controls { wish: Vec2::X * wish, run, ..Default::default() });
            }
            assert!((player.velocity.x - wish * cap).abs() < 0.01, "{wish} {run}: {:?}", player.velocity);
            assert!(player.feet.x - start.x > wish * cap * 0.5, "{wish} {run}: {:?}", player.feet);
            for _ in 0..120 {
                player.tick(&world, Controls::default());
            }
            assert_eq!(player.velocity.truncate(), Vec2::ZERO);
        }
    }

    #[test]
    fn retail_full_diagonal_stick_reaches_full_gait_speed() {
        let world = floor();
        // A radial stick pushed fully at 45 degrees.
        let diagonal = Vec2::ONE.normalize();
        assert!(square_stick(diagonal).distance(Vec2::ONE) < 1e-6);
        for (run, cap) in [(true, 216.), (false, 64.)] {
            let speed = |stick: Vec2| {
                let mut player = Player::retail(Vec3::Z * 0.04);
                // The camera yaw the viewer sets each frame; the wish is camera-relative.
                player.gait_yaw = Some(0.);
                player.tick(&world, Controls::default());
                for _ in 0..240 {
                    player.tick(&world, Controls { wish: stick, run, ..Default::default() });
                }
                assert!(player.grounded);
                player.velocity.truncate()
            };
            let radial = speed(diagonal).length();
            assert!((radial - cap * 90. / 127.).abs() < 0.5, "{run}: unmapped {radial}");
            let squared = speed(square_stick(diagonal));
            assert!((squared.length() - cap).abs() < 0.01, "{run}: {squared:?}");
            assert!(squared.normalize().distance(diagonal) < 1e-4, "{run}: {squared:?}");
            // A full push along one axis is unchanged.
            assert!((speed(square_stick(Vec2::X)).length() - cap).abs() < 0.01);
        }
        // Gentle tilts stay proportional in every direction.
        for tilt in [0.1_f32, 0.3, 0.5, 0.8] {
            assert_eq!(square_stick(Vec2::X * tilt), Vec2::X * tilt);
            for angle in [0.3_f32, std::f32::consts::FRAC_PI_4, 1.2] {
                let stick = Vec2::from_angle(angle) * tilt;
                let wish = signed_wish(0., square_stick(stick), 0.);
                assert!((wish.length() - tilt).abs() < 1. / 127., "{tilt} {angle}: {wish:?}");
                assert!(wish.normalize().dot(stick.normalize()) > 0.9998, "{tilt} {angle}: {wish:?}");
            }
        }
        assert_eq!(square_stick(Vec2::ZERO), Vec2::ZERO);
        assert_eq!(square_stick(Vec2::splat(1e-9)), Vec2::ZERO);
        assert_eq!(square_stick(Vec2::NAN), Vec2::ZERO);
        assert_eq!(square_stick(Vec2::new(f32::INFINITY, 0.)), Vec2::ZERO);
    }

    #[test]
    fn retail_jump_survives_an_unresolved_support_retrace() {
        use crate::collision::SupportKey;
        let world = floor();
        let feet = Vec3::Z * 0.04;
        let end = feet - Vec3::Z * 0.25;
        let contact = world.body_trace(feet, end);
        assert!(contact.fraction < 1.);
        assert_eq!(world.body_support(feet, end, contact), Some(SupportKey::World));
        // A few ulps of disagreement between the two traces still names the owner.
        let near = crate::collision::Trace { fraction: contact.fraction + 5e-5, ..contact };
        assert_eq!(world.body_support(feet, end, near), Some(SupportKey::World));
        let tilted = crate::collision::Trace {
            normal: (contact.normal + Vec3::X * 0.01).normalize(), ..contact
        };
        assert_eq!(world.body_support(feet, end, tilted), Some(SupportKey::World));
        let far = crate::collision::Trace { fraction: contact.fraction + 0.01, ..contact };
        assert_eq!(world.body_support(feet, end, far), None);
        let steep = crate::collision::Trace { normal: Vec3::X, ..contact };
        assert_eq!(world.body_support(feet, end, steep), None);

        let mut player = Player::retail(feet);
        player.tick(&world, Controls::default());
        assert!(player.grounded);
        assert_eq!(player.unresolved_support(contact), Some(SupportKey::World));
        assert_eq!(player.unresolved_support(crate::collision::Trace::default()), None);
        // A grounded press with no resolved owner still starts the wind-up, and
        // later unresolved ticks keep it instead of dropping the jump.
        let press = Controls { jump: true, ..Default::default() };
        assert!(!player.schedule_jump(press, player.unresolved_support(contact)));
        assert!(player.jump_pose().is_some());
        let pending = SupportKey::Dynamic(3);
        player.jump_request.as_mut().unwrap().support = pending;
        assert_eq!(player.unresolved_support(contact), Some(pending));
        for tick in 1..=jump_delay(false) {
            let fired = player.schedule_jump(Controls::default(), player.unresolved_support(contact));
            assert_eq!(fired, tick == jump_delay(false), "tick {tick}");
        }
        // An airborne body has no fallback.
        player.grounded = false;
        assert_eq!(player.unresolved_support(contact), None);
    }

    #[test]
    fn dry_slope_walkability_changes_at_point_seven() {
        for (normal_z, walkable) in [(0.69_f32, false), (0.71_f32, true)] {
            let slope = (1. - normal_z * normal_z).sqrt() / normal_z;
            let world = World::slope_fixture(slope);
            let eye = Vec3::Z * (EYE_HEIGHT + 15. * slope + 0.1);
            let mut player = Player::spawn(&world, eye).unwrap();
            assert_eq!(player.grounded, walkable);
            player.tick(
                &world,
                Controls {
                    jump: true,
                    ..Default::default()
                },
            );
            assert_eq!(player.jumps, u64::from(walkable));
        }
    }

    #[test]
    fn automatic_step_can_clear_a_thirty_unit_riser_but_not_thirty_two() {
        for (height, stepped) in [(30., true), (32., false)] {
            let world = World::fixture(&[
                (vec3(-1000., -1000., -100.), vec3(1000., 1000., 0.)),
                (vec3(50., -100., 0.), vec3(500., 100., height)),
            ]);
            let mut player = Player::spawn(&world, Vec3::Z * (EYE_HEIGHT + 0.04)).unwrap();
            for _ in 0..90 {
                player.tick(
                    &world,
                    Controls {
                        wish: Vec2::X,
                        ..Default::default()
                    },
                );
                assert!(world.body_clear(player.feet));
            }
            assert!(player.grounded);
            assert_eq!(player.feet.x > 50., stepped);
            assert!((player.feet.z - if stepped { height } else { 0. }).abs() < 0.1);
        }
    }
    #[test]
    fn brisk_walking_speed_and_running_are_stable() {
        let world = floor();
        for (run, fraction, expected) in [(false, 1., 104.), (false, 0.125, 13.), (true, 1., 320.)]
        {
            let mut p = Player::new(Vec3::Z * 0.04);
            let input = Controls {
                wish: Vec2::X * fraction,
                run,
                ..Default::default()
            };
            for _ in 0..120 {
                p.tick(&world, input);
            }
            let start = p.feet;
            for _ in 0..120 {
                p.tick(&world, input);
            }
            assert!((p.velocity.x - expected).abs() < 0.001);
            assert!((p.feet.x - start.x - expected).abs() < 0.01);
            assert!(world.body_clear(p.feet) && p.grounded);
        }
    }
    #[test]
    fn supported_spawn_stands_immediately_but_elevated_spawn_still_falls() {
        let world = floor();
        let mut standing = Player::spawn(&world, Vec3::Z * (EYE_HEIGHT + 0.04)).unwrap();
        assert!(standing.grounded);
        standing.tick(&world, Controls::default());
        assert!(standing.grounded && standing.landings == 0);
        let mut airborne = Player::spawn(&world, Vec3::Z * (EYE_HEIGHT + 16.)).unwrap();
        assert!(!airborne.grounded);
        for _ in 0..120 {
            airborne.tick(&world, Controls::default());
        }
        assert!(airborne.grounded && airborne.landings == 1);
    }
    #[test]
    fn falls_lands_jumps_and_lands_again() {
        let world = floor();
        let mut p = Player::new(vec3(0., 0., 100.));
        for _ in 0..240 {
            p.tick(&world, Controls::default());
        }
        assert!(p.grounded);
        assert!(p.feet.z > 0. && p.feet.z < 0.1);
        let floor = p.feet.z;
        p.tick(
            &world,
            Controls {
                jump: true,
                ..Default::default()
            },
        );
        let mut apex = p.feet.z;
        for _ in 0..120 {
            p.tick(&world, Controls::default());
            apex = apex.max(p.feet.z);
            assert!(world.body_clear(p.feet));
        }
        assert!(apex - floor > 98. && apex - floor < 102.);
        assert!(p.grounded);
        assert_eq!(p.jumps, 1);
        assert_eq!(p.landings, 2);
    }
    #[test]
    fn landing_preserves_impact_for_damage_once_then_stops() {
        let world = floor();
        for (height, damaging) in [(45., false), (500., true)] {
            let mut p = Player::new(vec3(0., 0., height));
            let mut stats = crate::inventory::Stats::default();
            for _ in 0..360 {
                let before = p.landings;
                p.tick(&world, Controls::default());
                if p.landings > before {
                    stats.fall(p.landing_speed);
                }
            }
            assert!(p.grounded);
            assert_eq!(p.landings, 1);
            assert_eq!(p.velocity.z, 0.);
            assert_eq!(stats.sanity() < 100., damaging);
            if damaging {
                assert!((880.0..910.0).contains(&p.landing_speed));
                assert_eq!(stats.sanity(), 95.);
            }
        }
    }
    #[test]
    fn slides_along_wall_without_penetrating() {
        let world = World::fixture(&[
            (vec3(-1000., -1000., -100.), vec3(1000., 1000., 0.)),
            (vec3(100., -1000., 0.), vec3(120., 1000., 200.)),
        ]);
        let mut p = Player::new(vec3(0., 0., 0.1));
        // Allow the brisk walking speed to reach and slide along the wall.
        for _ in 0..360 {
            p.tick(
                &world,
                Controls {
                    wish: Vec2::ONE,
                    ..Default::default()
                },
            );
            assert!(world.body_clear(p.feet));
        }
        assert!(p.feet.x < 85. && p.feet.x > 84.);
        assert!(p.feet.y > 150.);
    }
    #[test]
    fn climbs_low_step_but_cannot_climb_high_wall() {
        for height in [12., 32.] {
            let world = World::fixture(&[
                (vec3(-1000., -1000., -100.), vec3(1000., 1000., 0.)),
                (vec3(50., -100., 0.), vec3(500., 100., height)),
            ]);
            let mut p = Player::new(vec3(0., 0., 0.1));
            // Walk far enough to exercise the same step geometry at 104 units/s.
            for _ in 0..240 {
                p.tick(
                    &world,
                    Controls {
                        wish: Vec2::X,
                        ..Default::default()
                    },
                );
                assert!(world.body_clear(p.feet));
            }
            if height < 18. {
                assert!(p.feet.x > 180.);
                assert!((p.feet.z - height).abs() < 0.1);
            } else {
                assert!(p.feet.x < 35.);
                assert!(p.feet.z < 0.1);
            }
        }
    }
    #[test]
    fn ceiling_stops_jump_and_player_returns_to_floor() {
        let world = World::fixture(&[
            (vec3(-1000., -1000., -100.), vec3(1000., 1000., 0.)),
            (vec3(-100., -100., 80.), vec3(100., 100., 100.)),
        ]);
        let mut p = Player::new(vec3(0., 0., 0.1));
        p.tick(&world, Controls::default());
        p.tick(
            &world,
            Controls {
                jump: true,
                ..Default::default()
            },
        );
        for _ in 0..120 {
            p.tick(&world, Controls::default());
            assert!(p.feet.z + 56. < 80.);
            assert!(world.body_clear(p.feet));
        }
        assert!(p.grounded);
    }
    #[test]
    fn rendering_frame_rate_does_not_change_movement() {
        let world = floor();
        let mut positions = Vec::new();
        for rate in [30, 60, 144] {
            let mut clock = FixedClock::default();
            let mut p = Player::new(vec3(0., 0., 0.1));
            for _ in 0..rate * 2 {
                clock.advance(
                    1. / rate as f64,
                    &world,
                    &mut p,
                    Controls {
                        wish: Vec2::X,
                        ..Default::default()
                    },
                );
            }
            assert_eq!(clock.ticks, 240);
            positions.push(p.feet);
        }
        assert!(positions.windows(2).all(|p| (p[0] - p[1]).length() < 0.001));
    }
    #[test]
    fn short_jump_press_survives_a_frame_without_physics_tick() {
        let world = floor();
        let mut p = Player::new(vec3(0., 0., 0.1));
        let mut clock = FixedClock::default();
        clock.advance(
            0.002,
            &world,
            &mut p,
            Controls {
                jump: true,
                ..Default::default()
            },
        );
        clock.advance(0.008, &world, &mut p, Controls::default());
        assert_eq!(p.jumps, 1);
    }
    #[test]
    fn follows_slope_up_and_down_and_can_jump_while_climbing() {
        let world = World::ramp_fixture();
        let mut p = Player::new(vec3(0., 0., 8.));
        for _ in 0..200 {
            p.tick(
                &world,
                Controls {
                    wish: Vec2::X,
                    ..Default::default()
                },
            );
            assert!(p.grounded);
            assert!(world.body_clear(p.feet));
        }
        assert!(p.feet.x > 140. && p.feet.z > 70.);
        p.tick(
            &world,
            Controls {
                wish: Vec2::X,
                jump: true,
                ..Default::default()
            },
        );
        assert_eq!(p.jumps, 1);
        assert!(!p.grounded);
        for _ in 0..160 {
            p.tick(
                &world,
                Controls {
                    wish: -Vec2::X,
                    ..Default::default()
                },
            );
            assert!(world.body_clear(p.feet));
        }
        assert!(p.grounded);
        let before = p.feet;
        for _ in 0..60 {
            p.tick(
                &world,
                Controls {
                    wish: -Vec2::X,
                    ..Default::default()
                },
            );
            assert!(p.grounded);
        }
        assert!(p.feet.z < before.z - 15.);
    }
    #[test]
    fn two_wall_corner_does_not_oscillate_or_leak() {
        let world = World::fixture(&[
            (vec3(-1000., -1000., -100.), vec3(1000., 1000., 0.)),
            (vec3(100., -1000., 0.), vec3(120., 1000., 200.)),
            (vec3(-1000., 100., 0.), vec3(1000., 120., 200.)),
        ]);
        let mut p = Player::new(vec3(0., 0., 0.1));
        for _ in 0..480 {
            p.tick(
                &world,
                Controls {
                    wish: Vec2::ONE,
                    run: true,
                    ..Default::default()
                },
            );
            assert!(world.body_clear(p.feet));
        }
        assert!(p.feet.x > 84. && p.feet.x < 85. && p.feet.y > 84. && p.feet.y < 85.);
    }
}
