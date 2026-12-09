//! Stock server frames advance on active simulation time before any display clamp.
use std::time::Duration;

use serde::{Deserialize, Serialize};

const FRAME_MS: u64 = 50;
const FRAME: Duration = Duration::from_millis(FRAME_MS);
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
    pub(crate) fn configured() -> Self {
        if crate::vita_sim::effective().ai_server_clock { Self::Server } else { Self::Step }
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

    /// Account one fixed actor step of `step` seconds. The step cadence leaves the clock
    /// untouched and thinks every step.
    pub(crate) fn think(&mut self, cadence: Cadence, step: f32) -> Think {
        match cadence {
            Cadence::Step => Think { ticks: 1, dt: step, server: false },
            Cadence::Server => {
                let mut ticks = 0;
                self.advance(Self::delivery(step), false, |_| ticks += 1);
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
mod ai_pilot_tests;
#[cfg(test)]
mod tests {
    use super::*;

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
