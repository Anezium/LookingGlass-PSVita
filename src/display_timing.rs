//! Match measured owner swaps to vitaGL's FIFO display queue.
//!
//! `cap_queue_depth: 1` under the 30 fps cap also gates the queue: before the real AddEntry, a
//! swap waits until every earlier entry has returned from its display callback, so at most one
//! finished frame waits for the display. vitaGL's callback ends with the capped vblank wait
//! (`gxm.c:266-270`), whose wrapper calls `callback_returned`. A wait is bounded by
//! `GATE_TIMEOUT_US`. The gate fails open, off for the rest of the run, on a vsync interval
//! other than 1 (no wait, so no signal), any kernel or GXM error, counts out of step, or three
//! timeouts in a row.
//!
//! `cap_queue_depth: 3` starts at depth 1 and trips to depth 2 once per run through the same
//! fail-open path (reason `auto`) when `AutoTrip` sees the producer straddle the capped period.
use crate::display_gate::{wait_for_callbacks, AutoTrip, Timeouts, AUTO_FLIPS_DEFAULT, AUTO_WINDOW};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::{Acquire, Relaxed, Release}};

const SLOT_COUNT: usize = 16;
const NEXT_FRAME: i32 = 1;

const GATE_STATE_ON: u32 = 0x100;
const GATE_STATE_TIMEOUT: u32 = 0x200;
const SCE_KERNEL_ERROR_SEMA_OVF: i32 = 0x8002_8103_u32 as i32;

/// Why the gate turned itself off. Reason codes fit below GATE_ON.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Off {
    Vsync = 1,
    Sema,
    AddEntry,
    Wait,
    Signal,
    Counts,
    Timeouts,
    Auto,
}

fn off_name(code: u32) -> Option<&'static str> {
    Some(match code {
        1 => "vsync_interval", 2 => "sema", 3 => "add_entry", 4 => "wait_error", 5 => "signal_error",
        6 => "counts", 7 => "timeouts", 8 => "auto", _ => return None,
    })
}

struct Slot {
    ticket: AtomicU32,
    scheduled: AtomicU32,
    // Written and read by the swapping thread only.
    gate_wait_us: AtomicU32,
    add_entry_us: AtomicU32,
    gate_state: AtomicU32,
}

/// What the display side recorded for one measured swap.
#[derive(Clone, Copy)]
pub(crate) struct Displayed {
    pub scheduled_us: u32,
    pub add_entry_us: u32,
    pub gate_wait_us: u32,
    /// Earlier entries still queued or in their callback when the swap reached the gate; None with the gate off.
    pub gate_pending: Option<u32>,
    pub gate_timeout: bool,
}

/// Whole-run gate counters, menus and loading included.
pub(crate) struct GateStats {
    /// The configured depth: 1, or 3 for the adaptive gate.
    pub depth: u8,
    pub submitted: u32,
    pub completed: u32,
    pub waits: u32,
    pub timeouts: u32,
    pub max_wait_us: u32,
    pub off: Option<&'static str>,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);
static SUBMITTED: AtomicU32 = AtomicU32::new(0);
static DISPLAYED: AtomicU32 = AtomicU32::new(0);
static STAMPS: [Slot; SLOT_COUNT] = [const {
    Slot {
        ticket: AtomicU32::new(0), scheduled: AtomicU32::new(0), gate_wait_us: AtomicU32::new(0),
        add_entry_us: AtomicU32::new(0), gate_state: AtomicU32::new(0),
    }
}; SLOT_COUNT];

// Zero means unused. A bare Off reason has already been logged. Only active and
// unlogged states are >= GATE_ON, so depth 2 can bypass the gate with one load.
const GATE_ON: u32 = 0x100;
/// Depth 3: on, and the swapping thread feeds the trip rule.
const GATE_AUTO: u32 = 0x101;
const GATE_OFF_UNLOGGED: u32 = 0x200;
static GATE: AtomicU32 = AtomicU32::new(0);
static GATE_SEMA: AtomicI32 = AtomicI32::new(-1);
static DISPLAY_THREAD: AtomicI32 = AtomicI32::new(0);
/// Entries offered to the real AddEntry while the gate is on, the current one included, and
/// display callbacks that returned. An entry passes once `COMPLETED >= GATE_SUBMITTED - 1`.
static GATE_SUBMITTED: AtomicU32 = AtomicU32::new(0);
static COMPLETED: AtomicU32 = AtomicU32::new(0);
static WAITS: AtomicU32 = AtomicU32::new(0);
static TIMEOUTS: Timeouts = Timeouts::new();
static MAX_WAIT_US: AtomicU32 = AtomicU32::new(0);
static AUTO_CONFIGURED: AtomicBool = AtomicBool::new(false);
static AUTO: SwapThread<AutoTrip> = SwapThread(core::cell::UnsafeCell::new(AutoTrip::new(AUTO_FLIPS_DEFAULT)));

/// State only the swapping thread touches (`gate_wait` and `log_off`, both under AddEntry).
struct SwapThread<T>(core::cell::UnsafeCell<T>);
unsafe impl<T> Sync for SwapThread<T> {}

#[inline]
fn is_on(gate: u32) -> bool {
    gate == GATE_ON || gate == GATE_AUTO
}

type Void = core::ffi::c_void;
extern "C" {
    /// vitaGL `vgl.c:112`: the display callback waits for vblanks only while this is non-zero (`gxm.c:269`).
    static vsync_interval: u32;
    fn sceKernelGetProcessTimeLow() -> u32;
    fn sceGxmDisplayQueueFinish() -> i32;
    fn __real_sceGxmDisplayQueueAddEntry(old: *mut Void, new: *mut Void, data: *const Void) -> i32;
    fn __real_sceDisplaySetFrameBuf(buf: *const Void, sync: i32) -> i32;
    fn sceKernelGetThreadId() -> i32;
    fn sceKernelCreateSema(name: *const u8, attr: u32, init: i32, max: i32, option: *const Void) -> i32;
    fn sceKernelWaitSema(id: i32, signal: i32, timeout: *mut u32) -> i32;
    fn sceKernelSignalSema(id: i32, signal: i32) -> i32;
}

pub(crate) fn enable() {
    ENABLED.store(true, Release);
}

/// Before vglInit, so the counts start with the first display entry. Fails open without a semaphore.
/// `auto_flips` selects depth 3 with that `cap_queue_auto_flips`; None is depth 1.
pub(crate) fn enable_gate(auto_flips: Option<u32>) -> i32 {
    let id = unsafe { sceKernelCreateSema(b"lg-cap-queue\0".as_ptr(), 0, 0, 1, core::ptr::null()) };
    let auto = auto_flips.is_some();
    AUTO_CONFIGURED.store(auto, Relaxed);
    if let Some(flips) = auto_flips {
        // On the game thread before vglInit: no swap has reached the gate yet.
        unsafe { (*AUTO.0.get()).set_min_flips(flips) };
    }
    if id >= 0 {
        GATE_SEMA.store(id, Relaxed);
        GATE.store(if auto { GATE_AUTO } else { GATE_ON }, Release);
    } else {
        // No callbacks can run yet. Publish the failure even though the gate never came on.
        GATE.store(GATE_OFF_UNLOGGED | Off::Sema as u32, Release);
        log_off();
    }
    id
}

/// Fail open: the queue keeps vitaGL's two pending entries from here on. Any thread.
fn disable(reason: Off) {
    // Publish the first reason in the same transition that turns the gate off.
    let off = GATE_OFF_UNLOGGED | reason as u32;
    if GATE.compare_exchange(GATE_ON, off, Release, Relaxed).is_err() {
        let _ = GATE.compare_exchange(GATE_AUTO, off, Release, Relaxed);
    }
}

/// The first time the swapping thread sees the gate off, it logs why (never the display thread).
fn log_off() {
    let gate = GATE.load(Acquire);
    if gate & GATE_OFF_UNLOGGED != 0 {
        let code = gate & !GATE_OFF_UNLOGGED;
        // Only the swapping thread logs, and disable() can only replace GATE_ON or GATE_AUTO.
        GATE.store(code, Release);
        if let Some(reason) = off_name(code) {
            // Swapping thread only, like gate_wait. One println keeps the record whole.
            let trip = (code == Off::Auto as u32).then(|| unsafe { (*AUTO.0.get()).trip() }).flatten();
            let counts = trip.map_or(String::new(), |trip| format!(
                " window={AUTO_WINDOW} swaps={} waited={} late={} flips={} recent_flips={} waits={} max_wait_us={}",
                trip.swaps, trip.waited, trip.late, trip.flips, trip.recent_flips, WAITS.load(Relaxed), MAX_WAIT_US.load(Relaxed)));
            println!("[lg/display] cap_queue_gate off reason={reason} submitted={} completed={}{counts}",
                GATE_SUBMITTED.load(Relaxed), COMPLETED.load(Relaxed));
        }
    }
}

pub(crate) fn gate_stats() -> Option<GateStats> {
    let gate = GATE.load(Acquire);
    let off = off_name(gate & !GATE_OFF_UNLOGGED);
    (gate != 0).then(|| GateStats {
        depth: if AUTO_CONFIGURED.load(Relaxed) { 3 } else { 1 },
        submitted: GATE_SUBMITTED.load(Relaxed),
        completed: COMPLETED.load(Relaxed),
        waits: WAITS.load(Relaxed),
        timeouts: TIMEOUTS.total(),
        max_wait_us: MAX_WAIT_US.load(Relaxed),
        off,
    })
}

/// From the capped vblank wait wrapper, after the real wait: the display callback is returning.
#[inline]
pub(crate) fn callback_returned() {
    if !is_on(GATE.load(Relaxed)) || unsafe { sceKernelGetThreadId() } != DISPLAY_THREAD.load(Relaxed) {
        return;
    }
    // Count first, then signal: a waiter woken by this signal, or by its own timeout, sees the count.
    COMPLETED.fetch_add(1, Release);
    // Max count 1: a signal nobody waits for stays as one spare wakeup, which the waiter re-checks.
    let result = unsafe { sceKernelSignalSema(GATE_SEMA.load(Relaxed), 1) };
    if result < 0 && result != SCE_KERNEL_ERROR_SEMA_OVF {
        disable(Off::Signal);
    }
}

/// Earlier entries not yet back from their callback, for the entry numbered `submitted`.
fn pending(submitted: u32) -> u32 {
    submitted.wrapping_sub(1).wrapping_sub(COMPLETED.load(Acquire))
}

/// Depth 3 only: feed the trip rule and turn the gate off on a trip. Swapping thread only.
unsafe fn auto_record(arrival: u32, release: u32, waited: bool) {
    if (*AUTO.0.get()).record(arrival, release, waited).is_some() {
        disable(Off::Auto);
    }
}

/// Number this entry, then wait until `completed >= submitted - 1`. Returns (waited us, pending, timed out).
/// `AUTO` is a const so that depth 1 compiles to the same code as before depth 3 existed.
unsafe fn gate_wait<const AUTO: bool>() -> (u32, u32, bool) {
    let submitted = GATE_SUBMITTED.fetch_add(1, Relaxed).wrapping_add(1);
    if core::ptr::read_volatile(core::ptr::addr_of!(vsync_interval)) != 1 {
        disable(Off::Vsync);
        return (0, pending(submitted), false);
    }
    let arrival = if AUTO { now() } else { 0 };
    let before = pending(submitted);
    if before == 0 {
        TIMEOUTS.record(false);
        if AUTO {
            auto_record(arrival, arrival, false);
        }
        return (0, 0, false);
    }
    if before > 2 {
        // vitaGL never has more than two entries pending, so the counts are out of step.
        disable(Off::Counts);
        return (0, before, false);
    }
    let start = if AUTO { arrival } else { now() };
    let sema = GATE_SEMA.load(Relaxed);
    let timed_out = wait_for_callbacks(
        || pending(submitted),
        || now().wrapping_sub(start),
        |mut left| sceKernelWaitSema(sema, 1, &mut left),
    ).unwrap_or_else(|_| {
        disable(Off::Wait);
        false
    });
    let waited = now().wrapping_sub(start);
    WAITS.fetch_add(1, Relaxed);
    MAX_WAIT_US.fetch_max(waited, Relaxed);
    if TIMEOUTS.record(timed_out) {
        disable(Off::Timeouts);
    }
    if AUTO {
        auto_record(arrival, start.wrapping_add(waited), true);
    }
    (waited, before, timed_out)
}

fn now() -> u32 {
    unsafe { sceKernelGetProcessTimeLow() }.max(1)
}

pub(crate) fn input() -> Option<u32> {
    ENABLED.load(Acquire).then(now)
}

fn slot(ticket: u32) -> &'static Slot {
    &STAMPS[ticket as usize % SLOT_COUNT]
}

pub(crate) fn arm() -> Option<u32> {
    let ticket = SUBMITTED.load(Relaxed).wrapping_add(1);
    let slot = slot(ticket);
    if ticket == 0 || slot.ticket.load(Acquire) != 0 || FAILED.load(Relaxed) {
        return None;
    }
    slot.scheduled.store(0, Relaxed);
    slot.gate_wait_us.store(0, Relaxed);
    slot.add_entry_us.store(0, Relaxed);
    slot.gate_state.store(0, Relaxed);
    slot.ticket.store(ticket, Release);
    Some(ticket)
}

pub(crate) fn submitted(ticket: u32) -> bool {
    SUBMITTED.load(Relaxed) == ticket
}

pub(crate) fn take(ticket: u32) -> Option<Displayed> {
    let slot = slot(ticket);
    let time = slot.scheduled.load(Acquire);
    if time == 0 {
        return None;
    }
    let state = slot.gate_state.load(Relaxed);
    let displayed = Displayed {
        scheduled_us: time,
        add_entry_us: slot.add_entry_us.load(Relaxed),
        gate_wait_us: slot.gate_wait_us.load(Relaxed),
        gate_pending: (state & GATE_STATE_ON != 0).then_some(state & 0xff),
        gate_timeout: state & GATE_STATE_TIMEOUT != 0,
    };
    cancel(ticket);
    Some(displayed)
}

pub(crate) fn cancel(ticket: u32) {
    slot(ticket).ticket.store(0, Release);
}

pub(crate) fn finish() -> bool {
    (unsafe { sceGxmDisplayQueueFinish() } >= 0) && !FAILED.load(Relaxed)
}

#[no_mangle]
pub unsafe extern "C" fn __wrap_sceGxmDisplayQueueAddEntry(
    old: *mut Void, new: *mut Void, data: *const Void,
) -> i32 {
    let enabled = ENABLED.load(Acquire);
    // The gate keys on CAP_30 and cap_queue_depth alone (enable_gate), not on the timing trace.
    let gate = GATE.load(Acquire);
    if !enabled && gate < GATE_ON {
        return __real_sceGxmDisplayQueueAddEntry(old, new, data);
    }
    let gated = is_on(gate);
    // Gate before the real AddEntry, which then finds at most one entry pending.
    let (wait_us, pending, timed_out) = match gate {
        GATE_ON => gate_wait::<false>(),
        GATE_AUTO => gate_wait::<true>(),
        _ => (0, 0, false),
    };
    // Include swaps outside the viewer's measurement window, including loading.
    let ticket = if enabled { SUBMITTED.fetch_add(1, Relaxed).wrapping_add(1) } else { 0 };
    let enter = if enabled { now() } else { 0 };
    let result = __real_sceGxmDisplayQueueAddEntry(old, new, data);
    if gated && result < 0 {
        disable(Off::AddEntry);
    }
    log_off();
    if enabled {
        let add_us = now().wrapping_sub(enter);
        let slot = slot(ticket);
        if slot.ticket.load(Acquire) == ticket {
            slot.gate_wait_us.store(wait_us, Relaxed);
            slot.add_entry_us.store(add_us, Relaxed);
            let state = if gated {
                GATE_STATE_ON | pending.min(0xff) | if timed_out { GATE_STATE_TIMEOUT } else { 0 }
            } else { 0 };
            slot.gate_state.store(state, Relaxed);
        }
        if result < 0 {
            FAILED.store(true, Relaxed);
        }
    }
    result
}

#[no_mangle]
pub unsafe extern "C" fn __wrap_sceDisplaySetFrameBuf(buf: *const Void, sync: i32) -> i32 {
    let result = __real_sceDisplaySetFrameBuf(buf, sync);
    if sync == NEXT_FRAME && is_on(GATE.load(Relaxed)) {
        DISPLAY_THREAD.store(sceKernelGetThreadId(), Relaxed);
    }
    // vitaGL calls NEXTFRAME once per display queue entry, before waiting.
    if sync == NEXT_FRAME && ENABLED.load(Acquire) && !FAILED.load(Relaxed) {
        let ticket = DISPLAYED.fetch_add(1, Relaxed).wrapping_add(1);
        let slot = slot(ticket);
        if result < 0 {
            FAILED.store(true, Relaxed);
        } else if slot.ticket.load(Acquire) == ticket {
            slot.scheduled.store(now(), Release);
        }
    }
    result
}
