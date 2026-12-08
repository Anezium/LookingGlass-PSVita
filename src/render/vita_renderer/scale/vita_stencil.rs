//! Own the S8 plane omitted by deletion in the pinned VitaGL archive.
use std::{ffi::c_void, ptr::NonNull};

struct S8 {
    pointer: NonNull<c_void>,
    enqueue_free: unsafe extern "C" fn(*mut c_void),
}

impl Drop for S8 {
    fn drop(&mut self) {
        // Use the same deferred GPU-free ring as VitaGL's depth deletion.
        unsafe { (self.enqueue_free)(self.pointer.as_ptr()); }
    }
}

#[cfg(vitagl_scaled_stencil_abi)]
mod pinned {
    use super::*;

    extern "C" {
        static active_write_fb: *mut u8;
        static in_use_framebuffer: *mut u8;
        fn scene_reset();
        fn vglLazyFree(pointer: *mut c_void);
    }

    pub(in crate::render::vita_renderer::scale) struct NativeStencil {
        framebuffer: *mut u8,
        s8: Option<S8>,
    }

    impl NativeStencil {
        /// Called on the graphics owner with the candidate still bound, after the
        /// probe has had a chance to trigger the backend's lazy allocation.
        pub(in crate::render::vita_renderer::scale) unsafe fn capture() -> Self {
            let framebuffer = active_write_fb;
            // Verified against the archive hash in build.rs: glDeleteFramebuffers
            // loads depthbuffer_ptr at FBO+0x4c. The GXM surface stores depthData
            // at +4 and the separately allocated stencilData at +8 (pinned gxm.h).
            let s8 = NonNull::new(framebuffer).and_then(|fb| {
                let surface = fb.as_ptr().add(0x4c).cast::<*mut u8>().read();
                let surface = NonNull::new(surface)?;
                let pointer = surface.as_ptr().add(8).cast::<*mut c_void>().read();
                Some(S8 { pointer: NonNull::new(pointer)?, enqueue_free: vglLazyFree })
            });
            Self { framebuffer, s8 }
        }

        pub(in crate::render::vita_renderer::scale) fn allocated(&self) -> bool { self.s8.is_some() }

        pub(in crate::render::vita_renderer::scale) fn retire(&mut self) {
            // Miniquad's end_render_pass binds the default FBO but does not end
            // VitaGL's GXM scene. If it is still this FBO, leave that scene before
            // queuing its S8 storage or letting the framebuffer name be recycled.
            unsafe {
                if !self.framebuffer.is_null() && in_use_framebuffer == self.framebuffer {
                    debug_assert_ne!(active_write_fb, self.framebuffer);
                    scene_reset();
                }
            }
            drop(self.s8.take());
        }
    }
}

#[cfg(vitagl_scaled_stencil_abi)]
pub(super) use pinned::NativeStencil;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        static LIVE: Cell<usize> = const { Cell::new(0) };
        static DEFERRED: RefCell<Vec<(*mut c_void, usize)>> = const { RefCell::new(Vec::new()) };
        static FRAME: Cell<usize> = const { Cell::new(0) };
    }

    fn allocate() -> S8 {
        LIVE.set(LIVE.get() + 1);
        S8 { pointer: NonNull::from(Box::leak(Box::new(0u8))).cast(), enqueue_free: defer }
    }
    unsafe extern "C" fn defer(pointer: *mut c_void) {
        DEFERRED.with_borrow_mut(|queue| queue.push((pointer, FRAME.get() + 4)));
    }
    fn advance() {
        FRAME.set(FRAME.get() + 1);
        DEFERRED.with_borrow_mut(|queue| queue.retain(|&(pointer, deadline)| {
            if FRAME.get() < deadline { return true; }
            drop(unsafe { Box::from_raw(pointer.cast::<u8>()) });
            LIVE.set(LIVE.get() - 1);
            false
        }));
    }

    #[test]
    fn separate_s8_allocations_retire_across_twenty_map_changes() {
        let mut current = Some(allocate());
        for map in 0..20 {
            // Include an allocated-but-rejected probe and a switch to native.
            let next = (map != 10).then(allocate).filter(|_| map != 5);
            drop(std::mem::replace(&mut current, next));
            advance();
            assert!(LIVE.get() <= 5, "map {map} accumulated live S8 allocations");
        }
        for _ in 0..4 { advance(); }
        assert_eq!(LIVE.get(), 1, "only the current scaled owner remains");
        drop(current);
        for _ in 0..4 { advance(); }
        assert_eq!(LIVE.get(), 0);
    }
}
