//! Loading frames for long transitions, behind `loading_screen`.
//!
//! The loads stay synchronous between their existing stage boundaries. At a boundary the
//! async load functions call `between`, which presents a World Map frame while a load
//! is active, and returns at once
//! otherwise. No frame is presented inside a stage, so a stage costs what it cost before;
//! each boundary adds one frame. Sync callers drive the same async functions through
//! `run_ready`, which never presents.
mod world_map;

use crate::{assets::Assets, ui::Ui};
use std::cell::{Cell, RefCell};
use std::{future::Future, rc::Rc};
use std::time::Instant;

/// Stage boundaries that present a frame, the same for every load kind: two in
/// `campaign::load_visit` (or two of `Restored::build`'s first stages), two more in the scene
/// and cast build, one after the level art. The sixth step is the destination's first frame,
/// so the bar never reads full while the screen still says Loading.
pub(crate) const STEPS: u32 = 6;

struct Active {
    kind: &'static str,
    destination: String,
    done: u32,
    presents: u32,
    present_ms: f64,
    started: Instant,
    art: Option<world_map::WorldMap>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
    static SUPPRESS: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.with(|v| v.get()) { return on; }
    #[cfg(feature = "vita_renderer")]
    { crate::render::vita_renderer::config().loading_screen }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}
#[cfg(test)]
thread_local! { static TEST_ENABLED: Cell<Option<bool>> = const { Cell::new(None) }; }
#[cfg(test)]
pub(crate) fn set_enabled_for_test(on: Option<bool>) { TEST_ENABLED.with(|v| v.set(on)); }

// Test seam: present() returns before drawing or swapping, so a unit test can
// drive a staged load without a window and still see the accounting.
#[cfg(test)]
thread_local! { static TEST_NO_SWAP: Cell<bool> = const { Cell::new(false) }; }
#[cfg(test)]
pub(crate) fn set_no_swap_for_test(on: bool) { TEST_NO_SWAP.with(|v| v.set(on)); }

/// Ends the active load on drop, on success and on every error path alike.
pub(crate) struct Load(());
impl Drop for Load {
    fn drop(&mut self) {
        if let Some(a) = ACTIVE.with(|a| a.borrow_mut().take()) {
            eprintln!("[lg/loading] end kind={} destination={} steps={}/{STEPS} presents={} present_ms={:.3} wall_ms={:.3}",
                a.kind, a.destination, a.done, a.presents, a.present_ms, a.started.elapsed().as_secs_f64() * 1000.);
            // Pack reads since the last phase report, then play starts without the read window.
            if !crate::startup::in_phase() {
                crate::assets::read_stats::report("loading_screen");
                crate::assets::release_read_window();
            }
        }
    }
}

/// True while a loading screen is up on this thread.
pub(crate) fn is_active() -> bool {
    ACTIVE.try_with(|a| a.try_borrow().map(|a| a.is_some()).unwrap_or(true)).unwrap_or(false)
}

/// Start a load when the key is on. A second begin while one is active keeps the first.
pub(crate) fn begin(kind: &'static str, destination: &str, assets: &mut Assets, ui: &Rc<Ui>) -> Option<Load> {
    let load = begin_counted(kind, destination)?;
    let start = Instant::now();
    match world_map::WorldMap::load(assets, destination, ui) {
        Ok(art) => {
            ACTIVE.with(|a| a.borrow_mut().as_mut().expect("load just began").art = Some(art));
            eprintln!("[lg/loading] world_map=ready destination={destination} art_ms={:.3}", start.elapsed().as_secs_f64() * 1000.);
        }
        Err(error) => eprintln!("[lg/loading] world_map=fallback destination={destination} error={error:#}"),
    }
    Some(load)
}

fn begin_counted(kind: &'static str, destination: &str) -> Option<Load> {
    if !enabled() || ACTIVE.with(|a| a.borrow().is_some()) { return None; }
    // Pack reads made during play belong to no load: report them apart from this one.
    if !crate::startup::in_phase() { crate::assets::read_stats::report("outside_load"); }
    eprintln!("[lg/loading] begin kind={kind} destination={destination}");
    ACTIVE.with(|a| *a.borrow_mut() = Some(Active {
        kind, destination: destination.into(), done: 0, presents: 0, present_ms: 0., started: Instant::now(), art: None,
    }));
    Some(Load(()))
}

#[cfg(test)]
fn active() -> bool { ACTIVE.with(|a| a.borrow().is_some()) }

/// A loading screen without art, for tests outside this module.
#[cfg(test)]
pub(crate) fn begin_for_test(kind: &'static str) -> Option<Load> {
    set_enabled_for_test(Some(true));
    let load = begin_counted(kind, "test");
    set_enabled_for_test(None);
    load
}

/// Steps done and frames presented by the active load.
#[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
pub(crate) fn counts() -> Option<(u32, u32)> {
    ACTIVE.with(|a| a.borrow().as_ref().map(|a| (a.done, a.presents)))
}

/// The same for tests, without requiring the renderer feature.
#[cfg(test)]
fn test_counts() -> Option<(u32, u32)> {
    ACTIVE.with(|a| a.borrow().as_ref().map(|a| (a.done, a.presents)))
}

fn current_step() -> Option<u32> {
    ACTIVE.with(|a| a.borrow().as_ref().map(|a| a.done))
}

/// A finished stage. Presents one frame when a load is active and nothing suppresses frames.
pub(crate) async fn between(stage: &'static str) {
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    if stage == "scene_ready" {
        crate::transition_memory::host_queue_retry_save_load();
    }
    if SUPPRESS.with(|s| s.get()) > 0 { return; }
    let Some(done) = ACTIVE.with(|a| a.borrow_mut().as_mut().map(|a| {
        a.done = (a.done + 1).min(STEPS);
        a.done
    })) else { return };
    let start = Instant::now();
    present(done, stage).await;
    let ms = start.elapsed().as_secs_f64() * 1000.;
    note_present(ms);
    eprintln!("[lg/loading] step={stage} done={done}/{STEPS} present_ms={ms:.3}");
}

/// The load's current screen, once, outside a stage boundary. The boot entry has
/// no outgoing resources to retire, so it replaces the menu with this one frame
/// instead of running a retirement sequence.
pub(crate) async fn show() {
    if SUPPRESS.with(|s| s.get()) > 0 { return; }
    let Some(done) = current_step() else { return };
    let start = Instant::now();
    present(done, "begin").await;
    let ms = start.elapsed().as_secs_f64() * 1000.;
    note_present(ms);
    eprintln!("[lg/loading] present=begin done={done}/{STEPS} present_ms={ms:.3}");
}

/// Count one frame this load presented, wherever it drew: a stage boundary, the
/// boot's step-zero screen, or a retirement sequence inside the load. The end line
/// reports every swap, not only the `between` calls.
pub(crate) fn note_present(ms: f64) {
    ACTIVE.with(|a| if let Some(a) = a.borrow_mut().as_mut() {
        a.presents += 1;
        a.present_ms += ms;
    });
}

async fn present(done: u32, stage: &str) {
    #[cfg(test)]
    if TEST_NO_SWAP.with(|v| v.get()) { return; }
    crate::frame_profile::exclude_transition_frame();
    draw_or(draw_fallback);
    #[cfg(not(target_os = "vita"))]
    if let Some(dir) = std::env::var_os("LOOKING_GLASS_LOADING_SCREEN_CAPTURE") {
        let path = std::path::Path::new(&dir).join(format!("step{done}-{stage}.png"));
        crate::viewer::save_capture(&path).expect("loading screen capture");
    }
    #[cfg(target_os = "vita")]
    let _ = (stage, done);
    macroquad::prelude::next_frame().await;
}

/// Retirement swaps show step zero before the destination is built.
pub(crate) async fn released() {
    if current_step().is_some() {
        crate::transition_memory::released_with(|| draw_or(draw_fallback)).await;
    } else {
        crate::transition_memory::released().await;
    }
}

/// The active World Map, or a plain loading notice if the pack art is unavailable.
pub(crate) fn draw_or(otherwise: impl FnOnce()) {
    use macroquad::prelude::*;
    let drawn = ACTIVE.with(|active| {
        let active = active.borrow();
        let Some(active) = active.as_ref() else { return false; };
        let Some(art) = &active.art else { return false; };
        set_default_camera();
        clear_background(BLACK);
        art.draw(active.done);
        true
    });
    if !drawn {
        otherwise();
    }
}

pub(crate) fn draw_fallback() {
    use macroquad::prelude::*;
    set_default_camera();
    clear_background(BLACK);
    let text = "Loading";
    let size = 24;
    let width = measure_text(text, None, size, 1.).width;
    draw_text(text, (screen_width() - width) * 0.5, screen_height() * 0.5, size as f32, WHITE);
}

/// Drive a load future that only awaits `between` to completion without presenting frames.
/// Sync callers (checks, headless routes, startup restores) keep their exact behaviour.
pub(crate) fn run_ready<F: Future>(future: F) -> F::Output {
    struct Release;
    impl Drop for Release { fn drop(&mut self) { SUPPRESS.with(|s| s.set(s.get() - 1)); } }
    SUPPRESS.with(|s| s.set(s.get() + 1));
    let _release = Release;
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => panic!("a load awaited something other than a suppressed stage boundary"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { set_enabled_for_test(None); set_no_swap_for_test(false); }
    }

    /// Poll a genuinely ready load future without a window. `run_ready` suppresses
    /// frames, so the accounting tests drive `between`/`show` directly instead.
    fn drain<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("a test frame awaited a real swap"),
        }
    }

    async fn staged(log: &mut Vec<u32>) -> u32 {
        for stage in ["a", "b", "c"] {
            between(stage).await;
            log.push(current_step().unwrap_or(0));
        }
        7
    }

    #[test]
    fn off_by_default_and_begin_needs_the_key() {
        let _reset = Reset;
        set_enabled_for_test(None);
        assert!(!enabled(), "the code default keeps the black release frames");
        assert!(begin_counted("chapter-or-console", "gvillage").is_none());
        assert!(!active());
        set_enabled_for_test(Some(true));
        let load = begin_counted("death-retry", "hatter1").expect("key on starts a load");
        assert!(active());
        assert!(begin_counted("native-load", "gvillage").is_none(), "nested begin keeps the outer load");
        drop(load);
        assert!(!active(), "the guard ends the load");
    }

    #[test]
    fn sync_callers_never_present_or_count_steps() {
        let _reset = Reset;
        set_enabled_for_test(Some(true));
        let mut log = Vec::new();
        assert_eq!(run_ready(staged(&mut log)), 7, "no active load: every boundary is ready");
        assert_eq!(log, [0, 0, 0]);
        let _load = begin_counted("native-load", "gvillage").unwrap();
        log.clear();
        assert_eq!(run_ready(staged(&mut log)), 7, "active load: a suppressed boundary is ready too");
        assert_eq!(log, [0, 0, 0], "suppressed boundaries do not advance the bar");
        assert_eq!(SUPPRESS.with(|s| s.get()), 0, "suppression ends with run_ready");
    }

    #[test]
    fn suppression_survives_a_panicking_load() {
        let caught = std::panic::catch_unwind(|| run_ready(async { panic!("load failed") }));
        assert!(caught.is_err());
        assert_eq!(SUPPRESS.with(|s| s.get()), 0);
    }

    #[test]
    fn a_boot_load_counts_its_step_zero_screen_and_every_stage() {
        let _reset = Reset;
        set_enabled_for_test(Some(true));
        set_no_swap_for_test(true);
        let load = begin_counted("chapter-or-console", "gvillage").expect("key on starts a load");
        drain(show());
        assert_eq!(test_counts(), Some((0, 1)), "the boot's step-zero screen");
        for stage in ["scene", "npcs", "sound", "alice", "level_art"] {
            drain(between(stage));
        }
        assert_eq!(
            test_counts(),
            Some((5, 6)),
            "one boot screen plus the five stage frames: the count the end line reports"
        );
        drop(load);
        assert_eq!(test_counts(), None);
    }

    #[test]
    fn frames_presented_outside_a_stage_are_part_of_the_load() {
        let _reset = Reset;
        set_enabled_for_test(Some(true));
        set_no_swap_for_test(true);
        let load = begin_counted("death-retry", "hatter1").unwrap();
        // A retirement sequence inside the load presents its own frames.
        note_present(3.);
        note_present(5.);
        assert_eq!(test_counts(), Some((0, 2)));
        drain(between("scene"));
        assert_eq!(test_counts(), Some((1, 3)));
        drop(load);
        note_present(7.);
        assert_eq!(test_counts(), None, "no load is open, so nothing is counted");
    }

    #[test]
    fn a_boot_screen_only_presents_when_a_load_is_open() {
        let _reset = Reset;
        set_enabled_for_test(Some(true));
        set_no_swap_for_test(true);
        drain(show());
        assert_eq!(test_counts(), None, "no `begin`, no frame");
        let _load = begin_counted("chapter-or-console", "gvillage").unwrap();
        run_ready(show());
        assert_eq!(test_counts(), Some((0, 0)), "sync callers never present");
    }

}
