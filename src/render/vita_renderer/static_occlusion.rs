//! Experimental conservative screen tiles, built only from earlier retained draws.
//! A tile stores a far depth bound from one fully covering primitive, never a
//! sampled depth or the extent of an occluder's enclosing rectangle.
use super::{Blend, Group, Mat4, Pending, Vec3, Vec4};

const N: usize = 16;
const STEP: f32 = 2. / N as f32;
const XY_PAD: f32 = 0.006;
const Z_PAD: f32 = 0.00015;
const MAX_FACE: usize = 4;
const MAX_PROJECTED: usize = 96;
const MAX_STORED: usize = 4096;

#[derive(Clone, Copy)]
struct Face {
    positions: [Vec3; 4],
    len: usize,
    area2: f32,
}
impl Face {
    fn new(a: [Vec3; 3], b: Option<[Vec3; 3]>) -> Self {
        let area2 = (a[1] - a[0]).cross(a[2] - a[0]).length();
        if let Some(b) = b {
            // Recover only an exact axis-aligned coplanar quad from oppositely
            // directed shared edges. Do not invent a polygon across a BSP seam.
            for i in 0..3 {
                let (p, q, r) = (a[i], a[(i + 1) % 3], a[(i + 2) % 3]);
                for j in 0..3 {
                    let s = b[(j + 2) % 3];
                    if q != b[j] || p != b[(j + 1) % 3]
                        || !(0..3).any(|axis| p[axis] == q[axis] && p[axis] == r[axis] && p[axis] == s[axis])
                    { continue; }
                    let n = (q - p).cross(r - p);
                    let nr = (p - q).cross(s - q);
                    if n.dot(nr) > 0. {
                        return Self { positions: [p, s, q, r], len: 4, area2: area2 + nr.length() };
                    }
                }
            }
        }
        Self { positions: [a[0], a[1], a[2], a[2]], len: 3, area2 }
    }
}

struct Entry { cull: usize, first: usize, end: usize, candidate: bool }
pub(super) struct State { entries: Vec<Entry>, faces: Vec<Face> }

impl State {
    pub(super) fn new(pending: &[Pending], stream: Option<usize>) -> Self {
        let mut faces = Vec::new();
        let mut entries = Vec::with_capacity(pending.len());
        for (id, p) in pending.iter().enumerate() {
            let r = &p.recipe;
            let candidate = r.opaque && r.blend == 0 && r.stage.blend == Blend::Opaque
                && r.stage.alpha_test == 0 && r.model.is_none() && r.motion.is_none()
                && r.deform.is_none() && !p.liquid && p.sprite.is_none() && stream != Some(id);
            let first = faces.len();
            if candidate && faces.len() < MAX_STORED {
                let geo = &p.geometry;
                let tri = |i: &[u16]| std::array::from_fn(|k| Vec3::from_array(geo.vertices[i[k] as usize].position));
                let mut top = [None::<Face>; MAX_FACE];
                for (i, a) in geo.indices.chunks_exact(3).enumerate() {
                    let start = (i + 1) * 3;
                    let f = Face::new(tri(a), geo.indices.get(start..start + 3).map(tri));
                    if !f.area2.is_finite() || f.area2 < 256. { continue; }
                    if let Some(at) = top.iter().position(|v| v.is_none_or(|v| v.area2 < f.area2)) {
                        top[at..].rotate_right(1);
                        top[at] = Some(f);
                    }
                }
                faces.extend(top.into_iter().flatten().take(MAX_STORED - first));
            }
            entries.push(Entry { cull: r.cull, first, end: faces.len(), candidate });
        }
        Self { entries, faces }
    }

    pub(super) fn filter(&self, order: &mut Vec<(f32, usize)>, groups: &[Group], m: Mat4) {
        if !m.is_finite() { return; }
        let abs = Mat4::from_cols(m.x_axis.abs(), m.y_axis.abs(), m.z_axis.abs(), m.w_axis.abs());
        let mut tiles = Tiles::new();
        let mut budget = MAX_PROJECTED;
        order.retain(|&(_, id)| {
            let entry = &self.entries[id];
            if !entry.candidate { return true; }
            let g = &groups[id];
            if tiles.cells > 0 && bounds(m, abs, g.min, g.max).is_some_and(|(lo, hi)| tiles.hidden(lo, hi)) {
                return false;
            }
            for face in &self.faces[entry.first..entry.end] {
                if budget == 0 { break; }
                budget -= 1;
                tiles.add(face, entry.cull, m, abs);
            }
            true
        });
    }
}

// Bound clip-coordinate error before dividing by w. This deliberately gives
// each f32 dot-product more than the roundoff of an unfused multiply/add chain.
fn clip_error(abs: Mat4, p: Vec3) -> Vec4 {
    (abs * p.extend(1.)) * (16. * f32::EPSILON) + Vec4::splat(1e-7)
}

fn project(m: Mat4, p: Vec3, err: Vec4) -> Option<(Vec3, Vec3)> {
    let v = m * p.extend(1.);
    let wmin = v.w - err.w;
    if wmin < 4. || !v.is_finite() || !err.is_finite() { return None; }
    let ndc = v.truncate() / v.w;
    let pad = (err.truncate() + ndc.abs() * err.w) / wmin;
    (ndc.abs().max_element() < 8.).then_some((ndc, pad))
}

fn bounds(m: Mat4, abs: Mat4, min: Vec3, max: Vec3) -> Option<(Vec3, Vec3)> {
    if !min.is_finite() || !max.is_finite() { return None; }
    let err = clip_error(abs, min.abs().max(max.abs()));
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    // With w strictly positive, the extrema of each linear-fractional
    // coordinate over an AABB are attained at its vertices.
    for i in 0..8 {
        let p = Vec3::new(if i & 1 == 0 { min.x } else { max.x },
                         if i & 2 == 0 { min.y } else { max.y },
                         if i & 4 == 0 { min.z } else { max.z });
        let (p, pad) = project(m, p, err)?;
        lo = lo.min(p - pad);
        hi = hi.max(p + pad);
    }
    (lo.z > -1. + Z_PAD && lo.z <= 1.).then_some((
        lo - Vec3::new(XY_PAD, XY_PAD, Z_PAD), hi + Vec3::new(XY_PAD, XY_PAD, 0.)))
}

fn tile(x: f32) -> usize {
    (((x + 1.) / STEP).floor() as usize).min(N - 1)
}

struct Tiles { depth: [[f32; N]; N], cells: usize }
impl Tiles {
    fn new() -> Self {
        Self { depth: [[f32::INFINITY; N]; N], cells: 0 }
    }

    fn hidden(&self, lo: Vec3, hi: Vec3) -> bool {
        if hi.x < -1. || hi.y < -1. || lo.x > 1. || lo.y > 1. { return false; }
        (tile(lo.y)..=tile(hi.y)).all(|y|
            self.depth[y][tile(lo.x)..=tile(hi.x)].iter().all(|&d| d < lo.z))
    }

    fn add(&mut self, face: &Face, cull: usize, m: Mat4, abs: Mat4) {
        let mut p = [Vec3::ZERO; 4];
        let mut error = Vec3::ZERO;
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for (out, v) in p.iter_mut().zip(face.positions).take(face.len) {
            let Some((q, e)) = project(m, v, clip_error(abs, v.abs())) else { return };
            *out = q;
            error = error.max(e);
            lo = lo.min(q);
            hi = hi.max(q);
        }
        if lo.z - error.z < -1. + Z_PAD || hi.z + error.z > 1. - Z_PAD
            || hi.x < -1. || hi.y < -1. || lo.x > 1. || lo.y > 1. { return; }

        let n = (p[1] - p[0]).cross(p[2] - p[0]);
        // GL's world pipeline names clockwise front. Leave near-edge-on
        // geometry and any nonconvex projected four-vertex union alone.
        if n.z.abs() < 0.005 || (cull == 1 && n.z > 0.) || (cull == 2 && n.z < 0.) { return; }
        let (dx, dy) = (-n.x / n.z, -n.y / n.z);
        let extent = Vec3::new(STEP * 0.5, STEP * 0.5, 0.);
        let xy_error = error.x.max(error.y);
        if xy_error > 0.004 { return; }
        let xy_pad = XY_PAD + 4. * xy_error;
        let plane_pad = Z_PAD + error.z * 4. + xy_pad * (dx.abs() + dy.abs());
        let mut edges = [(0., 0., -1.); 4];
        for i in 0..face.len {
            let a = p[i];
            let d = p[(i+1) % face.len] - a;
            let l1 = d.x.abs() + d.y.abs();
            if l1 < 4. * xy_pad { return; }
            let sign = n.z.signum() / l1;
            let (x, y) = (-d.y * sign, d.x * sign);
            if (2..face.len).any(|j| {
                let t = p[(i+j) % face.len] - a;
                x * t.x + y * t.y <= xy_pad
            }) { return; }
            edges[i] = (x, y, -x * a.x - y * a.y - xy_pad - extent.x);
        }
        // Depth after perspective division is affine on this plane. Check
        // the second triangle's fourth vertex as well, padding both depth
        // slopes and the observed numerical deviation from coplanarity.
        let z = |x: f32, y: f32| p[0].z + dx * (x-p[0].x) + dy * (y-p[0].y);
        let deviation = (p[face.len-1].z - z(p[face.len-1].x, p[face.len-1].y)).abs();
        let zpad = plane_pad + deviation + extent.x * (dx.abs() + dy.abs());
        for y in tile(lo.y)..=tile(hi.y) {
            let sy = -1. + STEP * (y as f32 + 0.5);
            for x in tile(lo.x)..=tile(hi.x) {
                let sx = -1. + STEP * (x as f32 + 0.5);
                let d = z(sx, sy) + zpad;
                let before = self.depth[y][x];
                if d < before && edges[..face.len].iter().all(|&(a, b, c)| a*sx + b*sy + c > 0.) {
                    self.depth[y][x] = d;
                    self.cells += usize::from(before.is_infinite());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn quad(z: f32) -> Face {
        let a = Vec3::new(-1.25, -1.25, z);
        let b = Vec3::new(-1.25, 1.25, z);
        let c = Vec3::new(1.25, 1.25, z);
        let d = Vec3::new(1.25, -1.25, z);
        Face::new([a,b,c], Some([c,d,a]))
    }
    #[test]
    fn coverage_requires_filled_cells_and_strictly_nearer_depth() {
        let mut tiles = Tiles::new();
        tiles.add(&quad(0.), 1, Mat4::IDENTITY * 8., Mat4::IDENTITY * 8.);
        let p = Vec3::new(0.9, -0.5, 0.1);
        assert!(tiles.hidden(p, p));
        assert!(!tiles.hidden(p.with_z(0.), p));
        let mut wrong = Tiles::new();
        wrong.add(&quad(0.), 2, Mat4::IDENTITY * 8., Mat4::IDENTITY * 8.);
        wrong.add(&quad(-1.01), 1, Mat4::IDENTITY * 8., Mat4::IDENTITY * 8.);
        assert!(!wrong.hidden(p, p));
    }

    #[test]
    fn box_projection_fails_open_at_near_plane_and_for_nonfinite_bounds() {
        let m = Mat4::perspective_rh_gl(1.2, 1.5, 4., 8192.);
        let abs = Mat4::from_cols(m.x_axis.abs(), m.y_axis.abs(), m.z_axis.abs(), m.w_axis.abs());
        let low = Vec3::new(-1., -1., -10.);
        let high = Vec3::new(1., 1., -8.);
        let (lo, hi) = bounds(m, abs, low, high).unwrap();
        assert!(lo.x < 0. && hi.x > 0. && lo.y < 0. && hi.y > 0.);
        assert!(bounds(m, abs, low, high.with_z(-3.)).is_none());
        assert!(bounds(m, abs, low, high.with_z(f32::NAN)).is_none());
    }

    #[test]
    fn triangle_never_fills_outside_its_slanted_edge() {
        let mut tiles = Tiles::new();
        let [a,b,c,_] = quad(0.).positions;
        let tri = Face::new([a,b,c], None);
        tiles.add(&tri, 0, Mat4::IDENTITY * 8., Mat4::IDENTITY * 8.);
        assert!(tiles.cells > 0 && tiles.cells < N * N);
        let p = Vec3::new(0., 0., 0.2);
        assert!(!tiles.hidden(p, p));
    }
}
