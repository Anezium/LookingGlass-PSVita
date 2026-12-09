//! Flexible presentation for the shared and controller-owned climbing ropes.
//! The player's checked pendulum supplies the grip; the free tail keeps inertia.
use crate::{collision::World, traversal::Rope};
use macroquad::prelude::*;

// Integer simulation ticks avoid drift at the exact one-second boundary.
const REGRAB_TICKS: u8 = 120;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct RegrabLockouts(Vec<(crate::entity::Id, u8)>);
impl RegrabLockouts {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn tick(&mut self) {
        self.0.retain_mut(|(_, ticks)| {
            *ticks -= 1;
            *ticks > 0
        });
    }

    pub(crate) fn release(&mut self, id: crate::entity::Id) {
        if let Some((_, ticks)) = self.0.iter_mut().find(|(rope, _)| *rope == id) {
            *ticks = REGRAB_TICKS;
        } else {
            self.0.push((id, REGRAB_TICKS));
        }
    }

    pub(crate) fn blocks(&self, id: crate::entity::Id) -> bool {
        self.0.iter().any(|(rope, _)| *rope == id)
    }

    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.0.len() <= REGRAB_TICKS as usize
                && self
                    .0
                    .iter()
                    .enumerate()
                    .all(|(i, (id, ticks))| (1..=REGRAB_TICKS).contains(ticks)
                        && !self.0[..i].iter().any(|(other, _)| other == id)),
            "Invalid saved rope re-grab lockout"
        );
        Ok(())
    }
}

pub(crate) fn nearest_available<'a>(
    world: &'a World,
    eye: Vec3,
    reach: f32,
    lockouts: &RegrabLockouts,
) -> Option<&'a Rope> {
    if lockouts.is_empty() {
        return world.traversal.nearest_rope(world, eye, reach);
    }
    if world.traversal.managed_ropes {
        return None;
    }
    // Same reach and clear ray as an ordinary grab, but a blocked nearer
    // rope must not hide another eligible rope.
    world
        .traversal
        .ropes
        .iter()
        .filter(|r| r.enabled && r.length > 32. && !lockouts.blocks(r.id))
        .filter_map(|r| {
            let hand = vec3(
                r.anchor.x,
                r.anchor.y,
                eye.z.clamp(r.anchor.z - r.length, r.anchor.z - 24.),
            );
            let hit = world.sweep(eye, hand, Vec3::splat(0.5));
            let distance = eye.distance(hand);
            (distance < reach && !hit.start_solid && hit.fraction >= 1.).then_some((r, distance))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(r, _)| r)
}

const GRIP_HEIGHT: f32 = 72.;
const ANGLE_LIMIT: f32 = 1.5;
const ROPE_THINK: f32 = 1. / 20.;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Swing {
    angle: Vec2,
    // Stored in radians per think for compatibility with existing saves.
    rate: Vec2,
    span: f32,
    /// Imported Cartesian holds retain their physical tangent through release.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    imported: bool,
}

impl Swing {
    fn direction(&self) -> Vec3 {
        vec3(self.angle.x.sin(), self.angle.y.sin(), -1.).normalize()
    }

    fn tangential_velocity(&self) -> Vec3 {
        let direction = self.direction();
        let change = (self.rate * vec2(self.angle.x.cos(), self.angle.y.cos())).extend(0.);
        // Differentiate the normalized grip direction at a fixed span.
        (change - direction * direction.dot(change)) * (-direction.z * self.span / ROPE_THINK)
    }

    fn drift(&mut self, dt: f32) {
        self.angle = (self.angle + self.rate * (dt / ROPE_THINK))
            .clamp(Vec2::splat(-ANGLE_LIMIT), Vec2::splat(ANGLE_LIMIT));
    }

    fn advance_free(&mut self, dt: f32) {
        self.drift(dt);
        let sine = vec2(self.angle.x.sin(), self.angle.y.sin());
        self.rate -= sine * (40. / self.span) * dt;
        self.rate *= 0.95_f32.powf(dt / ROPE_THINK);
    }

    fn finish_held_think(&mut self, rider_velocity: Vec2) {
        // 0x100cd5c4..0x100cd79a: the stick kick, restoring kick and
        // damping follow the completed, clamped drift, once per think.
        let cosine = vec2(self.angle.x.cos(), self.angle.y.cos());
        let sine = vec2(self.angle.x.sin(), self.angle.y.sin());
        let kick = (0.2 * cosine * rider_velocity / self.span)
            .clamp(Vec2::splat(-0.017), Vec2::splat(0.017));
        self.rate = (self.rate + (kick - sine * (40. / self.span)) * ROPE_THINK) * 0.99;
    }

    fn import_rate(&mut self) {
        for i in 0..2 {
            let speed_sign = self.rate[i].signum();
            let angle = self.angle[i] * speed_sign;
            // Bound an old rate by the work available from rest at the
            // opposite turn. Ignore damping and allow the largest possible
            // pump over the entire arc, plus one discrete restoring kick.
            let gravity = 40. / self.span;
            let work = gravity * (angle.cos() - ANGLE_LIMIT.cos())
                + 0.017 * (angle + ANGLE_LIMIT);
            let rate = ((2. * work.max(0.)).sqrt() + (gravity + 0.017) * ROPE_THINK)
                * ROPE_THINK;
            // A legacy pose could already be pushing into the clamp. It
            // cannot contribute more than the remaining reachable angle.
            self.rate[i] = speed_sign * self.rate[i].abs().min(rate).min(ANGLE_LIMIT - angle);
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Swings {
    held: Option<crate::entity::Id>,
    // Phase of the held think. None on an old held grip identifies records
    // that used grip displacement as rider velocity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held_air_time: Option<f32>,
    ropes: std::collections::BTreeMap<crate::entity::Id, Swing>,
}

impl Swings {
    pub(crate) fn empty(&self) -> bool {
        self.ropes.is_empty()
    }
    pub(crate) fn owner(&self) -> Option<crate::entity::Id> {
        self.held
    }
    pub(crate) fn held(&self, id: crate::entity::Id) -> bool {
        self.held == Some(id)
    }
    pub(crate) fn hand(&self, feet: Vec3) -> Vec3 {
        feet + Vec3::Z
            * if self.held.is_some() {
                GRIP_HEIGHT
            } else {
                40.
            }
    }

    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.ropes.len() <= 128
                && self.held.is_none_or(|id| self.ropes.contains_key(&id))
                && self.held_air_time.is_none_or(|t| self.held.is_some() && (0. ..ROPE_THINK).contains(&t))
                && self.ropes.values().all(|s| s.angle.is_finite()
                    && s.angle.abs().max_element() <= ANGLE_LIMIT
                    && s.rate.is_finite()
                    && (1. ..=10000.).contains(&s.span)),
            "Invalid saved rope angles"
        );
        Ok(())
    }

    pub(crate) fn validate_world(
        &self,
        world: &World,
        p: &crate::movement::Player,
    ) -> anyhow::Result<()> {
        for (&id, s) in &self.ropes {
            let r = world
                .traversal
                .ropes
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| anyhow::anyhow!("Saved swing has no map rope"))?;
            anyhow::ensure!(s.span <= r.length, "Saved swing exceeds rope length");
            if self.held(id) {
                anyhow::ensure!(
                    p.script_motion == 1
                        && (world.traversal.managed_ropes
                            || p.rope
                                .as_ref()
                                .is_some_and(|g| g.id == id && (g.length - s.span).abs() < 0.01))
                        && p.rope_hand().distance(r.anchor + s.direction() * s.span) < 0.1,
                    "Saved swing disagrees with player grip"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn rotation(&self, id: crate::entity::Id) -> Quat {
        self.ropes.get(&id).map_or(Quat::IDENTITY, |s| {
            Quat::from_rotation_arc(-Vec3::Z, s.direction())
        })
    }

    fn direction(&self, id: crate::entity::Id) -> Vec3 {
        self.ropes.get(&id).map_or(-Vec3::Z, Swing::direction)
    }

    pub(crate) fn available<'a>(
        &self,
        world: &'a World,
        player: &crate::movement::Player,
        facing: Vec2,
        managed: bool,
    ) -> Option<&'a Rope> {
        if self.held.is_some()
            || player.rope.is_some()
            || player.grip_impaired
            || world.traversal.managed_ropes != managed
        {
            return None;
        }
        world
            .traversal
            .ropes
            .iter()
            .filter(|r| r.enabled && r.length >= 32. && !player.rope_locked(r.id))
            .filter_map(|r| {
                let (min, max) = *world.traversal.rope_bounds.get(&r.id)?;
                let dir = self.direction(r.id);
                let center = player.feet + crate::collision::PLAYER_CENTER;
                let half = crate::collision::PLAYER_HALF;
                let bottom = r.anchor + dir * r.length;
                if player.feet.z > r.anchor.z || center.z + half.z < bottom.z {
                    return None;
                }
                let span = ((center.z - r.anchor.z) / dir.z).clamp(0., r.length);
                let axis = r.anchor + dir * span;
                let bearing = (axis - center).truncate();
                let local = -bearing;
                if !local.cmpge(min - half.truncate()).all()
                    || !local.cmple(max + half.truncate()).all()
                    || facing.dot(bearing.normalize_or_zero()) <= 0.6
                {
                    return None;
                }
                let trace = world.sweep(center, axis, Vec3::splat(0.5));
                (!trace.start_solid && trace.fraction >= 1.)
                    .then_some((r, bearing.length_squared()))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(r, _)| r)
    }

    /// Grab `r`. Alice's horizontal velocity at the grab becomes swing rate
    /// once, here: the held step never reads her velocity back as drive.
    pub(crate) fn mount(
        &mut self,
        world: &World,
        r: &Rope,
        feet: &mut Vec3,
        velocity: Vec3,
    ) -> Option<f32> {
        let span = (r.anchor.z - (feet.z + GRIP_HEIGHT)).clamp(32., r.length);
        let target = r.anchor + self.direction(r.id) * span - Vec3::Z * GRIP_HEIGHT;
        let tr = world.body_trace(*feet, target);
        if tr.start_solid || tr.fraction < 1. || !world.body_clear(target) {
            return None;
        }
        let entry = self.ropes.entry(r.id).or_default();
        entry.span = span;
        entry.rate += grab_rate(velocity, span);
        self.held = Some(r.id);
        self.held_air_time = Some(0.);
        *feet = target;
        Some(span)
    }

    /// Hold `r` at the pose of a legacy Cartesian grip, for a save that moves
    /// from the legacy movement policy to the retail one. The body stays where
    /// it is: the retail grip point sits `GRIP_HEIGHT` above the feet, so the
    /// lean and span come from that point, and the feet are not rewritten.
    /// Convert the saved tangential motion with the inverse pose derivative,
    /// without applying the damping of a new grab. `None` when the angular
    /// model cannot hold this exact pose (a
    /// lean past its per-axis limit, a span outside the rope) or the body is
    /// not clear there.
    pub(crate) fn adopt(
        &mut self,
        world: &World,
        r: &Rope,
        feet: Vec3,
        velocity: Vec3,
    ) -> Option<f32> {
        if self.held.is_some() {
            return None;
        }
        let offset = feet + Vec3::Z * GRIP_HEIGHT - r.anchor;
        let depth = -offset.z;
        if depth < 1. {
            return None;
        }
        let lean = offset.truncate() / depth;
        if lean.abs().max_element() >= ANGLE_LIMIT.sin() {
            return None;
        }
        let span = offset.length();
        if !(32. ..=r.length).contains(&span) {
            return None;
        }
        let direction = offset / span;
        let tangent = velocity - direction * direction.dot(velocity);
        let angle = vec2(lean.x.asin(), lean.y.asin());
        // lean = offset.xy / -offset.z and angle = asin(lean).
        let lean_rate = (tangent.truncate() + lean * tangent.z) / depth;
        let rate = lean_rate * ROPE_THINK / vec2(angle.x.cos(), angle.y.cos());
        let swing = Swing { angle, rate, span, imported: true };
        let target = r.anchor + swing.direction() * span - Vec3::Z * GRIP_HEIGHT;
        if target.distance(feet) > 0.01 || !world.body_clear(feet) {
            return None;
        }
        self.ropes.insert(r.id, swing);
        self.held = Some(r.id);
        self.held_air_time = Some(0.);
        Some(span)
    }

    /// Import an old angular grip once, before a step or an immediate release.
    /// Old rates used oversized kicks and could point into the clamp even
    /// while the hand was stationary. Preserve the pose, not excess speed.
    pub(crate) fn import_held_velocity(&mut self, velocity: &mut Vec3) {
        if let Some(id) = self.held.filter(|_| self.held_air_time.is_none()) {
            self.ropes.get_mut(&id).unwrap().import_rate();
            *velocity = Vec3::ZERO;
            self.held_air_time = Some(0.);
        }
    }

    pub(crate) fn release(
        &mut self, id: crate::entity::Id, launch: Option<(Vec3, f32)>,
    ) -> Option<Vec3> {
        if !self.held(id) {
            return None;
        }
        self.held = None;
        self.held_air_time = None;
        let swing = self.ropes.get_mut(&id).unwrap();
        let imported = std::mem::take(&mut swing.imported);
        launch.map(|(forward, rope_length)| {
            let kick = forward * 100.;
            let carry = if imported {
                swing.tangential_velocity()
            } else {
                (swing.rate * (swing.span / ROPE_THINK)).extend(0.)
            };
            // Only the forward impulse acts back on the rope, divided by
            // its full authored length.
            swing.rate -= kick.truncate() * (ROPE_THINK / rope_length);
            carry + Vec3::Z * 300. + kick
        })
    }

    pub(crate) fn free_step(&mut self, world: &World, dt: f32) {
        self.ropes.retain(|id, swing| {
            let Some(r) = world.traversal.ropes.iter().find(|r| r.id == *id) else {
                return false;
            };
            if self.held == Some(*id) {
                return true;
            }
            let old = swing.angle;
            let from = r.anchor + swing.direction() * r.length;
            swing.advance_free(dt);
            let to = r.anchor + swing.direction() * r.length;
            let hit = world.sweep(from, to, Vec3::splat(0.5));
            if hit.start_solid || hit.fraction < 1. {
                swing.angle = old;
                swing.rate *= -0.5;
            }
            swing.angle.length_squared() + swing.rate.length_squared() > 1e-10
        });
    }

    pub(crate) fn step(
        &mut self,
        world: &World,
        r: &Rope,
        feet: &mut Vec3,
        span: &mut f32,
        velocity: &mut Vec3,
        rise: f32,
        wish: Vec2,
        air_speed: f32,
        dt: f32,
    ) {
        self.import_held_velocity(velocity);
        let air_time = self.held_air_time.as_mut().expect("held rope has an air clock");
        let swing = self
            .ropes
            .get_mut(&r.id)
            .expect("held rope has saved angles");
        let center = r.anchor - Vec3::Z * GRIP_HEIGHT;
        let climb = if rise < 0. { 45.15 } else { 38.565 };
        let next = (*span - climb * rise * dt).clamp(32., r.length);
        let target = center + swing.direction() * next;
        let tr = world.body_trace(*feet, target);
        if !tr.start_solid && tr.fraction == 1. && world.body_clear(target) {
            *span = next;
            swing.span = next;
            *feet = target;
        }
        let old = swing.angle;
        // Sample one signed command at the 50-ms boundary and apply the
        // matching dry-air acceleration to the live velocity (including
        // any hit). Do not blend intermediate commands or feed in swept
        // grip displacement. The body still sweeps at 120 Hz.
        let until_think = ROPE_THINK - *air_time;
        swing.drift(dt);
        if dt + 1e-7 >= until_think {
            let air = crate::movement::dry_air_accel(*velocity, wish, air_speed, ROPE_THINK);
            swing.finish_held_think(air.truncate());
            *air_time = (dt - until_think).max(0.);
            *velocity = Vec3::ZERO;
        } else {
            *air_time += dt;
        }
        let target = center + swing.direction() * *span;
        let hit = world.body_trace(*feet, target);
        if hit.start_solid || hit.fraction < 1. || !world.body_clear(target) {
            swing.angle = old;
            swing.rate *= -0.5;
        } else {
            *feet = target;
        }
    }
}

/// Consume the incoming rider velocity once. Unlike the sustained input
/// term, a catch can bring in horizontal speed from a run or fall.
const GRAB_RATE_LIMIT: f32 = 0.08;
fn grab_rate(velocity: Vec3, span: f32) -> Vec2 {
    (velocity.truncate() * (0.2 * ROPE_THINK / span.max(1.)))
        .clamp(Vec2::splat(-GRAB_RATE_LIMIT), Vec2::splat(GRAB_RATE_LIMIT))
}

/// Legacy Cartesian grips already carry tangential swing velocity.
pub(crate) fn jump_off(velocity: &mut Vec3, facing: f32) {
    let (sin, cos) = facing.sin_cos();
    *velocity += vec3(cos * 100., sin * 100., 300.);
}

/// Swept, frictionless contact for a strand particle. Keep the tangential part
/// of both the remaining displacement and its inertia when it touches a wall.
fn slide_particle(world: &World, from: Vec3, to: Vec3, velocity: Vec3) -> (Vec3, Vec3) {
    let half = Vec3::splat(0.7);
    let mut position = from;
    let mut remaining = to - from;
    let mut normals = Vec::new();
    for _ in 0..4 {
        let hit = world.sweep(position, position + remaining, half);
        if hit.start_solid {
            if !world.sweep(to, to, half).start_solid {
                return (to, velocity);
            }
            return (position, Vec3::ZERO);
        }
        position += remaining * hit.fraction;
        if hit.fraction >= 1. {
            break;
        }
        normals.push(hit.normal);
        remaining = crate::movement::constrain(remaining * (1. - hit.fraction), &normals);
        if remaining.length_squared() < 1e-10 {
            break;
        }
    }
    (position, crate::movement::constrain(velocity, &normals))
}

/// Both rope controllers use the same collision response. Resolve climbing
/// separately so an inward swing cannot cancel an otherwise clear ascent.
#[allow(clippy::too_many_arguments)]
pub fn step_grip(
    world: &World,
    anchor: Vec3,
    max_length: f32,
    feet: &mut Vec3,
    length: &mut f32,
    velocity: &mut Vec3,
    input: crate::movement::Controls,
    dt: f32,
) {
    let center = anchor - Vec3::Z * 40.;
    let radial = (*feet - center).normalize_or_zero();
    let wanted = (*length - input.rise * 100. * dt).clamp(32., max_length);
    let end = center + radial * wanted;
    let hit = world.body_trace(*feet, end);
    if !hit.start_solid {
        let next = feet.lerp(end, hit.fraction);
        if world.body_clear(next) {
            *feet = next;
            *length = feet.distance(center);
        }
    }

    *velocity += (input.wish.extend(0.) * 450. - Vec3::Z * 500.) * dt;
    *velocity *= 1. - 0.7 * dt;
    *velocity = velocity.clamp_length_max(500.);
    let direction = (*feet + *velocity * dt - center).normalize_or_zero();
    let mut target = center + direction * *length;
    let mut normals = Vec::new();
    for _ in 0..4 {
        let hit = world.body_trace(*feet, target);
        if hit.start_solid {
            *velocity = Vec3::ZERO;
            return;
        }
        if hit.fraction >= 1. && world.body_clear(target) {
            *feet = target;
            let radial = (*feet - center).normalize_or_zero();
            // Remove radial momentum without reintroducing motion into a wall.
            normals.extend([radial, -radial]);
            *velocity = crate::movement::constrain(*velocity, &normals);
            return;
        }
        normals.push(hit.normal);
        *velocity = crate::movement::constrain(*velocity, &normals);
        let contact = feet.lerp(target, hit.fraction);
        let height = (contact - center).dot(hit.normal);
        if height.abs() >= *length {
            break;
        }
        // The wall cuts the pendulum sphere into a circle. Project onto that
        // circle rather than normalising a slide back inside the same wall.
        let circle = center + hit.normal * height;
        let tangent = target - circle;
        let tangent = tangent - hit.normal * tangent.dot(hit.normal);
        target =
            circle + tangent.normalize_or_zero() * (*length * *length - height * height).sqrt();
    }
}

pub fn grip_facing(anchor: Vec3, feet: Vec3, facing: f32, dt: f32) -> f32 {
    let toward = (anchor - feet).truncate();
    // Directly below the anchor the facing is undefined; numerical drift must
    // not turn Alice through 180 degrees as she passes underneath it.
    if toward.length_squared() < 4. {
        return facing;
    }
    let delta = (toward.y.atan2(toward.x) - facing + std::f32::consts::PI)
        .rem_euclid(std::f32::consts::TAU)
        - std::f32::consts::PI;
    facing + delta.clamp(-dt * 6., dt * 6.)
}

pub struct Strand {
    pub model: usize,
    pub anchor: Vec3,
    pub length: f32,
    pub points: Vec<Vec3>,
    previous: Vec<Vec3>,
    remaining: f32,
    grip: Option<Vec3>,
}
impl Strand {
    pub fn new(r: &Rope) -> Self {
        let count = (r.length / 16.).ceil().clamp(8., 128.) as usize;
        let points: Vec<_> = (0..=count)
            .map(|i| r.anchor - Vec3::Z * r.length * i as f32 / count as f32)
            .collect();
        Self {
            model: r.model,
            anchor: r.anchor,
            length: r.length,
            previous: points.clone(),
            points,
            remaining: 0.,
            grip: None,
        }
    }
    pub fn update(&mut self, dt: f32, grip: Option<Vec3>, world: &World) {
        if !dt.is_finite() || dt <= 0. {
            return;
        }
        let count = self.points.len() - 1;
        let spacing = self.length / count as f32;
        if grip.is_some() && self.grip.is_none() {
            let hand = grip.unwrap();
            let length = hand.distance(self.anchor);
            let direction = (hand - self.anchor).normalize_or_zero();
            for (i, p) in self.points.iter_mut().enumerate() {
                let along = spacing * i as f32;
                *p = if along <= length {
                    self.anchor + direction * along
                } else {
                    hand - Vec3::Z * (along - length)
                };
            }
            self.previous.clone_from(&self.points);
        }
        let dt = dt.min(0.1);
        const STEP: f32 = 1. / 120.;
        let mut elapsed = STEP - self.remaining;
        self.remaining += dt;
        while self.remaining + 1e-6 >= STEP {
            self.remaining = (self.remaining - STEP).max(0.);
            // Sample the moving hand at each physics step, rather than applying
            // an entire render frame's climb/swing as one abrupt displacement.
            let hand = grip.map(|p| self.grip.unwrap_or(p).lerp(p, (elapsed / dt).clamp(0., 1.)));
            elapsed += STEP;
            let length = hand.map_or(0., |p| p.distance(self.anchor).min(self.length));
            let direction = hand.map_or(-Vec3::Z, |p| (p - self.anchor).normalize_or_zero());
            let pinned = (length / spacing).floor().min(count as f32) as usize;
            let before = self.points.clone();
            self.points[0] = self.anchor;
            for i in 1..=count {
                let velocity = (self.points[i] - self.previous[i]) * 0.992;
                self.previous[i] = self.points[i];
                if i <= pinned {
                    // The loaded span is taut. Material positions never change
                    // as the hand slides across a segment boundary.
                    self.points[i] = self.anchor + direction * (spacing * i as f32);
                } else {
                    self.points[i] += velocity - Vec3::Z * (500. * STEP * STEP);
                }
            }
            for _ in 0..16 {
                for i in pinned + 1..=count {
                    let first = i == pinned + 1;
                    let from = if first {
                        hand.unwrap_or(self.anchor)
                    } else {
                        self.points[i - 1]
                    };
                    // Only the short span from the hand to the next material
                    // point changes length; every complete segment stays fixed.
                    let rest = if first {
                        spacing * i as f32 - length
                    } else {
                        spacing
                    };
                    let delta = self.points[i] - from;
                    let correction = delta.normalize_or_zero() * (delta.length() - rest);
                    if first {
                        self.points[i] -= correction;
                    } else {
                        self.points[i] -= correction * 0.5;
                        self.points[i - 1] += correction * 0.5;
                    }
                }
            }
            for (i, from) in before.into_iter().enumerate().skip(pinned + 1) {
                let (point, velocity) = slide_particle(
                    world,
                    from,
                    self.points[i],
                    self.points[i] - self.previous[i],
                );
                self.points[i] = point;
                self.previous[i] = point - velocity;
            }
        }
        self.grip = grip;
    }
    pub fn vertices(&self, origin: Vec3, rotation: Quat) -> Vec<Vertex> {
        let mut vertices = Vec::new();
        for (i, &p) in self.points.iter().enumerate() {
            let tangent = (self.points[(i + 1).min(self.points.len() - 1)]
                - self.points[i.saturating_sub(1)])
            .normalize_or_zero();
            let axis = if tangent.x.abs() < 0.8 {
                Vec3::X
            } else {
                Vec3::Y
            };
            let right = tangent.cross(axis).normalize_or_zero();
            let up = tangent.cross(right);
            let along = i as f32 / (self.points.len() - 1) as f32 * self.length;
            for side in 0..=8 {
                let angle = side as f32 / 8. * std::f32::consts::TAU;
                let radius = 1.25 * (1. + 0.1 * (angle * 3. + along * 0.8).sin());
                vertices.push(Vertex {
                    position: rotation.conjugate()
                        * (p + (right * angle.cos() + up * angle.sin()) * radius - origin),
                    uv: vec2(side as f32 / 8. + along / 64., along / 24.),
                    color: [195, 185, 155, 255],
                    normal: Vec4::ZERO,
                });
            }
        }
        vertices
    }
    pub fn indices(&self) -> Vec<u16> {
        let mut out = Vec::new();
        for i in 0..self.points.len() - 1 {
            for s in 0..8 {
                let a = (i * 9 + s) as u16;
                out.extend([a, a + 9, a + 1, a + 1, a + 9, a + 10]);
            }
        }
        out
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retail_garden_vine_uses_model_touch_and_retains_grip_after_reload() -> anyhow::Result<()> {
        use crate::movement::{Controls, Player};
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let map = crate::bsp::Bsp::parse(&assets.read("maps/garden1.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        let r = world.traversal.ropes.iter().find(|r| r.model == 50).unwrap();
        let id = r.id;
        let anchor = r.anchor;
        let feet = anchor - vec3(32., 0., 300. + GRIP_HEIGHT);
        let mut p = Player::retail(feet);
        assert!(p.swings.available(&world, &p, vec2(0.6, 0.8), false).is_none());
        assert_eq!(p.swings.available(&world, &p, Vec2::X, false).unwrap().id, id);
        p.tick(&world, Controls { wish: Vec2::X, ..Default::default() });
        assert!(p.swings.held(id));
        assert_eq!(p.rope.as_ref().unwrap().length, 300.);
        assert_eq!(p.rope_hand().z, p.feet.z + 72.);
        let mut saved: Player = serde_json::from_value(serde_json::to_value(&p)?)?;
        saved.validate_save()?;
        saved.validate_world(&world)?;
        let roof = p.feet + Vec3::Z * 66.;
        world.set_dynamic(vec![crate::collision::Collider::box_bounds(roof - vec3(200., 200., 0.), roof + vec3(200., 200., 8.))]);
        for _ in 0..50 {
            let input = Controls { rise: 1., wish: Vec2::Y, ..Default::default() };
            p.tick(&world, input);
            saved.tick(&world, input);
            assert_eq!(p.feet, saved.feet);
            assert!(world.body_clear(p.feet) && p.feet.z <= roof.z - 64.);
        }
        let mut stats = crate::inventory::Stats::default();
        stats.set_health(0.)?;
        p.prepare_rope_damage(&mut stats);
        p.tick(&world, Controls::default());
        assert!(p.rope.is_none() && p.rope_locked(id));
        Ok(())
    }

    #[test]
    fn angular_rope_hit_rolls_once_even_if_the_pain_clip_stays_queued() -> anyhow::Result<()> {
        use crate::movement::{Controls, Player, RopeGrip};
        let (world, id) = open_rope_world();
        let rope = world.traversal.rope(id).unwrap();
        let mut caught = Player::retail(rope.anchor - Vec3::Z * 150.);
        let length = caught.swings.mount(&world, rope, &mut caught.feet, Vec3::ZERO).unwrap();
        caught.rope = Some(RopeGrip { id, length, rise: 0. });
        let impulse = vec3(-37., 14., 11.);
        let mut stats = crate::inventory::Stats::default();
        let mut miss = stats.clone();
        miss.pain.rope_release_draw(); // Seed 2531011, the recorded acorn miss.
        miss.damage(10.);

        // A save between impact and movement must restore the pending hit.
        miss = serde_json::from_value(serde_json::to_value(&miss)?)?;
        let mut kept = caught.clone();
        kept.knockback(impulse);
        assert_eq!(kept.velocity, impulse);
        let mut expected = miss.pain.clone();
        assert!(expected.rope_release_draw() >= 0.1);
        kept.prepare_rope_damage(&mut miss);
        assert_eq!(serde_json::to_value(&miss.pain)?["seed"], serde_json::to_value(&expected)?["seed"]);
        for slice in 0..36 {
            kept.prepare_rope_damage(&mut miss);
            kept.tick(&world, Controls::default());
            assert!(kept.swings.held(id));
            if slice < 5 {
                assert_eq!(kept.velocity, impulse);
            }
        }
        assert_eq!(kept.velocity, Vec3::ZERO);
        assert_eq!(miss.pain.current.unwrap().elapsed, 0.);
        assert_eq!(serde_json::to_value(&miss.pain)?["seed"], serde_json::to_value(&expected)?["seed"]);

        // New hits can raise the signal even though the old clip is still
        // queued. The second draw misses and the third releases.
        assert!(expected.rope_release_draw() >= 0.1);
        assert!(expected.rope_release_draw() < 0.1);
        miss.damage(10.);
        kept.prepare_rope_damage(&mut miss);
        kept.tick(&world, Controls::default());
        assert!(kept.swings.held(id));
        miss.damage(10.);
        kept.prepare_rope_damage(&mut miss);
        kept.tick(&world, Controls::default());
        assert!(kept.rope.is_none() && kept.rope_locked(id));
        assert_eq!(serde_json::to_value(&miss.pain)?["seed"], serde_json::to_value(&expected)?["seed"]);

        // Off-rope evaluation consumes damage without spending a draw or
        // turning the queued animation into a later release.
        stats.damage(10.);
        Player::retail(caught.feet).prepare_rope_damage(&mut stats);
        caught.prepare_rope_damage(&mut stats);
        assert!(!caught.angular_pain_release());
        caught.knockback(impulse);
        stats.damage(10.);
        assert!(caught.swings.held(id));
        caught.prepare_rope_damage(&mut stats);
        let input = Controls { wish: Vec2::X, ..Default::default() };
        caught.tick(&world, input);
        assert!(caught.rope.is_none() && caught.rope_locked(id));
        let expected = impulse + vec3(100., 0., 300. - 800. / 120.);
        assert!(caught.velocity.abs_diff_eq(expected, 1e-4), "{:?} != {expected:?}", caught.velocity);
        Ok(())
    }

    #[test]
    fn legacy_rope_rate_bounds_review_pose_and_preserves_ordinary_and_returning_rates() {
        for (angle, rate, bound) in [
            (-1.4753, -0.2103, 0.017),
            (1.4753, 0.2103, 0.017),
            (-0.25, -0.006, 0.006),
            (-1.4753, 0.002, 0.002),
        ] {
            let id = crate::entity::Id(1);
            let mut s = Swings {
                held: Some(id),
                ropes: [(id, Swing { angle: Vec2::X * angle, rate: Vec2::X * rate, span: 500., imported: false })].into(),
                ..Default::default()
            };
            let mut velocity = Vec3::X * -800.;
            s.import_held_velocity(&mut velocity);
            assert_eq!(velocity, Vec3::ZERO);
            assert_eq!(s.ropes[&id].angle.x, angle);
            let launch = s.release(id, Some((Vec3::Y, 900.))).unwrap();
            assert!((launch.x.abs() - bound * 10000.).abs() < 6., "{launch:?}");
            assert_eq!(launch.yz(), vec2(100., 300.));
        }
    }

    #[test]
    fn fd301402_rope_save_releases_from_a_pinned_pose_and_can_resume_neutral() -> anyhow::Result<()> {
        use crate::movement::{Controls, Player};
        let id = crate::entity::Id(1);
        let mut world = World::fixture(&[]);
        let anchor = Vec3::Z * 900.;
        world.traversal.ropes.push(Rope {
            id, model: 1, enabled: true, origin: Vec3::ZERO, anchor, length: 900.,
        });
        // Captured by pumping in-phase on exact fd301402, then saving a second
        // consecutive tick at -1.5 rad with zero swept velocity and rate -0.184.
        let mut resumed: Player = serde_json::from_str(include_str!("testdata/s15-fd301402-rope.json"))?;
        resumed.validate_save()?;
        resumed.validate_world(&world)?;
        assert_eq!(resumed.swings.ropes[&id].angle.x, -1.5);
        assert!(resumed.swings.ropes[&id].rate.x < -0.18);
        assert_eq!(resumed.velocity, Vec3::ZERO);
        let mut released = resumed.clone();
        released.tick(&world, Controls { jump: true, wish: -Vec2::X, ..Default::default() });
        assert!(released.rope_locked(id) && released.rope.is_none());
        assert!(released.velocity.abs_diff_eq(vec3(-100., 0., 300. - 800. / 120.), 1e-4));
        let start = resumed.feet;
        for _ in 0..120 {
            resumed.tick(&world, Controls::default());
            resumed.validate_world(&world)?;
            assert_eq!(resumed.velocity, Vec3::ZERO);
        }
        assert!(resumed.feet.x > start.x && resumed.swings.held(id));
        Ok(())
    }

    #[test]
    fn fd301402_rope_save_just_before_the_clamp_releases_and_resumes() -> anyhow::Result<()> {
        use crate::movement::{Controls, Player};
        let id = crate::entity::Id(1);
        let mut world = World::fixture(&[]);
        world.traversal.ropes.push(Rope {
            id, model: 1, enabled: true, origin: Vec3::ZERO, anchor: Vec3::Z * 900., length: 900.,
        });
        // The last 120-Hz held tick before first saturation in the base.
        let mut resumed: Player = serde_json::from_str(include_str!("testdata/s15-fd301402-near-rope.json"))?;
        resumed.validate_save()?;
        resumed.validate_world(&world)?;
        let swing = &resumed.swings.ropes[&id];
        assert_eq!((swing.angle.x, swing.rate.x, swing.span), (-1.4753013, -0.21029848, 500.));

        let mut released = resumed.clone();
        released.tick(&world, Controls { jump: true, wish: Vec2::Y, ..Default::default() });
        assert!(released.rope_locked(id) && released.rope.is_none());
        assert!(released.velocity.abs_diff_eq(vec3(-164.52, 100., 300. - 800. / 120.), 0.02),
            "{:?}", released.velocity);
        for _ in 0..120 {
            resumed.tick(&world, Controls::default());
            resumed.validate_world(&world)?;
        }
        assert!(resumed.swings.held(id) && resumed.swings.ropes[&id].angle.x > -1.5);
        Ok(())
    }

    #[test]
    fn stock_ordinary_rope_inventory_mounts_and_restores_each_grip() -> anyhow::Result<()> {
        use crate::movement::{Controls, Player};
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        for (name, count) in [
            ("potears1", 1), ("potears2", 0), ("potears3", 0),
            ("garden1", 8), ("garden2", 9), ("garden3", 0), ("garden4", 0),
            ("hedge1", 0), ("hedge2", 0), ("hedge3", 1), ("funhouse", 5), ("rchess1", 1),
        ] {
            let map = crate::bsp::Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
            let world = World::from_bsp(&map)?;
            assert_eq!(world.traversal.ropes.len(), count, "{name}");
            for rope in &world.traversal.ropes {
                let mut grip = None;
                'approach: for depth in (36..rope.length as usize).step_by(12) {
                    for i in 0..8 {
                        let wish = Vec2::from_angle(i as f32 * std::f32::consts::FRAC_PI_4);
                        for distance in [18., 24., 12., 30., 8.] {
                            let feet = rope.anchor - Vec3::Z * (depth as f32 + GRIP_HEIGHT)
                                - (wish * distance).extend(0.);
                            if !world.body_clear(feet) { continue; }
                            let mut p = Player::retail(feet);
                            p.tick(&world, Controls { wish, ..Default::default() });
                            if p.rope.as_ref().is_some_and(|g| g.id == rope.id) {
                                grip = Some(p);
                                break 'approach;
                            }
                        }
                    }
                }
                let mut p = grip.unwrap_or_else(|| panic!("{name} *{} #{}: no clear angular approach", rope.model, rope.id.0));
                // Compare exact held continuation, including an incomplete think.
                let mut restored: Player = serde_json::from_slice(&serde_json::to_vec(&p)?)?;
                for i in 0..24 {
                    let input = Controls { wish: if i < 12 { Vec2::X } else { -Vec2::Y }, ..Default::default() };
                    p.tick(&world, input);
                    restored.tick(&world, input);
                    assert!(world.body_clear(p.feet));
                    p.validate_world(&world)?;
                }
                assert_eq!(serde_json::to_vec(&p)?, serde_json::to_vec(&restored)?);
                p.tick(&world, Controls { wish: Vec2::X, jump: true, ..Default::default() });
                assert!(!p.swings.held(rope.id) && p.rope_locked(rope.id));
                println!("PASS {name} *{} #{}: angular mount, hold, restore and release", rope.model, rope.id.0);
            }
        }
        Ok(())
    }

    #[test]
    fn angular_damping_and_limits_use_the_simulation_clock() {
        for (attached, damping) in [(true, 0.99), (false, 0.95)] {
            let mut s = Swing { angle: Vec2::ZERO, rate: vec2(2., -2.), span: 300., imported: false };
            if attached {
                s.drift(ROPE_THINK);
                s.finish_held_think(Vec2::ZERO);
            } else {
                s.advance_free(ROPE_THINK);
            }
            let expected = (2. - (40. / 300.) * 1.5_f32.sin() * ROPE_THINK) * damping;
            assert!(s.rate.abs_diff_eq(vec2(expected, -expected), 1e-6));
            assert_eq!(s.angle, vec2(1.5, -1.5));
        }
    }

    #[test]
    fn blocked_swing_rebounds_without_moving_the_grip_or_free_tip_through_the_wall() {
        let mut world = World::fixture(&[(vec3(16., -64., -64.), vec3(30., 64., 320.))]);
        let id = crate::entity::Id(1);
        world.traversal.ropes.push(Rope {
            id, model: 1, enabled: true, origin: Vec3::Z * 150.,
            anchor: Vec3::Z * 300., length: 300.,
        });
        let r = &world.traversal.ropes[0];
        let start = Vec3::Z * 100.;
        let mut feet = start;
        let mut swings = Swings::default();
        let mut span = swings.mount(&world, r, &mut feet, Vec3::ZERO).unwrap();
        swings.ropes.get_mut(&id).unwrap().rate = Vec2::X;
        let mut velocity = Vec3::ZERO;
        swings.step(&world, r, &mut feet, &mut span, &mut velocity, 0., Vec2::ZERO, 200., 0.05);
        assert_eq!(feet, start);
        assert_eq!(swings.ropes[&id].angle, Vec2::ZERO);
        let bounced = -0.5 * (1. - 40. * 1.0_f32.sin() * ROPE_THINK / span);
        assert!(swings.ropes[&id].rate.abs_diff_eq(Vec2::X * (0.99 * bounced), 1e-6));

        swings.release(id, None);
        swings.ropes.get_mut(&id).unwrap().rate = Vec2::X;
        swings.free_step(&world, 0.05);
        assert_eq!(swings.ropes[&id].angle, Vec2::ZERO);
        assert!(swings.ropes[&id].rate.abs_diff_eq(Vec2::X * (0.95 * bounced), 1e-6));
    }

    fn open_rope_world() -> (World, crate::entity::Id) {
        let mut world = World::fixture(&[]);
        let id = crate::entity::Id(1);
        world.traversal.ropes.push(Rope {
            id, model: 1, enabled: true, origin: Vec3::Z * 150.,
            anchor: Vec3::Z * 300., length: 300.,
        });
        (world, id)
    }

    /// Mechanical energy per unit mass in think units: kinetic from the
    /// angular rate, potential from the same restoring term `advance` uses.
    fn swing_energy(s: &Swing) -> f32 {
        let k = 40. * ROPE_THINK / s.span;
        0.5 * s.rate.length_squared() + k * (2. - s.angle.x.cos() - s.angle.y.cos())
    }

    #[test]
    fn neutral_stick_damps_a_running_grab_instead_of_feeding_it() {
        let (world, id) = open_rope_world();
        let r = &world.traversal.ropes[0];
        let mut feet = Vec3::Z * 100.;
        let mut velocity = vec3(200., 0., 0.);
        let mut swings = Swings::default();
        let mut span = swings.mount(&world, r, &mut feet, velocity).unwrap();
        velocity = Vec3::ZERO;
        let grabbed = swings.ropes[&id].clone();
        // The incoming speed is consumed once and scaled by the retail rider gain.
        assert!((grabbed.rate.x - 0.2 * 200. * ROPE_THINK / span).abs() < 1e-6, "{grabbed:?}");
        assert_eq!(grabbed.rate.y, 0.);
        let initial = swing_energy(&grabbed);
        let mut peak = 0_f32;
        let mut last = feet;
        for _ in 0..360 {
            swings.step(&world, r, &mut feet, &mut span, &mut velocity,
                0., Vec2::ZERO, 200., 1. / 120.);
            peak = peak.max(swings.ropes[&id].angle.length());
            assert!(feet.distance(last) < 4., "grip jumped {last:?} -> {feet:?}");
            last = feet;
        }
        let end = &swings.ropes[&id];
        println!("neutral 3 s: peak {peak}, final {:?}, energy {initial} -> {}", end.angle,
            swing_energy(end));
        assert!(peak < 0.3, "a neutral grab ran away to {peak} rad");
        assert!(end.angle.length() < 0.3, "{end:?}");
        // 0.99 per think over 60 thinks leaves about 0.55 of the rate.
        assert!(swing_energy(end) < initial * 0.75, "{} !< {initial}", swing_energy(end));
        assert!(velocity.length() < 200.);
    }

    #[test]
    fn stick_pumping_in_phase_still_builds_a_smooth_swing() {
        let (world, id) = open_rope_world();
        let r = &world.traversal.ropes[0];
        let mut feet = Vec3::Z * 100.;
        let mut velocity = Vec3::ZERO;
        let mut swings = Swings::default();
        let mut span = swings.mount(&world, r, &mut feet, velocity).unwrap();
        let mut last = swings.ropes[&id].angle;
        let mut peak = 0_f32;
        for _ in 0..600 {
            // Push the way the swing is already moving, as a player pumps.
            let rate = swings.ropes[&id].rate.x;
            let wish = if rate < 0. { -Vec2::X } else { Vec2::X };
            swings.step(&world, r, &mut feet, &mut span, &mut velocity,
                0., wish, 200., 1. / 120.);
            let angle = swings.ropes[&id].angle;
            assert!((angle - last).length() < 0.015, "swing stepped {last:?} -> {angle:?}");
            last = angle;
            peak = peak.max(angle.x.abs());
        }
        println!("pumped 5 s: peak {peak}");
        assert!((0.28..0.40).contains(&peak), "pump peak {peak} rad");
        // A steady lean, by contrast, settles instead of growing.
        let mut held = 0_f32;
        let (world, id) = open_rope_world();
        let r = &world.traversal.ropes[0];
        let mut feet = Vec3::Z * 100.;
        let mut swings = Swings::default();
        let mut span = swings.mount(&world, r, &mut feet, Vec3::ZERO).unwrap();
        for _ in 0..600 {
            swings.step(&world, r, &mut feet, &mut span, &mut velocity,
                0., Vec2::X, 200., 1. / 120.);
            held = held.max(swings.ropes[&id].angle.x.abs());
        }
        println!("held 5 s: peak {held}");
        assert!((0.07..0.13).contains(&held), "held peak {held} rad");
    }

    /// A grip 500 units below its anchor exercises uncapped stick kick and
    /// slower swing than the 128-unit grip above.
    fn long_rope(controls: impl Fn(&Swing) -> crate::movement::Controls, grab: Vec3, seconds: f32)
        -> (f32, Vec<f32>) {
        let mut world = World::fixture(&[]);
        let id = crate::entity::Id(1);
        world.traversal.ropes.push(Rope {
            id, model: 1, enabled: true, origin: Vec3::Z * 300.,
            anchor: Vec3::Z * 900., length: 900.,
        });
        let r = &world.traversal.ropes[0];
        let mut feet = Vec3::Z * (900. - GRIP_HEIGHT - 500.);
        let mut velocity = grab;
        let mut swings = Swings::default();
        let mut span = swings.mount(&world, r, &mut feet, velocity).unwrap();
        assert_eq!(span, 500.);
        velocity = Vec3::ZERO;
        let mut angles = Vec::new();
        let mut last = feet;
        let mut max_step: f32 = 0.;
        for _ in 0..(seconds * 120.) as usize {
            let c = controls(&swings.ropes[&id]);
            swings.step(&world, r, &mut feet, &mut span, &mut velocity, c.rise, c.wish, 200., 1. / 120.);
            let step = feet.distance(last);
            assert!(step < 8., "grip jumped {step} units");
            max_step = max_step.max(step);
            last = feet;
            angles.push(swings.ropes[&id].angle.x);
        }
        println!("span 500: largest 120 Hz grip step {max_step} units");
        (span, angles)
    }
    fn peak(angles: &[f32]) -> f32 {
        angles.iter().fold(0_f32, |m, a| m.max(a.abs()))
    }
    fn forward(_: &Swing) -> crate::movement::Controls {
        crate::movement::Controls { wish: Vec2::X, ..Default::default() }
    }

    #[test]
    fn held_stick_on_a_500_unit_span_leans_and_settles() {
        let (_, angles) = long_rope(forward, Vec3::ZERO, 10.);
        let first = peak(&angles[..360]);
        let late = peak(&angles[960..]);
        println!("span 500 held: first-swing peak {first}, last 2 s peak {late}");
        // Clean-air 20 u/s at unity stick yields atan(0.2 * 20 / 40)
        // equilibrium once no kick is capped.
        assert!((0.15..0.20).contains(&first), "first swing {first}");
        assert!(late < first, "a held stick kept growing: {late} >= {first}");
        let mean = angles[960..].iter().sum::<f32>() / angles[960..].len() as f32;
        assert!((mean - 0.1_f32.atan()).abs() < 0.025, "lean {mean}");
    }

    #[test]
    fn held_rope_samples_only_the_think_boundary_command() {
        let (world, id) = open_rope_world();
        let rope = world.traversal.rope(id).unwrap();
        let run = |before: Vec2| {
            let mut s = Swings::default();
            let mut feet = rope.anchor - Vec3::Z * 200.;
            let mut span = s.mount(&world, rope, &mut feet, Vec3::ZERO).unwrap();
            let mut v = Vec3::ZERO;
            for i in 0..6 {
                let wish = if i == 5 { Vec2::X } else { before };
                s.step(&world, rope, &mut feet, &mut span, &mut v, 0., wish, 200., 1. / 120.);
            }
            assert_eq!(v, Vec3::ZERO);
            s.ropes[&id].rate
        };
        let rate = run(Vec2::X);
        assert_eq!(run(-Vec2::X), rate);
        assert_eq!(run(Vec2::Y), rate);
        assert!(rate.x > 0. && rate.y == 0.);
    }

    #[test]
    fn pumping_a_500_unit_span_grows_beyond_the_constant_stick_lean() {
        let pump = |s: &Swing| crate::movement::Controls {
            wish: if s.rate.x < 0. { -Vec2::X } else { Vec2::X },
            ..Default::default()
        };
        // A 120-Hz reversal does not dilute the command sampled at the think.
        let (_, angles) = long_rope(pump, Vec3::ZERO, 12.);
        let half = angles.iter().position(|a| a.abs() >= 0.5).map(|i| i as f32 / 120.);
        let top = peak(&angles);
        println!("span 500 pumped: 0.5 rad after {half:?} s, peak {top}");
        assert!(half.is_some_and(|t| (9.0..10.6).contains(&t)), "{half:?}");
        assert!((0.50..0.65).contains(&top), "pump peak {top}");
    }

    #[test]
    fn running_grabs_on_a_500_unit_span_follow_the_stick() {
        for speed in [216., 320.] {
            let grab = vec3(speed, 0., 0.);
            let (_, held) = long_rope(forward, grab, 3.);
            let (_, neutral) = long_rope(|_| Default::default(), grab, 6.);
            let (held, first, last) = (peak(&held), peak(&neutral[..240]), peak(&neutral[600..]));
            println!("span 500 grab {speed}: held peak {held}, neutral peak {first} then {last}");
            assert!((0.17..0.24).contains(&held), "held {held}");
            assert!((0.045..0.11).contains(&first) && last < first, "neutral {first} -> {last}");
        }
    }

    #[test]
    fn angular_release_uses_grip_span_for_launch_and_full_length_for_recoil() {
        let id = crate::entity::Id(1);
        for span in [120., 480.] {
            let rate = vec2(0.8, -0.6) * ROPE_THINK;
            let mut s = Swings { held: Some(id), held_air_time: Some(0.), ropes: [(id, Swing {
                angle: vec2(0.6, -0.3), rate, span, imported: false,
            })].into(), ..Default::default() };
            let velocity = s.release(id, Some((Vec3::Y, 600.))).unwrap();
            assert!(velocity.abs_diff_eq(vec3(0.8 * span, 100. - 0.6 * span, 300.), 1e-4));
            assert_eq!(s.ropes[&id].rate, rate - Vec2::Y * (100. * ROPE_THINK / 600.));
            assert!(!s.held(id));
            assert!(s.release(id, Some((Vec3::Y, 600.))).is_none());
        }
    }

    #[test]
    fn adopted_oblique_grip_releases_with_the_saved_tangential_velocity() {
        let id = crate::entity::Id(1);
        let rope = Rope { id, model: 1, enabled: true, origin: Vec3::ZERO, anchor: Vec3::Z * 300., length: 350. };
        let offset = vec3(52., -40., -200.);
        let feet = rope.anchor + offset - Vec3::Z * GRIP_HEIGHT;
        let saved = vec3(160., -70., 30.);
        let unit = offset.normalize();
        let tangent = saved - unit * unit.dot(saved);
        let mut swings = Swings::default();
        assert!(swings.adopt(&World::fixture(&[]), &rope, feet, saved).is_some());
        let mut restored: Swings = serde_json::from_slice(&serde_json::to_vec(&swings).unwrap()).unwrap();
        let velocity = restored.release(id, Some((Vec3::Y, rope.length))).unwrap();
        assert!(velocity.abs_diff_eq(tangent + vec3(0., 100., 300.), 1e-3), "{velocity:?}");
    }

    #[test]
    fn grab_impulse_is_clamped_on_short_ropes() {
        assert_eq!(grab_rate(vec3(5000., -5000., 0.), 32.), vec2(0.08, -0.08));
        assert_eq!(grab_rate(vec3(0., 0., -900.), 200.), Vec2::ZERO);
    }

    #[test]
    fn particles_slide_along_contacts_and_keep_tangential_inertia() {
        let world = World::fixture(&[
            (vec3(-100., -100., -10.), vec3(100., 100., 0.)),
            (vec3(10., -100., 0.), vec3(20., 100., 100.)),
        ]);
        let (p, v) = slide_particle(
            &world,
            vec3(0., 0., 2.),
            vec3(20., 15., -4.),
            vec3(20., 15., -6.),
        );
        assert!(!world.sweep(p, p, Vec3::splat(0.7)).start_solid);
        assert!(p.y > 14.9 && p.x < 9.31 && p.z > 0.69, "{p:?}");
        assert_eq!(v, vec3(0., 15., 0.));
        let (escaped, _) = slide_particle(&world, p, p + vec3(-5., 0., 5.), vec3(-5., 0., 5.));
        assert!(escaped.x < p.x - 4.9 && escaped.z > p.z + 4.9);
    }

    #[test]
    fn grip_can_climb_slide_and_escape_while_pushing_against_a_wall() {
        let world = World::fixture(&[(vec3(40., -500., -100.), vec3(60., 500., 500.))]);
        let anchor = vec3(0., 0., 320.);
        let mut feet = vec3(24.96, 0., 100.);
        let mut length = (feet + Vec3::Z * 40.).distance(anchor);
        let mut velocity = Vec3::X * 100.;
        let original = feet;
        for _ in 0..90 {
            step_grip(
                &world,
                anchor,
                320.,
                &mut feet,
                &mut length,
                &mut velocity,
                crate::movement::Controls {
                    wish: Vec2::ONE,
                    rise: 1.,
                    ..Default::default()
                },
                1. / 120.,
            );
            assert!(world.body_clear(feet));
            assert!(((feet + Vec3::Z * 40.).distance(anchor) - length).abs() < 0.01);
        }
        assert!(feet.z > original.z + 60. && feet.y > 30., "{feet:?}");
        let before = feet;
        for _ in 0..90 {
            step_grip(
                &world,
                anchor,
                320.,
                &mut feet,
                &mut length,
                &mut velocity,
                crate::movement::Controls {
                    wish: -Vec2::X,
                    ..Default::default()
                },
                1. / 120.,
            );
            assert!(world.body_clear(feet));
        }
        assert!(feet.x < before.x - 20., "{feet:?}");
    }

    #[test]
    fn anchor_crossing_preserves_and_smoothly_changes_facing() {
        assert_eq!(grip_facing(Vec3::Z * 300., Vec3::ZERO, 1.2, 1. / 120.), 1.2);
        let next = grip_facing(Vec3::Z * 300., Vec3::X * 10., 0., 1. / 120.);
        assert!(next.abs() <= 0.051);
    }
    fn fixture() -> Rope {
        Rope {
            id: crate::entity::Id(1),
            model: 1,
            enabled: true,
            origin: Vec3::ZERO,
            anchor: Vec3::Z * 320.,
            length: 320.,
        }
    }
    #[test]
    fn climbing_a_vertical_rope_does_not_shake_its_material_points() {
        let w = World::fixture(&[]);
        let r = fixture();
        for hz in [30, 60, 144] {
            let mut s = Strand::new(&r);
            let rest = s.points.clone();
            let mut error = 0_f32;
            // Descend through every segment boundary, reach the end, then climb
            // back up. Vertical climbing should not stretch/re-space the strand.
            for frame in 0..6 * hz {
                let t = frame as f32 / hz as f32;
                let length = if t <= 3. {
                    32. + t * 96.
                } else {
                    320. - (t - 3.) * 96.
                };
                s.update(1. / hz as f32, Some(r.anchor - Vec3::Z * length), &w);
                for (p, initial) in s.points.iter().zip(&rest) {
                    error = error.max(p.distance(*initial));
                }
            }
            println!("vertical climb {hz} Hz: maximum material drift {error}");
            assert!(
                error < 1.,
                "climbing re-spaced rope material at {hz} Hz: {error}"
            );
        }
    }
    #[test]
    fn climbing_while_swinging_stays_continuous_across_frame_rates() {
        let w = World::fixture(&[]);
        let r = fixture();
        let hand = |t: f32| {
            let angle = 0.35 + 0.1 * (t * 1.2).sin();
            r.anchor + vec3(angle.sin(), 0., -angle.cos()) * (160. + 100. * t.sin())
        };
        let mut reference: Option<Vec<Vec3>> = None;
        for hz in [30, 60, 144] {
            let mut s = Strand::new(&r);
            s.update(1. / 120., Some(hand(0.)), &w);
            let mut peak_speed = 0_f32;
            for frame in 1..=12 * hz {
                let before = s.points.clone();
                s.update(1. / hz as f32, Some(hand(frame as f32 / hz as f32)), &w);
                for (p, old) in s.points.iter().zip(before) {
                    peak_speed = peak_speed.max(p.distance(old) * hz as f32);
                    assert!(p.is_finite());
                }
            }
            println!("climb/swing {hz} Hz: peak material speed {peak_speed}");
            assert!(
                peak_speed < 300.,
                "climbing kicked a material point: {peak_speed}"
            );
            if let Some(points) = &reference {
                let error = s
                    .points
                    .iter()
                    .zip(points)
                    .map(|(a, b)| a.distance(*b))
                    .fold(0_f32, f32::max);
                println!("climb/swing {hz} Hz: final deviation from 30 Hz {error}");
                assert!(
                    error < 2.,
                    "rope motion depends on rendering frequency: {error}"
                );
            } else {
                reference = Some(s.points.clone());
            }
        }
    }
    #[test]
    fn anchor_grip_tail_inertia_and_pause() {
        let w = World::fixture(&[]);
        let r = Rope {
            id: crate::entity::Id(1),
            model: 1,
            enabled: true,
            origin: Vec3::ZERO,
            anchor: Vec3::Z * 320.,
            length: 320.,
        };
        let mut s = Strand::new(&r);
        for i in 0..240 {
            let a = i as f32 / 240. * 0.5;
            let hand = r.anchor + vec3(a.sin(), 0., -a.cos()) * 160.;
            s.update(1. / 120., Some(hand), &w);
            assert_eq!(s.points[0], r.anchor);
            assert!(s.points.iter().all(|p| p.is_finite()));
        }
        let hand = s.points[10];
        let tail = *s.points.last().unwrap();
        assert!(
            (tail - hand)
                .normalize()
                .distance((hand - r.anchor).normalize())
                > 0.1,
            "tail must bend below the grip"
        );
        let paused = s.points.clone();
        s.update(0., None, &w);
        assert_eq!(s.points, paused);
        s.update(1. / 60., None, &w);
        assert!(s.points.last().unwrap().distance(tail) > 0.01);
        assert_eq!(s.points[0], r.anchor);
    }
}

#[cfg(test)]
#[path = "rope_garden1_tests.rs"]
mod garden1_tests;
