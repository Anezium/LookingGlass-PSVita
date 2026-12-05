//! Actor sight, memory and acquisition are separate from weapon traces.
#[cfg(test)]
mod server_frame_tests;
use super::Target;
use crate::collision::World;
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy)]
pub(crate) struct Vision {
    range: f32,
    horizontal_cos: f32,
}

impl Default for Vision {
    fn default() -> Self {
        Self::new(1536., 150.)
    }
}

impl Vision {
    pub(crate) fn new(range: f32, fov: f32) -> Self {
        Self { range, horizontal_cos: (0.5 * fov.to_radians()).cos() }
    }

    fn measure(self, world: &World, from: Vec3, yaw: f32, to: Vec3) -> (bool, bool) {
        let delta = to - from;
        if delta.length_squared() > self.range * self.range {
            return (false, false);
        }
        let trace = world.npc_sight(from, to);
        let los = !trace.start_solid && trace.fraction >= 1.;
        let horizontal = delta.truncate().normalize_or_zero();
        let front = horizontal == Vec2::ZERO
            || horizontal.dot(vec2(yaw.cos(), yaw.sin())) >= self.horizontal_cos;
        (los, los && front)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Observation {
    pub target: Option<Target>,
    pub visible: bool,
    pub visible_ignoring_fov: bool,
    pub last_seen: Option<Vec3>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Perception {
    now: f64,
    next_scan: f64,
    rng: u32,
    track: Option<Track>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Track {
    id: usize,
    until: f64,
    sample_at: f64,
    visible: bool,
    los: bool,
    last_seen: Option<(f64, Vec3)>,
}

impl Perception {
    pub(crate) fn seeded(seed: usize) -> Self {
        Self { rng: seed as u32, ..Self::default() }
    }
    pub(crate) fn valid(&self) -> bool {
        self.now.is_finite() && self.now >= 0. && self.next_scan.is_finite()
            && self.track.as_ref().is_none_or(|t| {
                t.until.is_finite() && t.sample_at.is_finite()
                    && t.last_seen.is_none_or(|(time, point)| {
                        (0. ..=self.now).contains(&time) && point.is_finite()
                    })
            })
    }

    fn jitter(&mut self, min: f64, span: f64) -> f64 {
        self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
        min + span * ((self.rng >> 8) as f64 / 16_777_216.)
    }

    /// Candidates contain live, eligible bodies only. An explicit combat
    /// assignment bypasses the autonomous scan, never the current LOS trace.
    pub(crate) fn update(
        &mut self,
        dt: f32,
        world: &World,
        from: Vec3,
        yaw: f32,
        vision: Vision,
        candidates: &[Target],
        forced: Option<Target>,
    ) -> Observation {
        self.now += f64::from(dt);
        if forced.is_some_and(|force| self.track.as_ref().is_none_or(|t| t.id != force.id)) {
            self.track = forced.map(|f| self.new_track(f.id));
        }

        if let Some(mut track) = self.track.take() {
            let body = forced.filter(|f| f.id == track.id)
                .or_else(|| candidates.iter().find(|f| f.id == track.id).copied());
            if let Some(body) = body {
                if self.now >= track.sample_at {
                    let (los, visible) = vision.measure(world, from, yaw, body.center);
                    self.sample(&mut track, body, los, visible);
                }
                if forced.is_some() || self.now < track.until {
                    let result = Self::observation(body, &track);
                    self.track = Some(track);
                    return result;
                }
            }
        }

        if self.now < self.next_scan {
            return Observation::default();
        }
        self.next_scan = self.now + self.jitter(0.8, 0.4);
        let closest = candidates.iter()
            .filter(|t| vision.measure(world, from, yaw, t.center).1)
            .min_by(|a, b| from.distance_squared(a.center).total_cmp(&from.distance_squared(b.center))
                .then_with(|| a.id.cmp(&b.id)))
            .copied();
        if let Some(body) = closest {
            let mut track = self.new_track(body.id);
            self.sample(&mut track, body, true, true);
            let result = Self::observation(body, &track);
            self.track = Some(track);
            result
        } else {
            Observation::default()
        }
    }

    fn new_track(&self, id: usize) -> Track {
        Track { id, until: self.now + 30., sample_at: self.now, visible: false, los: false, last_seen: None }
    }

    fn sample(&mut self, track: &mut Track, body: Target, los: bool, visible: bool) {
        track.sample_at = self.now + self.jitter(0.2, 0.1);
        track.los = los;
        track.visible = visible;
        if los {
            track.until = self.now + 30.;
        }
        if visible {
            track.last_seen = Some((self.now, body.center));
        }
    }

    fn observation(body: Target, track: &Track) -> Observation {
        Observation { target: Some(body), visible: track.visible, visible_ignoring_fov: track.los,
            last_seen: track.last_seen.map(|(_, point)| point) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(id: usize, center: Vec3) -> Target {
        Target { id, center, half: Vec3::splat(16.) }
    }

    #[test]
    fn cache_does_not_grant_shot_clearance_and_retention_does_not_grant_sight() {
        let clear = World::fixture(&[]);
        let wall = World::fixture(&[(vec3(30., -20., -20.), vec3(50., 20., 20.))]);
        let mut p = Perception::default();
        let mut t = target(7, Vec3::X * 100.);
        let seen = p.update(0., &clear, Vec3::ZERO, 0., Vision::default(), &[t], None);
        assert!(seen.visible && seen.visible_ignoring_fov);
        assert!((0.2..0.3).contains(&p.track.as_ref().unwrap().sample_at));
        assert!(p.update(0.1, &wall, Vec3::ZERO, 0., Vision::default(), &[t], None).visible);
        let context = crate::combat::Context { world: &wall, targets: &[t] };
        assert!(crate::combat::contact(&context, Vec3::ZERO, t.center, 0.).is_none());
        t.center = -t.center;
        let behind = p.update(0.21, &clear, Vec3::ZERO, 0., Vision::default(), &[t], None);
        assert!(!behind.visible && behind.visible_ignoring_fov);
        assert_eq!(behind.last_seen, seen.last_seen);
        let expired = p.update(30., &clear, Vec3::ZERO, 0., Vision::default(), &[], None);
        assert!(expired.target.is_none() && expired.last_seen.is_none());
    }

    #[test]
    fn forced_target_bypasses_pending_scan_without_inheriting_sight_or_memory() {
        let w = World::fixture(&[]);
        let far = target(7, Vec3::X * 1537.);
        let near = target(9, Vec3::X * 30.);
        let mut p = Perception::default();
        assert!(p.update(0., &w, Vec3::ZERO, 0., Vision::default(), &[far], None).target.is_none());
        assert!((0.8..1.2).contains(&p.next_scan));
        assert!(p.update(0.1, &w, Vec3::ZERO, 0., Vision::default(), &[near], None).target.is_none());
        let chosen = p.update(1.11, &w, Vec3::ZERO, 0., Vision::default(), &[near], None);
        assert_eq!(chosen.target.unwrap().id, 9);
        let force = p.update(0.01, &w, Vec3::ZERO, 0., Vision::default(), &[near], Some(far));
        assert_eq!(force.target.unwrap().id, 7);
        assert!(!force.visible && force.last_seen.is_none());
        let blocked = p.update(29.99, &w, Vec3::ZERO, 0., Vision::default(), &[far], None);
        assert!(blocked.target.is_some() && !blocked.visible);
        assert!(p.update(0.02, &w, Vec3::ZERO, 0., Vision::default(), &[far], None).target.is_none());
    }
}
