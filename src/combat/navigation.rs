//! Small, persistent ground detours. Every edge uses the actor's real supported hull.
use super::*;
use crate::collision::NavSweepCache;
pub(crate) mod pth;
/// Stagger phases of authored route searches. Slots that share a phase may
/// search on the same tick, so more than eight blocked residents pair up.
const STAGGER_SLOTS: usize = 8;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Detour {
    path: Vec<Vec3>,
    goal: Option<Vec3>,
    retry: f32,
}
impl Detour {
    pub fn valid(&self) -> bool {
        self.path.len() <= 32
            && self
                .path
                .iter()
                .chain(self.goal.iter())
                .all(|p| p.is_finite() && p.abs().max_element() < 100_000.)
            && self.retry.is_finite()
            && (0. ..=0.5).contains(&self.retry)
    }
    pub(crate) fn inactive(&self) -> bool {
        self.path.is_empty() && self.goal.is_none() && self.retry == 0.
    }
    pub(crate) fn has_waypoints(&self) -> bool { !self.path.is_empty() }
    /// The wait before a route search that starts from rest. Slots are spread
    /// one 50 ms server frame apart, so residents blocked on the same tick
    /// search on different frames and keep those phases through the 0.5 s retry.
    /// Slot 0 searches at once; the longest wait is 0.35 s plus one step.
    pub(crate) fn stagger(slot: usize) -> f32 {
        (slot % STAGGER_SLOTS) as f32 * 0.05
    }
    pub(crate) fn authored_step(
        &mut self, world: &World, paths: pth::Paths<'_>, feet: Vec3, goal: Vec3,
        half: Vec3, stride: f32, dt: f32,
    ) -> Vec3 {
        // A running retry or wait keeps this resident's phase. Only a detour
        // at rest takes its slot's wait before searching.
        let mut at_rest = self.retry == 0.;
        self.retry = (self.retry - dt).max(0.);
        if self.goal.is_some_and(|p| p.distance_squared(goal) > 96. * 96.) {
            self.clear();
            at_rest = true;
        }
        self.goal = Some(goal);
        if self.path.is_empty() && self.retry == 0. {
            let wait = Self::stagger(paths.slot);
            if at_rest && wait > 0. {
                self.retry = wait;
            } else {
                paths.graph.grounded_route(world, feet, goal, half, &mut self.path);
                self.retry = 0.5;
            }
        }
        while self.path.first().is_some_and(|at| at.distance_squared(feet) < 3. * 3.) {
            self.path.remove(0);
        }
        let Some(&next) = self.path.first() else { return feet; };
        let step = steer_body(world, feet, (next - feet).with_z(0.).clamp_length_max(stride), half);
        if step.outcome != MoveOutcome::BlockedBody && step.feet == feet { self.path.clear(); }
        step.feet
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn walk(
        &mut self,
        world: &World,
        feet: Vec3,
        goal: Vec3,
        half: Vec3,
        distance: f32,
        dt: f32,
    ) -> Vec3 {
        self.walk_result(world, feet, goal, half, distance, dt).feet
    }
    pub(crate) fn walk_result(
        &mut self, world: &World, feet: Vec3, goal: Vec3, half: Vec3, distance: f32, dt: f32,
    ) -> Walk {
        let _category=crate::phase_census::query_category(crate::phase_census::QueryCategory::Navigation);
        crate::phase_census::path_count(crate::phase_census::Counter::NavigationWalks,1);
        crate::sim_maps::count("navigation_walk_calls", 1);
        let _npc_work = crate::npc::profile::work(crate::npc::profile::Phase::Movement);
        if dt <= 0. || distance <= 0. {
            return Walk::stay(feet, MoveOutcome::Blocked);
        }
        self.retry = (self.retry - dt).max(0.);
        if self.goal.is_some_and(|old| old.distance(goal) > 96.) {
            self.path.clear();
        }
        self.goal = Some(goal);
        while self
            .path
            .first()
            .is_some_and(|p| p.truncate().distance(feet.truncate()) <= 2.)
        {
            self.path.remove(0);
        }
        let target = self.path.first().copied().unwrap_or(goal);
        let delta = (target - feet).with_z(0.).clamp_length_max(distance);
        if delta.length_squared() < 0.001 {
            return Walk::stay(feet, MoveOutcome::Blocked);
        }
        let step = steer_body(world, feet, delta, half);
        if step.outcome == MoveOutcome::BlockedBody
            || step.feet.truncate().distance_squared(feet.truncate()) > 0.0001
        {
            return step;
        }
        self.path.clear();
        if self.retry == 0. {
            self.path = plan(world, feet, goal, half);
            self.retry = 0.5;
        }
        Walk::stay(feet, step.outcome)
    }
}

fn edge(
    world: &World, from: Vec3, goal: Vec3, half: Vec3, mut nav: Option<&mut NavSweepCache>,
) -> Option<Vec3> {
    let _no_bodies = world.without_body_mover();
    let delta = (goal - from).with_z(0.);
    let steps = (delta.length() / 12.).ceil().max(1.) as usize;
    let step = delta / steps as f32;
    let mut p = from;
    for _ in 0..steps {
        let q = walk_body_with_navigation(world, p, step, half, 0, nav.as_deref_mut());
        if q.truncate().distance_squared((p + step).truncate()) > 0.1 {
            return None;
        }
        p = q;
    }
    Some(p)
}

/// Whether movement sweeps go through a `NavSweepCache` (the `nav_sweep_cache` switch).
pub(crate) fn sweep_cache_enabled() -> bool {
    #[cfg(feature = "vita_renderer")]
    return crate::render::vita_renderer::config().nav_sweep_cache;
    #[cfg(not(feature = "vita_renderer"))]
    false
}
fn plan(world: &World, feet: Vec3, goal: Vec3, half: Vec3) -> Vec<Vec3> {
    let _no_bodies = world.without_body_mover();
    let timer = crate::spike_log::on().then(std::time::Instant::now);
    let mut tests = 0u32;
    let mut nav = sweep_cache_enabled().then(NavSweepCache::default);
    let mut edge = |from: Vec3, aim: Vec3| {
        tests += 1;
        edge(world, from, aim, half, nav.as_mut())
    };
    let (path, expanded) = search(feet, goal, &mut edge);
    if let Some(t) = timer {
        crate::spike_log::planner(crate::spike_log::NAV_PLAN, t.elapsed().as_secs_f64() * 1000., expanded, tests);
    }
    #[cfg(not(target_os = "vita"))]
    if std::env::var_os("LOOKING_GLASS_ROUTE_TRACE").is_some() {
        println!("[lg/route-trace] ground start={:?} goal={:?} half={:?} expanded={expanded} tests={tests} path={}",
            feet.to_array().map(f32::to_bits), goal.to_array().map(f32::to_bits), half.to_array(), path.len());
    }
    path
}
/// The plan search, with `edge` walking every grid edge. Returns the path and the number of
/// nodes expanded.
fn search(feet: Vec3, goal: Vec3, edge: &mut impl FnMut(Vec3, Vec3) -> Option<Vec3>) -> (Vec<Vec3>, u32) {
    crate::phase_census::path_count(crate::phase_census::Counter::NavigationPlans,1);
    crate::sim_maps::count("navigation_plans", 1);
    struct Node {
        p: Vec3,
        parent: usize,
        cost: f32,
        closed: bool,
        cell: (i32, i32),
    }
    let remaining = |p: Vec3| p.truncate().distance(goal.truncate());
    let mut nodes = vec![Node {
        p: feet,
        parent: 0,
        cost: 0.,
        closed: false,
        cell: (0, 0),
    }];
    let mut seen = std::collections::BTreeSet::from([(0, 0, (feet.z / 16.).round() as i32)]);
    let mut best = 0;
    let mut expanded = 0u32;
    for _ in 0..96 {
        let Some(i) = (0..nodes.len())
            .filter(|&i| !nodes[i].closed)
            .min_by(|&a, &b| {
                (nodes[a].cost + remaining(nodes[a].p))
                    .total_cmp(&(nodes[b].cost + remaining(nodes[b].p)))
            })
        else {
            break;
        };
        nodes[i].closed = true;
        expanded += 1;
        let at = nodes[i].p;
        if remaining(at) < remaining(nodes[best].p) {
            best = i;
        }
        if remaining(at) < 72. && (at.z - goal.z).abs() < 80. {
            if let Some(p) = edge(at, goal) {
                nodes.push(Node {
                    p,
                    parent: i,
                    cost: 0.,
                    closed: true,
                    cell: (0, 0),
                });
                best = nodes.len() - 1;
                break;
            }
        }
        for (x, y) in [
            (1, 0),
            (0, 1),
            (-1, 0),
            (0, -1),
            (1, 1),
            (-1, 1),
            (-1, -1),
            (1, -1),
        ] {
            if nodes.len() >= 384 {
                break;
            }
            let cell = (nodes[i].cell.0 + x, nodes[i].cell.1 + y);
            let aim = vec3(
                feet.x + cell.0 as f32 * 48.,
                feet.y + cell.1 as f32 * 48.,
                at.z,
            );
            if seen.contains(&(cell.0, cell.1, (at.z / 16.).round() as i32)) {
                continue;
            }
            if let Some(p) = edge(at, aim) {
                if seen.insert((cell.0, cell.1, (p.z / 16.).round() as i32)) {
                    nodes.push(Node {
                        p,
                        parent: i,
                        cost: nodes[i].cost + p.distance(at),
                        closed: false,
                        cell,
                    });
                }
            }
        }
    }
    if remaining(nodes[best].p) + 12. >= remaining(feet) {
        return (Vec::new(), expanded);
    }
    let mut path = Vec::new();
    while best != 0 && path.len() < 32 {
        path.push(nodes[best].p);
        best = nodes[best].parent;
    }
    if best != 0 {
        return (Vec::new(), expanded);
    }
    path.reverse();
    (path, expanded)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn living_obstructions_preserve_detour_waypoints_and_do_not_arm_retry() {
        use crate::collision::{BodyObstacle, BodyRule};
        let mut world = World::fixture(&[(vec3(-500., -500., -20.), vec3(500., 500., 0.))]);
        world.set_body_rule(BodyRule { solid: true, tops: true });
        world.set_actor_bodies([BodyObstacle {
            id: 2, min: vec3(32., -100., 0.), max: vec3(60., 100., 80.),
        }]);
        let feet = Vec3::Z * 0.1;
        let goal = Vec3::X * 100.;
        let half = vec3(30., 30., 40.);
        let _scope = world.body_mover_scope(1);
        let mut nav = Detour { path: vec![goal], goal: Some(goal), retry: 0. };
        let step = nav.walk_result(&world, feet, goal, half, 10., 1. / 120.);
        assert_eq!(step.outcome, MoveOutcome::BlockedBody);
        assert_eq!(nav.path, [goal]);
        assert_eq!(nav.retry, 0.);
        world.sync_actor_body(2, None);
        assert!(nav.walk_result(&world, feet, goal, half, 10., 1. / 120.).moved());
    }

    #[test]
    fn cached_walks_match_recorded_detour_inputs_bit_for_bit() {
        use crate::collision::{set_sah_enabled_for_test, Collider};
        // a2-04 at step 1334. The first plan node expands in this order.
        let feet = Vec3::from_array([3310205121, 1141932048, 3266748818].map(f32::from_bits));
        let half = Vec3::splat(36.);
        let deltas = [
            vec3(12., 0., 0.), vec3(0., 12., 0.), vec3(-12., 0., 0.), vec3(0., -12., 0.),
            vec3(8., 8., 0.), vec3(-8., 8., 0.), vec3(-8., -8., 0.), vec3(8., -8., 0.),
        ];
        // Box fixtures use the recorded inputs without carrying map geometry.
        let floor = (
            feet + vec3(-200., -200., -20.),
            feet + vec3(200., 200., -0.1),
        );
        let step = (
            feet + vec3(-80., 43., -2.),
            feet + vec3(40., 120., 6.),
        );
        set_sah_enabled_for_test(Some(true));
        let mut world = World::fixture(&[floor, step]);
        set_sah_enabled_for_test(None);
        let blocker = Collider::fixture(
            feet + vec3(40., -35., 0.), feet + vec3(60., 35., 120.),
        );
        let mut previous = None;
        for dynamic in [vec![], vec![blocker], vec![]] {
            world.set_dynamic(dynamic);
            let mut nav = NavSweepCache::default();
            for &delta in &deltas {
                let mut at = feet;
                for _ in 0..4 {
                    let expected = walk_body(&world, at, delta, half);
                    let cached = walk_body_with_navigation(&world, at, delta, half, 0, Some(&mut nav));
                    assert_eq!(expected.to_array().map(f32::to_bits), cached.to_array().map(f32::to_bits));
                    at = expected;
                }
            }
            assert!(nav.has_candidates());
            let east = walk_body(&world, feet, deltas[0], half);
            if let Some(old) = previous {
                assert_ne!(old, east, "fixture must exercise publication changes");
            }
            previous = Some(east);
        }
    }

    #[test]
    fn detours_around_a_pillar_and_restores_midway() {
        let world = World::fixture(&[
            (vec3(-500., -500., -20.), vec3(500., 500., 0.)),
            (vec3(90., -65., 0.), vec3(150., 65., 120.)),
        ]);
        let half = vec3(36., 36., 36.);
        let goal = vec3(330., 0., 0.1);
        let mut nav = Detour::default();
        let mut at = Vec3::Z * 0.1;
        for _ in 0..120 {
            at = nav.walk(&world, at, goal, half, 1., 1. / 120.);
        }
        let mut restored: Detour =
            serde_json::from_value(serde_json::to_value(&nav).unwrap()).unwrap();
        let mut other = at;
        for _ in 0..650 {
            at = nav.walk(&world, at, goal, half, 1., 1. / 120.);
            other = restored.walk(&world, other, goal, half, 1., 1. / 120.);
            assert_eq!(at, other);
            assert!(
                !world
                    .sweep(at + Vec3::Z * 36., at + Vec3::Z * 36., half)
                    .start_solid
            );
        }
        assert!(at.distance(goal) < 3., "{at:?}");
        assert!(nav.valid());
    }
    #[test]
    fn no_route_across_a_gap_or_sealed_wall_and_pause_is_inert() {
        for world in [
            World::fixture(&[
                (vec3(-100., -150., -20.), vec3(60., 150., 0.)),
                (vec3(180., -150., -20.), vec3(500., 150., 0.)),
            ]),
            World::fixture(&[
                (vec3(-100., -150., -20.), vec3(500., 150., 0.)),
                (vec3(70., -150., 0.), vec3(80., 150., 200.)),
            ]),
        ] {
            let mut nav = Detour::default();
            let mut at = Vec3::Z * 0.1;
            for _ in 0..300 {
                at = nav.walk(
                    &world,
                    at,
                    vec3(300., 0., 0.1),
                    vec3(36., 36., 36.),
                    1.,
                    1. / 120.,
                );
            }
            assert!(at.x < 40.);
            let before = serde_json::to_value(&nav).unwrap();
            assert_eq!(
                at,
                nav.walk(&world, at, Vec3::X * 400., Vec3::splat(36.), 1., 0.)
            );
            assert_eq!(before, serde_json::to_value(nav).unwrap());
        }
    }
}
