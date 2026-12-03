//! Reuse empty, exclusively owned CPU arrays, never a texture or publication.
use super::{Pass, Vertex};
use std::cell::RefCell;
use std::mem::{size_of, take};

const SLOTS: usize = 192;
const MAX_BYTES: usize = 1024 * 1024;

struct Bank<T>([Vec<T>; SLOTS], usize);
impl<T> Bank<T> {
    const fn new() -> Self { Self([const { Vec::new() }; SLOTS], 0) }

    fn take(&mut self, len: usize, bytes: &mut usize) -> Vec<T> {
        if len == 0 { return Vec::new(); }
        let best = self.0[..self.1].iter().enumerate()
            .filter(|(_, v)| v.capacity() >= len)
            .min_by_key(|(_, v)| v.capacity()).map(|(i, _)| i);
        best.map_or_else(|| Vec::with_capacity(len), |i| {
            self.1 -= 1;
            self.0.swap(i, self.1);
            let v = take(&mut self.0[self.1]);
            *bytes -= v.capacity() * size_of::<T>();
            v
        })
    }

    fn put(&mut self, v: &mut Vec<T>, bytes: &mut usize) {
        let n = v.capacity().saturating_mul(size_of::<T>());
        if n == 0 || n > MAX_BYTES - *bytes { return; }
        if self.1 < SLOTS {
            v.clear();
            self.0[self.1] = take(v);
            self.1 += 1;
            *bytes += n;
        }
    }

    fn clear(&mut self) {
        for v in &mut self.0[..self.1] { *v = Vec::new(); }
        self.1 = 0;
    }
}

struct Scratch {
    vertices: Bank<Vertex>,
    indices: Bank<u16>,
    passes: Bank<Pass>,
    bytes: usize,
}
impl Scratch {
    const fn new() -> Self {
        Self { vertices: Bank::new(), indices: Bank::new(), passes: Bank::new(), bytes: 0 }
    }
    fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
        self.passes.clear();
        self.bytes = 0;
    }
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = const { RefCell::new(Scratch::new()) };
}

pub(super) fn release_scene() { SCRATCH.with(|s| s.borrow_mut().clear()); }

pub(super) fn enabled() -> bool { crate::render::vita_renderer::config().frame_alloc_fast }

pub(super) fn passes(len: usize) -> Vec<Pass> {
    SCRATCH.with(|s| {
        let Scratch { passes, bytes, .. } = &mut *s.borrow_mut();
        passes.take(len, bytes)
    })
}

pub(super) fn geometry(v: &[Vertex], i: &[u16]) -> (Vec<Vertex>, Vec<u16>) {
    SCRATCH.with(|s| {
        let Scratch { vertices, indices, bytes, .. } = &mut *s.borrow_mut();
        let mut vv = vertices.take(v.len(), bytes);
        let mut ii = indices.take(i.len(), bytes);
        vv.extend_from_slice(v);
        ii.extend_from_slice(i);
        (vv, ii)
    })
}

/// Called only after draw or merge has consumed all references to the local arrays.
/// Shared publications remain untouched. Only empty Vec allocations enter the bank.
pub(super) fn recycle(passes: &mut Vec<Pass>) {
    SCRATCH.with(|s| {
        let Scratch { vertices, indices, passes: bank, bytes } = &mut *s.borrow_mut();
        for p in passes.iter_mut() {
            if p.model && p.geometry.is_none() {
                vertices.put(&mut p.mesh.vertices, bytes);
                indices.put(&mut p.mesh.indices, bytes);
            }
        }
        bank.put(passes, bytes);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_best_fit_and_shared_capacity_limit() {
        let mut scratch = Scratch::new();
        let mut large = vec![45u16; 128];
        let mut small = vec![90u16; 32];
        let expected = small.as_ptr();
        scratch.indices.put(&mut large, &mut scratch.bytes);
        scratch.indices.put(&mut small, &mut scratch.bytes);
        let mut leased = scratch.indices.take(31, &mut scratch.bytes);
        assert!(leased.is_empty());
        assert_eq!(leased.as_ptr(), expected);
        leased.extend_from_slice(&[0, 7, 42]);
        assert_eq!(leased, [0, 7, 42]);
        let mut oversize = Vec::<Vertex>::with_capacity(MAX_BYTES / size_of::<Vertex>() + 1);
        scratch.vertices.put(&mut oversize, &mut scratch.bytes);
        assert!(oversize.capacity() > 0);
        assert_eq!(scratch.bytes, 128 * size_of::<u16>());
    }
    #[test]
    fn unload_releases_all_three_banks() {
        SCRATCH.with(|s| {
            let Scratch { vertices, indices, passes, bytes } = &mut *s.borrow_mut();
            vertices.put(&mut Vec::with_capacity(3), bytes);
            indices.put(&mut Vec::with_capacity(5), bytes);
            passes.put(&mut Vec::with_capacity(1), bytes);
            assert!(*bytes > 0);
        });
        crate::render_fx::release_scene();
        SCRATCH.with(|s| {
            let s = s.borrow();
            assert_eq!(s.bytes, 0);
            assert!(s.vertices.0.iter().all(|v| v.capacity() == 0));
            assert!(s.indices.0.iter().all(|v| v.capacity() == 0));
            assert!(s.passes.0.iter().all(|v| v.capacity() == 0));
        });
    }
}
