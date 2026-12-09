//! Stock-style server frames and the Card Guard decision pilot.
//!
//! The pilot's epoch is actor-local active time, not the presentation clock or a
//! global world epoch. A fresh guard first thinks on its sixth executed step.
//! Paused, inactive and flying wave guards do not deliver steps to this clock.
//! On S22 upgrades Heart/Spade inherit their existing perception timestamp and
//! phase, then use one delivery for both perception and decisions. Club/Diamond
//! start a fresh decision epoch. Key-off restores discard pending pilot decisions
//! and cached observations, but leave legacy gameplay and perception state intact.
use std::time::Duration;

use serde::{Deserialize, Serialize};

const FRAME_MS: u64 = 50;
const FRAME: Duration = Duration::from_millis(FRAME_MS);
const STEPS_PER_FRAME: u32 = 6;
const FRAME_NS: u64 = 50_000_000;
const LEGACY_STEP_NS: u64 = 8_333_334;
// Six S22 steps total FRAME_NS + 4 ns.
const LEGACY_FRAME_DRIFT_NS: i64 = (STEPS_PER_FRAME as u64 * LEGACY_STEP_NS - FRAME_NS) as i64;
// Every aligned S22 phase satisfies `-4 <= legacy_pending - phase * LEGACY_STEP_NS < 8_333_330`.
const MAX_LEGACY_ALIGNMENT_OFFSET_NS: i64 = LEGACY_STEP_NS as i64 - LEGACY_FRAME_DRIFT_NS;
const FRAME_SECONDS: f32 = 0.05;
// A server-cadence timer within this of zero has expired: repeated f32 debits of 0.05 can
// leave a residue that would otherwise cost one extra 50 ms frame.
const EXPIRED_SECONDS: f32 = 1e-4;
// Limit work per delivery. Outstanding whole frames stay in the save alongside
// the sub-frame remainder and drain in timestamp order on later active calls.
const MAX_FRAMES_PER_DELIVERY: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServerClock {
    now_ms: u64,
    pending: Duration,
}

/// When AI owners think. `Step` is the S22 behavior: every fixed 120 Hz actor step thinks
/// and debits its timers by that step. `Server` (`vita_sim.ai_server_clock`, default off)
/// thinks once per 50 ms server frame; movement and collision stay on the fixed step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cadence {
    Step,
    Server,
}

impl Cadence {
    /// Animation age still advances as before. Compare the recovered step count
    /// against the authored duration in nanoseconds for server decisions only.
    pub(crate) fn clip_done(self, age: f32, duration: ClipDeadline) -> bool {
        match self {
            Self::Step => age >= duration.legacy,
            Self::Server => {
                let steps = (f64::from(age) * 120.).round() as u64;
                steps.saturating_mul(1_000_000_000) >= duration.nanos.saturating_mul(120)
            }
        }
    }

    pub(crate) fn configured() -> Self {
        if crate::vita_sim::effective().ai_server_clock { Self::Server } else { Self::Step }
    }
}

/// Keep the original f32 expression for S22 and a separate authored deadline
/// for pilot comparisons. Multiply the frame count only after decoding the rate.
#[derive(Clone, Copy)]
pub struct ClipDeadline {
    legacy: f32,
    nanos: u64,
}

fn authored_seconds(seconds: f32) -> f64 {
    let exact = f64::from(seconds);
    // Only recover authored values with the exact same binary32 encoding.
    // In particular, do not snap a genuinely off-grid deadline to a think.
    for rate in [120., 60., 30., 24.] {
        let nominal = (exact * rate).round() / rate;
        if nominal as f32 == seconds {
            return nominal;
        }
    }
    let decimal = (exact * 1_000_000.).round() / 1_000_000.;
    if decimal as f32 == seconds { decimal } else { exact }
}

impl From<f32> for ClipDeadline {
    fn from(seconds: f32) -> Self {
        Self { legacy: seconds, nanos: (authored_seconds(seconds) * 1_000_000_000.).round() as u64 }
    }
}

impl ClipDeadline {
    pub(crate) const HALF_SECOND: Self = Self { legacy: 0.5, nanos: 500_000_000 };

    pub(crate) fn frames(count: usize, frame_seconds: f32) -> Self {
        Self {
            legacy: count as f32 * frame_seconds,
            nanos: (authored_seconds(frame_seconds) * count as f64 * 1_000_000_000.).round() as u64,
        }
    }

    pub(crate) fn legacy_only(seconds: f32) -> Self {
        Self { legacy: seconds, nanos: 0 }
    }

    pub(crate) fn legacy(self) -> f32 {
        self.legacy
    }

    pub(crate) fn max(self, other: Self) -> Self {
        Self { legacy: self.legacy.max(other.legacy), nanos: self.nanos.max(other.nanos) }
    }
}

/// The think owed by one fixed actor step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Think {
    /// Server boundaries completed by this step; always 1 for `Cadence::Step`.
    pub(crate) ticks: u32,
    /// Timer seconds to debit on this think.
    pub(crate) dt: f32,
    server: bool,
}

impl Think {
    pub(crate) fn due(self) -> bool {
        self.ticks > 0
    }

    /// Debit a countdown. The step cadence keeps the exact S22 arithmetic.
    pub(crate) fn debit(self, timer: f32) -> f32 {
        let left = (timer - self.dt).max(0.);
        if self.server && left < EXPIRED_SECONDS { 0. } else { left }
    }
}

impl ServerClock {
    #[cfg(test)]
    pub(crate) fn now_ms(&self) -> u64 {
        self.now_ms
    }

    /// True for a clock that never ran, so owners can keep it out of key-off saves.
    pub(crate) fn is_idle(&self) -> bool {
        *self == Self::default()
    }

    /// S22 perception and pre-modulo-six pilot saves used a duration accumulator.
    pub(crate) fn valid_legacy(&self) -> bool {
        self.now_ms % FRAME_MS == 0 && self.now_ms.checked_add(FRAME_MS).is_some() && self.pending < FRAME
    }

    pub(crate) fn valid_fixed(&self) -> bool {
        self.valid_legacy() && self.pending == Self::phase_duration(self.phase())
    }

    pub(crate) fn valid_legacy_actor(&self) -> bool {
        self.valid_legacy()
            && ((self.now_ms % LEGACY_STEP_NS) * 1_000_000 + u64::from(self.pending.subsec_nanos()))
                % LEGACY_STEP_NS == 0
    }

    /// Keep the number of deliveries remaining until the next legacy boundary.
    pub(crate) fn aligned(&self) -> Self {
        let remaining = (FRAME_NS - u64::from(self.pending.subsec_nanos())).div_ceil(LEGACY_STEP_NS);
        let phase = STEPS_PER_FRAME - remaining as u32;
        Self { now_ms: self.now_ms, pending: Self::phase_duration(phase) }
    }

    /// Legacy time included a ceiling on each delivery. A signed offset
    /// preserves an upgraded clock's exact starting time even after drift
    /// has already carried into a different legacy frame.
    pub(crate) fn legacy_offset(&self, legacy: &Self) -> i64 {
        i64::try_from(i128::from(legacy.pending.subsec_nanos()) - self.legacy_nanos())
            .expect("valid ServerClock legacy offset fits in i64")
    }

    /// Migrate a prior modulo-50-ms `legacy_clock_offset` (0..50_000_000) into
    /// the signed delta representation that preserves frame carries.
    pub(crate) fn migrated_legacy_offset(&self, offset: u64) -> Option<i64> {
        if offset >= FRAME_NS {
            return None;
        }
        let legacy_pending = ((self.legacy_nanos().rem_euclid(i128::from(FRAME_NS)) as u64)
            + offset)
            % FRAME_NS;
        let same_frame = i128::from(legacy_pending) - self.legacy_nanos();
        let candidate = if same_frame < -self.legacy_drift() - i128::from(LEGACY_FRAME_DRIFT_NS) {
            same_frame + i128::from(FRAME_NS)
        } else {
            same_frame
        };
        let delta = i64::try_from(candidate).ok()?;
        self.legacy_with_offset(delta).is_some().then_some(delta)
    }

    pub(crate) fn legacy_with_offset(&self, offset: i64) -> Option<Self> {
        if !self.valid_fixed() {
            return None;
        }
        // An aligned legacy phase can precede the rounded step by at most
        // four ns (plus accumulated drift) and never exceeds one step minus four ns.
        let min_offset = -self.legacy_drift() - i128::from(LEGACY_FRAME_DRIFT_NS);
        let max_offset = i128::from(MAX_LEGACY_ALIGNMENT_OFFSET_NS);
        let offset = i128::from(offset);
        if !(min_offset..max_offset).contains(&offset) {
            return None;
        }
        let nanos = self.legacy_nanos() + offset;
        let frames = nanos.div_euclid(i128::from(FRAME_NS));
        let delta_ms = i64::try_from(frames.checked_mul(i128::from(FRAME_MS))?).ok()?;
        let clock = Self {
            now_ms: self.now_ms.checked_add_signed(delta_ms)?,
            pending: Duration::from_nanos(nanos.rem_euclid(i128::from(FRAME_NS)) as u64),
        };
        clock.valid_legacy().then_some(clock)
    }

    fn legacy_nanos(&self) -> i128 {
        self.legacy_drift() + i128::from(self.phase()) * i128::from(LEGACY_STEP_NS)
    }

    fn legacy_drift(&self) -> i128 {
        // Keep whole frames until projection, so they carry into the legacy timestamp.
        i128::from(self.now_ms / FRAME_MS) * i128::from(LEGACY_FRAME_DRIFT_NS)
    }

    fn phase(&self) -> u32 {
        (u64::from(self.pending.subsec_nanos()) * u64::from(STEPS_PER_FRAME)).div_ceil(FRAME_NS) as u32
    }

    fn phase_duration(phase: u32) -> Duration {
        Duration::from_nanos(u64::from(phase) * FRAME_NS / u64::from(STEPS_PER_FRAME))
    }

    pub(crate) fn next_step_thinks(&self) -> bool {
        self.phase() + 1 == STEPS_PER_FRAME
    }

    /// Account one fixed actor step of `step` seconds. The step cadence leaves the clock
    /// untouched and thinks every step.
    pub(crate) fn think(&mut self, cadence: Cadence, step: f32) -> Think {
        match cadence {
            Cadence::Step => Think { ticks: 1, dt: step, server: false },
            Cadence::Server => {
                let phase = (self.phase() + 1) % STEPS_PER_FRAME;
                self.pending = Self::phase_duration(phase);
                let ticks = u32::from(phase == 0);
                if ticks != 0 {
                    self.now_ms = self.now_ms.checked_add(FRAME_MS).unwrap_or(self.now_ms);
                }
                Think { ticks, dt: ticks as f32 * FRAME_SECONDS, server: true }
            }
        }
    }

    pub(crate) fn elapsed_secs(&self) -> f64 {
        self.now_ms as f64 / 1000.
    }

    pub(crate) fn delivery(seconds: f32) -> Duration {
        if !seconds.is_finite() || seconds <= 0. {
            return Duration::ZERO;
        }
        let seconds = f64::from(seconds);
        // Fixed actor updates and display updates commonly express rational
        // frame durations as f32. Snap nominal rates before rounding to ns.
        for hz in [120., 60., 30., 1000.] {
            let count = (seconds * hz).round();
            if count > 0. && (seconds - count / hz).abs() <= 0.000_000_01 {
                return Duration::from_nanos((count * 1_000_000_000. / hz).ceil() as u64);
            }
        }
        Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
    }

    /// Dispatch each completed boundary once, oldest first. Owners sharing a
    /// tick run in the caller's fixed order before the next boundary is issued.
    pub(crate) fn advance(&mut self, elapsed: Duration, paused: bool, mut think: impl FnMut(u64)) {
        if paused {
            return;
        }
        self.pending = self.pending.saturating_add(elapsed);
        for _ in 0..MAX_FRAMES_PER_DELIVERY {
            if self.pending < FRAME {
                break;
            }
            self.pending -= FRAME;
            self.now_ms = self.now_ms.saturating_add(FRAME_MS);
            think(self.now_ms);
        }
    }
}

#[cfg(test)]
pub(crate) mod ai_pilot_tests;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_clock_has_no_drift_at_long_running_phases() {
        let mut clock = ServerClock { now_ms: 104_166_650, pending: Duration::ZERO };
        for step in 1..=12 {
            let due = clock.think(Cadence::Server, 1. / 120.).due();
            assert_eq!(due, step % 6 == 0);
            assert_eq!(clock.pending, ServerClock::phase_duration(step % 6));
        }
        assert_eq!(clock.now_ms, 104_166_750);
    }

    #[test]
    fn legacy_projection_carries_rounding_into_the_timestamp() {
        let deliveries = 12_500_003;
        let mut clock = ServerClock::default();
        for _ in 0..deliveries {
            clock.think(Cadence::Server, 1. / 120.);
        }
        let s22_nanos = deliveries * 8_333_334_u64;
        let expected = ServerClock {
            now_ms: s22_nanos / 50_000_000 * 50,
            pending: Duration::from_nanos(s22_nanos % 50_000_000),
        };
        assert_eq!((expected.now_ms, expected.pending), (104_166_700, Duration::from_nanos(2)));
        assert_eq!(clock.legacy_with_offset(0), Some(expected.clone()));

        let upgraded = expected.aligned();
        let offset = upgraded.legacy_offset(&expected);
        assert!(offset < 0);
        assert_eq!(upgraded.legacy_with_offset(offset), Some(expected.clone()));
        let mut upgraded = upgraded;
        for _ in 0..6 {
            upgraded.think(Cadence::Server, 1. / 120.);
        }
        let later = upgraded.legacy_with_offset(offset).unwrap();
        assert_eq!((later.now_ms, later.pending), (104_166_750, Duration::from_nanos(6)));

        // Prior modulo-50-ms offsets (0..50_000_000) migrate without gaining 50 ms.
        let prior_mod = (FRAME_NS + 2 - (upgraded.legacy_nanos().rem_euclid(i128::from(FRAME_NS)) as u64)) % FRAME_NS;
        let at_upgrade = expected.aligned();
        let prior_at_upgrade = (FRAME_NS + 2 - (at_upgrade.legacy_nanos().rem_euclid(i128::from(FRAME_NS)) as u64)) % FRAME_NS;
        assert_eq!(prior_at_upgrade, 41_666_666);
        let migrated = at_upgrade.migrated_legacy_offset(prior_at_upgrade).unwrap();
        assert_eq!(migrated, -8_333_334);
        assert_eq!(at_upgrade.legacy_with_offset(migrated), Some(expected));
        assert_eq!(prior_mod, 41_666_662);

        // Wrapped phase-5 positive alignment offset preserves frame carry.
        let wrapped = ServerClock { now_ms: 100_000, pending: ServerClock::phase_duration(5) };
        let wrapped_delta = wrapped.migrated_legacy_offset(8_333_329).unwrap();
        assert_eq!(wrapped_delta, 8_333_329);
        let projected = wrapped.legacy_with_offset(wrapped_delta).unwrap();
        assert_eq!((projected.now_ms, projected.pending), (100_050, Duration::from_nanos(7_999)));

        // Past the 6-day and 7.2-day drift boundaries, same-frame migration still holds.
        let day6 = ServerClock { now_ms: 520_833_500, pending: Duration::ZERO };
        let day6_delta = day6.migrated_legacy_offset(8_333_322).unwrap();
        assert_eq!(day6.legacy_with_offset(day6_delta), Some(ServerClock { now_ms: 520_833_500, pending: Duration::from_nanos(2) }));
        let day7 = ServerClock { now_ms: 625_000_000, pending: Duration::ZERO };
        let day7_delta = day7.migrated_legacy_offset(2).unwrap();
        assert_eq!(day7.legacy_with_offset(day7_delta), Some(ServerClock { now_ms: 625_000_000, pending: Duration::from_nanos(2) }));

        // Out-of-range offsets are rejected.
        let early = ServerClock { now_ms: 50, pending: Duration::ZERO };
        assert_eq!(early.migrated_legacy_offset(30_000_000), None);
        assert_eq!(early.migrated_legacy_offset(FRAME_NS), None);
        assert_eq!(early.legacy_with_offset(MAX_LEGACY_ALIGNMENT_OFFSET_NS), None);
    }

    #[test]
    fn bounded_catch_up_restores_debt_and_subframe_time_without_allocating() {
        let mut clock = ServerClock::default();
        let mut ticks = [0; 11];
        let mut n = 0;
        let mut record = |ms| {
            ticks[n] = ms;
            n += 1;
        };
        let alloc = crate::kernel_alloc::Scope::begin();
        clock.advance(Duration::from_millis(543), false, &mut record);
        assert_eq!(alloc.finish(), 0);
        assert_eq!(clock.now_ms, 400);
        assert_eq!(clock.pending, Duration::from_millis(143));
        let saved = serde_json::to_vec(&clock).unwrap();
        clock.advance(Duration::from_secs(8), true, |_| panic!("paused think"));
        assert_eq!(serde_json::to_vec(&clock).unwrap(), saved);
        clock = serde_json::from_slice(&saved).unwrap();
        clock.advance(Duration::ZERO, false, &mut record);
        clock.advance(Duration::from_millis(7), false, record);
        assert_eq!(
            ticks,
            [50, 100, 150, 200, 250, 300, 350, 400, 450, 500, 550]
        );
        assert_eq!(clock.pending, Duration::ZERO);
    }
}
