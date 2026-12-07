//! Retail camera earthquakes (G0.3 section 5).
//!
//! One global `level.earthquake_end` / `level.earthquake_mag` pair (fgame
//! `0x101cd57c` / `0x101cd580`) is written by three sources: the TIKI and
//! script `earthquake` call (`Entity::Earthquake`, `0x1006d750`) with its
//! `quakeadjust` decay (`0x100681f0`), and the `func_earthquake` entity
//! (`0x10064720`) with its ramp think (`0x10064810`). The last writer wins;
//! nothing adds up. Once per 50 ms server frame the player draws a new
//! uniform jitter (`0x100b82e0`): `2m` degrees of pitch and yaw, `3m` of
//! roll. The client subtracts it from the view angles and leaves the eye in
//! place (`0x30026bb9`); the offset is held, not interpolated.
//!
//! Level code reports its sources through a fixed-size [`Feed`] every step.
//! Each report carries a stable key and the seconds since it fired, so a
//! source fires once and is backdated to its own clock. Nothing here
//! allocates.
use super::scene::Earthquake;
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};

/// Server frame length (`sv_fps 20`).
const FRAME: f32 = 0.05;
/// `quakeadjust` reposts itself after this delay.
const ADJUST: f32 = 0.1;
/// A one-shot call is reported for this long after it fires, which covers a
/// step at any frame rate the port runs; the key keeps it from firing twice.
const FRESH: f32 = 0.25;
const FEED: usize = 16;
const OWNERS: usize = 8;
const FUNCS: usize = 8;
const SEEN: usize = 32;

/// `func_earthquake` spawn parameters. The response table has no `distance`
/// key, so map `distance` keys do nothing (G0.3 5.2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FuncQuake {
    pub magnitude: f32,
    pub duration: f32,
    /// 1 skips the ramp up, 2 skips the ramp down.
    pub spawnflags: u32,
}
impl FuncQuake {
    /// Constructor defaults: magnitude 1.0, duration 0.8.
    pub(crate) const DEFAULT: Self = Self { magnitude: 1., duration: 0.8, spawnflags: 0 };
    pub(crate) fn from_entity(e: &std::collections::BTreeMap<String, String>) -> Self {
        let number = |key: &str, default: f32| {
            e.get(key).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(default)
        };
        Self {
            magnitude: number("magnitude", Self::DEFAULT.magnitude),
            duration: number("duration", Self::DEFAULT.duration),
            spawnflags: number("spawnflags", 0.) as u32,
        }
    }
    /// The map's `func_earthquake` with this targetname.
    pub(crate) fn find(map: &crate::bsp::Bsp, targetname: &str) -> Option<Self> {
        map.entities.iter()
            .find(|e| e.get("classname").is_some_and(|c| c == "func_earthquake")
                && e.get("targetname").is_some_and(|t| t == targetname))
            .map(Self::from_entity)
    }
}

/// The latest `earthquake` call one owner made, kept in the owner's state so a
/// save restores it. A later call from the same owner replaces it, which is
/// what retail does: each call cancels the owner's pending `quakeadjust` and
/// overwrites the global pair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Shot {
    serial: u32,
    age: f32,
    magnitude: f32,
    time: f32,
    /// Zero means no distance argument.
    max_distance: f32,
    fade: bool,
    /// `distance(self, player)` when the call fired.
    distance: f32,
}
impl Shot {
    pub(crate) fn fire(&mut self, quake: Earthquake, distance: f32) {
        *self = Self {
            serial: self.serial.wrapping_add(1).max(1),
            age: 0.,
            magnitude: quake.magnitude,
            time: quake.time,
            max_distance: quake.max_distance.unwrap_or(0.),
            fade: quake.fade_with_time,
            distance,
        };
    }
    /// Restored state stays inside the ranges `fire` and `advance` produce.
    pub(crate) fn valid(&self) -> bool {
        (0. ..=60.).contains(&self.age) && self.magnitude.is_finite() && self.time.is_finite()
            && self.time >= 0. && self.max_distance.is_finite() && self.distance.is_finite()
    }
    pub(crate) fn advance(&mut self, dt: f32) {
        if self.serial != 0 && dt.is_finite() && dt > 0. {
            self.age = (self.age + dt).min(60.);
        }
    }
    fn quake(&self) -> Earthquake {
        Earthquake {
            magnitude: self.magnitude,
            time: self.time,
            max_distance: (self.max_distance > 0.).then_some(self.max_distance),
            fade_with_time: self.fade,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Call { quake: Earthquake, distance: f32 },
    Func(FuncQuake),
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Entry {
    key: u64,
    owner: u32,
    elapsed: f32,
    source: Source,
}
/// The sources the levels report for one step.
#[derive(Debug, PartialEq)]
pub(crate) struct Feed {
    entries: [Option<Entry>; FEED],
}
impl Default for Feed {
    fn default() -> Self {
        Self { entries: [None; FEED] }
    }
}
impl Feed {
    fn push(&mut self, entry: Entry) {
        if let Some(slot) = self.entries.iter_mut().find(|e| e.is_none()) {
            *slot = Some(entry);
        }
    }
    /// An owner's latest `earthquake` call, while it is fresh.
    pub(crate) fn shot(&mut self, owner: u32, shot: &Shot) {
        if shot.serial != 0 && shot.age < FRESH {
            self.push(Entry {
                key: u64::from(owner) << 32 | u64::from(shot.serial),
                owner,
                elapsed: shot.age,
                source: Source::Call { quake: shot.quake(), distance: shot.distance },
            });
        }
    }
    /// A scripted `earthquake` call made `elapsed` seconds ago at a fixed point
    /// of a saved timeline; `instance` tells repeated calls apart.
    pub(crate) fn call(&mut self, owner: u32, instance: u32, elapsed: f32, quake: Earthquake, distance: f32) {
        if elapsed.is_finite() && (0. ..FRESH).contains(&elapsed) {
            self.push(Entry {
                key: u64::from(owner) << 32 | u64::from(instance),
                owner,
                elapsed,
                source: Source::Call { quake, distance },
            });
        }
    }
    /// A `func_earthquake` triggered `elapsed` seconds ago. `instance` tells
    /// repeated triggers of one entity apart.
    pub(crate) fn func(&mut self, owner: u32, instance: u32, elapsed: f32, func: FuncQuake) {
        if elapsed.is_finite() && (0. ..func.duration).contains(&elapsed) {
            self.push(Entry {
                key: u64::from(owner) << 32 | u64::from(instance),
                owner: owner | 0x8000_0000,
                elapsed,
                source: Source::Func(func),
            });
        }
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.iter().flatten().count()
    }
    /// Whether no source is active this step.
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.iter().all(Option::is_none)
    }
}
/// A stable owner id for a named source.
pub(crate) const fn owner(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut hash = 0x811c_9dc5_u32;
    let mut i = 0;
    while i < bytes.len() {
        hash = (hash ^ bytes[i] as u32).wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash & 0x7fff_ffff
}

#[derive(Clone, Copy, Debug, Default)]
struct Adjust {
    owner: u32,
    next: f32,
    amount: f32,
    /// `level.time` when the call's quake ends. The slot retires after the event at
    /// or past this time: by then a fading quake has removed its whole magnitude and
    /// a plain one has removed it at once. Retail reposts until its entity dies; the
    /// port has no entity lifetime here, so a finished slot would keep subtracting
    /// from a later owner's quake until the map changes.
    end: f32,
    live: bool,
}
#[derive(Clone, Copy, Debug)]
struct Func {
    owner: u32,
    start: f32,
    quake: FuncQuake,
    live: bool,
}
const IDLE_FUNC: Func = Func { owner: 0, start: 0., quake: FuncQuake::DEFAULT, live: false };

/// The level-wide earthquake state. Reset with the camera handoff on every map
/// change, as the retail level globals are.
pub(crate) struct Quakes {
    /// `level.time` of the last server frame, from the start of the visit.
    time: f32,
    /// Port time since that frame.
    carry: f32,
    end: f32,
    mag: f32,
    adjust: [Adjust; OWNERS],
    funcs: [Func; FUNCS],
    seen: [u64; SEEN],
    next_seen: usize,
    shake: Vec3,
    rand: u32,
}
impl Default for Quakes {
    fn default() -> Self {
        Self {
            time: 0.,
            carry: 0.,
            end: 0.,
            mag: 0.,
            adjust: [Adjust::default(); OWNERS],
            funcs: [IDLE_FUNC; FUNCS],
            seen: [0; SEEN],
            next_seen: 0,
            shake: Vec3::ZERO,
            rand: 0x1d87_2b41,
        }
    }
}
impl Quakes {
    /// Camera-only switch. Leave the levels' own clocks, quake triggers and
    /// associated cues alone, but skip gathering and sampling the shake.
    pub(crate) fn step_camera(&mut self, dt: f32, sources: impl FnOnce(&mut Feed)) -> Vec3 {
        if !crate::config_input::earthquake() { return Vec3::ZERO; }
        let mut feed = Feed::default();
        sources(&mut feed);
        self.step(dt, &feed)
    }

    /// The jitter held since the last server frame: pitch, yaw, roll in degrees.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn shake(&self) -> Vec3 {
        self.shake
    }
    /// The C runtime `rand()` the fgame calls: `seed * 214013 + 2531011`, bits 16-30.
    fn rand(&mut self) -> u32 {
        self.rand = self.rand.wrapping_mul(214_013).wrapping_add(2_531_011);
        (self.rand >> 16) & 0x7fff
    }
    /// fgame `crandom()`: `2 * ((rand & 0x7fff) / 32768) - 1`.
    fn crandom(&mut self) -> f32 {
        2. * (self.rand() as f32 / 32768.) - 1.
    }
    fn seen(&mut self, key: u64) -> bool {
        if self.seen.contains(&key) {
            return true;
        }
        self.seen[self.next_seen] = key;
        self.next_seen = (self.next_seen + 1) % SEEN;
        false
    }
    /// `Entity::Earthquake` at `level.time = at`.
    fn call(&mut self, owner: u32, at: f32, quake: Earthquake, distance: f32) {
        for a in self.adjust.iter_mut().filter(|a| a.live && a.owner == owner) {
            a.live = false;
        }
        let mut mag = quake.magnitude;
        if let Some(limit) = quake.max_distance {
            let d = (distance - 50.).max(0.);
            if d >= limit {
                return;
            }
            mag *= 1. - d / limit;
        }
        // Port guard: a zero, negative or non-finite duration would post a fade step of
        // `mag / 0`, and `0 / 0` turns the magnitude into NaN for the rest of the visit.
        // Such a call ends at once: it overwrites the pair, shakes nothing and posts no
        // `quakeadjust`. No stock call does this.
        if !(quake.time > 0.) || !quake.time.is_finite() {
            self.end = at;
            self.mag = 0.;
            return;
        }
        let end = at + quake.time;
        let (next, amount) = if quake.fade_with_time {
            (at + ADJUST, mag / (quake.time * 10.))
        } else {
            (end, mag)
        };
        let slot = self.adjust.iter().position(|a| !a.live).unwrap_or(0);
        self.adjust[slot] = Adjust { owner, next, amount, end, live: true };
        self.end = end;
        self.mag = mag;
    }
    /// `func_earthquake` activation at `level.time = at`. A trigger while the
    /// entity is still active restarts it.
    fn activate(&mut self, owner: u32, at: f32, quake: FuncQuake) {
        if at + quake.duration > self.end {
            self.end = at + quake.duration;
            self.mag = quake.magnitude;
        }
        let slot = self.funcs.iter().position(|f| f.live && f.owner == owner)
            .or_else(|| self.funcs.iter().position(|f| !f.live))
            .unwrap_or(0);
        self.funcs[slot] = Func { owner, start: at, quake, live: true };
    }
    fn apply(&mut self, entry: Entry, now: f32) {
        let at = now - entry.elapsed.max(0.);
        match entry.source {
            Source::Call { quake, distance } => self.call(entry.owner, at, quake, distance),
            Source::Func(quake) => self.activate(entry.owner, at, quake),
        }
    }
    /// One server frame at `level.time = self.time`: pending `quakeadjust`
    /// events, the `func_earthquake` thinks and deactivations, then the
    /// player's jitter.
    fn frame(&mut self) {
        let now = self.time;
        for i in 0..OWNERS {
            while self.adjust[i].live && self.adjust[i].next <= now + 1e-4 {
                self.mag -= self.adjust[i].amount;
                if self.mag <= 0.1 {
                    self.mag = 0.;
                }
                if self.adjust[i].next >= self.adjust[i].end - 1e-4 {
                    self.adjust[i].live = false;
                }
                self.adjust[i].next += ADJUST;
            }
        }
        for i in 0..FUNCS {
            let Func { start, quake, live, .. } = self.funcs[i];
            if !live || now <= start {
                continue;
            }
            let duration = quake.duration;
            if now >= start + duration - 1e-4 {
                self.funcs[i].live = false;
                self.end = 0.;
                self.mag = 0.;
                continue;
            }
            let f = now - start;
            if f < 0.5 * duration {
                if quake.spawnflags & 1 == 0 {
                    self.mag = quake.magnitude * (f / (0.33 * duration)).min(1.);
                }
            } else if quake.spawnflags & 2 == 0 {
                self.mag = quake.magnitude
                    * (1. - (now - (start + 0.66 * duration)) / (0.33 * duration)).min(1.);
            }
        }
        self.shake = if now < self.end {
            let m = self.mag;
            vec3(2. * m * self.crandom(), 2. * m * self.crandom(), 3. * m * self.crandom())
        } else {
            Vec3::ZERO
        };
    }
    /// Advance by one port step and return the view-angle jitter to subtract:
    /// pitch, yaw and roll in degrees. A paused step passes `dt = 0` and holds it.
    pub(crate) fn step(&mut self, dt: f32, feed: &Feed) -> Vec3 {
        let dt = if dt.is_finite() { dt.clamp(0., 1.) } else { 0. };
        self.carry += dt;
        let now = self.time + self.carry;
        let mut fresh = [None; FEED];
        for (slot, entry) in fresh.iter_mut().zip(feed.entries.iter().flatten()) {
            if !self.seen(entry.key) {
                *slot = Some(*entry);
            }
        }
        while self.carry >= FRAME {
            self.carry -= FRAME;
            self.time += FRAME;
            for slot in &mut fresh {
                if let Some(entry) = slot.filter(|e| now - e.elapsed <= self.time) {
                    self.apply(entry, now);
                    *slot = None;
                }
            }
            self.frame();
        }
        for entry in fresh.into_iter().flatten() {
            self.apply(entry, now);
        }
        self.shake
    }
}

/// Subtract the jitter from the view angles and rebuild the view, eye fixed
/// (cgame `0x30026bb9`): `refdefViewAngles -= shake`, then AnglesToAxis.
/// Returns the new target and up vectors.
pub(crate) fn shaken(eye: Vec3, target: Vec3, up: Vec3, shake: Vec3) -> (Vec3, Vec3) {
    let to = target - eye;
    let length = to.length();
    if shake == Vec3::ZERO || !shake.is_finite() || length <= 0. || !length.is_finite() {
        return (target, up);
    }
    let f = to / length;
    let yaw = f.y.atan2(f.x);
    let pitch = -f.z.clamp(-1., 1.).asin();
    let frame = |pitch: f32, yaw: f32| {
        let (sp, cp) = pitch.sin_cos();
        let (sy, cy) = yaw.sin_cos();
        (vec3(cp * cy, cp * sy, -sp), vec3(sp * cy, sp * sy, cp), vec3(sy, -cy, 0.))
    };
    let (_, up0, right0) = frame(pitch, yaw);
    let roll = up.dot(right0).atan2(up.dot(up0));
    let (pitch, yaw, roll) = (pitch - shake.x.to_radians(), yaw - shake.y.to_radians(), roll - shake.z.to_radians());
    let (forward, up0, right0) = frame(pitch, yaw);
    let (sr, cr) = roll.sin_cos();
    (eye + forward * length, up0 * cr + right0 * sr)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(magnitude: f32, time: f32, max_distance: Option<f32>, fade: bool) -> Earthquake {
        Earthquake { magnitude, time, max_distance, fade_with_time: fade }
    }
    fn run(q: &mut Quakes, seconds: f32, feed: &Feed) -> Vec<Vec3> {
        (0..(seconds / FRAME).round() as usize).map(|_| q.step(FRAME, feed)).collect()
    }

    #[test]
    #[cfg(feature = "vita_renderer")]
    fn earthquake_off_leaves_the_camera_unshaken() {
        let mut shot = Shot::default();
        shot.fire(call(1., 1.4, None, false), 0.);
        let mut q = Quakes::default();
        let view = |shake| shaken(Vec3::ZERO, Vec3::X, Vec3::Z, shake);
        let shake = q.step_camera(FRAME, |feed| feed.shot(owner("weapon"), &shot));
        assert_ne!(view(shake), (Vec3::X, Vec3::Z));
        crate::render::vita_renderer::with_config(|c| c.earthquake = false, || {
            let shake = q.step_camera(FRAME, |_| panic!("disabled quake collected sources"));
            assert_eq!(view(shake), (Vec3::X, Vec3::Z));
        });
    }

    #[test]
    fn earthquake_call_sets_the_global_pair_and_jitters_at_20_hz() {
        let mut q = Quakes::default();
        let mut shot = Shot::default();
        shot.fire(call(1., 1.4, None, false), 9999.);
        let mut feed = Feed::default();
        feed.shot(owner("bill"), &shot);
        // Two port frames per server frame: the jitter is held, not interpolated.
        let first = q.step(0.025, &feed);
        assert_eq!(first, Vec3::ZERO);
        let held = q.step(0.025, &feed);
        assert_eq!(q.step(0.01, &Feed::default()), held);
        assert!(held != Vec3::ZERO);
        assert!(held.x.abs() <= 2. && held.y.abs() <= 2. && held.z.abs() <= 3.);
        // The same report does not fire twice; the quake ends after 1.4 s.
        let shakes = run(&mut q, 1.5, &feed);
        assert!(shakes[..26].iter().all(|s| *s != Vec3::ZERO));
        assert_eq!(*shakes.last().unwrap(), Vec3::ZERO);
        // Without decay one quakeadjust removes the whole magnitude at the end.
        assert_eq!(q.mag, 0.);
    }

    #[test]
    fn distance_and_decay_follow_entity_earthquake() {
        // `d = max(0, dist - 50)`; out of range returns before setting anything.
        let mut q = Quakes::default();
        q.call(1, 0., call(2., 0.5, Some(3000.), true), 3050.);
        assert_eq!((q.end, q.mag), (0., 0.));
        q.call(1, 0., call(2., 0.5, Some(3000.), true), 1550.);
        assert_eq!(q.mag, 2. * 0.5);
        assert_eq!(q.end, 0.5);
        // Decay: `quakeadjust(mag / (dur * 10))` every 0.1 s, zero at or below 0.1.
        let mut mags = vec![];
        for _ in 0..12 {
            q.time += FRAME;
            q.frame();
            mags.push(q.mag);
        }
        assert!((mags[1] - 0.8).abs() < 1e-5 && (mags[3] - 0.6).abs() < 1e-5, "{mags:?}");
        assert_eq!(mags[9], 0.);
        // A later call from the same owner cancels the pending adjust; the last caller wins.
        q.call(1, q.time, call(0.25, 0.5, None, false), 0.);
        q.call(2, q.time, call(1., 1., None, false), 0.);
        assert_eq!(q.mag, 1.);
        assert_eq!(q.adjust.iter().filter(|a| a.live).count(), 2);
        assert_eq!(q.adjust.iter().filter(|a| a.live && a.owner == 1).count(), 1);
    }

    #[test]
    fn finished_adjusts_retire_and_zero_durations_stay_finite() {
        // A fading quake retires its slot once its decay has run out, so it does not
        // eat into a later owner's quake.
        let mut q = Quakes::default();
        q.call(1, 0., call(1., 0.5, None, true), 0.);
        for _ in 0..12 {
            q.time += FRAME;
            q.frame();
        }
        assert_eq!(q.mag, 0.);
        assert!(q.adjust.iter().all(|a| !a.live), "the decay is over");
        q.call(2, q.time, call(0.8, 1., None, false), 0.);
        for _ in 0..19 {
            q.time += FRAME;
            q.frame();
            assert_eq!(q.mag, 0.8, "only the new owner's adjust runs");
            assert!(q.shake != Vec3::ZERO);
        }
        q.time += FRAME;
        q.frame();
        assert_eq!(q.mag, 0.);
        assert!(q.adjust.iter().all(|a| !a.live), "a plain quake retires with its one event");
        // `earthquake m 0 d 1` and friends end at once without a NaN.
        for time in [0., -1., f32::NAN, f32::INFINITY] {
            let mut q = Quakes::default();
            q.call(1, 0., call(1., time, None, true), 0.);
            assert_eq!((q.end, q.mag), (0., 0.), "{time}");
            assert!(q.adjust.iter().all(|a| !a.live));
            q.time += FRAME;
            q.frame();
            assert_eq!(q.shake, Vec3::ZERO);
            // A later quake shakes normally.
            q.call(2, q.time, call(1., 0.5, None, true), 0.);
            q.time += FRAME;
            q.frame();
            assert!(q.mag.is_finite() && q.mag > 0. && q.shake != Vec3::ZERO, "{time}");
        }
    }

    #[test]
    fn func_earthquake_ramps_over_the_first_and_last_third() {
        let mut q = Quakes::default();
        let quake = FuncQuake { magnitude: 0.6, duration: 3., spawnflags: 0 };
        let mut feed = Feed::default();
        feed.func(owner("pillar_quake1"), 0, 0., quake);
        let mut mags = vec![];
        for _ in 0..70 {
            q.step(FRAME, &feed);
            mags.push((q.time, q.mag, q.shake));
        }
        // The trigger lands on the first server frame, at 0.05 s.
        let at = |f: f32| mags.iter().find(|(time, ..)| (time - 0.05 - f).abs() < 1e-3).unwrap().1;
        assert!((at(0.5) - 0.6 * 0.5 / 0.99).abs() < 1e-4, "ramp up {}", at(0.5));
        assert!((at(1.25) - 0.6).abs() < 1e-5, "plateau");
        assert!((at(2.5) - 0.6 * (1. - (2.5 - 1.98) / 0.99)).abs() < 1e-4, "ramp down {}", at(2.5));
        // Deactivate clears the pair; the shake stops.
        assert_eq!(at(3.), 0.);
        assert_eq!(mags.last().unwrap().2, Vec3::ZERO);
        // Spawnflag 1 holds the activation magnitude through the first half.
        let mut q = Quakes::default();
        let mut feed = Feed::default();
        feed.func(7, 0, 0., FuncQuake { spawnflags: 1, ..quake });
        run(&mut q, 0.5, &feed);
        assert_eq!(q.mag, 0.6);
    }

    #[test]
    fn reports_are_backdated_and_fire_once() {
        let mut q = Quakes::default();
        let mut feed = Feed::default();
        feed.func(3, 0, 1., FuncQuake { magnitude: 1., duration: 4., spawnflags: 0 });
        assert_eq!(feed.len(), 1);
        q.step(FRAME, &feed);
        // Activated one second ago: the end is three seconds out.
        assert!((q.end - (FRAME - 1. + 4.)).abs() < 1e-4);
        // A report past its duration, or a stale shot, is not fed.
        let mut feed = Feed::default();
        feed.func(3, 1, 4., FuncQuake { magnitude: 1., duration: 4., spawnflags: 0 });
        let mut shot = Shot::default();
        shot.fire(call(1., 1., None, false), 0.);
        shot.advance(FRESH);
        feed.shot(1, &shot);
        assert_eq!(feed.len(), 0);
    }

    #[test]
    fn shake_turns_the_view_and_keeps_the_eye() {
        let eye = vec3(10., 20., 30.);
        let target = eye + vec3(100., 0., 0.);
        assert_eq!(shaken(eye, target, Vec3::Z, Vec3::ZERO), (target, Vec3::Z));
        // Pitch is positive down: subtracting it raises the view.
        let (t, up) = shaken(eye, target, Vec3::Z, vec3(2., 0., 0.));
        assert!((t - eye).length() - 100. < 1e-3 && t.z > eye.z);
        assert!((t - eye).normalize().dot(up).abs() < 1e-5);
        // Yaw turns about Z; roll tilts the up vector about the view direction.
        let (t, _) = shaken(eye, target, Vec3::Z, vec3(0., 3., 0.));
        assert!(t.y < eye.y && (t.z - eye.z).abs() < 1e-4);
        let (t, up) = shaken(eye, target, Vec3::Z, vec3(0., 0., 3.));
        assert!((t - target).length() < 1e-3);
        assert!((up.y.atan2(up.z).to_degrees() - 3.).abs() < 1e-3, "roll {up:?}");
        // A rolled base view round-trips through the angle decomposition.
        let rolled = vec3(0., -(0.3f32).sin(), (0.3f32).cos());
        let (t, up) = shaken(eye, target, rolled, vec3(0., 0., 1e-9));
        assert!((t - target).length() < 1e-3 && (up - rolled).length() < 1e-4);
    }

    #[test]
    fn stepping_allocates_nothing() {
        let mut q = Quakes::default();
        let mut shot = Shot::default();
        shot.fire(call(1., 1., Some(2000.), true), 100.);
        let mut feed = Feed::default();
        feed.shot(1, &shot);
        feed.func(2, 0, 0., FuncQuake::DEFAULT);
        q.step(FRAME, &feed);
        let scope = crate::kernel_alloc::Scope::begin();
        for _ in 0..200 {
            let mut feed = Feed::default();
            feed.shot(1, &shot);
            std::hint::black_box(q.step(0.033, &feed));
        }
        assert_eq!(scope.finish(), 0);
    }
}
