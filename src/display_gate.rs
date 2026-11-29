//! Wait and timeout accounting shared by the Vita display gate and its host tests.
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// `cap_queue_depth: 3` looks at the last `AUTO_WINDOW` gated swaps.
pub(super) const AUTO_WINDOW: usize = 120;
/// Trip when more than this many swaps of the window waited and as many more were late (25% each).
const AUTO_TRIP_ABOVE: u16 = 30;
/// A swap that did not wait counts as late when it left the gate within this time of the previous
/// one. A longer gap is a loading step or a hitch, not a producer-bound frame.
const AUTO_LATE_MAX_US: u32 = 100_000;
const AUTO_WAITED: u8 = 1;
const AUTO_LATE: u8 = 2;

/// The window counts when the depth-3 gate tripped back to depth 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Trip {
    pub swaps: u32,
    pub waited: u16,
    pub late: u16,
}

/// The one-way trip rule of `cap_queue_depth: 3`, fed by the swapping thread only.
///
/// Depth 1 costs nothing on a display-bound map: every swap waits, and the wait replaces the
/// stall the real AddEntry has at depth 2 (D2 potears2: 480 of 481 swaps waited, none late). It
/// costs cadence when the producer straddles the capped period: fast frames wait out the previous
/// callback's sleep while slow frames arrive after it (D2/D3 centipede1: about 31% waited, 54 or
/// more of every 120 swaps late). The rule trips on that mix, once per run.
pub(super) struct AutoTrip {
    ring: [u8; AUTO_WINDOW],
    next: usize,
    waited: u16,
    late: u16,
    swaps: u32,
    last_release: u32,
    trip: Option<Trip>,
}

impl AutoTrip {
    pub(super) const fn new() -> Self {
        Self { ring: [0; AUTO_WINDOW], next: 0, waited: 0, late: 0, swaps: 0, last_release: 0, trip: None }
    }

    pub(super) fn trip(&self) -> Option<Trip> {
        self.trip
    }

    /// One gated swap: when it reached the gate, when it left (both non-zero process times), and
    /// whether it waited for a callback. Returns the counts once, on the swap that trips.
    pub(super) fn record(&mut self, arrival_us: u32, release_us: u32, waited: bool) -> Option<Trip> {
        if self.trip.is_some() {
            return None;
        }
        let since = if self.last_release == 0 { u32::MAX } else { arrival_us.wrapping_sub(self.last_release) };
        self.last_release = release_us;
        let flags = if waited { AUTO_WAITED } else if since <= AUTO_LATE_MAX_US { AUTO_LATE } else { 0 };
        let old = core::mem::replace(&mut self.ring[self.next], flags);
        self.next = (self.next + 1) % AUTO_WINDOW;
        self.waited = self.waited + u16::from(flags & AUTO_WAITED != 0) - u16::from(old & AUTO_WAITED != 0);
        self.late = self.late + u16::from(flags & AUTO_LATE != 0) - u16::from(old & AUTO_LATE != 0);
        self.swaps = self.swaps.wrapping_add(1);
        if self.waited > AUTO_TRIP_ABOVE && self.late > AUTO_TRIP_ABOVE {
            self.trip = Some(Trip { swaps: self.swaps, waited: self.waited, late: self.late });
        }
        self.trip
    }
}

const GATE_TIMEOUT_US: u32 = 100_000;
const GATE_TIMEOUTS_TO_DISABLE: u32 = 3;
const SCE_KERNEL_ERROR_WAIT_TIMEOUT: i32 = 0x8002_8005_u32 as i32;

pub(super) struct Timeouts {
    total: AtomicU32,
    consecutive: AtomicU32,
}

impl Timeouts {
    pub(super) const fn new() -> Self {
        Self {
            total: AtomicU32::new(0),
            consecutive: AtomicU32::new(0),
        }
    }

    pub(super) fn total(&self) -> u32 {
        self.total.load(Relaxed)
    }

    /// Record each swap on the swapping thread. Returns true when the gate should turn off.
    pub(super) fn record(&self, timed_out: bool) -> bool {
        if timed_out {
            self.total.fetch_add(1, Relaxed);
            self.consecutive.fetch_add(1, Relaxed) + 1 >= GATE_TIMEOUTS_TO_DISABLE
        } else {
            self.consecutive.store(0, Relaxed);
            false
        }
    }
}

/// Ok(true) means the deadline expired with a callback still pending. Err is a kernel failure.
pub(super) fn wait_for_callbacks(
    mut pending: impl FnMut() -> u32,
    mut elapsed_us: impl FnMut() -> u32,
    mut wait: impl FnMut(u32) -> i32,
) -> Result<bool, i32> {
    loop {
        // The wrapping difference is negative if completion has passed the target.
        // Re-check after every wakeup, including a kernel timeout, before testing the deadline.
        if (pending() as i32) <= 0 {
            return Ok(false);
        }
        let elapsed = elapsed_us();
        if elapsed >= GATE_TIMEOUT_US {
            return Ok(true);
        }
        let result = wait(GATE_TIMEOUT_US - elapsed);
        if result < 0 && result != SCE_KERNEL_ERROR_WAIT_TIMEOUT {
            return Err(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD_US: u32 = 33_367;

    /// Feed (work before the gate, wait at the gate) pairs; returns the trip and its swap index.
    fn feed(auto: &mut AutoTrip, swaps: impl IntoIterator<Item = (u32, u32)>) -> Option<(usize, Trip)> {
        let mut clock = 1_000_000u32;
        let mut first = None;
        for (index, (work, wait)) in swaps.into_iter().enumerate() {
            let arrival = clock + work;
            clock = arrival + wait;
            if let Some(trip) = auto.record(arrival, clock, wait > 0) {
                first.get_or_insert((index, trip));
            }
        }
        first
    }

    #[test]
    fn display_bound_trace_never_trips() {
        // potears2 C (D2 arms 44, 45, 52): frame ~30.3 ms, a 3-8 ms wait on every swap, up to 14 ms.
        let mut auto = AutoTrip::new();
        let trace = (0..3000u32).map(|i| (PERIOD_US - 3_000 - i % 5 * 1_000, 3_000 + i % 5 * 1_000 + i % 97 * 50));
        assert_eq!(feed(&mut auto, trace), None);
        // One unwaited swap in 481 (the arms' worst window).
        assert_eq!(feed(&mut auto, (0..120).map(|i| if i == 60 { (34_000, 0) } else { (30_000, 3_000) })), None);
    }

    #[test]
    fn producer_bound_trace_without_waits_never_trips() {
        // centipede1 B-like timing with no wait at the gate: nothing to give back.
        let mut auto = AutoTrip::new();
        assert_eq!(feed(&mut auto, (0..1000u32).map(|i| (35_000 + i % 7 * 1_000, 0))), None);
    }

    #[test]
    fn mixed_trace_trips_once_on_the_thirty_first_of_each() {
        // centipede1 C: one fast frame that waits, then two late ones.
        let mut auto = AutoTrip::new();
        let trace = (0..600u32).map(|i| if i % 3 == 0 { (25_000, 8_000) } else { (38_000, 0) });
        let (index, trip) = feed(&mut auto, trace).expect("mixed trace tripped");
        assert_eq!((index, trip), (90, Trip { swaps: 91, waited: 31, late: 60 }));
        // One way: the rule stays tripped and returns nothing more.
        assert_eq!(auto.record(1, 2, true), None);
        assert_eq!(auto.trip(), Some(trip));
    }

    #[test]
    fn thresholds_are_strict_and_the_window_forgets() {
        const WAITED: (u32, u32) = (20_000, 10_000);
        const LATE: (u32, u32) = (99_000, 0); // just under the 100 ms limit
        const NEUTRAL: (u32, u32) = (101_000, 0); // a loading step or a hitch
        let run = |parts: &[((u32, u32), usize)]| parts.iter().flat_map(|&(swap, n)| std::iter::repeat_n(swap, n)).collect::<Vec<_>>();

        // Exactly 30 of each in one window: no trip.
        let mut auto = AutoTrip::new();
        assert_eq!(feed(&mut auto, run(&[(WAITED, 30), (LATE, 30), (NEUTRAL, 60)])), None);

        // 30 waited and 31 late, then the 31st wait trips.
        let mut auto = AutoTrip::new();
        let (index, trip) = feed(&mut auto, run(&[(WAITED, 30), (LATE, 31), (WAITED, 1)])).expect("tripped");
        assert_eq!((index, trip), (61, Trip { swaps: 62, waited: 31, late: 31 }));

        // Waits that left the 120-swap window no longer count.
        let mut auto = AutoTrip::new();
        assert_eq!(feed(&mut auto, run(&[(WAITED, 31), (NEUTRAL, 120), (LATE, 31)])), None);
    }

    #[test]
    fn loading_steps_between_waits_do_not_trip() {
        // A few slow loading swaps (over 100 ms each) among display-bound swaps.
        let mut auto = AutoTrip::new();
        let trace = (0..2000u32).map(|i| if i % 20 == 0 { (400_000, 0) } else { (30_000, 3_500) });
        assert_eq!(feed(&mut auto, trace), None);
    }

    #[test]
    fn swaps_without_a_wait_break_the_timeout_streak() {
        let timeouts = Timeouts::new();
        for _ in 0..3 {
            assert!(!timeouts.record(true));
            assert!(!timeouts.record(false));
        }
        assert_eq!(timeouts.total(), 3);
        assert!(!timeouts.record(true));
        assert!(!timeouts.record(true));
        assert!(timeouts.record(true));
        assert_eq!(timeouts.total(), 6);
    }

    #[test]
    fn semaphore_failure_is_distinct_from_timeout() {
        let error = 0x8002_8100_u32 as i32;
        assert_eq!(wait_for_callbacks(|| 1, || 0, |_| error), Err(error));

        let mut elapsed = [0, GATE_TIMEOUT_US].into_iter();
        assert_eq!(
            wait_for_callbacks(|| 1, || elapsed.next().unwrap(), |left| {
                assert_eq!(left, GATE_TIMEOUT_US);
                SCE_KERNEL_ERROR_WAIT_TIMEOUT
            }),
            Ok(true)
        );
    }

    #[test]
    fn completion_past_target_after_wakeup_exits_without_timeout() {
        let mut pending = [1, u32::MAX].into_iter();
        let mut wait_calls = 0;
        let result = wait_for_callbacks(|| pending.next().unwrap(), || 0, |_| {
            wait_calls += 1;
            SCE_KERNEL_ERROR_WAIT_TIMEOUT
        });
        assert_eq!(result, Ok(false));
        assert_eq!(wait_calls, 1);
    }
}
