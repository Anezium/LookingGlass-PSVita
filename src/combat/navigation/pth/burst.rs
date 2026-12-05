//! Host-test counters for one batch of synchronous path searches.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Work {
    pub routes: usize,
    pub pops: usize,
    pub edge_checks: usize,
    /// Edge checks answered from the open route scope without a sweep.
    pub memo_hits: usize,
    pub attachment_checks: usize,
    pub sweeps: u64,
    pub route_allocations: u64,
    pub cost_len: usize,
    pub parent_len: usize,
    pub queue_peak: usize,
    pub queue_capacity: usize,
}

thread_local! { static WORK: Cell<Work> = Cell::default(); }

pub(crate) fn take() -> Work {
    WORK.take()
}

pub(crate) fn peek() -> Work {
    WORK.get()
}

pub(super) fn record(update: impl FnOnce(&mut Work)) {
    let mut work = WORK.get();
    update(&mut work);
    WORK.set(work);
}

pub(super) fn queue(len: usize, capacity: usize) {
    record(|w| {
        w.queue_peak = w.queue_peak.max(len);
        w.queue_capacity = w.queue_capacity.max(capacity);
    });
}

pub(super) struct RouteCount {
    sweeps: u64,
    #[cfg(not(target_os = "vita"))]
    allocations: u64,
}

impl RouteCount {
    pub(super) fn begin() -> Self {
        Self {
            sweeps: crate::collision::TEST_SWEEPS.get(),
            #[cfg(not(target_os = "vita"))]
            allocations: crate::kernel_alloc::Scope::calls_so_far(),
        }
    }
}

impl Drop for RouteCount {
    fn drop(&mut self) {
        record(|w| {
            w.sweeps += crate::collision::TEST_SWEEPS.get() - self.sweeps;
            #[cfg(not(target_os = "vita"))]
            {
                w.route_allocations +=
                    crate::kernel_alloc::Scope::calls_so_far() - self.allocations;
            }
        });
    }
}
