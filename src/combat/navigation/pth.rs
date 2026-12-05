//! Version-one Alice PathSearch archive. Edges remain directed and are
//! rechecked against the live hull before use.
use super::*;
use anyhow::{bail, ensure, Context};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
#[cfg(test)]
pub(crate) mod burst;

#[derive(Debug)]
pub(crate) struct Graph(Vec<Node>);
#[derive(Debug)]
struct Node {
    at: Vec3,
    name: String,
    edges: Vec<Edge>,
}

#[derive(Debug)]
struct Edge {
    to: usize,
    cost: u32,
    // Preserve the per-width clearance table and conditional entity reference.
    // The live body remains authoritative until their native indexing is proven.
    _clearance: [u8; 16],
    _entity: u32,
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> anyhow::Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).context("Truncated path archive")?;
        self.0 = tail;
        Ok(head)
    }
    fn u16(&mut self) -> anyhow::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> anyhow::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn string(&mut self) -> anyhow::Result<&'a str> {
        let len = self.u32()? as usize;
        ensure!(len <= 1024, "Oversized path string");
        Ok(std::str::from_utf8(self.take(len)?)?)
    }
    fn object(&mut self, class: &str, ordinal: usize) -> anyhow::Result<Reader<'a>> {
        ensure!(self.u32()? == 15, "Expected archived path object");
        let bytes = self.u32()? as usize;
        ensure!(self.string()? == class, "Unexpected path object class");
        ensure!(self.u32()? as usize == ordinal, "Path object order changed");
        Ok(Reader(self.take(bytes)?))
    }
}

impl Graph {
    pub(crate) fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader(bytes);
        ensure!(r.take(4)? == b"ALIC" && r.u32()? == 1
            && r.string()? == "Alice Archive Version 1", "Unsupported path archive");
        let objects = r.u32()? as usize;
        ensure!(r.u32()? == 6, "Missing PathSearch metadata");
        let count = r.u32()? as usize;
        ensure!(count <= 8192 && objects == count + 1, "Invalid path node count");
        r.take(12)?; // archive map identity vector
        // PathSearch's size spans the count and all node records.
        let mut search = r.object("PathSearch", 1)?;
        ensure!(r.0.is_empty(), "Trailing path archive data");
        ensure!(search.u32()? as usize == count, "PathSearch count disagrees");
        let mut nodes = Vec::with_capacity(count);
        for id in 0..count {
            let mut n = search.object("PathNode", id + 2)?;
            ensure!(n.u32()? as usize == id, "Path node index changed");
            n.u32()?; // node flags
            let at = vec3(f32::from_bits(n.u32()?), f32::from_bits(n.u32()?), f32::from_bits(n.u32()?));
            ensure!(at.is_finite() && at.abs().max_element() < 100_000., "Invalid path position");
            n.take(16)?; // angles and authored-angle marker
            n.string()?; // target
            let name = n.string()?.to_owned();
            n.take(12)?; // reserved node metadata
            let connections = n.u32()? as usize;
            ensure!(connections <= 64 && n.0.len() == connections * 24, "Invalid path edges");
            let mut edges = Vec::with_capacity(connections);
            for _ in 0..connections {
                let to = n.u16()? as usize;
                let cost = u32::from(n.u16()?);
                ensure!(to < count && to != id, "Invalid path edge destination");
                let _clearance = n.take(16)?.try_into()?;
                let _entity = n.u32()?;
                edges.push(Edge { to, cost, _clearance, _entity });
            }
            nodes.push(Node { at, name, edges });
        }
        if !search.0.is_empty() { bail!("Trailing PathSearch data"); }
        Ok(Self(nodes))
    }

    /// Take the lowest-cost supported directed route, with a live hull check
    /// on attachment, edges and departure. A closed door invalidates its edge.
    pub(super) fn grounded_route(&self, world: &World, from: Vec3, goal: Vec3, half: Vec3) -> Vec<Vec3> {
        #[cfg(test)]
        let _route = burst::RouteCount::begin();
        let end = |at: Vec3, dst: Vec3| (at.z - dst.z).abs() <= 16.
            && at.distance_squared(dst) <= 144. * 144.;
        let supported = |at: Vec3, dst: Vec3| {
            super::edge(world, at, dst, half, None)
                .is_some_and(|p| (p.z - dst.z).abs() <= 8.)
        };
        let mut queue = BinaryHeap::new();
        let mut costs = vec![u32::MAX; self.0.len()];
        let mut parents: Vec<Option<usize>> = vec![None; self.0.len()];
        #[cfg(test)]
        burst::record(|w| {
            w.routes += 1;
            w.cost_len = costs.len();
            w.parent_len = parents.len();
        });
        for (i, node) in self.0.iter().enumerate() {
            if end(from, node.at) {
                #[cfg(test)]
                burst::record(|w| w.attachment_checks += 1);
                if !supported(from, node.at) { continue; }
                costs[i] = from.distance(node.at) as u32;
                queue.push(Reverse((costs[i], i)));
                #[cfg(test)]
                burst::queue(queue.len(), queue.capacity());
            }
        }
        for _ in 0..128 {
            let Some(Reverse((cost, id))) = queue.pop() else { break; };
            #[cfg(test)]
            burst::record(|w| w.pops += 1);
            if costs[id] != cost { continue; }
            let node = &self.0[id];
            if end(node.at, goal) && supported(node.at, goal) {
                let mut path = vec![goal, node.at];
                let mut current = id;
                while let Some(parent) = parents[current] {
                    if path.len() == 32 { return Vec::new(); }
                    path.push(self.0[parent].at);
                    current = parent;
                }
                path.reverse();
                return path;
            }
            for e in &node.edges {
                let next = &self.0[e.to];
                let candidate = cost + e.cost.max(1);
                // Directed authored jumps/drops belong to a different behavior.
                if candidate < costs[e.to] && (node.at.z - next.at.z).abs() <= 64. {
                    #[cfg(test)]
                    burst::record(|w| w.edge_checks += 1);
                    if !supported(node.at, next.at) { continue; }
                    costs[e.to] = candidate;
                    parents[e.to] = Some(id);
                    queue.push(Reverse((candidate, e.to)));
                    #[cfg(test)]
                    burst::queue(queue.len(), queue.capacity());
                }
            }
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_archive_preserves_directed_drop_and_rejects_truncation() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let bytes = assets.read("maps/wchess1.pth")?;
        let graph = Graph::parse(&bytes)?;
        assert_eq!(graph.0.len(), 465);
        let id = |name| graph.0.iter().position(|node| node.name == name).unwrap();
        let top = id("red_bishop2_dest1");
        let bottom = id("t94");
        assert_eq!(graph.0[top].at.z - graph.0[bottom].at.z, 192.);
        assert!(graph.0[top].edges.iter().any(|e| e.to == bottom));
        assert!(!graph.0[bottom].edges.iter().any(|e| e.to == top));
        assert!(Graph::parse(&bytes[..bytes.len() - 1]).is_err());
        Ok(())
    }

    #[test]
    fn route_rechecks_doors_and_rejects_unsupported_edges() {
        let node = |x, y, to: &[usize]| Node {
            at: vec3(x, y, 0.125), name: String::new(),
            edges: to.iter().map(|&to| Edge { to, cost: 170, _clearance: [128; 16], _entity: 0 }).collect(),
        };
        let graph = Graph(vec![node(0., 0., &[1]), node(170., 0., &[2]), node(340., 0., &[])]);
        let floor = (vec3(-100., -80., -32.), vec3(500., 80., 0.));
        let mut world = World::fixture(&[floor]);
        let start = graph.0[0].at;
        let goal = graph.0[2].at;
        let half = vec3(12., 12., 32.);
        assert!(!graph.grounded_route(&world, start, goal, half).is_empty());
        assert!(graph.grounded_route(&world, goal, start, half).is_empty());
        world.set_dynamic(vec![crate::collision::Collider::fixture(
            vec3(90., -80., 0.), vec3(110., 80., 128.))]);
        assert!(graph.grounded_route(&world, start, goal, half).is_empty());
        let gap = World::fixture(&[(floor.0, vec3(90., 80., 0.)),
            (vec3(140., -80., -32.), floor.1)]);
        assert!(graph.grounded_route(&gap, start, goal, half).is_empty());
    }
}
