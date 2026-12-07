use super::*;
use crate::{
    assets::Assets,
    combat::navigation::{pth::{burst, Graph, Paths}, Detour},
    kernel_alloc,
};

/// Four Heart and four Spade guards on the retail funhouse graph, blocked by a
/// sealed wall with a reachable ground layer behind them. A controlled floor
/// isolates route work from map load and art.
fn blocked_guards() -> Result<(Graph, World, Vec3, [Guard; 8])> {
    let world = World::fixture(&[
        (vec3(-8192., -8192., -32.), vec3(8192., 8192., 0.)),
        (vec3(1624., -8192., 0.), vec3(1640., 8192., 256.)),
    ]);
    blocked_guards_on(world, |_| 0.)
}

/// The same guards on `world`, whose floor height at a point is `floor`. Guards and path
/// nodes are raised to where the widest guard box (half 38) rests: on its highest corner.
fn blocked_guards_on(world: World, floor: impl Fn(Vec2) -> f32) -> Result<(Graph, World, Vec3, [Guard; 8])> {
    let rest = |p: Vec2| [vec2(-38., -38.), vec2(38., -38.), vec2(-38., 38.), vec2(38., 38.)]
        .iter().map(|c| floor(p + *c)).fold(f32::MIN, f32::max);
    let base = std::env::var_os("ALICE_BASE_DIR")
        .ok_or_else(|| anyhow::anyhow!("ALICE_BASE_DIR is required"))?;
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let mut graph = Graph::parse(&assets.read("maps/funhouse.pth")?)?;
    graph.drape(|p| rest(p.truncate()));
    let eye = vec3(2400., 2424., 64.);
    let guards: [Guard; 8] = std::array::from_fn(|i| {
        let kind = if i % 2 == 0 { Kind::Heart } else { Kind::Spade };
        let y = 2184. + i as f32 * 80.;
        let mut g = Guard::new(kind, vec3(0., y, rest(vec2(1600., y)) + 0.125), 0., 1., i);
        g.feet.x = 1624. - g.target(i).half.x - 0.125;
        g.place(&world);
        g.set(Phase::Run);
        g.last_seen = eye;
        g.memory = 6.;
        g
    });
    Ok((graph, world, eye, guards))
}

#[test]
#[ignore = "requires ALICE_BASE_DIR retail path archive"]
fn blocked_guard_burst_exhausts_the_search_budget() -> Result<()> {
    let (graph, world, eye, guards) = blocked_guards()?;
    // Worst case: every guard shares one stagger phase and searches on the same
    // tick, as eight guards whose slots are equal modulo eight would.
    let mut expected = None;
    for trial in 0..4 {
        let mut batch = guards.clone();
        let mut feedback = Feedback::default();
        burst::take();
        let start = std::time::Instant::now();
        let alloc = kernel_alloc::Scope::begin();
        {
            let _frame = graph.route_scope(&world);
            for g in &mut batch {
                g.step_with_paths(&world, eye, &Clips, &mut feedback, Some(Paths { graph: &graph, slot: 0 }));
            }
        }
        let allocations = alloc.finish();
        let elapsed = start.elapsed();
        let work = burst::take();
        assert_eq!(work.routes, batch.len());
        assert_eq!(work.pops, 128 * batch.len());
        assert!(batch.iter().all(|g| !g.detour.has_waypoints()));
        assert_eq!((work.cost_len, work.parent_len), (381, 381));
        assert!(work.sweeps > (work.edge_checks - work.memo_hits) as u64 && work.memo_hits > 0);
        // The first search ever sizes the shared storage. Later frames reuse it.
        if trial > 0 {
            assert_eq!(work.route_allocations, 0);
            if let Some(first) = expected {
                assert_eq!((work, allocations), first);
            }
            expected = Some((work, allocations));
        }
        println!(
            "PTH funhouse synchronized trial={trial} guards=8 {work:?} allocations={allocations} elapsed_us={}",
            elapsed.as_micros()
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires ALICE_BASE_DIR retail path archive"]
fn blocked_guard_burst_staggers_over_server_frames() -> Result<()> {
    let (graph, world, eye, guards) = blocked_guards()?;
    // Warm the shared storage and both hull slots as the first frames of a level would.
    for g in &guards[..2] {
        let _frame = graph.route_scope(&world);
        g.clone().step_with_paths(&world, eye, &Clips, &mut Feedback::default(), Some(Paths { graph: &graph, slot: 0 }));
    }
    for trial in 0..2 {
        let mut batch = guards.clone();
        let mut first = [None; 8];
        let mut per_tick = Vec::new();
        let mut total = burst::Work::default();
        let mut allocations = 0;
        let mut slowest = std::time::Duration::ZERO;
        let mut max_tick_sweeps = 0;
        let start = std::time::Instant::now();
        // One retry period plus the longest wait, each tick its own frame so no
        // answer outlives the tick that swept it.
        for tick in 0..72 {
            let mut feedback = Feedback::default();
            burst::take();
            let tick_start = std::time::Instant::now();
            let alloc = kernel_alloc::Scope::begin();
            {
                let _frame = graph.route_scope(&world);
                for (slot, g) in batch.iter_mut().enumerate() {
                    let routes = burst::peek().routes;
                    g.step_with_paths(&world, eye, &Clips, &mut feedback, Some(Paths { graph: &graph, slot }));
                    if burst::peek().routes > routes && first[slot].is_none() {
                        first[slot] = Some(tick);
                    }
                }
            }
            allocations += alloc.finish();
            slowest = slowest.max(tick_start.elapsed());
            let work = burst::take();
            per_tick.push(work.routes);
            max_tick_sweeps = max_tick_sweeps.max(work.sweeps);
            total.routes += work.routes;
            total.pops += work.pops;
            total.edge_checks += work.edge_checks;
            total.attachment_checks += work.attachment_checks;
            total.memo_hits += work.memo_hits;
            total.sweeps += work.sweeps;
            total.route_allocations += work.route_allocations;
            total.queue_peak = total.queue_peak.max(work.queue_peak);
        }
        let elapsed = start.elapsed();
        // Slot s first searches s server frames (6 ticks each) after blocking,
        // give or take the step that rounding leaves on the wait.
        for (slot, tick) in first.iter().enumerate() {
            let tick = tick.expect("every blocked guard searches within one retry period");
            assert!((6 * slot..=6 * slot + 1).contains(&tick), "slot {slot} first searched at tick {tick}");
            assert!(Detour::stagger(slot) <= 0.35);
        }
        let max_tick = per_tick.iter().copied().max().unwrap_or(0);
        // Frames of a 20 Hz display, six ticks each.
        let max_frame = per_tick.chunks(6).map(|w| w.iter().sum::<usize>()).max().unwrap_or(0);
        assert_eq!(max_tick, 1);
        assert_eq!(max_frame, 1);
        // Route searches allocate nothing. The guard step outside them keeps its
        // own allocation per guard and tick, unchanged from the baseline fixture.
        assert_eq!(total.route_allocations, 0);
        println!(
            "PTH funhouse staggered trial={trial} guards=8 ticks=72 first_search_ticks={first:?} \
             max_searches_per_tick={max_tick} max_searches_per_6_ticks={max_frame} \
             max_sweeps_per_tick={max_tick_sweeps} {total:?} \
             allocations={allocations} slowest_tick_us={} elapsed_us={}",
            slowest.as_micros(), elapsed.as_micros()
        );
    }
    Ok(())
}

/// Wave 3 review N5: the synchronized burst under the retail ground rule, on the flat floor
/// and on a 6 degree slope with the graph draped over it (above the bottom check's fast
/// path, so every walk step runs the 93-unit probes). Every search stays inside the PTH bound: 128 pops per guard, and at most
/// 13 sweeps per walk step (lift, horizontal, the unlifted retry, down, four fast-path
/// probes, five bottom probes; legacy: 7) times the graph's most walk steps per search.
#[test]
#[ignore = "requires ALICE_BASE_DIR retail path archive"]
fn blocked_guard_burst_is_bounded_under_the_retail_rule() -> Result<()> {
    use crate::collision::NpcGround;
    let rise = 6f32.to_radians().tan();
    let flat = || World::fixture(&[
        (vec3(-8192., -8192., -32.), vec3(8192., 8192., 0.)),
        (vec3(1624., -8192., 0.), vec3(1640., 8192., 256.)),
    ]);
    let sloped = || {
        let mut world = World::fixture(&[
            (vec3(-8192., -8192., -4000.), vec3(8192., 8192., 4000.)),
            (vec3(1624., -8192., -4000.), vec3(1640., 8192., 4000.)),
        ]);
        world.tilt_fixture_hull(0, vec3(0., -rise, 1.), vec3(0., 2400., 0.));
        world
    };
    let mut report = Vec::new();
    for (name, ground, slope) in [("legacy flat", NpcGround::Legacy, false), ("retail flat", NpcGround::Retail, false),
                                  ("retail 6deg", NpcGround::Retail, true)] {
        let mut world = if slope { sloped() } else { flat() };
        world.set_npc_ground(ground);
        let floor = |p: Vec2| if slope { rise * (p.y - 2400.) } else { 0. };
        let (graph, world, _, guards) = blocked_guards_on(world, floor)?;
        // Alice beyond the wall, on the floor.
        let eye = vec3(2400., 2424., floor(vec2(2400., 2424.)) + 64.);
        assert!(slope || eye.z == 64.);
        let (_, walk_steps) = graph.max_walk_steps();
        let per_step = if ground == NpcGround::Retail { 13 } else { 7 };
        // The first search on a graph sizes its storage; measure the second frame.
        let mut work = burst::Work::default();
        let mut batch = guards.clone();
        for _ in 0..2 {
            batch = guards.clone();
            let mut feedback = Feedback::default();
            burst::take();
            {
                let _frame = graph.route_scope(&world);
                for g in &mut batch {
                    g.step_with_paths(&world, eye, &Clips, &mut feedback, Some(Paths { graph: &graph, slot: 0 }));
                }
            }
            work = burst::take();
        }
        assert_eq!(work.routes, batch.len(), "{name}");
        assert!(work.pops <= 128 * batch.len(), "{name}: {work:?}");
        assert_eq!(work.route_allocations, 0, "{name}");
        let bound = (per_step * walk_steps * batch.len()) as u64;
        assert!(work.sweeps <= bound, "{name}: {} sweeps over the bound {bound}", work.sweeps);
        println!("PTH funhouse burst {name}: guards=8 {work:?} sweep_bound={bound}");
        report.push((name, work.sweeps, work.pops));
    }
    println!("N5 burst sweeps/pops: {report:?}");
    Ok(())
}
