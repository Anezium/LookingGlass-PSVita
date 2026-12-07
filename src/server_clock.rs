//! Stock server frames advance on active simulation time before any display clamp.
use std::time::Duration;

use serde::{Deserialize, Serialize};

const FRAME_MS: u64 = 50;
const FRAME: Duration = Duration::from_millis(FRAME_MS);
// Limit work per delivery. Outstanding whole frames stay in the save alongside
// the sub-frame remainder and drain in timestamp order on later active calls.
const MAX_FRAMES_PER_DELIVERY: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServerClock {
    now_ms: u64,
    pending: Duration,
}

impl ServerClock {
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
