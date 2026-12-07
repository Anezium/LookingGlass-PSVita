//! Ordered static SAH. See tools/sah_r8/CONTRACT.md for the pruning proof.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
static BUILDS: AtomicU64 = AtomicU64::new(0);
pub(super) fn builds() -> u64 { BUILDS.load(Ordering::Relaxed) }
const LEAF: u32 = 1 << 31;
const NONE: u32 = u32::MAX;
pub(super) const CANDIDATES: usize = 256;
const CERT_CACHE: usize = 128;
/// Whether a query's hull filter (`StaticGeometry::skip_for`) drops this hull. An empty
/// filter keeps every hull, so the player's queries pay one length test.
#[inline]
pub(super) fn skipped(skip: &[u64], hull: u32) -> bool {
    !skip.is_empty() && skip[hull as usize / 64] >> (hull % 64) & 1 != 0
}
#[derive(Default,Clone,Copy,Debug,serde::Serialize)]
pub(super) struct Counts {
    pub nodes:u64, pub tested:u64, pub clipped:u64, pub planes:u64,
    pub certificates:u64, pub fallbacks:u64,
}
// All populated bins contain finite bounds. Keep operand order so ties use
// the same operand, including bounds with signed zero.
fn union_bins(left: Option<Bounds>, right: Option<Bounds>) -> Option<Bounds> {
    match (left, right) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (a, b) => a.or(b),
    }
}
#[derive(Debug,Clone,Copy)]
#[repr(C)]
struct SpatialNode {bounds:Bounds,first:u32,second:u32}
#[derive(Debug,Clone,Copy)]
#[repr(C)]
struct Certificate {bounds:Bounds,parent:u32}
#[derive(Debug,Clone,Copy)]
#[repr(C)]
struct Original {hull:u32,leaf:u32}
#[derive(Debug)]
pub(super) struct Hierarchy {
    nodes:Box<[SpatialNode]>, indices:Box<[u32]>,
    legacy:Box<[Certificate]>, order:Box<[Original]>,
    finite:bool,
}
#[derive(Clone, Copy, Debug)]
pub(super) struct BlockHint { rank: u32, leaf: Bounds }
impl Default for BlockHint {
    fn default() -> Self { Self { rank: 0, leaf: Bounds { min: Vec3::ZERO, max: Vec3::ZERO } } }
}
impl Hierarchy {
    #[cfg(test)]
    pub fn build(hulls: &[Hull], tree: &Node) -> Self {
        Self::build_with(hulls, tree, false)
    }

    pub(super) fn build_with(hulls: &[Hull], tree: &Node, fast: bool) -> Self {
        BUILDS.fetch_add(1, Ordering::Relaxed);
        let start=std::time::Instant::now();
        assert!(hulls.len()<(LEAF as usize)/2);
        let mut legacy = match tree { Node::Flat(flat) => Vec::with_capacity(flat.nodes.len()), _ => Vec::new() };
        let mut order=Vec::with_capacity(hulls.len());
        fn certificate(n: MedianRef<'_>,parent:u32,nodes:&mut Vec<Certificate>,order:&mut Vec<Original>) {
            let id=nodes.len() as u32;
            match n.view() {
                MedianView::Leaf(bounds, hulls) => {
                    nodes.push(Certificate{bounds,parent});
                    order.extend(hulls.iter().map(|&h|Original{hull:h as u32,leaf:id}));
                }
                MedianView::Branch(bounds, left, right) => {
                    nodes.push(Certificate{bounds,parent});
                    certificate(left,id,nodes,order);
                    certificate(right,id,nodes,order);
                }
            }
        }
        certificate(MedianRef::Nested(tree),NONE,&mut legacy,&mut order);
        let mut ranks:Vec<u32>=(0..order.len() as u32).collect();
        let mut nodes=Vec::new();let mut indices=Vec::with_capacity(hulls.len());
        if fast {
            // Rank order is fixed by the legacy certificates. Keep the same arithmetic and
            // partition sequence while removing repeated lookups and center calculations.
            let bounds: Vec<_> = order.iter().map(|rank| hulls[rank.hull as usize].bounds).collect();
            let centers: Vec<_> = bounds.iter()
                .map(|&b| [0usize, 1, 2].map(|axis| Self::center(b, axis)))
                .collect();
            #[cfg(feature = "vita_renderer")]
            let prefix = crate::render::vita_renderer::config().collision_sah_prefix;
            #[cfg(not(feature = "vita_renderer"))]
            let prefix = false;
            if prefix {
                Self::split_fast::<true>(&bounds, &centers,
                    &mut ranks, &mut nodes, &mut indices, 0);
            } else {
                Self::split_fast::<false>(&bounds, &centers,
                    &mut ranks, &mut nodes, &mut indices, 0);
            }
        } else {
            Self::split(hulls,&order,&mut ranks,&mut nodes,&mut indices,0);
        }
        let finite=hulls.iter().all(|h|h.bounds.min.is_finite()&&h.bounds.max.is_finite()&&h.bounds.min.cmple(h.bounds.max).all());
        let out=Self{nodes:nodes.into_boxed_slice(),indices:indices.into_boxed_slice(),legacy:legacy.into_boxed_slice(),order:order.into_boxed_slice(),finite};
        drop(ranks);
        let bytes=out.storage_bytes();
        // One load-time record, outside the measured frame window.
        println!("COLLISION_SAH_LOAD hulls={} nodes={} certificates={} bytes={} build_us={}",hulls.len(),out.nodes.len(),out.legacy.len(),bytes,start.elapsed().as_micros());
        out
    }
    pub fn storage_bytes(&self)->usize {
        self.nodes.len()*std::mem::size_of::<SpatialNode>()+self.indices.len()*4+
        self.legacy.len()*std::mem::size_of::<Certificate>()+self.order.len()*8
    }
    fn center(bounds: Bounds, axis: usize) -> f64 {
        (f64::from(bounds.min[axis]) + f64::from(bounds.max[axis])) * 0.5
    }

    fn split(hulls:&[Hull],order:&[Original],ranks:&mut[u32],nodes:&mut Vec<SpatialNode>,indices:&mut Vec<u32>,depth:usize)->u32 {
        let bound=|rank:u32|hulls[order[rank as usize].hull as usize].bounds;
        let bounds=ranks.iter().map(|&r|bound(r)).reduce(Bounds::union).unwrap();
        let id=nodes.len() as u32;nodes.push(SpatialNode{bounds,first:0,second:0});
        if ranks.len()<=8 || depth==48 {
            nodes[id as usize].first=indices.len() as u32;nodes[id as usize].second=LEAF|ranks.len() as u32;
            indices.extend_from_slice(ranks);return id;
        }
        let area=|b:Bounds| {let d=(b.max.as_dvec3()-b.min.as_dvec3()).max(glam::DVec3::ZERO);2.*(d.x*d.y+d.x*d.z+d.y*d.z)};
        let center=|r:u32,a:usize| {let b=bound(r);(b.min[a] as f64+b.max[a] as f64)*0.5};
        let mut best=(f64::INFINITY,0usize,0usize,0f64,1f64);
        for axis in 0..3 {
            let mn=ranks.iter().map(|&r|center(r,axis)).fold(f64::INFINITY,f64::min);
            let mx=ranks.iter().map(|&r|center(r,axis)).fold(f64::NEG_INFINITY,f64::max);
            if !mn.is_finite()||!mx.is_finite()||mx<=mn {continue;}
            let bin=|r|(((center(r,axis)-mn)/(mx-mn)*16.) as usize).min(15);
            let mut bs=[None::<Bounds>;16];let mut ns=[0usize;16];
            for &r in ranks.iter(){let i=bin(r);ns[i]+=1;bs[i]=Some(bs[i].map_or(bound(r),|a|a.union(bound(r))));}
            for cut in 1..16 {
                let nl:usize=ns[..cut].iter().sum();let nr=ranks.len()-nl;if nl==0||nr==0{continue;}
                let a=bs[..cut].iter().flatten().copied().reduce(Bounds::union).unwrap();
                let b=bs[cut..].iter().flatten().copied().reduce(Bounds::union).unwrap();
                let cost=area(a)*nl as f64+area(b)*nr as f64;
                if cost<best.0 {best=(cost,axis,cut,mn,mx);}
            }
        }
        let mut middle=0;
        if best.0.is_finite() {
            for i in 0..ranks.len() {
                let bin=(((center(ranks[i],best.1)-best.3)/(best.4-best.3)*16.)as usize).min(15);
                if bin<best.2 {ranks.swap(i,middle);middle+=1;}
            }
        }
        if middle==0||middle==ranks.len(){middle=ranks.len()/2;}
        let (a,b)=ranks.split_at_mut(middle);
        let left=Self::split(hulls,order,a,nodes,indices,depth+1);
        let right=Self::split(hulls,order,b,nodes,indices,depth+1);
        nodes[id as usize].first=left;nodes[id as usize].second=right;id
    }
    fn split_fast<const PREFIX: bool>(
        rank_bounds: &[Bounds],
        centers: &[[f64; 3]],
        ranks: &mut [u32],
        nodes: &mut Vec<SpatialNode>,
        indices: &mut Vec<u32>,
        depth: usize,
    ) -> u32 {
        let bound = |rank: u32| rank_bounds[rank as usize];
        let center = |rank: u32, axis: usize| centers[rank as usize][axis];
        let bounds=ranks.iter().map(|&r|bound(r)).reduce(Bounds::union).unwrap();
        let id=nodes.len() as u32;nodes.push(SpatialNode{bounds,first:0,second:0});
        if ranks.len()<=8 || depth==48 {
            nodes[id as usize].first=indices.len() as u32;nodes[id as usize].second=LEAF|ranks.len() as u32;
            indices.extend_from_slice(ranks);return id;
        }
        let area=|b:Bounds| {let d=(b.max.as_dvec3()-b.min.as_dvec3()).max(glam::DVec3::ZERO);2.*(d.x*d.y+d.x*d.z+d.y*d.z)};
        let mut best=(f64::INFINITY,0usize,0usize,0f64,1f64);
        for axis in 0..3 {
            let mn=ranks.iter().map(|&r|center(r,axis)).fold(f64::INFINITY,f64::min);
            let mx=ranks.iter().map(|&r|center(r,axis)).fold(f64::NEG_INFINITY,f64::max);
            if !mn.is_finite()||!mx.is_finite()||mx<=mn {continue;}
            let bin=|r|(((center(r,axis)-mn)/(mx-mn)*16.) as usize).min(15);
            let mut bs=[None::<Bounds>;16];let mut ns=[0usize;16];
            for &r in ranks.iter(){let i=bin(r);ns[i]+=1;bs[i]=Some(bs[i].map_or(bound(r),|a|a.union(bound(r))));}
            if PREFIX && bounds.min.is_finite() && bounds.max.is_finite() {
                let mut suffix = [None; 16];
                suffix[15] = bs[15];
                for i in (0..15).rev() {
                    suffix[i] = union_bins(bs[i], suffix[i + 1]);
                }
                let mut prefix = None;
                let mut left = 0;
                for cut in 1..16 {
                    prefix = union_bins(prefix, bs[cut - 1]);
                    left += ns[cut - 1];
                    let (Some(a), Some(b)) = (prefix, suffix[cut]) else { continue };
                    let right = ranks.len() - left;
                    let cost = area(a) * left as f64 + area(b) * right as f64;
                    if cost < best.0 {
                        best = (cost, axis, cut, mn, mx);
                    }
                }
            } else {
                for cut in 1..16 {
                    let nl:usize=ns[..cut].iter().sum();let nr=ranks.len()-nl;if nl==0||nr==0{continue;}
                    let a=bs[..cut].iter().flatten().copied().reduce(Bounds::union).unwrap();
                    let b=bs[cut..].iter().flatten().copied().reduce(Bounds::union).unwrap();
                    let cost=area(a)*nl as f64+area(b)*nr as f64;
                    if cost<best.0 {best=(cost,axis,cut,mn,mx);}
                }
            }
        }
        let mut middle=0;
        if best.0.is_finite() {
            for i in 0..ranks.len() {
                let bin=(((center(ranks[i],best.1)-best.3)/(best.4-best.3)*16.)as usize).min(15);
                if bin<best.2 {ranks.swap(i,middle);middle+=1;}
            }
        }
        if middle==0||middle==ranks.len(){middle=ranks.len()/2;}
        let (a,b)=ranks.split_at_mut(middle);
        let left=Self::split_fast::<PREFIX>(rank_bounds,centers,a,nodes,indices,depth+1);
        let right=Self::split_fast::<PREFIX>(rank_bounds,centers,b,nodes,indices,depth+1);
        nodes[id as usize].first=left;nodes[id as usize].second=right;id
    }
    fn gather(&self,id:u32,g:&StaticGeometry,q:&SweepBounds,out:&mut[u32;CANDIDATES],len:&mut usize,c:&mut Counts)->bool {
        c.nodes+=1;let n=&self.nodes[id as usize];if !q.overlaps(n.bounds){return true;}
        if n.second&LEAF!=0 {
            for &rank in &self.indices[n.first as usize..n.first as usize+(n.second&!LEAF)as usize] {
                c.tested+=1;
                if q.overlaps(g.hulls[self.order[rank as usize].hull as usize].bounds) {
                    if *len==out.len(){return false;}out[*len]=rank;*len+=1;
                }
            }true
        }else{self.gather(n.first,g,q,out,len,c)&&self.gather(n.second,g,q,out,len,c)}
    }
    fn admitted(&self,mut id:u32,q:&SweepBounds,cache:&mut[u32;CERT_CACHE],c:&mut Counts)->bool {
        // Direct-mapped pure-predicate cache, local to this query and thread.
        // Cache collisions only repeat work. Never infer acceptance from a hash.
        let mut path=[0u32;64];let mut len=0;let mut accepted=true;
        while id!=NONE {
            let entry=cache[id as usize&(CERT_CACHE-1)];
            if entry&!LEAF==id {accepted=entry&LEAF==0;break;}
            let n=&self.legacy[id as usize];c.certificates+=1;
            path[len]=id;len+=1;
            if !q.overlaps(n.bounds){accepted=false;break;}id=n.parent;
        }
        // A rejection certifies every descendant on this path as rejected too.
        for &id in &path[..len] {cache[id as usize&(CERT_CACHE-1)]=id|if accepted{0}else{LEAF};}
        accepted
    }
    fn supports_trace(&self, a: Vec3, b: Vec3, h: Vec3, q: &SweepBounds) -> bool {
        // Non-finite inverse includes tiny nonzero delta whose reciprocal overflows.
        // Delta overflow can produce inverse zero; require finite endpoints/delta too.
        self.finite && a.is_finite() && b.is_finite() && h.is_finite() && h.cmpge(Vec3::ZERO).all()
            && (b-a).is_finite() && q.inverse.is_finite() && q.padding.is_finite()
            && q.bounds.min.is_finite() && q.bounds.max.is_finite()
    }
    /// The ordered trace over the hulls `skip` keeps, with the legacy admission tests.
    pub(super) fn trace_skip(&self,g:&StaticGeometry,a:Vec3,b:Vec3,h:Vec3,q:&SweepBounds,c:&mut Counts,skip:&[u64])->Option<Trace> {
        if !self.supports_trace(a, b, h, q) { return None; }
        let mut candidates=[0u32;CANDIDATES];let mut len=0;
        if !self.gather(0,g,q,&mut candidates,&mut len,c){return None;}
        candidates[..len].sort_unstable();
        Some(self.trace_ordered(g, a, b, h, q, c, candidates[..len].iter().copied(), skip))
    }
    pub(super) fn trace_in_window(
        &self, g: &StaticGeometry, a: Vec3, b: Vec3, h: Vec3, q: &SweepBounds,
        window: &mut super::nav_sweep::Window, c: &mut Counts, skip: &[u64],
    ) -> Option<Trace> {
        if !self.supports_trace(a, b, h, q) { return None; }
        let ranks = window.ranks(q, |region, ranks, len| self.gather(0, g, region, ranks, len, c))?;
        // A hit on a hull's bounds implies a hit on each enclosing SAH node.
        // Keep the original slab check, rank order and legacy admission test.
        let candidates = ranks.iter().copied().filter(|&rank| {
            q.overlaps(g.hulls[self.order[rank as usize].hull as usize].bounds)
        });
        c.tested += ranks.len() as u64;
        Some(self.trace_ordered(g, a, b, h, q, c, candidates, skip))
    }
    fn trace_ordered(
        &self, g: &StaticGeometry, a: Vec3, b: Vec3, h: Vec3, q: &SweepBounds,
        c: &mut Counts, ranks: impl Iterator<Item = u32>, skip: &[u64],
    ) -> Trace {
        let mut cache=[NONE;CERT_CACHE];let mut result=Trace::default();
        for rank in ranks {
            let original=self.order[rank as usize];
            if skipped(skip, original.hull) { continue; }
            let hull=&g.hulls[original.hull as usize];
            c.clipped+=1;let mut proposed=result;
            clip_hull_counted(hull,a,b,h,&mut proposed,c);
            if bits(proposed)!=bits(result)&&self.admitted(original.leaf,q,&mut cache,c){result=proposed;}
        }
        result
    }
}
impl Hierarchy {
    /// A boolean answer does not depend on candidate order. Keep every spatial certificate
    /// predicate and stop the traversal on the first blocking hull. The tree is immutable
    /// and its build depth is capped at 48; no scratch buffer can overflow.
    ///
    /// The legacy ancestor test (`admitted`) is implied here: every certificate bound on a
    /// root-to-leaf chain is the union of the hull bounds below it, and `q.overlaps` is
    /// monotone under box containment, so a hull whose own bounds overlap the query proves
    /// that all of its ancestors overlap it too. Callers check the hull bounds first.
    #[allow(clippy::too_many_arguments)]
    fn blocked_any(&self, id: u32, g: &StaticGeometry, a: Vec3, b: Vec3, h: Vec3,
                   q: &SweepBounds, c: &mut Counts, skip: &[u64]) -> bool {
        c.nodes += 1;
        let n = &self.nodes[id as usize];
        if !q.overlaps(n.bounds) { return false; }
        if n.second & LEAF == 0 {
            return self.blocked_any(n.first, g, a, b, h, q, c, skip)
                || self.blocked_any(n.second, g, a, b, h, q, c, skip);
        }
        for &rank in &self.indices[n.first as usize..n.first as usize + (n.second & !LEAF) as usize] {
            c.tested += 1;
            let original = self.order[rank as usize];
            if skipped(skip, original.hull) { continue; }
            let hull = &g.hulls[original.hull as usize];
            if !q.overlaps(hull.bounds) { continue; }
            c.clipped += 1;
            let mut result = Trace::default();
            clip_hull_counted(hull, a, b, h, &mut result, c);
            if result.start_solid || result.fraction < 1. {
                return true;
            }
        }
        false
    }
    /// Re-test one previously blocking hull before traversing. It is a positive witness,
    /// never a cached answer: every spatial ancestor predicate and the clipping run again.
    pub(super) fn blocked_hinted(&self, g: &StaticGeometry, a: Vec3, b: Vec3, h: Vec3,
        q: &SweepBounds, hint: &mut Option<BlockHint>) -> Option<(bool,bool)> {
        self.blocked_hinted_skip(g, a, b, h, q, hint, &[])
    }
    /// `blocked_hinted` over the hulls `skip` keeps. A witness on a skipped hull is not
    /// re-tested, and the traversal never stores one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn blocked_hinted_skip(&self, g: &StaticGeometry, a: Vec3, b: Vec3, h: Vec3,
        q: &SweepBounds, hint: &mut Option<BlockHint>, skip: &[u64]) -> Option<(bool,bool)> {
        if !self.finite || !a.is_finite() || !b.is_finite() || !h.is_finite() || h.cmplt(Vec3::ZERO).any()
            || !(b-a).is_finite() || !q.inverse.is_finite() || !q.padding.is_finite()
            || !q.bounds.min.is_finite() || !q.bounds.max.is_finite() { return None; }
        let mut counts=Counts::default();
        // A witness re-test needs every predicate the full traversal would apply. The spatial
        // nodes on the stored root-to-leaf chain are nested, so their bounds overlap the query
        // box exactly when the leaf's bounds do; one box test replaces the whole chain. The
        // hull's own bounds test then implies the legacy ancestors, as in `blocked_any`.
        if let Some(witness)=hint.as_ref() {
            let original=self.order[witness.rank as usize];
            let hull=&g.hulls[original.hull as usize];
            if !skipped(skip, original.hull) && q.overlaps(witness.leaf) && q.overlaps(hull.bounds) {
                let mut t=Trace::default();
                clip_hull_counted(hull,a,b,h,&mut t,&mut counts);
                if t.start_solid || t.fraction<1. {
                    return Some((true,true));
                }
            }
        }
        // Short lattice edges are usually clear. The witness above is exact when it hits,
        // so a miss traverses directly.
        if (b-a).length_squared()<=160.*160. {
            return Some((self.blocked_any(0,g,a,b,h,q,&mut counts,skip),false));
        }
        let blocked=self.find_blocker(0,g,a,b,h,q,&mut counts,hint,skip);
        Some((blocked,false))
    }
    #[allow(clippy::too_many_arguments)]
    fn find_blocker(&self,id:u32,g:&StaticGeometry,a:Vec3,b:Vec3,h:Vec3,q:&SweepBounds,
        counts:&mut Counts, hint:&mut Option<BlockHint>, skip:&[u64]) -> bool {
        let n=&self.nodes[id as usize];
        if !q.overlaps(n.bounds) { return false; }
        if n.second&LEAF==0 {
            return self.find_blocker(n.first,g,a,b,h,q,counts,hint,skip)
                || self.find_blocker(n.second,g,a,b,h,q,counts,hint,skip);
        }
        for &rank in &self.indices[n.first as usize..n.first as usize+(n.second&!LEAF) as usize] {
            let original=self.order[rank as usize]; let hull=&g.hulls[original.hull as usize];
            if skipped(skip, original.hull) || !q.overlaps(hull.bounds) { continue; }
            let mut t=Trace::default();clip_hull_counted(hull,a,b,h,&mut t,counts);
            if t.start_solid || t.fraction<1. {
                let witness=hint.get_or_insert_with(BlockHint::default);
                witness.rank=rank;witness.leaf=n.bounds;
                return true;
            }
        }
        false
    }
    /// `trace` that returns at the first admitted candidate changing the result. Every change
    /// `clip_hull` makes is a start in solid or a fraction below 1, so this is `trace`'s yes/no answer.
    #[cfg(test)]
    pub fn blocked(&self,g:&StaticGeometry,a:Vec3,b:Vec3,h:Vec3,q:&SweepBounds,c:&mut Counts)->Option<bool> {
        self.blocked_skip(g,a,b,h,q,c,&[])
    }
    /// `blocked` over the hulls `skip` keeps.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn blocked_skip(&self,g:&StaticGeometry,a:Vec3,b:Vec3,h:Vec3,q:&SweepBounds,c:&mut Counts,skip:&[u64])->Option<bool> {
        if !self.finite||!a.is_finite()||!b.is_finite()||!h.is_finite()||h.cmplt(Vec3::ZERO).any()||!(b-a).is_finite()||
            !q.inverse.is_finite()||!q.padding.is_finite()||!q.bounds.min.is_finite()||!q.bounds.max.is_finite(){return None;}
        if crate::sim_maps::sweep_any() {
            return Some(self.blocked_any(0, g, a, b, h, q, c, skip));
        }
        let mut candidates=[0u32;CANDIDATES];let mut len=0;
        if !self.gather(0,g,q,&mut candidates,&mut len,c){return None;}
        candidates[..len].sort_unstable();
        let mut cache=[NONE;CERT_CACHE];let none=bits(Trace::default());
        for &rank in &candidates[..len] {
            let original=self.order[rank as usize];
            if skipped(skip, original.hull) { continue; }
            let hull=&g.hulls[original.hull as usize];
            c.clipped+=1;let mut proposed=Trace::default();
            clip_hull_counted(hull,a,b,h,&mut proposed,c);
            if bits(proposed)!=none&&self.admitted(original.leaf,q,&mut cache,c){return Some(true);}
        }
        Some(false)
    }
}
pub(super) fn bits(t:Trace)->[u32;6] {
    [t.fraction.to_bits(),t.normal.x.to_bits(),t.normal.y.to_bits(),t.normal.z.to_bits(),t.start_solid as u32,t.all_solid as u32]
}
#[cfg(test)]
mod tests;
