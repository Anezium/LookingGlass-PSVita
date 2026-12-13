//! The two launchers use their target to set velocity, not to place the
//! Automaton on the floor below it. Only the scripted motion is shared.
//! Decisions, damage and projectiles still belong to each live actor.
use super::*;
use crate::{clockwork::HALF, collision::SKIN, movement::GRAVITY};
use std::collections::BTreeMap;

// The PC box trace stops 1/8 unit above a horizontal floor.
const RETAIL_CLIP_EPSILON: f32 = 0.125;
const DT: f32 = 1. / 20.;
const SUBSTEPS: u16 = 6;
const MAX_STEPS: u16 = 96 * SUBSTEPS;

pub(super) struct Launch {
    pub start: Vec3,
    pub end: Vec3,
    initial: Vec3,
}

impl Launch {
    pub(super) fn load(
        map: &Bsp,
        arena: &World,
        points: &BTreeMap<String, Transform>,
        spawn: &str,
        target: &str,
    ) -> Result<Self> {
        let start = points.get(spawn).context("Missing Clockwork spawn")?.translation;
        let push = map.entities.iter().find(|e| {
            e.get("classname").is_some_and(|s| s == "trigger_push")
                && e.get("target").is_some_and(|s| s == target)
        }).context("Missing Clockwork launcher")?;
        let origin = push.get("origin").and_then(|s| crate::interaction::vector(s))
            .context("Missing Clockwork launcher origin")?;
        let speed = crate::traversal::launch_velocity(origin, points[target].translation)
            .context("Invalid Clockwork launcher target")?;
        let offset = Vec3::Z * HALF.z;
        // Actor start traces to 32 units below the spawn marker. The spawn
        // supplies a vertical speed of -1 for the first step into the push.
        let top = start + Vec3::Z;
        let end = start - Vec3::Z * 32.;
        let down = arena.sweep(top + offset, end + offset, HALF);
        ensure!(!down.start_solid, "Obstructed Clockwork spawn {spawn}");
        let at = top.lerp(end, down.fraction) - Vec3::Z * ((1. + GRAVITY * DT) * DT);
        // The unopposed endpoint is useful for constructing an encounter
        // already in progress. Never snap a live actor to that point.
        let mut path = Flight::new(at, speed);
        for _ in 0..48 {
            path.tick(arena, Vec3::ZERO);
            if path.stopped() {
                return Ok(Self { start: at, end: path.to, initial: speed });
            }
        }
        anyhow::bail!("Clockwork launch did not settle on the arena deck")
    }

    pub(super) fn flight(&self) -> Flight {
        Flight::new(self.start, self.initial)
    }
}

/// One server step is interpolated over six physics substeps. Hits received
/// partway through it stay on the actor until the next velocity update.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Flight {
    from: Vec3,
    to: Vec3,
    velocity: Vec3,
    grounded: bool,
    elapsed: u16,
}

impl Flight {
    fn new(at: Vec3, velocity: Vec3) -> Self {
        Self { from: at, to: at, velocity, grounded: false, elapsed: 0 }
    }

    fn stopped(&self) -> bool {
        self.grounded && self.velocity.truncate().length_squared() == 0.
    }

    fn position(&self) -> Vec3 {
        let part = self.elapsed % SUBSTEPS;
        if part == 0 { self.to }
        else { self.from.lerp(self.to, part as f32 / SUBSTEPS as f32) }
    }

    pub(super) fn valid(&self, feet: Vec3) -> bool {
        self.elapsed < MAX_STEPS
            && self.from.is_finite() && self.to.is_finite()
            && self.velocity.length_squared() <= 4000_f32.powi(2)
            && self.from.distance_squared(self.to) <= 201_f32.powi(2)
            && !(self.elapsed % SUBSTEPS == 0 && self.stopped())
            && self.position().distance_squared(feet) < 0.0001
    }

    pub(super) fn advance(
        &mut self, world: &World, actor: &mut crate::clockwork::Automaton,
    ) -> bool {
        if self.elapsed % SUBSTEPS == 0 {
            self.tick(world, actor.take_push_impulse());
        }
        self.elapsed += 1;
        actor.feet = self.position();
        self.elapsed < MAX_STEPS && (self.elapsed % SUBSTEPS != 0 || !self.stopped())
    }

    fn tick(&mut self, world: &World, impulse: Vec3) {
        self.from = self.to;
        let mut v = self.velocity + impulse;
        // A hit changes the actual velocity. In the air there is no ground
        // friction, including between two successive impacts.
        let sliding = self.grounded && impulse.z <= 0.;
        if sliding {
            let speed = v.truncate().length();
            let remaining = (speed - DT * speed.max(100.) * 4.).max(0.);
            let scale = if remaining > 0. { remaining / speed } else { 0. };
            v = (v.truncate() * scale).extend(0.);
        }
        v.z -= GRAVITY * DT;
        v = v.clamp_length_max(4000.);
        let end = self.from + v * DT;
        let offset = Vec3::Z * HALF.z;
        let tr = world.sweep(self.from + offset, end + offset, HALF);
        self.grounded = false;
        self.velocity = v;
        if tr.start_solid {
            self.velocity = Vec3::ZERO;
            self.grounded = true;
        } else if tr.fraction >= 1. {
            self.to = end;
        } else if v.z < 0. && tr.normal.z >= 0.999 {
            // Recover the PC box margin on this flat deck. Clip the
            // vertical component with 1.01 overbounce, then spend the
            // remaining fraction of the server step along the surface.
            let deck = self.from.lerp(end, tr.fraction).z + (RETAIL_CLIP_EPSILON - SKIN);
            self.to = end;
            if !sliding {
                self.to.z = deck + (deck - end.z).max(0.) * 0.01;
                self.velocity.z -= v.z * 1.01;
            } else {
                self.to.z = deck;
                self.velocity.z = 0.;
            }
            self.grounded = true;
        } else {
            self.to = self.from.lerp(end, tr.fraction);
            self.velocity -= tr.normal * v.dot(tr.normal).min(0.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_uses_the_launcher_origin_and_continues_past_the_apex() {
        let w = World::fixture(&[(vec3(4600., -200., -24.), vec3(6700., 500., 0.))]);
        for (x, launcher, target, sign) in [
            (6528., 6536., 6332., -1.),
            (4800., 4800., 5004., 1.),
        ] {
            let velocity = crate::traversal::launch_velocity(
                vec3(launcher, 160., 16.), vec3(target, 160., 164.),
            ).unwrap();
            let start = vec3(x, 160., 29.95);
            let mut flight = Flight::new(start, velocity);
            let mut bot = crate::clockwork::Automaton::new(start, 0., 1., 7, true);
            for (tick, horizontal, z) in [
                (0, 0., 29.95),
                (1, 16.768555, 52.281052),
                (12, 201.222656, 165.922638),
                (24, 402.445312, 13.895243),
                (25, 419.213867, 0.243989),
                (26, 432.628906, 0.125),
                (33, 474.497559, 0.125),
                (36, 476.289551, 0.125),
            ] {
                while flight.elapsed < tick * SUBSTEPS {
                    assert!(flight.valid(bot.feet));
                    let moving = flight.advance(&w, &mut bot);
                    assert_eq!(moving, flight.elapsed < 216);
                    if flight.elapsed == 3 {
                        assert_eq!(bot.feet, start.lerp(flight.to, 0.5));
                    }
                }
                let expected = vec3(x + horizontal * sign, 160., z);
                assert!(expected.distance(bot.feet) < 0.002, "tick {tick}: {:?}", bot.feet);
            }
        }
    }
}
