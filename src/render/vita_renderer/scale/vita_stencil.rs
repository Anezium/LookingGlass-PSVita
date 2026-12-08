//! Own the S8 plane omitted by deletion in the pinned VitaGL archive.
use std::{ffi::c_void, ptr::NonNull};

struct S8<F: FnMut(NonNull<c_void>)> {
    pointer: NonNull<c_void>,
    enqueue_free: F,
}

impl<F: FnMut(NonNull<c_void>)> Drop for S8<F> {
    fn drop(&mut self) {
        // Use the same deferred GPU-free ring as VitaGL's depth deletion.
        (self.enqueue_free)(self.pointer);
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
        s8: Option<S8<fn(NonNull<c_void>)>>,
    }

    fn enqueue_free(pointer: NonNull<c_void>) {
        unsafe { vglLazyFree(pointer.as_ptr()); }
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
                Some(S8 { pointer: NonNull::new(pointer)?, enqueue_free: enqueue_free as fn(_) })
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

    #[test]
    fn separate_s8_allocations_retire_across_twenty_map_changes() {
        let frame = Cell::new(0);
        let live = Cell::new(0);
        let deferred = RefCell::new(Vec::<(NonNull<c_void>, usize)>::new());
        let allocate = || {
            live.set(live.get() + 1);
            S8 {
                pointer: NonNull::from(Box::leak(Box::new(0u8))).cast(),
                enqueue_free: |pointer| deferred.borrow_mut().push((pointer, frame.get() + 4)),
            }
        };
        let advance = || {
            frame.set(frame.get() + 1);
            deferred.borrow_mut().retain(|&(pointer, deadline)| {
                if frame.get() < deadline { return true; }
                drop(unsafe { Box::from_raw(pointer.cast::<u8>().as_ptr()) });
                live.set(live.get() - 1);
                false
            });
        };
        let mut current = Some(allocate());
        for map in 0..20 {
            // Include an allocated-but-rejected probe and a switch to native.
            let next = (map != 10).then(allocate).filter(|_| map != 5);
            drop(std::mem::replace(&mut current, next));
            advance();
            assert!(live.get() <= 5, "map {map} accumulated live S8 allocations");
        }
        for _ in 0..4 { advance(); }
        assert_eq!(live.get(), 1, "only the current scaled owner remains");
        drop(current);
        for _ in 0..4 { advance(); }
        assert_eq!(live.get(), 0);
    }
}
