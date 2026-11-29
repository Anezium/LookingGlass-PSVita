//! `actor_fogfree_gpu_gate`: take the fog-free actor route only on frames that follow a
//! GPU-bound frame.
//!
//! The fog-free twins save fragment work and nothing else. On a CPU-bound frame their admission
//! scan and the twin/base program switches only add render time (I19: garden3 before its hot
//! window, qlair). The signal is the time the game thread spent inside `sceGxmEndScene` during
//! the previous frame, which the release wrapper in `gpu_timing.rs` sums; that call is where the
//! game thread waits for the GPU. A closed gate makes the frame draw as with
//! `actor_fogfree_route` off. Both routes are exact, so the gate moves time and not pixels.
//!
//! The gate opens on the first frame whose wait reaches `enter_ms`. It closes after `hold`
//! consecutive frames at or under `exit_ms`; any frame above `exit_ms` restarts that count.
//! So once open it stays open for at least `hold` frames.
//!
//! The host has no meaningful EndScene wait: there the gate stays closed unless
//! `LOOKING_GLASS_FOGFREE_GATE` forces it (`open`, `closed`, or `toggle:N`, which starts
//! closed and flips every N frames).

use std::cell::Cell;

/// The hysteresis state machine, separate from its inputs so it can be tested.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gate { open: bool, low: u32 }

impl Gate {
    /// Feeds one frame's EndScene wait and returns whether the next frame routes.
    pub(crate) fn step(&mut self, wait_ms: f32, enter_ms: f32, exit_ms: f32, hold: u32) -> bool {
        if self.open {
            if wait_ms > exit_ms {
                self.low = 0;
            } else {
                self.low += 1;
                if self.low >= hold { *self = Self::default(); }
            }
        } else if wait_ms >= enter_ms {
            *self = Self { open: true, low: 0 };
        }
        self.open
    }
    pub(crate) fn is_open(self) -> bool { self.open }
}

#[derive(Clone, Copy, Default)]
struct State {
    gate: Gate,
    /// The EndScene running total in microseconds at the previous frame start.
    last_end_us: Option<u32>,
    #[cfg(not(target_os = "vita"))]
    frames: u64,
}

thread_local! { static STATE: Cell<State> = Cell::new(State::default()); }

#[cfg(not(target_os = "vita"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Forced { Open, Closed, Toggle(u64) }

#[cfg(not(target_os = "vita"))]
fn parse_forced(text: &str) -> Option<Forced> {
    match text {
        "open" => Some(Forced::Open),
        "closed" => Some(Forced::Closed),
        _ => text.strip_prefix("toggle:").and_then(|n| n.parse().ok()).filter(|n| *n > 0).map(Forced::Toggle),
    }
}

#[cfg(not(target_os = "vita"))]
fn forced() -> Option<Forced> {
    static FORCED: std::sync::OnceLock<Option<Forced>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| {
        let text = std::env::var("LOOKING_GLASS_FOGFREE_GATE").ok()?;
        let parsed = parse_forced(&text);
        assert!(parsed.is_some(), "LOOKING_GLASS_FOGFREE_GATE must be open, closed or toggle:N, not {text:?}");
        parsed
    })
}

/// The EndScene running total in microseconds, or None while nothing sums it.
fn end_us() -> Option<u32> {
    #[cfg(target_os = "vita")]
    { crate::gpu_timing::spike_peek().map(|[_, end, _]| end) }
    #[cfg(not(target_os = "vita"))]
    { None }
}

fn enabled() -> bool {
    let c = crate::render::vita_renderer::config();
    c.actor_fogfree_route && c.actor_fogfree_gpu_gate
}

/// Top of each viewer frame, after `spike_log::begin_frame` so the spike line of a frame shows
/// the gate state that frame used. Decides the gate for the frame that starts now.
pub(crate) fn frame() {
    if !enabled() { return; }
    let c = crate::render::vita_renderer::config();
    let mut s = STATE.with(Cell::get);
    #[cfg(not(target_os = "vita"))]
    let forced = forced();
    #[cfg(target_os = "vita")]
    let forced = None::<()>;
    if let Some(_f) = forced {
        #[cfg(not(target_os = "vita"))]
        {
            let open = match _f { Forced::Open => true, Forced::Closed => false, Forced::Toggle(n) => s.frames / n % 2 == 1 };
            s.gate = Gate { open, low: 0 };
            s.frames += 1;
        }
    } else {
        // The EndScene wrapper sums its time only once this flag is set (two timer reads per scene).
        #[cfg(target_os = "vita")]
        crate::gpu_timing::spike_enable();
        // No total (a survey window owns the wrappers): keep the current state.
        if let Some(now) = end_us() {
            if let Some(last) = s.last_end_us {
                let wait_ms = now.wrapping_sub(last) as f32 / 1000.;
                s.gate.step(wait_ms, c.actor_fogfree_gate_enter_ms, c.actor_fogfree_gate_exit_ms,
                    c.actor_fogfree_gate_hold_frames);
            }
            s.last_end_us = Some(now);
        }
    }
    STATE.with(|cell| cell.set(s));
    if c.spike_log_ms > 0. { crate::spike_log::actor_fog_free_gate(s.gate.is_open()); }
}

/// Whether this frame may take the fog-free route. Always true with the gate key off.
pub(crate) fn open() -> bool {
    !crate::render::vita_renderer::config().actor_fogfree_gpu_gate || STATE.with(Cell::get).gate.is_open()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(waits: &[f32], enter: f32, exit: f32, hold: u32) -> Vec<bool> {
        let mut g = Gate::default();
        waits.iter().map(|w| g.step(*w, enter, exit, hold)).collect()
    }

    #[test]
    fn starts_closed_and_opens_on_the_first_wait_at_the_enter_threshold() {
        assert!(!Gate::default().is_open());
        assert_eq!(run(&[0.3, 1.99, 2.0], 2., 1., 30), [false, false, true]);
        assert_eq!(run(&[0.3, 40.], 2., 1., 30), [false, true]);
    }

    #[test]
    fn waits_between_the_thresholds_neither_open_nor_close() {
        assert_eq!(run(&[1.5; 5], 2., 1., 2), [false; 5]);
        let mut waits = vec![3.0];
        waits.extend([1.5; 50]);
        assert!(run(&waits, 2., 1., 2).iter().all(|o| *o));
    }

    #[test]
    fn closes_only_after_hold_consecutive_low_frames() {
        let waits = [5., 0.3, 0.3, 0.3, 0.3];
        assert_eq!(run(&waits, 2., 1., 3), [true, true, true, false, false]);
        // The exit threshold itself counts as low.
        assert_eq!(run(&[5., 1.0], 2., 1., 1), [true, false]);
    }

    #[test]
    fn a_frame_above_exit_restarts_the_low_count() {
        let waits = [5., 0.3, 0.3, 1.2, 0.3, 0.3, 0.3];
        assert_eq!(run(&waits, 2., 1., 3), [true, true, true, true, true, true, false]);
    }

    #[test]
    fn hold_is_a_minimum_open_time_and_reopening_is_immediate() {
        let mut waits = vec![2.5];
        waits.extend([0.3; 30]);
        waits.push(2.5);
        let states = run(&waits, 2., 1., 30);
        assert!(states[..30].iter().all(|o| *o));
        assert!(!states[30]);
        assert!(states[31]);
    }

    #[test]
    fn hold_zero_closes_on_the_first_low_frame() {
        assert_eq!(run(&[5., 0.3], 2., 1., 0), [true, false]);
    }

    #[test]
    fn device_traces_open_in_the_hot_window_only() {
        // D2 arm 17 (route off) frames 540-562: the gate opens after frame 548 (3.16 ms).
        let onset = [0.34, 0.44, 0.41, 0.34, 0.31, 0.32, 0.99, 1.09, 3.16, 1.82, 2.75, 4.90];
        let states = run(&onset, 2., 1., 30);
        assert_eq!(states.iter().position(|o| *o), Some(8));
        // D2 arm 18 (route on) frames 551-562 stay above exit often enough to hold.
        let mut waits = vec![3.16];
        waits.extend([0.89, 3.09, 4.05, 3.31, 1.51, 3.66, 3.00, 3.27, 5.01, 1.36, 1.42, 1.46]);
        // Then the hot window ends (frame 633) and the gate closes 30 frames later.
        waits.extend([0.32; 31]);
        let states = run(&waits, 2., 1., 30);
        assert!(states[..42].iter().all(|o| *o));
        assert!(!states[42]);
        // Pre-hot and qlair: every frame 0.3-0.8 ms keeps it closed.
        assert!(run(&[0.31, 0.58, 0.8, 0.45, 0.33], 2., 1., 30).iter().all(|o| !*o));
    }

    #[test]
    fn host_override_parses_strictly() {
        assert_eq!(parse_forced("open"), Some(Forced::Open));
        assert_eq!(parse_forced("closed"), Some(Forced::Closed));
        assert_eq!(parse_forced("toggle:7"), Some(Forced::Toggle(7)));
        for bad in ["", "on", "toggle:", "toggle:0", "toggle:-1", "Open"] {
            assert_eq!(parse_forced(bad), None, "{bad}");
        }
    }
}
