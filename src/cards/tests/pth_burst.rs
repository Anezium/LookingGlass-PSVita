use super::*;
use crate::{
    assets::Assets,
    combat::navigation::pth::{burst, Graph},
    kernel_alloc,
};

#[test]
#[ignore = "requires ALICE_BASE_DIR retail path archive"]
fn blocked_guard_burst_exhausts_the_search_budget() -> Result<()> {
    let base = std::env::var_os("ALICE_BASE_DIR")
        .ok_or_else(|| anyhow::anyhow!("ALICE_BASE_DIR is required"))?;
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let graph = Graph::parse(&assets.read("maps/funhouse.pth")?)?;
    // Keep the stock graph's ground layer reachable while sealing every direct
    // approach. A controlled floor isolates route work from map load and art.
    let world = World::fixture(&[
        (vec3(-8192., -8192., -32.), vec3(8192., 8192., 0.)),
        (vec3(1624., -8192., 0.), vec3(1640., 8192., 256.)),
    ]);
    let eye = vec3(2400., 2424., 64.);
    let guards: [Guard; 8] = std::array::from_fn(|i| {
        let kind = if i % 2 == 0 { Kind::Heart } else { Kind::Spade };
        let mut g = Guard::new(kind, vec3(0., 2184. + i as f32 * 80., 0.125), 0., 1., i);
        g.feet.x = 1624. - g.target(i).half.x - 0.125;
        g.place(&world);
        g.set(Phase::Run);
        g.last_seen = eye;
        g.memory = 6.;
        g
    });
    let mut expected = None;
    for trial in 0..4 {
        let mut batch = guards.clone();
        let mut feedback = Feedback::default();
        burst::take();
        let start = std::time::Instant::now();
        let alloc = kernel_alloc::Scope::begin();
        for g in &mut batch {
            g.step_with_paths(&world, eye, &Clips, &mut feedback, Some(&graph));
        }
        let allocations = alloc.finish();
        let elapsed = start.elapsed();
        let work = burst::take();
        assert_eq!(work.routes, batch.len());
        assert_eq!(work.pops, 128 * batch.len());
        assert!(batch.iter().all(|g| !g.detour.has_waypoints()));
        assert_eq!((work.cost_len, work.parent_len), (381, 381));
        assert!(work.sweeps > work.edge_checks as u64 && work.edge_checks > 0);
        if let Some(first) = expected {
            assert_eq!((work, allocations), first);
        }
        expected = Some((work, allocations));
        println!(
            "PTH funhouse trial={trial} guards=8 {work:?} allocations={allocations} elapsed_us={}",
            elapsed.as_micros()
        );
    }
    Ok(())
}
