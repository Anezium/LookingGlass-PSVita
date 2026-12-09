//! Actor sight, memory and acquisition are separate from weapon traces.
#[cfg(test)]
mod server_frame_tests;
use super::{Opponents, Target};
use crate::{collision::World, server_clock::ServerClock};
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

    fn in_range(self, delta: Vec3) -> bool {
        delta.length_squared() <= self.range * self.range
    }

    fn in_fov(self, delta: Vec3, yaw: f32) -> bool {
        if self.horizontal_cos <= -1. { return true; }
        let horizontal = delta.truncate().normalize_or_zero();
        horizontal == Vec2::ZERO || horizontal.dot(vec2(yaw.cos(), yaw.sin())) >= self.horizontal_cos
    }

    fn measure(self, world: &World, from: Vec3, yaw: f32, to: Vec3) -> (bool, bool) {
        let delta = to - from;
        let los = self.in_range(delta) && clear_shot(world, from, to);
        (los, los && self.in_fov(delta, yaw))
    }

}

pub(crate) fn clear_shot(world: &World, from: Vec3, to: Vec3) -> bool {
    let trace = world.npc_sight(from, to);
    !trace.start_solid && trace.fraction >= 1.
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Observation {
    pub target: Option<Target>,
    pub visible: bool,
    pub visible_ignoring_fov: bool,
    pub last_seen: Option<Vec3>,
    pub noise: Option<Vec3>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Perception {
    now: f64,
    next_scan: f64,
    rng: u32,
    track: Option<Track>,
    #[serde(default)]
    clock: ServerClock,
    #[serde(default)]
    pub(crate) hearing: Hearing,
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

const HEARING: u8 = 2;
const PAIN_RANGE: f32 = 1500.;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct PainNoise {
    pub source: usize,
    pub at: Vec3,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Hearing {
    mask: u8,
    pending: Option<Vec3>,
    outgoing: Option<Vec3>,
    pain_due: f64,
    rng: u32,
}

impl Default for Hearing {
    fn default() -> Self {
        Self { mask: HEARING, pending: None, outgoing: None, pain_due: 0., rng: 0 }
    }
}

impl Hearing {
    pub(crate) fn receive(&mut self, noise: PainNoise, id: usize, alive: bool, at: Vec3, world: &World) {
        if self.mask & HEARING != 0 && self.pending.is_none() && alive && noise.source != id
            && at.distance_squared(noise.at) <= PAIN_RANGE * PAIN_RANGE
            && world.noise_areas_connected(noise.at, at)
        {
            self.pending = Some(noise.at);
        }
    }

    pub(crate) fn take_pain(&mut self, source: usize) -> Option<PainNoise> {
        self.outgoing.take().map(|at| PainNoise { source, at })
    }

    fn emit(&mut self, now: f64, at: Vec3) {
        if now >= self.pain_due {
            self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
            self.pain_due = now + 0.4 + 0.2 * (f64::from(self.rng >> 8) / 16_777_216.);
            if self.outgoing.is_none() {
                self.outgoing = Some(at);
            }
        }
    }

    fn valid(&self) -> bool {
        self.pain_due.is_finite() && self.pain_due >= 0.
            && self.pending.is_none_or(Vec3::is_finite)
            && self.outgoing.is_none_or(Vec3::is_finite)
    }
}

impl Perception {
    pub(crate) fn seeded(seed: usize) -> Self {
        Self { rng: seed as u32, hearing: Hearing { rng: (seed as u32) ^ 0x4e4f4953, ..Hearing::default() }, ..Self::default() }
    }
    pub(crate) fn valid(&self) -> bool {
        self.now.is_finite() && self.now >= 0. && self.next_scan.is_finite() && self.hearing.valid()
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

    pub(crate) fn clock(&self) -> &ServerClock {
        &self.clock
    }

    pub(crate) fn set_clock(&mut self, clock: ServerClock) {
        self.clock = clock;
    }

    pub(crate) fn valid_guard_track(&self) -> bool {
        self.track.as_ref().is_none_or(|t| {
            matches!(t.id, crate::dice::ALICE | crate::dice::SUMMON)
                && (!t.visible || (t.los && t.last_seen.is_some()))
        })
    }

    pub(crate) fn has_thought(&self) -> bool {
        self.now > 0.
    }

    pub(crate) fn pain_noise(&mut self, at: Vec3) {
        self.hearing.emit(self.now, at);
    }

    pub(crate) fn combat_update(
        &mut self, dt: f32, world: &World, from: Vec3, yaw: f32, vision: Vision,
        eye: Vec3, notarget: bool, opponents: &mut Opponents, force_alice: bool,
    ) -> Observation {
        self.combat_sample(dt, world, from, yaw, vision, eye, notarget, opponents, force_alice, None)
    }

    pub(crate) fn combat_sample(
        &mut self, dt: f32, world: &World, from: Vec3, yaw: f32, vision: Vision,
        eye: Vec3, notarget: bool, opponents: &mut Opponents, force_alice: bool,
        pilot: Option<(&ServerClock, bool)>,
    ) -> Observation {
        let alice = Target { id: crate::dice::ALICE, center: eye, half: Vec3::ZERO };
        let mut candidates = [alice; 2];
        let mut count = usize::from(!notarget);
        if let Some(summon) = opponents.summon {
            candidates[count] = summon;
            count += 1;
        } else if pilot.is_none_or(|(_, due)| due) {
            opponents.demon = false;
        }
        let forced = if force_alice && !notarget { Some(alice) }
            else { opponents.summon.filter(|_| opponents.demon) };
        self.update_with_clock(dt, world, from, yaw, vision, &candidates[..count], forced, pilot)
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
        self.update_with_clock(dt, world, from, yaw, vision, candidates, forced, None)
    }

    fn update_with_clock(
        &mut self, dt: f32, world: &World, from: Vec3, yaw: f32, vision: Vision,
        candidates: &[Target], forced: Option<Target>, pilot: Option<(&ServerClock, bool)>,
    ) -> Observation {
        if let Some((clock, false)) = pilot {
            // A missing body invalidates the usable sample immediately. Assignment,
            // track eviction, and reacquisition still wait for the boundary.
            self.clock = clock.clone();
            return self.track.as_ref().and_then(|track| {
                candidates.iter().find(|t| t.id == track.id).map(|t| Self::observation(*t, track))
            }).unwrap_or_default();
        }
        if forced.is_some_and(|force| self.track.as_ref().is_none_or(|t| t.id != force.id)) {
            self.track = forced.map(|f| self.new_track(f.id));
        }
        let body = |id| forced.filter(|f| f.id == id)
            .or_else(|| candidates.iter().find(|f| f.id == id).copied());
        if self.track.as_ref().is_some_and(|t| body(t.id).is_none()) {
            self.track = None;
            self.next_scan = self.now;
        }
        let mut noise = None;
        let mut clock = std::mem::take(&mut self.clock);
        // Old saves have timestamps but no server clock. Keep all existing
        // deadlines relative to that epoch instead of discarding their memory.
        let epoch = self.now - clock.elapsed_secs();
        let initial = self.now == 0.;
        let mut tick = |now| {
            self.now = now;
            if let Some(at) = self.hearing.pending.take() {
                noise = Some(at);
                if self.track.is_none() {
                    self.next_scan = self.next_scan.min(now);
                }
            }
            self.think(world, from, yaw, vision, candidates, forced);
        };
        if let Some((pilot_clock, true)) = pilot {
            tick(epoch + pilot_clock.elapsed_secs());
            clock = pilot_clock.clone();
        } else if dt == 0. && initial {
            tick(0.);
        } else if dt > 0. {
            clock.advance(ServerClock::delivery(dt), false, |ms| tick(epoch + ms as f64 / 1000.));
        }
        self.clock = clock;
        let mut result = self.track.as_ref().and_then(|t| body(t.id).map(|b| Self::observation(b, t)))
            .unwrap_or_default();
        result.noise = noise;
        result
    }

    fn think(&mut self, world: &World, from: Vec3, yaw: f32, vision: Vision,
        candidates: &[Target], forced: Option<Target>) {
        if let Some(mut track) = self.track.take() {
            let body = forced.filter(|f| f.id == track.id)
                .or_else(|| candidates.iter().find(|f| f.id == track.id).copied());
            if let Some(body) = body {
                if self.now >= track.sample_at {
                    let (los, visible) = vision.measure(world, from, yaw, body.center);
                    self.sample(&mut track, body, los, visible);
                }
                if forced.is_some() || self.now + 1e-9 < track.until {
                    self.track = Some(track);
                    return;
                }
            }
        }

        if self.now < self.next_scan {
            return;
        }
        self.next_scan = self.now + self.jitter(0.8, 0.4);
        let closest = candidates.iter()
            .filter(|t| {
                let delta = t.center - from;
                vision.in_range(delta) && vision.in_fov(delta, yaw) && clear_shot(world, from, t.center)
            })
            .min_by(|a, b| from.distance_squared(a.center).total_cmp(&from.distance_squared(b.center))
                .then_with(|| a.id.cmp(&b.id)))
            .copied();
        if let Some(body) = closest {
            let mut track = self.new_track(body.id);
            self.sample(&mut track, body, true, true);
            self.track = Some(track);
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
            last_seen: track.last_seen.map(|(_, point)| point), noise: None }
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
        for _ in 0..10 {
            p.update(0.1, &w, Vec3::ZERO, 0., Vision::default(), &[near], None);
        }
        let chosen = p.update(0.05, &w, Vec3::ZERO, 0., Vision::default(), &[near], None);
        assert_eq!(chosen.target.unwrap().id, 9);
        let force = p.update(0.01, &w, Vec3::ZERO, 0., Vision::default(), &[near], Some(far));
        assert_eq!(force.target.unwrap().id, 7);
        assert!(!force.visible && force.last_seen.is_none());
        for _ in 0..599 {
            let blocked = p.update(0.05, &w, Vec3::ZERO, 0., Vision::default(), &[far], None);
            assert!(blocked.target.is_some() && !blocked.visible);
        }
        assert!(p.update(0.05, &w, Vec3::ZERO, 0., Vision::default(), &[far], None).target.is_none());
    }
    #[test]
    fn heard_noise_uses_area_connectivity_not_a_sight_ray_and_keeps_first_event() {
        let wall = (vec3(-2., -30., -30.), vec3(2., 30., 30.));
        let at = Vec3::X * 50.;
        let first = PainNoise { source: 2, at: Vec3::NEG_X * 50. };
        let second = PainNoise { source: 3, at: Vec3::NEG_X * 100. };
        let mut p = Perception::default();

        let mut world = World::fixture(&[wall]);
        world.fixture_noise_portal(false);
        p.hearing.receive(first, 1, true, at, &world);
        assert!(p.hearing.pending.is_none(), "close but disconnected rooms");
        world.fixture_noise_portal(true);
        world.set_dynamic(vec![crate::collision::Collider::fixture(wall.0, wall.1)]);
        p.hearing.receive(first, 1, true, at, &world);
        assert!(p.hearing.pending.is_none(), "door closes the portal");
        world.set_dynamic(vec![]);
        assert!(!clear_shot(&world, at, first.at), "direct path remains occluded");
        p.hearing.receive(first, 1, true, at, &world);
        assert_eq!(p.hearing.pending.take(), Some(first.at));

        let same_area = World::fixture(&[wall]);
        p.hearing.receive(first, 2, true, at, &same_area);
        p.hearing.receive(first, 1, false, at, &same_area);
        p.hearing.receive(first, 1, true, Vec3::Y * 1501., &same_area);
        p.hearing.mask = 0;
        p.hearing.receive(first, 1, true, at, &same_area);
        assert!(p.hearing.pending.is_none(), "identity, death, radius and mask gates");
        p.hearing.mask = HEARING;
        p.hearing.receive(first, 1, true, at, &same_area);
        p.hearing.receive(second, 1, true, at, &same_area);
        let hear = p.update(0.05, &same_area, at, 0., Vision::default(), &[], None);
        assert_eq!(hear.noise, Some(first.at));
        assert!(hear.target.is_none() && !hear.visible && hear.last_seen.is_none());
        assert!(p.update(0.05, &same_area, at, 0., Vision::default(), &[], None).noise.is_none());
    }

    #[test]
    fn pain_debounce_is_independent_of_sight_and_survives_reload() {
        let mut source = Perception::seeded(2);
        let clear = World::fixture(&[]);
        let wall = World::fixture(&[(vec3(20., -30., -30.), vec3(25., 30., 30.))]);
        let t = target(2, Vec3::X * 90.);
        let mut listener = Perception::seeded(1);
        source.pain_noise(t.center);
        let due = source.hearing.pain_due;
        assert!((0.4..0.6).contains(&due));
        let mut source: Perception = serde_json::from_slice(&serde_json::to_vec(&source).unwrap()).unwrap();
        let noise = source.hearing.take_pain(2).unwrap();
        source.pain_noise(t.center);
        assert!(source.hearing.take_pain(2).is_none());
        listener.hearing.receive(noise, 1, true, Vec3::ZERO, &wall);
        let heard = listener.update(0.05, &wall, Vec3::ZERO, 0., Vision::default(), &[t], None);
        assert_eq!(heard.noise, Some(t.center));
        assert!(heard.target.is_none() && heard.last_seen.is_none());
        while source.now < due {
            source.update(0.05, &clear, t.center, 0., Vision::default(), &[], None);
            if source.now < due {
                source.pain_noise(t.center);
                assert!(source.hearing.take_pain(2).is_none());
            }
        }
        source.pain_noise(t.center);
        assert!(source.hearing.take_pain(2).is_some());
        for _ in 0..25 {
            listener.update(0.05, &clear, Vec3::ZERO, 0., Vision::default(), &[t], None);
        }
        let seen = listener.update(0.05, &clear, Vec3::ZERO, 0., Vision::default(), &[t], None);
        assert!(seen.visible && seen.last_seen == Some(t.center) && seen.noise.is_none());
    }

    #[test]
    fn production_perception_deliveries_match_at_30_and_60_hz() {
        let mut results = Vec::new();
        for hz in [30, 60] {
            let clear = World::fixture(&[]);
            let blocked = World::fixture(&[(vec3(30., -30., -30.), vec3(40., 30., 30.))]);
            let bodies = [target(9, Vec3::X * 100.), target(7, Vec3::X * 100.)];
            let mut observer = Perception::seeded(71);
            let mut roster = Vec::new();
            for frame in 1..=4 * hz {
                let world = if frame > hz && frame <= 3 * hz { &blocked } else { &clear };
                let result = observer.update(1. / hz as f32, world, Vec3::ZERO, 0.,
                    Vision::default(), &bodies, None);
                if 20 * frame / hz != 20 * (frame - 1) / hz {
                    roster.push((observer.now.to_bits(), result.target.map(|t| t.id),
                        result.visible, result.visible_ignoring_fov, result.last_seen, observer.rng));
                }
            }
            assert_eq!(roster.len(), 80);
            assert_eq!(roster[0].1, Some(7));
            assert!(roster[0].2 && !roster[35].2 && roster[79].2);
            results.push(roster);
        }
        assert_eq!(results[0], results[1]);
    }

    #[test]
    fn retail_facade_bsp_has_an_acoustic_area_link() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let map = crate::bsp::Bsp::parse(&assets.read("maps/facade.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        let from = vec3(320., 430., -1286.);
        let to = vec3(320., 495., -1286.);
        let leaves = map.visibility.noise_leaves(&map.planes);
        assert!(leaves.area(from).is_some() && leaves.area(to).is_some());
        assert_ne!(leaves.area(from), leaves.area(to));
        assert!(world.noise_areas_connected(from, to));
        world.set_dynamic(vec![crate::collision::Collider::fixture(
            vec3(315., 462., -1291.), vec3(325., 466., -1281.))]);
        assert!(!world.noise_areas_connected(from, to));
        Ok(())
    }

}
