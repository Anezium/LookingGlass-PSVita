//! Version-one Alice PathSearch archive. Edges remain directed and are
//! rechecked against the live hull before use.
use super::*;
use anyhow::{bail, ensure, Context};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
#[cfg(test)]
pub(crate) mod burst;

#[derive(Debug)]
pub(crate) struct Graph {
    nodes: Vec<Node>,
    edge_count: usize,
    /// Search storage reused by every route search on this graph, so a
    /// steady-state search allocates nothing. Never carried by a save.
    scratch: RefCell<Scratch>,
}
#[derive(Debug)]
struct Node {
    at: Vec3,
    name: String,
    /// Index of this node's first edge in the flattened edge order.
    first_edge: usize,
    edges: Vec<Edge>,
}

/// The path graph as one resident sees it: the shared graph and the resident's
/// stable stagger slot, its index in the level's actor list.
#[derive(Clone, Copy)]
pub(crate) struct Paths<'a> {
    pub graph: &'a Graph,
    pub slot: usize,
}

#[derive(Debug, Default)]
struct Scratch {
    costs: Vec<u32>,
    parents: Vec<u32>,
    queue: BinaryHeap<Reverse<(u32, usize)>>,
    memo: EdgeMemo,
}

/// Rise per unit run of the steepest floor the retail walk mover accepts (normal z 0.7).
const RETAIL_RISE: f32 = 1.0202;

#[cfg(test)]
impl Graph {
    /// Raise every node by `lift(node)`: the same graph draped over a fixture floor.
    pub(crate) fn drape(&mut self, lift: impl Fn(Vec3) -> f32) {
        for n in &mut self.nodes { n.at.z += lift(n.at); }
    }
    /// The most walk steps one search can take on this graph: 128 pops, each checking the
    /// walkable out-edges of the node it settles (the nodes with the longest edges first),
    /// one goal check of at most 12 steps per pop, and attachments to every node. A walk
    /// step is one 12-unit `edge` sub-step, one `walk_body` call.
    pub(crate) fn max_walk_steps(&self) -> (usize, usize) {
        let steps = |a: Vec3, b: Vec3| ((b - a).with_z(0.).length() / 12.).ceil().max(1.) as usize;
        let mut per_node: Vec<(usize, usize)> = self.nodes.iter().map(|n| {
            let walkable = n.edges.iter().filter(|e| (n.at.z - self.nodes[e.to].at.z).abs() <= 64.);
            walkable.fold((0, 0), |(checks, walk), e| (checks + 1, walk + steps(n.at, self.nodes[e.to].at)))
        }).collect();
        per_node.sort_by(|a, b| b.1.cmp(&a.1));
        let pops = per_node.len().min(128);
        let walk = per_node[..pops].iter().map(|n| n.1).sum::<usize>() + pops * 12 + self.nodes.len() * 12;
        per_node.sort_by(|a, b| b.0.cmp(&a.0));
        let checks = per_node[..pops].iter().map(|n| n.0).sum();
        (checks, walk)
    }
}

/// Whether `half` walks from `at` to `dst` and ends within 8 units of its height: the live
/// recheck of one directed edge, under the world's ground rule (NAV-06).
pub(crate) fn edge_supported(world: &World, at: Vec3, dst: Vec3, half: Vec3) -> bool {
    super::edge(world, at, dst, half, None).is_some_and(|p| (p.z - dst.z).abs() <= 8.)
}

/// Hull sizes that can share directed edge answers inside one scope.
const MEMO_HULLS: usize = 4;
/// Directed edge answers shared by the searches of one `RouteScope`. An entry
/// holds `epoch << 1 | supported` and counts only when its epoch is the open
/// scope's, so opening a scope forgets every earlier answer without a clear.
#[derive(Debug, Default)]
struct EdgeMemo {
    /// Address of the World the open scope borrows; zero when no scope is open.
    world: usize,
    epoch: u32,
    hulls: Vec<MemoHull>,
}
#[derive(Debug)]
struct MemoHull {
    half: [u32; 3],
    epoch: u32,
    edges: Vec<u32>,
}

impl EdgeMemo {
    /// The memo slot for `half` in the open scope. A slot last used by an
    /// earlier scope is reassigned; its entries are already stale.
    fn claim(&mut self, half: Vec3, edge_count: usize) -> Option<usize> {
        let half = half.to_array().map(f32::to_bits);
        let epoch = self.epoch;
        if let Some(i) = self.hulls.iter().position(|h| h.epoch == epoch && h.half == half) {
            return Some(i);
        }
        if let Some(i) = self.hulls.iter().position(|h| h.epoch != epoch) {
            self.hulls[i].half = half;
            self.hulls[i].epoch = epoch;
            return Some(i);
        }
        if self.hulls.len() < MEMO_HULLS {
            self.hulls.push(MemoHull { half, epoch, edges: vec![0; edge_count] });
            return Some(self.hulls.len() - 1);
        }
        None
    }
}

/// Holds the World borrowed while shared edge answers live. Dropping it ends
/// the scope, so the next frame sweeps every edge again against moved supports.
pub(crate) struct RouteScope<'a>(Option<&'a Graph>);
impl Drop for RouteScope<'_> {
    fn drop(&mut self) {
        if let Some(graph) = self.0 {
            graph.scratch.borrow_mut().memo.world = 0;
        }
    }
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
        let mut edge_count = 0;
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
            nodes.push(Node { at, name, first_edge: edge_count, edges });
            edge_count += connections;
        }
        if !search.0.is_empty() { bail!("Trailing PathSearch data"); }
        Ok(Self { nodes, edge_count, scratch: RefCell::default() })
    }

    /// Inside the returned scope, route searches against `world` share their
    /// directed edge answers. The scope borrows `world`, and every solid a sweep
    /// reads is published through `&mut World`, so a shared answer is the one a
    /// fresh sweep would give. A nested scope shares the outer one.
    pub(crate) fn route_scope<'a>(&'a self, world: &'a World) -> RouteScope<'a> {
        let mut scratch = self.scratch.borrow_mut();
        let memo = &mut scratch.memo;
        if memo.world != 0 { return RouteScope(None); }
        memo.world = world as *const World as usize;
        memo.epoch += 1;
        // Entries of the last wrap would read as current; zero is what a new entry holds.
        if memo.epoch >= 1 << 31 {
            for hull in &mut memo.hulls {
                hull.edges.fill(0);
                hull.epoch = 0;
            }
            memo.epoch = 1;
        }
        RouteScope(Some(self))
    }

    /// Write into `path` the lowest-cost supported directed route, with a live
    /// hull check on attachment, edges and departure, or leave it empty. A
    /// closed door invalidates its edge.
    pub(super) fn grounded_route(
        &self, world: &World, from: Vec3, goal: Vec3, half: Vec3, path: &mut Vec<Vec3>,
    ) {
        let _no_bodies = world.without_body_mover();
        #[cfg(test)]
        let _route = burst::RouteCount::begin();
        path.clear();
        // Under the retail ground rule a node up or down a walkable ramp is in reach: the
        // height allowance grows with the run at the steepest walkable slope (normal z 0.7,
        // rise 1.02 per unit). `supported` still walks the hull to it.
        let rise = match world.npc_ground() {
            crate::collision::NpcGround::Legacy => 0.,
            crate::collision::NpcGround::Retail => RETAIL_RISE,
        };
        let end = |at: Vec3, dst: Vec3| (at.z - dst.z).abs() <= 16. + rise * (at - dst).truncate().length()
            && at.distance_squared(dst) <= 144. * 144.;
        let supported = |at: Vec3, dst: Vec3| edge_supported(world, at, dst, half);
        let mut scratch = self.scratch.borrow_mut();
        let Scratch { costs, parents, queue, memo } = &mut *scratch;
        costs.clear();
        costs.resize(self.nodes.len(), u32::MAX);
        parents.clear();
        parents.resize(self.nodes.len(), u32::MAX);
        queue.clear();
        let hull = (memo.world == world as *const World as usize)
            .then(|| memo.claim(half, self.edge_count)).flatten();
        let epoch = memo.epoch;
        #[cfg(test)]
        burst::record(|w| {
            w.routes += 1;
            w.cost_len = costs.len();
            w.parent_len = parents.len();
        });
        for (i, node) in self.nodes.iter().enumerate() {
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
            let node = &self.nodes[id];
            if end(node.at, goal) && supported(node.at, goal) {
                path.extend([goal, node.at]);
                let mut current = id;
                while let Some(&parent) = parents.get(current).filter(|&&p| p != u32::MAX) {
                    if path.len() == 32 {
                        path.clear();
                        return;
                    }
                    path.push(self.nodes[parent as usize].at);
                    current = parent as usize;
                }
                path.reverse();
                return;
            }
            for (k, e) in node.edges.iter().enumerate() {
                let next = &self.nodes[e.to];
                let candidate = cost + e.cost.max(1);
                // Directed authored jumps/drops belong to a different behavior.
                if candidate < costs[e.to] && (node.at.z - next.at.z).abs() <= 64. {
                    #[cfg(test)]
                    burst::record(|w| w.edge_checks += 1);
                    let entry = hull.map(|h| &mut memo.hulls[h].edges[node.first_edge + k]);
                    let ok = match entry {
                        Some(entry) if *entry >> 1 == epoch => {
                            #[cfg(test)]
                            burst::record(|w| w.memo_hits += 1);
                            *entry & 1 == 1
                        }
                        Some(entry) => {
                            let ok = supported(node.at, next.at);
                            *entry = epoch << 1 | u32::from(ok);
                            ok
                        }
                        None => supported(node.at, next.at),
                    };
                    if !ok { continue; }
                    costs[e.to] = candidate;
                    parents[e.to] = id as u32;
                    queue.push(Reverse((candidate, e.to)));
                    #[cfg(test)]
                    burst::queue(queue.len(), queue.capacity());
                }
            }
        }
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
        assert_eq!(graph.nodes.len(), 465);
        let id = |name| graph.nodes.iter().position(|node| node.name == name).unwrap();
        let top = id("red_bishop2_dest1");
        let bottom = id("t94");
        assert_eq!(graph.nodes[top].at.z - graph.nodes[bottom].at.z, 192.);
        assert!(graph.nodes[top].edges.iter().any(|e| e.to == bottom));
        assert!(!graph.nodes[bottom].edges.iter().any(|e| e.to == top));
        assert!(Graph::parse(&bytes[..bytes.len() - 1]).is_err());
        Ok(())
    }

    /// NAV-06 census: for every stock `.pth`, the directed walkable edges (height change at
    /// most 64) that the live hull rejects under the legacy and the retail ground rule, per
    /// hull half-width. Slow, so ignored: `cargo test --release pth_ramp_census -- --ignored
    /// --nocapture`. Edges are checked in the map's player world, as residents walk there.
    #[test]
    #[ignore]
    fn pth_ramp_census() -> anyhow::Result<()> {
        use crate::collision::NpcGround;
        const HULLS: [f32; 6] = [16., 24., 32., 38., 44., 52.];
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let base = std::path::PathBuf::from(base);
        let names: Vec<String> = crate::assets::Assets::open(&base)?
            .names().filter(|n| n.ends_with(".pth")).map(str::to_owned).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let rows = std::sync::Mutex::new(Vec::new());
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| -> anyhow::Result<()> {
                    let mut assets = crate::assets::Assets::open(&base)?;
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(name) = names.get(i) else { return Ok(()) };
                        let bsp = name.replace(".pth", ".bsp");
                        if !assets.contains(&bsp) {
                            rows.lock().unwrap().push((name.clone(), 0, None));
                            continue;
                        }
                        let graph = Graph::parse(&assets.read(name)?)?;
                        let map = crate::bsp::Bsp::parse(&assets.read(&bsp)?)?;
                        let mut world = World::from_bsp(&map)?;
                        let edges: Vec<(Vec3, Vec3)> = graph.nodes.iter().flat_map(|n| {
                            n.edges.iter().map(|e| (n.at, graph.nodes[e.to].at))
                        }).filter(|(a, b)| (a.z - b.z).abs() <= 64.).collect();
                        let mut counts = [[0usize; 2]; HULLS.len()];
                        let mut causes = [[0usize; CAUSES.len()]; HULLS.len()];
                        for (h, hull) in HULLS.iter().enumerate() {
                            let half = vec3(*hull, *hull, 40.);
                            for (g, ground) in [NpcGround::Legacy, NpcGround::Retail].into_iter().enumerate() {
                                world.set_npc_ground(ground);
                                for (a, b) in &edges {
                                    let cause = edge_failure(&world, *a, *b, half);
                                    assert_eq!(cause.is_some(), !edge_supported(&world, *a, *b, half), "{name} {a} {b}");
                                    let Some(cause) = cause else { continue };
                                    counts[h][g] += 1;
                                    if ground == NpcGround::Retail { causes[h][cause] += 1; }
                                }
                            }
                        }
                        rows.lock().unwrap().push((name.clone(), edges.len(), Some((counts, causes))));
                    }
                });
            }
        });
        let mut rows = rows.into_inner().unwrap();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut total = [[0usize; 2]; HULLS.len()];
        let mut total_causes = [[0usize; CAUSES.len()]; HULLS.len()];
        let mut edges = 0;
        println!("[pth-census] archive edges | rejected legacy/retail at half {HULLS:?}");
        for (name, count, counts) in &rows {
            let Some((counts, causes)) = counts else {
                println!("[pth-census] {name} no bsp");
                continue;
            };
            edges += count;
            let cells: Vec<String> = counts.iter().map(|[l, r]| format!("{l}/{r}")).collect();
            println!("[pth-census] {name} {count} | {}", cells.join(" "));
            for (t, c) in total.iter_mut().zip(counts) {
                t[0] += c[0];
                t[1] += c[1];
            }
            for (t, c) in total_causes.iter_mut().zip(causes) {
                for (t, c) in t.iter_mut().zip(c) { *t += c; }
            }
            let cells: Vec<String> = causes.iter().map(|c| c.map(|n| n.to_string()).join("/")).collect();
            println!("[pth-cause] {name} | {}", cells.join(" "));
        }
        let cells: Vec<String> = total.iter().map(|[l, r]| format!("{l}/{r}")).collect();
        println!("[pth-census] TOTAL archives={} edges={edges} | {}", rows.len(), cells.join(" "));
        println!("[pth-cause] retail first failing outcome per rejected edge, {} at half {HULLS:?}", CAUSES.join("/"));
        let cells: Vec<String> = total_causes.iter().map(|c| c.map(|n| n.to_string()).join("/")).collect();
        println!("[pth-cause] TOTAL | {}", cells.join(" "));
        Ok(())
    }

    /// Why `edge_supported` refuses an edge: the outcome of the first 12-unit sub-step that
    /// does not reach its target, or `EndHeight` when the walk ends more than 8 off the node.
    const CAUSES: [&str; 6] = ["Blocked", "BlockedFall", "Stuck", "Liquid", "EndHeight", "Moved"];
    fn edge_failure(world: &World, at: Vec3, dst: Vec3, half: Vec3) -> Option<usize> {
        use crate::combat::MoveOutcome;
        let delta = (dst - at).with_z(0.);
        let steps = (delta.length() / 12.).ceil().max(1.) as usize;
        let step = delta / steps as f32;
        let mut p = at;
        for _ in 0..steps {
            let w = crate::combat::walk_body_result(world, p, step, half, 0, None, world.npc_ground());
            if w.feet.truncate().distance_squared((p + step).truncate()) > 0.1 {
                return Some(match w.outcome {
                    MoveOutcome::Blocked => 0,
                    MoveOutcome::BlockedFall => 1,
                    MoveOutcome::Stuck => 2,
                    MoveOutcome::Liquid => 3,
                    MoveOutcome::Moved => 5,
                    MoveOutcome::BlockedBody => unreachable!("path edges ignore bodies"),
                });
            }
            p = w.feet;
        }
        ((p.z - dst.z).abs() > 8.).then_some(4)
    }

    /// The most work one search can do on each shipped graph: 128 pops, each
    /// settling one node and checking its walkable out-edges once, one goal
    /// check of at most 12 walk steps per pop, and attachments to every node.
    /// Walk steps are the 12-unit `edge` sub-steps that each sweep the hull.
    #[test]
    fn retail_graphs_bound_one_search() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let names: Vec<String> = assets.names().filter(|n| n.ends_with(".pth")).map(str::to_owned).collect();
        assert!(!names.is_empty());
        for name in names {
            let graph = Graph::parse(&assets.read(&name)?)?;
            let (checks, walk) = graph.max_walk_steps();
            println!("PTH bound {name} nodes={} edges={} max_edge_checks={checks} max_walk_steps={walk}",
                graph.nodes.len(), graph.edge_count);
        }
        Ok(())
    }

    fn line_graph() -> Graph {
        let mut nodes = Vec::new();
        let mut first_edge = 0;
        for (x, to) in [(0., &[1][..]), (170., &[2][..]), (340., &[][..])] {
            nodes.push(Node {
                at: vec3(x, 0., 0.125), name: String::new(), first_edge,
                edges: to.iter().map(|&to| Edge { to, cost: 170, _clearance: [128; 16], _entity: 0 }).collect(),
            });
            first_edge += to.len();
        }
        Graph { nodes, edge_count: first_edge, scratch: RefCell::default() }
    }

    fn route(graph: &Graph, world: &World, from: Vec3, goal: Vec3, half: Vec3) -> Vec<Vec3> {
        let mut path = vec![Vec3::NAN];
        graph.grounded_route(world, from, goal, half, &mut path);
        path
    }

    #[test]
    fn route_rechecks_doors_and_rejects_unsupported_edges() {
        let graph = line_graph();
        let floor = (vec3(-100., -80., -32.), vec3(500., 80., 0.));
        let mut world = World::fixture(&[floor]);
        let start = graph.nodes[0].at;
        let goal = graph.nodes[2].at;
        let half = vec3(12., 12., 32.);
        assert!(!route(&graph, &world, start, goal, half).is_empty());
        assert!(route(&graph, &world, goal, start, half).is_empty());
        world.set_dynamic(vec![crate::collision::Collider::fixture(
            vec3(90., -80., 0.), vec3(110., 80., 128.))]);
        assert!(route(&graph, &world, start, goal, half).is_empty());
        let gap = World::fixture(&[(floor.0, vec3(90., 80., 0.)),
            (vec3(140., -80., -32.), floor.1)]);
        assert!(route(&graph, &gap, start, goal, half).is_empty());
    }

    #[test]
    fn shared_edge_answers_match_fresh_sweeps_and_end_with_their_scope() {
        let graph = line_graph();
        let floor = (vec3(-100., -80., -32.), vec3(500., 80., 0.));
        let mut world = World::fixture(&[floor]);
        let (start, goal, half) = (graph.nodes[0].at + Vec3::X, graph.nodes[2].at, vec3(12., 12., 32.));
        let fresh = route(&graph, &world, start, goal, half);
        assert_eq!(fresh.len(), 4);
        let bits = |path: &[Vec3]| path.iter().map(|p| p.to_array().map(f32::to_bits)).collect::<Vec<_>>();
        {
            let _scope = graph.route_scope(&world);
            burst::take();
            let first = route(&graph, &world, start, goal, half);
            let cold = burst::take();
            let second = route(&graph, &world, start, goal, half);
            let warm = burst::take();
            assert_eq!((bits(&first), bits(&second)), (bits(&fresh), bits(&fresh)));
            assert_eq!((cold.memo_hits, warm.memo_hits), (0, warm.edge_checks));
            assert!(warm.edge_checks > 0 && warm.sweeps < cold.sweeps);
            // Another hull and another world never read these answers.
            assert!(route(&graph, &world, start, goal, vec3(12., 12., 64.)).len() == 4);
            let gap = World::fixture(&[(floor.0, vec3(90., 80., 0.)),
                (vec3(140., -80., -32.), floor.1)]);
            assert!(route(&graph, &gap, start, goal, half).is_empty());
            assert_eq!(burst::take().memo_hits, 0);
        }
        // A support that moves between scopes is swept again, never remembered.
        world.set_dynamic(vec![crate::collision::Collider::fixture(
            vec3(250., -80., 0.), vec3(270., 80., 128.))]);
        let _scope = graph.route_scope(&world);
        assert!(route(&graph, &world, start, goal, half).is_empty());
        assert_eq!(burst::take().memo_hits, 0);
    }

    #[test]
    fn steady_state_search_reuses_its_storage() {
        let graph = line_graph();
        let world = World::fixture(&[(vec3(-100., -80., -32.), vec3(500., 80., 0.))]);
        let (start, goal, half) = (graph.nodes[0].at + Vec3::X, graph.nodes[2].at, vec3(12., 12., 32.));
        let mut path = Vec::with_capacity(32);
        graph.grounded_route(&world, start, goal, half, &mut path);
        let _scope = graph.route_scope(&world);
        graph.grounded_route(&world, start, goal, half, &mut path);
        burst::take();
        let alloc = crate::kernel_alloc::Scope::begin();
        graph.grounded_route(&world, start, goal, half, &mut path);
        let found = path.len();
        graph.grounded_route(&world, goal, start, half, &mut path);
        let allocations = alloc.finish();
        let work = burst::take();
        assert_eq!((found, path.len(), work.routes), (4, 0, 2));
        assert_eq!((allocations, work.route_allocations), (0, 0));
    }
}
