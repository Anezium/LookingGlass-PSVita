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
const MAX_TICKS: usize = 48;
pub(super) const MAX_STEP: u16 = MAX_TICKS as u16 * SUBSTEPS;

pub(super) struct Launch {
    feet: Vec<Vec3>,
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
        Self::build(at, speed, |a, b| {
            let tr = arena.sweep(a + offset, b + offset, HALF);
            if tr.start_solid || tr.fraction >= 1. || tr.normal.z < 0.999 {
                return None;
            }
            // The flat arena deck uses the PC actor trace margin. The
            // general box sweep stops a little closer to the same plane.
            Some(a.lerp(b, tr.fraction).z + (RETAIL_CLIP_EPSILON - SKIN))
        })
    }

    fn build(
        mut at: Vec3,
        mut v: Vec3,
        mut floor: impl FnMut(Vec3, Vec3) -> Option<f32>,
    ) -> Result<Self> {
        let mut feet = Vec::with_capacity(MAX_TICKS + 1);
        feet.push(at);
        let mut landed = None;
        for _ in 0..MAX_TICKS {
            if let Some(deck) = landed {
                let speed = v.truncate().length();
                if speed <= f32::EPSILON {
                    return Ok(Self { feet });
                }
                let remaining = (speed - DT * speed.max(100.) * 4.).max(0.);
                v = (v.truncate() * (remaining / speed)).extend(0.);
                at += v * DT;
                at.z = deck;
                feet.push(at);
                if remaining == 0. {
                    return Ok(Self { feet });
                }
                continue;
            }
            v.z -= GRAVITY * DT;
            let mut next = at + v * DT;
            if v.z < 0. {
                if let Some(deck) = floor(at, next) {
                    // Clip the vertical component with 1.01 overbounce and
                    // spend the remainder of this server step after impact.
                    next.z = deck + (deck - next.z).max(0.) * 0.01;
                    landed = Some(deck);
                }
            }
            at = next;
            feet.push(at);
        }
        anyhow::bail!("Clockwork launch did not settle on the arena deck")
    }

    pub(super) fn start(&self) -> Vec3 { self.feet[0] }

    pub(super) fn end(&self) -> Vec3 { *self.feet.last().unwrap() }

    pub(super) fn sample(&self, step: u16) -> Vec3 {
        let i = (step / SUBSTEPS) as usize;
        let part = step % SUBSTEPS;
        if i + 1 >= self.feet.len() {
            return self.end();
        }
        if part == 0 {
            self.feet[i]
        } else {
            self.feet[i].lerp(self.feet[i + 1], part as f32 / SUBSTEPS as f32)
        }
    }

    pub(super) fn moving(&self, step: u16) -> bool {
        usize::from(step / SUBSTEPS) + 1 < self.feet.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_uses_the_launcher_origin_and_continues_past_the_apex() {
        for (x, launcher, target, sign) in [
            (6528., 6536., 6332., -1.),
            (4800., 4800., 5004., 1.),
        ] {
            let velocity = crate::traversal::launch_velocity(
                vec3(launcher, 160., 16.), vec3(target, 160., 164.),
            ).unwrap();
            let flight = Launch::build(vec3(x, 160., 29.95), velocity, |_, b| {
                (b.z <= 0.125).then_some(0.125)
            }).unwrap();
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
                let actual = flight.sample(tick * SUBSTEPS);
                let expected = vec3(x + horizontal * sign, 160., z);
                assert!(expected.distance(actual) < 0.002, "tick {tick}: {actual:?}");
            }
            assert!(flight.moving(215));
            assert!(!flight.moving(216));
            assert_eq!(flight.sample(u16::MAX), flight.end());
            assert_eq!(flight.sample(3), flight.sample(0).lerp(flight.sample(6), 0.5));
        }
    }
}
