//! Fixed-step movement with the PC dry-movement acceleration and step limits.
use crate::collision::{Trace, World, SURF_NO_DAMAGE};
use crate::water::Immersion;
#[cfg(test)]
use macroquad::prelude::vec3;
use macroquad::prelude::{Vec2, Vec3};

pub const EYE_HEIGHT: f32 = 48.;
pub const FIXED_DT: f32 = 1. / 120.;
// Brisk walk: about two authored strides per second (51.3-51.7 units each).
pub const WALK_SPEED: f32 = 104.;
const RUN_SPEED: f32 = 320.;
const STEP_HEIGHT: f32 = 31.;
// Separate from the step-up retry, despite using the same trace distance.
const DOWNHILL_SNAP: f32 = 31.;
const FOOTING_PROBE: f32 = 2.;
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

#[derive(Clone, Copy, Default)]
pub struct Controls {
    pub use_pressed: bool,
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
    #[serde(default, skip_serializing_if = "crate::rope::RegrabLockouts::is_empty")]
    rope_lockouts: crate::rope::RegrabLockouts,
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
    pub ground_normal: Vec3,
    pub jumps: u64,
    pub landings: u64,
    /// Dry-equivalent impact speed for existing route and diagnostic callers.
    pub landing_speed: f32,
    #[serde(skip)]
    pub(crate) landing_event: FallEvent,
    pub immersion: Immersion,
    pub swimming: bool,
    pub liquid_damage: f32,
    #[serde(default)] liquid_clock: crate::powerups::LiquidClock,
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
        self.rope_lockouts.validate()?;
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
                && self.liquid_damage >= 0.,
            "Invalid saved movement state: velocity {:?}, ground {:?}, motion {}, facing {}, water {}, damage {}",
            self.velocity, self.ground_normal, self.script_motion, self.script_facing, self.immersion.level, self.liquid_damage
        );
        if let Some(c) = &self.climb {
            anyhow::ensure!(
                (0.0..=0.65).contains(&c.elapsed)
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
            ledge: None,
            ledge_cooldown: 0.,
            tea: false,
            breath: Default::default(),
            rope: None,
            rope_lockouts: Default::default(),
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
            ground_normal: Vec3::Z,
            jumps: 0,
            landings: 0,
            landing_speed: 0.,
            landing_event: FallEvent::None,
            immersion: Immersion::default(),
            swimming: false,
            liquid_damage: 0.,
            liquid_clock: Default::default(),
            climbs: 0,
            climb_height: 0.,
            climb_direction: Vec2::ZERO,
            climb: None,
        }
    }
    pub fn cancel_climb(&mut self) {
        self.climb = None;
        if self.ledge.take().is_some() {
            self.ledge_cooldown = 0.5;
        }
    }
    pub fn release_rope(&mut self) {
        if let Some(grip) = self.rope.take() {
            self.rope_lockouts.release(grip.id);
        }
        if self.script_motion == 1 {
            self.script_motion = 0;
        }
    }
    /// Apply an authored impulse once. Briefly protect it from input acceleration;
    /// collision still clips the resulting velocity on every fixed tick.
    pub fn knockback(&mut self, impulse: Vec3) {
        if !impulse.is_finite() || impulse.length_squared() < 0.01 {
            return;
        }
        self.cancel_climb();
        self.release_rope();
        self.velocity = (self.velocity + impulse).clamp_length_max(10000.);
        self.knockback_time = 0.2;
        if self.velocity.z > 1. {
            self.grounded = false;
        }
    }
    pub fn rope_prompt(&self, world: &World) -> Option<&'static str> {
        if self.ledge.is_some() {
            Some("Forward or Space pull up / A-D move along edge / Back or Ctrl let go")
        } else if self.rope.is_some() {
            Some("E release rope / Space up / Ctrl down / WASD swing")
        } else {
            crate::rope::nearest_available(world, self.eye(), 76., &self.rope_lockouts)
                .map(|_| "E grab rope")
        }
    }
    pub fn validate_world(&self, world: &World) -> anyhow::Result<()> {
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
                    && ((self.feet + Vec3::Z * 40.).distance(r.anchor) - g.length).abs() < 0.1
                    && self.script_motion == 1
                    && self.climb.is_none(),
                "Saved rope grip is detached"
            );
        }
        Ok(())
    }
    fn tick_rope(&mut self, world: &World, input: &mut Controls) -> bool {
        // Keep Space's existing climb binding. E while rising jumps off, as
        // does a jump-only edge from callers that expose a separate control.
        let jump_off = (input.jump && input.rise <= 0.) || (input.use_pressed && input.rise > 0.);
        if (input.use_pressed || jump_off) && self.rope.is_some() {
            self.release_rope();
            input.jump = false;
            input.use_pressed = false;
            if jump_off && !self.grounded {
                crate::rope::jump_off(&mut self.velocity, self.script_facing);
                // Don't accelerate or catch a ledge during the release slice.
                // The next slice can still grab a different rope.
                self.knockback_time = self.knockback_time.max(FIXED_DT);
            }
            return false;
        }
        if self.rope.is_none() && self.knockback_time <= 0. {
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
        let Some(g) = &mut self.rope else {
            return false;
        };
        let Some(r) = world.traversal.rope(g.id) else {
            self.release_rope();
            return false;
        };
        let before = g.length;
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
        g.rise = if (before - g.length).abs() > 0.001 {
            (before - g.length).signum()
        } else {
            0.
        };
        self.script_facing =
            crate::rope::grip_facing(r.anchor, self.feet, self.script_facing, FIXED_DT);
        self.script_motion = 1;
        self.grounded = false;
        self.swimming = false;
        self.immersion = Immersion::sample(world, self.feet);
        true
    }
    pub fn eye(&self) -> Vec3 {
        self.feet + Vec3::Z * EYE_HEIGHT
    }
    /// A blocked spawn may be lifted slightly, never teleported sideways through geometry.
    pub fn spawn(world: &World, eye: Vec3) -> Option<Self> {
        let base = eye - Vec3::Z * EYE_HEIGHT;
        (0..=16)
            .map(|i| base + Vec3::Z * (i * 8) as f32)
            .find(|&p| world.body_clear(p))
            .map(|feet| {
                let mut player = Self::new(feet);
                player.immersion = Immersion::sample(world, feet);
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
    pub fn tick(&mut self, world: &World, mut input: Controls) {
        self.ledge_cooldown = (self.ledge_cooldown - FIXED_DT).max(0.);
        self.rope_lockouts.tick();
        self.knockback_time = (self.knockback_time - FIXED_DT).max(0.);
        self.steam = world.traversal.updraft(self.feet);
        self.updraft_time = if self.steam {
            0.1
        } else {
            (self.updraft_time - FIXED_DT).max(0.)
        };
        let gravity = if self.updraft_time > 0. {
            -GRAVITY * 0.25
        } else {
            GRAVITY
        };
        if self.steam {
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
        self.immersion = Immersion::sample(world, self.feet);
        self.liquid_damage += self.liquid_clock.damage(self.immersion);
        self.liquid_damage += self.breath.tick(self.immersion.level == 3);
        if let Some(mut hang) = self.ledge.take() {
            if let Some((feet, complete)) = hang.tick(world, self.feet, input) {
                self.feet = feet;
                self.velocity = Vec3::ZERO;
                self.grounded = complete;
                self.swimming = false;
                self.climb_direction = hang.forward;
                self.immersion = Immersion::sample(world, feet);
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
        let ground_end = self.feet - Vec3::Z * FOOTING_PROBE;
        let ground = world.body_trace(self.feet, ground_end);
        self.grounded = !ground.start_solid
            && ground.fraction < 1.
            && ground.normal.z >= GROUND_Z
            && self.velocity.dot(ground.normal) <= 1.;
        if self.grounded {
            self.ground_normal = ground.normal;
        }
        if self.updraft_time > 0. {
            self.grounded = false;
        }
        let was_swimming = self.swimming;
        self.swimming = self.immersion.level == 3
            // A jump from a shallow, supported pool must keep its ascent. Switching
            // to swimming here clamps it back to the float line before it can clear
            // an ordinary bank (notably Herbaceous Border's slime basin).
            || (self.immersion.level >= 2 && !self.grounded
                && (was_swimming || self.velocity.z <= 0.))
            || (was_swimming && self.immersion.level == 1 && !self.grounded);
        let landed_before_move = !previous_ground && self.grounded && !self.swimming;
        if landed_before_move {
            self.record_landing(world, fall, self.feet, ground_end, ground);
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
                && Immersion::sample(world, next).level < 3;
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
            self.immersion = Immersion::sample(world, self.feet);
            if supported {
                self.grounded = true;
                self.ground_normal = bank.normal;
            }
            if self.immersion.level == 0 || supported {
                self.swimming = false;
            }
            return;
        }
        let jump = input.jump && self.grounded;
        let wish = input.wish.clamp_length_max(1.);
        let mut horizontal = self.velocity.truncate();
        let dry = self.immersion.level == 0 && self.updraft_time <= 0.;
        let power = if self.tea { 2. } else { 1. };
        let ground_speed = if input.run { RUN_SPEED } else { WALK_SPEED };
        if self.knockback_time <= 0. {
            if dry {
                if self.grounded && !jump {
                    let cap = ground_speed * power;
                    horizontal = ground_friction(horizontal, wish.length() * cap);
                    horizontal = accelerate(horizontal, wish, cap, GROUND_ACCEL);
                } else {
                    horizontal = accelerate(horizontal, wish, AIR_SPEED * power, AIR_ACCEL);
                }
            } else if self.grounded || wish.length_squared() > 0. {
                let speed = ground_speed * power * if self.immersion.level > 0 { 0.7 } else { 1. };
                let acceleration = if self.grounded { 1800. } else { 420. };
                horizontal += (wish * speed - horizontal).clamp_length_max(acceleration * FIXED_DT);
            }
        }
        self.velocity.x = horizontal.x;
        self.velocity.y = horizontal.y;
        if jump {
            let impulse = JUMP_SPEED * if self.tea { 1.5 } else { 1. };
            if dry {
                self.velocity.z += impulse;
            } else {
                self.velocity.z = impulse;
            }
            self.grounded = false;
            self.jumps += 1;
        } else if self.grounded {
            self.velocity.z = -(self.ground_normal.x * self.velocity.x
                + self.ground_normal.y * self.velocity.y)
                / self.ground_normal.z;
        }
        let before_push_z = self.velocity.z;
        let launch = world.traversal.push(self.feet, &mut self.velocity);
        crate::traversal::current::apply(
            &world.traversal.currents,
            world,
            self.feet,
            &mut self.velocity,
        );
        if launch {
            self.knockback_time = 0.2;
        }
        if launch || self.velocity.z > before_push_z + 1. {
            self.grounded = false;
        }
        let was_ground = self.grounded;
        if !self.grounded {
            self.velocity.z -= gravity * FIXED_DT * 0.5;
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
                crate::ledge::Hang::catch(world, start, self.feet, velocity, direction, input)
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
        let mut to = from - Vec3::Z * FOOTING_PROBE;
        let mut down = world.body_trace(from, to);
        let is_support = |hit: Trace| {
            !hit.start_solid && !hit.all_solid && hit.fraction < 1. && hit.normal.z >= GROUND_Z
                && !jump && (was_ground || self.velocity.dot(hit.normal) <= 1.)
        };
        // Refresh ordinary footing first. Only dry walkers who lost support or
        // an airborne apex can follow the longer drop. Authored launches and
        // deliberate jumps must keep their trajectories.
        if !is_support(down)
            && !jump
            && !launch
            && self.updraft_time <= 0.
            && (was_ground || (fall.velocity_z >= 0. && self.velocity.z <= 0.))
            && Immersion::sample(world, from).level == 0
        {
            if let Some(feet) = downhill_snap(world, from) {
                from = feet;
                to = from - Vec3::Z * FOOTING_PROBE;
                down = world.body_trace(from, to);
            }
        }
        self.feet = from;
        self.grounded = is_support(down);
        if self.grounded {
            self.feet = from.lerp(to, down.fraction);
            self.ground_normal = down.normal;
            self.velocity -= self.ground_normal * self.velocity.dot(self.ground_normal);
            if !previous_ground && !landed_before_move {
                self.record_landing(world, fall, from, to, down);
            }
        }
        self.immersion = Immersion::sample(world, self.feet);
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
    pub fn climbing(&self) -> bool {
        self.climb.is_some()
    }
    pub fn climb_progress(&self) -> Option<f32> {
        self.climb
            .as_ref()
            .map(|c| (c.elapsed / 0.65).clamp(0., 1.))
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
        let reach = if self.swimming { 84. } else { 64. };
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
        self.climb_height = height;
        self.climb_direction = wish.normalize();
        self.climb = Some(Climb {
            start: self.feet,
            raised,
            end,
            elapsed: 0.,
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
        let t = (climb.elapsed / 0.65).min(1.);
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
        self.immersion = Immersion::sample(world, self.feet);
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
    let speed = velocity.length();
    if speed == 0. || (requested_speed == 0. && speed < 1.) {
        return Vec2::ZERO;
    }
    // Let a lightly tilted Vita stick move even when its speed cap is below
    // the PC keyboard's stop-speed floor. Full input and coasting use 50.
    let stop = if requested_speed > 0. {
        STOP_SPEED.min(requested_speed)
    } else {
        STOP_SPEED
    };
    let drop = speed.max(stop) * GROUND_FRICTION * FIXED_DT;
    velocity * ((speed - drop).max(0.) / speed)
}

fn accelerate(velocity: Vec2, wish: Vec2, cap: f32, rate: f32) -> Vec2 {
    let magnitude = wish.length();
    if magnitude == 0. {
        return velocity;
    }
    let direction = wish / magnitude;
    let speed = magnitude * cap;
    // Cap only the component the input asks for. Don't brake an existing
    // launch or erase velocity perpendicular to the requested direction.
    let available = (speed - velocity.dot(direction)).max(0.);
    velocity + direction * available.min(speed * rate * FIXED_DT)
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
    let (eye, yaw) = map.spawn();
    let mut player = Player::spawn(&world, eye).context("No clear player body at map spawn")?;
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
