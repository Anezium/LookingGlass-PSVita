//! Spawned guards drop into a push volume, then fly at the campaign server
//! cadence. The trigger target sets the velocity, not the landing position.
use super::*;
use crate::collision::SKIN;

const RETAIL_CLIP_EPSILON: f32 = 0.125;

const STEP: f32 = 1. / 20.;
const PARTS: u8 = 6;

/// The last part of each 20 Hz step publishes
/// the endpoint exactly to avoid accumulating drift on long flights.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Segment {
    from: Vec3,
    to: Vec3,
    part: u8,
    floor: bool,
}

impl Segment {
    pub(super) fn start(w: &World, body: &mut crate::cards::Guard) -> Self {
        let b = body.target(0);
        let offset = Vec3::Z * b.half.z;
        let start = body.feet + Vec3::Z;
        let end = body.feet - Vec3::Z * 32.;
        let tr = w.sweep(start + offset, end + offset, b.half);
        let mut p = start.lerp(end, tr.fraction);
        // Initial downward velocity is one unit per second. The first
        // server step moves into the trigger before the push takes over.
        let down = Vec3::Z * ((1. + crate::movement::GRAVITY * STEP) * STEP);
        let hit = w.sweep(p + offset, p + offset - down, b.half);
        p -= down * hit.fraction;
        body.feet = p;
        Self { from: p, to: p, part: 0, floor: false }
    }

    fn position(&self) -> Vec3 {
        if self.part == 0 { self.to }
        else { self.from.lerp(self.to, self.part as f32 / PARTS as f32) }
    }

    pub(super) fn valid(&self, feet: Vec3) -> bool {
        self.part < PARTS && !(self.part == 0 && self.floor)
            && self.from.is_finite() && self.to.is_finite()
            && self.from.distance_squared(self.to) <= 201_f32.powi(2)
            && feet.distance_squared(self.position()) < 0.0001
    }

    pub(super) fn advance(
        &mut self, w: &World, body: &mut crate::cards::Guard, velocity: &mut Vec3,
    ) -> bool {
        if self.part == 0 {
            self.from = body.feet;
            self.to = self.from;
            velocity.z -= crate::movement::GRAVITY * STEP;
            let b = body.target(0);
            let offset = Vec3::Z * b.half.z;
            let mut left = STEP;
            for _ in 0..4 {
                let delta = *velocity * left;
                let origin = self.to + offset;
                let tr = w.sweep(origin, origin + delta, b.half);
                if tr.start_solid { break; }
                if tr.fraction >= 1. {
                    self.to += delta;
                    break;
                }
                // Restore the retail plane clearance along the actual
                // direction of motion, including the two sloped banks.
                let approach = -delta.dot(tr.normal);
                let fraction = if approach > 0. {
                    (tr.fraction - (RETAIL_CLIP_EPSILON - SKIN) / approach).max(0.)
                } else { tr.fraction };
                self.to += delta * fraction;
                self.floor |= tr.normal.z > 0.65 && velocity.z <= 0.;
                left *= 1. - fraction;
                let into = velocity.dot(tr.normal).min(0.);
                *velocity -= tr.normal * (into * 1.01);
                if left <= 0. || into >= 0. { break; }
            }
        }
        self.part = (self.part + 1) % PARTS;
        body.feet = self.position();
        self.part == 0 && self.floor
    }
}

#[cfg(test)]
mod shore_tests {
    use super::*;

    #[test]
    fn reject_invalid_steps_and_displaced_guard() {
        let mut s = Segment { from: Vec3::ZERO, to: Vec3::X * 12., part: 3, floor: true };
        let feet = Vec3::X * 6.;
        assert!(s.valid(feet));
        assert!(!s.valid(feet + Vec3::X));
        s.part = PARTS;
        assert!(!s.valid(s.to));
        s.part = 0;
        assert!(!s.valid(s.to));
        s.floor = false;
        assert!(s.valid(s.to));
        s.from.z = f32::NAN;
        assert!(!s.valid(s.to));
        s.from = Vec3::Y * 300.;
        assert!(!s.valid(s.to));
        s.to.x = f32::INFINITY;
        assert!(!s.valid(feet));
    }
}
