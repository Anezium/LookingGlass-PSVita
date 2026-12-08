//! Wave 3 host gates for the NPC ground rule (V12 master plan §3 Wave 3, AUDIT-02 §2.4):
//! ramps, steps, ledges, liquids and step-rate determinism, legacy against retail.
use super::*;
use crate::collision::NpcGround;

/// Half-widths of the shipped walking families (AUDIT-02 §2.2).
const HULLS: [f32; 6] = [16., 24., 32., 38., 44., 52.];
const ANGLES: [f32; 9] = [10., 15., 20., 30., 40., 45., 45.5, 46., 50.];
const STRIDE: f32 = 8.;

fn half(h: f32) -> Vec3 {
    vec3(h, h, 40.)
}
fn with(mut world: World, ground: NpcGround) -> World {
    world.set_npc_ground(ground);
    world
}
fn step(world: &World, feet: Vec3, delta: Vec3, half: Vec3, allowed: i32) -> Walk {
    walk_body_result(world, feet, delta, half, allowed, None, world.npc_ground())
}

/// A planar ramp through the origin rising `degrees` along the yaw direction.
struct Ramp {
    rise: f32,
    dir: Vec2,
}
impl Ramp {
    fn new(degrees: f32, yaw_degrees: f32) -> Self {
        let yaw = yaw_degrees.to_radians();
        Self { rise: degrees.to_radians().tan(), dir: vec2(yaw.cos(), yaw.sin()) }
    }
    fn world(&self, ground: NpcGround) -> World {
        with(World::plane_fixture(vec3(-self.rise * self.dir.x, -self.rise * self.dir.y, 1.)), ground)
    }
    fn height(&self, p: Vec2) -> f32 {
        self.rise * p.dot(self.dir)
    }
    /// Feet just above the ramp at `xy`: an axis-aligned box rests on its highest corner.
    fn rest(&self, xy: Vec2, half: Vec3) -> Vec3 {
        let top = [vec2(-1., -1.), vec2(1., -1.), vec2(-1., 1.), vec2(1., 1.)]
            .iter()
            .map(|c| self.height(xy + *c * half.truncate()))
            .fold(f32::MIN, f32::max);
        xy.extend(top + 0.5)
    }
    /// The retail answer: floor normal z strictly above 0.7, and every bottom probe within one
    /// step of the centre floor. `None` when the case sits within float noise of a limit.
    fn retail_walkable(&self, half: f32) -> Option<bool> {
        let normal = 1. / (1. + self.rise * self.rise).sqrt();
        let drop = 0.5 * half * (self.dir.x.abs() + self.dir.y.abs()) * self.rise;
        if (normal - retail_walk::WALK_NORMAL).abs() < 1e-4 || (drop - retail_walk::STEP).abs() < 0.05 {
            return None;
        }
        Some(normal > retail_walk::WALK_NORMAL && drop <= retail_walk::STEP)
    }
}

/// Steps taken out of `steps` before the first failure, and that failure.
fn cross(world: &World, start: Vec3, dir: Vec2, half: Vec3, steps: usize) -> (usize, Option<MoveOutcome>) {
    let mut feet = start;
    for i in 0..steps {
        let w = step(world, feet, (dir * STRIDE).extend(0.), half, 0);
        if !w.moved() {
            return (i, Some(w.outcome));
        }
        feet = w.feet;
    }
    (steps, None)
}

#[test]
fn the_legacy_rule_fails_a_twenty_degree_ramp_for_a_32_unit_hull() {
    // Wave 3 step 1: reproduce NAV-01 before changing the rule.
    let ramp = Ramp::new(20., 0.);
    let world = ramp.world(NpcGround::Legacy);
    let h = half(32.);
    for dir in [ramp.dir, -ramp.dir] {
        let (moved, outcome) = cross(&world, ramp.rest(Vec2::ZERO, h), dir, h, 20);
        assert_eq!((moved, outcome), (0, Some(MoveOutcome::BlockedFall)), "uphill and downhill alike");
    }
    // The same hull still crosses 10 degrees, and the retail rule crosses 20.
    let gentle = Ramp::new(10., 0.);
    assert_eq!(cross(&gentle.world(NpcGround::Legacy), gentle.rest(Vec2::ZERO, h), gentle.dir, h, 20).1, None);
    assert_eq!(cross(&ramp.world(NpcGround::Retail), ramp.rest(Vec2::ZERO, h), ramp.dir, h, 20).1, None);
}

#[test]
fn retail_ramps_follow_the_floor_normal_and_the_bottom_check() {
    let mut checked = 0;
    for yaw in [0., 45.] {
        for degrees in ANGLES {
            let ramp = Ramp::new(degrees, yaw);
            let world = ramp.world(NpcGround::Retail);
            for hull in HULLS {
                let Some(walkable) = ramp.retail_walkable(hull) else { continue };
                let h = half(hull);
                for (name, dir) in [("uphill", ramp.dir), ("downhill", -ramp.dir)] {
                    let start = ramp.rest(Vec2::ZERO, h);
                    let (moved, outcome) = cross(&world, start, dir, h, 20);
                    let case = format!("{degrees} deg, yaw {yaw}, half {hull}, {name}");
                    if walkable {
                        assert_eq!(outcome, None, "{case}: stopped after {moved}");
                    } else {
                        assert_eq!((moved, outcome), (0, Some(MoveOutcome::BlockedFall)), "{case}");
                    }
                    checked += 1;
                }
            }
        }
    }
    assert!(checked >= 200, "{checked}");
}

#[test]
fn retail_ramp_steps_stay_on_the_surface() {
    // Uphill and downhill on 30 degrees at 45 yaw: the feet follow the ramp and each step
    // moves the full stride.
    let ramp = Ramp::new(30., 45.);
    let world = ramp.world(NpcGround::Retail);
    let h = half(32.);
    for dir in [ramp.dir, -ramp.dir] {
        let mut feet = ramp.rest(Vec2::ZERO, h);
        for _ in 0..30 {
            let w = step(&world, feet, (dir * STRIDE).extend(0.), h, 0);
            assert!(w.moved());
            assert!(((w.feet - feet).truncate().length() - STRIDE).abs() < 1e-3);
            let resting = ramp.rest(w.feet.truncate(), h).z - 0.5;
            assert!((w.feet.z - resting).abs() < 0.2, "{} vs {resting}", w.feet.z);
            feet = w.feet;
        }
    }
}

/// Flat floor at z = 0 for x < 0 and a platform `height` high from x = 0.
fn step_world(height: f32, ground: NpcGround) -> World {
    with(
        World::fixture(&[
            (vec3(-1000., -500., -50.), vec3(0., 500., 0.)),
            (vec3(0., -500., -50.), vec3(1000., 500., height)),
        ]),
        ground,
    )
}

#[test]
fn retail_steps_up_and_down_to_31_and_not_32() {
    let h = half(32.);
    for height in [16., 30., 31., 32., 40.] {
        let world = step_world(height, NpcGround::Retail);
        let passes = height <= retail_walk::STEP;
        // Up: from the low floor across the riser.
        // Off the 8-unit grid, so no probe lands exactly on the riser's face.
        let (_, up) = cross(&world, vec3(-79.7, 0., 0.5), Vec2::X, h, 30);
        let mut feet = vec3(-79.7, 0., 0.5);
        for _ in 0..30 {
            let w = step(&world, feet, Vec3::X * STRIDE, h, 0);
            if !w.moved() {
                break;
            }
            feet = w.feet;
        }
        if passes {
            assert_eq!(up, None, "{height} up");
            assert!((feet.z - height).abs() < 0.2, "{height}: {feet}");
        } else {
            assert_eq!(up, Some(MoveOutcome::Blocked), "{height} up");
            assert!(feet.z < 1. && feet.x < 0., "{height}: {feet}");
        }
        // Down: from the platform off the riser.
        let start = vec3(80.3, 0., height + 0.5);
        let (_, down) = cross(&world, start, -Vec2::X, h, 30);
        if passes {
            assert_eq!(down, None, "{height} down");
        } else {
            assert_eq!(down, Some(MoveOutcome::BlockedFall), "{height} down");
        }
    }
    // The legacy rule stops at 17 up (16 lift) and 19 down (18 drop): a 30-unit step fails.
    let world = step_world(30., NpcGround::Legacy);
    assert!(cross(&world, vec3(-79.7, 0., 0.5), Vec2::X, h, 30).1.is_some());
}

#[test]
fn retail_ledges_allow_half_of_the_half_width_of_overhang() {
    // A platform ending at x = 0 over a 100-unit drop: deeper than the 93-unit probe.
    for ground in [NpcGround::Retail, NpcGround::Legacy] {
        let world = with(
            World::fixture(&[
                (vec3(-1000., -500., -50.), vec3(0., 500., 0.)),
                (vec3(-1000., -500., -200.), vec3(1000., 500., -100.)),
            ]),
            ground,
        );
        for hull in HULLS {
            let h = half(hull);
            let start = vec3(-hull - 20., 0., 0.5);
            for (overhang, accepted) in [(0.49, true), (0.51, false)] {
                // The hull's leading face ends `overhang × half-width` past the edge.
                let target = (overhang - 1.) * hull;
                let w = step(&world, start, Vec3::X * (target - start.x), h, 0);
                if ground == NpcGround::Retail {
                    assert_eq!(w.moved(), accepted, "half {hull}, overhang {overhang}");
                    if !accepted {
                        assert_eq!(w.outcome, MoveOutcome::BlockedFall);
                    }
                } else {
                    // Legacy needs support under the outer corners: no overhang at all.
                    assert!(!w.moved(), "legacy half {hull}, overhang {overhang}");
                }
            }
        }
    }
}

#[test]
fn retail_walkers_wade_shallow_water_and_avoid_lava_unless_immune() {
    let h = half(32.);
    let pool = |depth: f32, contents: i32, ground: NpcGround| {
        let mut world = with(World::fixture(&[(vec3(-1000., -500., -50.), vec3(1000., 500., 0.))]), ground);
        world.add_liquid(vec3(0., -500., 0.), vec3(1000., 500., depth), contents, None);
        world
    };
    let wade = |world: &World, allowed: i32| {
        let mut feet = vec3(-60., 0., 0.5);
        for _ in 0..30 {
            let w = step(world, feet, Vec3::X * STRIDE, h, allowed);
            if !w.moved() {
                return Some(w.outcome);
            }
            feet = w.feet;
        }
        None
    };
    let full = 2. * h.z + 20.;
    for (depth, passes) in [(4., true), (32., true), (full, false)] {
        let outcome = wade(&pool(depth, retail_walk::WATER, NpcGround::Retail), 0);
        assert_eq!(outcome.is_none(), passes, "water {depth}");
        if !passes {
            assert_eq!(outcome, Some(MoveOutcome::Liquid));
        }
    }
    // The legacy rule refuses water that reaches 4 units above the feet (NAV-04).
    assert_eq!(wade(&pool(8., retail_walk::WATER, NpcGround::Legacy), 0), Some(MoveOutcome::Liquid));
    for contents in [retail_walk::LAVA, retail_walk::SLIME] {
        let world = pool(4., contents, NpcGround::Retail);
        assert_eq!(wade(&world, 0), Some(MoveOutcome::Liquid), "{contents:#x}");
        assert_eq!(wade(&world, contents), None, "immune to {contents:#x}");
    }
}

/// Wave 3 review N3: 19.4 units of headroom under a ceiling at 100, and a lintel hanging 10
/// lower. The partial lift hits the lintel; retail moves from the unlifted origin and passes
/// under it. The legacy rule keeps its old gap.
#[test]
fn retail_walks_under_a_lintel_from_a_partial_lift() {
    let h = half(24.);
    let fixture = |ground| with(World::fixture(&[
        (vec3(-1000., -500., -50.), vec3(1000., 500., 0.)),
        (vec3(-1000., -500., 100.), vec3(1000., 500., 150.)),
        (vec3(40., -500., 90.), vec3(60., 500., 100.)),
    ]), ground);
    let start = vec3(-40., 0., 0.5);
    let world = fixture(NpcGround::Retail);
    assert_eq!(cross(&world, start, Vec2::X, h, 20), (20, None));
    let mut feet = start;
    for _ in 0..20 {
        feet = step(&world, feet, Vec3::X * STRIDE, h, 0).feet;
    }
    assert!(feet.x > 110. && (feet.z - 0.1).abs() < 0.5, "{feet}");
    // A lintel low enough to stop the unlifted box still blocks.
    let low = with(World::fixture(&[
        (vec3(-1000., -500., -50.), vec3(1000., 500., 0.)),
        (vec3(-1000., -500., 100.), vec3(1000., 500., 150.)),
        (vec3(40., -500., 70.), vec3(60., 500., 100.)),
    ]), NpcGround::Retail);
    assert_eq!(cross(&low, start, Vec2::X, h, 20).1, Some(MoveOutcome::Blocked));
    assert_eq!(cross(&fixture(NpcGround::Legacy), start, Vec2::X, h, 20).1, Some(MoveOutcome::Blocked));
}

/// Wave 3 review N1: one `NavSweepCache` through a retail walk on a 20 degree ramp (fast path
/// failing, 93-unit probes on every step), a staircase of 24-unit steps and a walk to a ledge.
/// Each window gathers at most once per step, far less often over the walk, and every answer
/// equals the uncached step.
#[test]
fn retail_walks_gather_each_nav_window_at_most_once_per_step() {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { crate::collision::set_sah_enabled_for_test(None); } }
    let _reset = Reset;
    crate::collision::set_sah_enabled_for_test(Some(true));
    let ramp = Ramp::new(20., 0.);
    let stairs: Vec<(Vec3, Vec3)> = (0..12)
        .map(|i| (vec3(-1000. + 64. * i as f32, -500., -50.), vec3(1000., 500., 24. * i as f32)))
        .collect();
    let ledge = [(vec3(-1000., -500., -50.), vec3(0., 500., 0.)), (vec3(-1000., -500., -300.), vec3(1000., 500., -200.))];
    let h = half(24.);
    let mut report = Vec::new();
    for (name, world, start, dir, steps) in [
        ("ramp up", ramp.world(NpcGround::Retail), ramp.rest(Vec2::ZERO, h), Vec2::X, 60),
        ("ramp down", ramp.world(NpcGround::Retail), ramp.rest(vec2(480., 0.), h), -Vec2::X, 60),
        ("stairs up", with(World::fixture(&stairs), NpcGround::Retail), vec3(-970.3, 0., 0.5), Vec2::X, 100),
        ("stairs down", with(World::fixture(&stairs), NpcGround::Retail), vec3(-280.3, 0., 264.5), -Vec2::X, 100),
        ("ledge", with(World::fixture(&ledge), NpcGround::Retail), vec3(-300.3, 0., 0.5), Vec2::X, 60),
    ] {
        assert!(world.static_geometry_has_sah(), "{name}: the windows need the SAH");
        let mut nav = crate::collision::NavSweepCache::default();
        let mut feet = start;
        let mut moved = 0;
        for i in 0..steps {
            let before = nav.window_gathers();
            let delta = (dir * STRIDE).extend(0.);
            let cached = walk_body_result(&world, feet, delta, h, 0, Some(&mut nav), world.npc_ground());
            let fresh = step(&world, feet, delta, h, 0);
            assert_eq!(cached, fresh, "{name} step {i}");
            let after = nav.window_gathers();
            assert!(after.0 - before.0 <= 1 && after.1 - before.1 <= 1,
                "{name} step {i}: point {} body {} gathers in one step", after.0 - before.0, after.1 - before.1);
            if !fresh.moved() { break; }
            moved += 1;
            feet = fresh.feet;
        }
        let (point, body) = nav.window_gathers();
        assert!(moved >= 30, "{name}: {moved} steps");
        assert!(point <= moved / 4 + 2 && body <= moved / 4 + 2, "{name}: point {point} body {body} over {moved} steps");
        report.push(format!("{name}: {moved} steps, point {point}, body {body}"));
    }
    println!("N1 nav window gathers: {}", report.join("; "));
}

#[test]
fn starting_inside_solid_is_stuck() {
    let world = with(World::fixture(&[(vec3(-100., -100., -50.), vec3(100., 100., 100.))]), NpcGround::Retail);
    let w = step(&world, Vec3::ZERO, Vec3::X * STRIDE, half(32.), 0);
    assert_eq!(w, Walk { feet: Vec3::ZERO, outcome: MoveOutcome::Stuck });
}

#[test]
fn retail_ramp_walks_are_deterministic_at_30_60_and_120_hz() {
    let ramp = Ramp::new(30., 45.);
    let world = ramp.world(NpcGround::Retail);
    let h = half(32.);
    let run = |hz: u32| {
        let mut feet = ramp.rest(Vec2::ZERO, h);
        let stride = 95. / hz as f32;
        for _ in 0..hz * 2 {
            feet = step(&world, feet, (ramp.dir * stride).extend(0.), h, 0).feet;
        }
        feet
    };
    let mut ends = Vec::new();
    for hz in [30, 60, 120] {
        let a = run(hz);
        assert_eq!(a.to_array().map(f32::to_bits), run(hz).to_array().map(f32::to_bits), "{hz} Hz repeats bit for bit");
        assert!((a.truncate().length() - 190.).abs() < 0.05, "{hz} Hz: {a}");
        ends.push(a);
    }
    for end in &ends[1..] {
        assert!(end.distance(ends[0]) < 0.5, "{end} vs {}", ends[0]);
    }
}

#[test]
fn bosses_keep_the_legacy_rule_on_a_retail_world() {
    let ramp = Ramp::new(20., 0.);
    let world = ramp.world(NpcGround::Retail);
    let h = half(32.);
    let start = ramp.rest(Vec2::ZERO, h);
    assert_eq!(walk_body_boss(&world, start, Vec3::X * STRIDE, h), start);
    assert_ne!(walk_body(&world, start, Vec3::X * STRIDE, h), start);
}

#[test]
fn club_guards_hold_and_diamonds_shoot_when_a_ledge_stops_the_chase() {
    // A platform ending at x = 100 over a 60-unit drop, deeper than one step. Alice stands
    // below: out of the Club's melee reach, and past the Diamond's 600-unit firing range.
    let world = with(
        World::fixture(&[
            (vec3(-1000., -500., -50.), vec3(100., 500., 0.)),
            (vec3(-1000., -500., -200.), vec3(2000., 500., -60.)),
        ]),
        NpcGround::Retail,
    );
    for ranged in [false, true] {
        let eye = vec3(if ranged { 700. } else { 200. }, 0., -12.);
        let mut g = if ranged { Guard::diamond(Vec3::Z * 0.1, 0., 1.) } else { Guard::new(Vec3::Z * 0.1, 0., 1.) };
        let mut held = 0;
        let mut ran_in_place = 0;
        for _ in 0..120 * 6 {
            let (before, chasing) = (g.feet, g.state == State::Chase);
            g.advance(1. / 120., &world, eye, timing());
            // A frame that starts and ends in Chase without moving: hold or run in place.
            if chasing && g.state == State::Chase && g.feet == before {
                if g.clip() == "walk" {
                    ran_in_place += 1;
                } else {
                    held += 1;
                }
            }
        }
        assert!(g.feet.x > 20. && g.feet.x < 100., "{}", g.feet);
        assert_eq!(ran_in_place, 0, "ranged={ranged}");
        if ranged {
            assert!(g.attacks > 0, "the Diamond falls back to its bolt");
        } else {
            assert!(held > 0);
            assert_eq!(g.attacks, 0);
        }
    }
}

#[test]
fn a_guard_saved_mid_ramp_resumes_exactly() {
    let ramp = Ramp::new(30., 0.);
    let world = ramp.world(NpcGround::Retail);
    let eye = vec3(300., 0., ramp.height(vec2(300., 0.)) + 48.);
    let mut g = Guard::new(ramp.rest(Vec2::ZERO, vec3(24., 24., 40.)), 0., 1.);
    for _ in 0..120 * 2 {
        g.advance(1. / 120., &world, eye, timing());
    }
    assert!(g.feet.x > 30., "the guard climbs the ramp: {}", g.feet);
    let saved = serde_json::to_value(&g).unwrap();
    let mut restored: Guard = serde_json::from_value(saved).unwrap();
    for _ in 0..120 {
        g.advance(1. / 120., &world, eye, timing());
        restored.advance(1. / 120., &world, eye, timing());
        assert_eq!(g.feet.to_array().map(f32::to_bits), restored.feet.to_array().map(f32::to_bits));
    }
}

fn timing() -> Timing {
    Timing { sever: None, alert: 0.3, attack: 0.8, hit: 0.4, pain: 0.3, death: 1. }
}

#[test]
fn s8_fix_activated_fence_allows_egress_but_denies_reentry() {
    for ground in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = with(World::plane_fixture(Vec3::Z), ground);
        world.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        world.set_actor_query_masks(true);
        let fence = crate::collision::Collider::box_bounds(vec3(-8., -80., 0.), vec3(8., 80., 128.));
        let half = vec3(12., 12., 20.);
        let mut feet = vec3(2., 0., 0.1);
        let across = feet - Vec3::X * 50.;
        assert!(step(&world, feet, across - feet, half, 0).moved());
        world.set_actor_fences(vec![fence]);
        let inside = feet + Vec3::Z * half.z;
        assert!(!world.sweep(inside, inside, Vec3::ZERO).start_solid);
        world.with_cast_queries(|| assert!(!world.shot_sweep(inside, inside, Vec3::ZERO).start_solid));
        assert!(!step(&world, feet, -Vec3::X, half, 0).moved(), "cannot move deeper ({ground:?})");
        for _ in 0..24 {
            let walk = step(&world, feet, Vec3::X, half, 0);
            assert!(walk.moved(), "outward step from {feet:?} under {ground:?}: {walk:?}");
            feet = walk.feet;
        }
        assert!(!step(&world, feet, across - feet, half, 0).moved(), "cannot re-enter ({ground:?})");
        world.set_actor_fences(vec![]);
        assert!(step(&world, feet, across - feet, half, 0).moved(), "can cross after notsolid ({ground:?})");
    }
}

#[test]
fn s8_fix_small_walker_escapes_ice_with_both_ground_rules() {
    for ground in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = with(World::plane_fixture(Vec3::Z), ground);
        world.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        world.set_weapon_obstacles(vec![Target {
            id: 800_000_000, center: Vec3::Z * 59., half: vec3(24., 24., 59.),
        }]);
        let half = vec3(10., 10., 20.);
        let mut feet = vec3(0., 0., 0.1);
        for _ in 0..38 {
            let walk = step(&world, feet, Vec3::X, half, 0);
            assert!(walk.moved(), "short egress from {feet:?} under {ground:?}: {walk:?}");
            assert!(walk.feet.z < 1., "overlap cannot be counted as floor support");
            feet = walk.feet;
        }
        assert!(!step(&world, feet, -Vec3::X * 16., half, 0).moved(), "ice still blocks entry ({ground:?})");
    }
}

#[test]
fn s8_fix_two_overlapping_ice_walls_allow_a_shared_side_exit() {
    for ground in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = with(World::plane_fixture(Vec3::Z), ground);
        world.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        world.set_weapon_obstacles([-30., 30.].into_iter().enumerate().map(|(i, x)| Target {
            id: 800_000_000 + i, center: vec3(x, 0., 59.), half: vec3(24., 24., 59.),
        }).collect());
        let half = vec3(10., 10., 20.);
        let mut feet = vec3(0., 0., 0.1);
        let inside = |feet| world.sweep(feet + Vec3::Z * half.z, feet + Vec3::Z * half.z, half).start_solid;
        assert!(inside(feet));
        assert_eq!(step(&world, feet, Vec3::X, half, 0), Walk::stay(feet, MoveOutcome::Stuck));
        for _ in 0..36 {
            let walk = step(&world, feet, Vec3::Y, half, 0);
            assert!(walk.moved(), "no shared side exit from {feet:?} under {ground:?}: {walk:?}");
            assert!((walk.feet - feet).truncate().length() <= 1.001, "egress must not teleport");
            feet = walk.feet;
            if !inside(feet) { break; }
        }
        assert!(feet.y.abs() >= 34. && feet.x.abs() < 0.001 && !inside(feet));
        assert!(!step(&world, feet, -Vec3::Y * feet.y.signum(), half, 0).moved(),
            "cannot re-enter either wall ({ground:?})");
    }
}

#[test]
fn s8_fix_single_fence_uses_far_exit_when_nearest_side_faces_wall() {
    for ground in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = with(World::fixture(&[
            (vec3(-300., -300., -32.), vec3(300., 300., 0.)),
            (vec3(19., -150., 0.), vec3(24., 150., 128.)),
        ]), ground);
        world.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        world.set_actor_query_masks(true);
        world.set_actor_fences(vec![crate::collision::Collider::box_bounds(
            vec3(-8., -80., 0.), vec3(8., 80., 128.),
        )]);
        let half = vec3(10., 10., 20.);
        let mut feet = vec3(6., 0., 0.1);
        let inside = |feet| world.with_cast_queries(|| {
            let center = feet + Vec3::Z * half.z;
            world.sweep(center, center, half).start_solid
        });
        assert!(inside(feet));
        // The near face is blocked. The locomotion primitive does not turn or
        // cross the deeper middle to invent an exit, but can walk tangentially.
        for _ in 0..10 {
            let walk = step(&world, feet, Vec3::X, half, 0);
            if !walk.moved() { break; }
            assert_eq!(walk.feet.truncate(), feet.truncate() + Vec2::X);
            feet = walk.feet;
        }
        assert!(feet.x < 9. && inside(feet));
        assert!(!step(&world, feet, Vec3::X, half, 0).moved());
        for _ in 0..91 {
            let walk = step(&world, feet, Vec3::Y, half, 0);
            assert!(walk.moved(), "{feet:?} {ground:?}: {walk:?}");
            assert_eq!(walk.feet.truncate(), feet.truncate() + Vec2::Y);
            feet = walk.feet;
            if !inside(feet) { break; }
        }
        assert!(feet.y >= 90. && !inside(feet));
        assert!(!step(&world, feet, -Vec3::Y * 2., half, 0).moved(), "cannot re-enter fence ({ground:?})");
    }
}

const OVERLAP_WALKER: Vec3 = Vec3::new(10., 10., 20.);

fn s8_overlap_world(boxes: &[(Vec3, Vec3)], ground: NpcGround) -> World {
    let mut world = with(World::fixture(boxes), ground);
    world.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
    world.set_actor_query_masks(true);
    world
}

fn s8_fence(min: Vec3, max: Vec3) -> crate::collision::Collider {
    crate::collision::Collider::box_bounds(min, max)
}

fn s8_take_step(world: &World, feet: Vec3, delta: Vec3) -> Vec3 {
    let walk = step(world, feet, delta, OVERLAP_WALKER, 0);
    assert!(walk.moved(), "{feet:?} + {delta:?} under {:?}: {walk:?}", world.npc_ground());
    assert!((walk.feet.truncate() - feet.truncate() - delta.truncate()).length() < 1e-4);
    walk.feet
}

#[test]
fn s8_fix_rereview2_oblique_exit_does_not_need_a_sampled_direction() {
    let boxes = [
        (vec3(-160., -160., -64.), vec3(160., 160., 0.)),
        (vec3(-160., -40., 0.), vec3(-30., 40., 180.)),
        (vec3(-160., -160., 0.), vec3(160., -40., 180.)),
        (vec3(-160., 40., 0.), vec3(160., 160., 180.)),
    ];
    let start = Vec3::Z * 0.1;
    let heading = vec3(1., 0.55, 0.).normalize();
    let short = (vec3(30., -40., 0.), vec3(32., 0., 180.));
    for rule in [NpcGround::Legacy, NpcGround::Retail] {
        for moving in [false, true] {
            let mut geometry = boxes.to_vec();
            if !moving { geometry.push(short); }
            let mut world = s8_overlap_world(&geometry, rule);
            world.set_actor_fences(vec![s8_fence(vec3(-30., -30., 0.), vec3(30., 30., 160.))]);
            if moving { world.set_dynamic(vec![s8_fence(short.0, short.1)]); }

            let mut direct = start;
            for _ in 0..24 {
                let w = step(&world, direct, Vec3::X, OVERLAP_WALKER, 0);
                if !w.moved() { break; }
                assert_eq!(w.feet.truncate(), direct.truncate() + Vec2::X);
                direct = w.feet;
            }
            assert!((18. ..20.).contains(&direct.x), "{rule:?} {moving}: {direct:?}");
            assert!(!step(&world, direct, Vec3::X, OVERLAP_WALKER, 0).moved());

            let mut feet = start;
            for _ in 0..48 { feet = s8_take_step(&world, feet, heading); }
            assert!(feet.x > 40. && (10. ..30.).contains(&feet.y));
            assert!(!step(&world, feet, -heading * 4., OVERLAP_WALKER, 0).moved());
        }
    }
}

#[test]
fn s8_fix_rereview2_three_small_drops_do_not_make_one_large_drop() {
    let boxes = [
        (vec3(-200., -160., -100.), vec3(16., 160., 0.)),
        (vec3(16., -160., -100.), vec3(40., 160., -12.)),
        (vec3(40., -160., -100.), vec3(64., 160., -24.)),
        (vec3(64., -160., -100.), vec3(200., 160., -36.)),
        (vec3(-200., -120., -100.), vec3(-11., 120., 180.)),
        (vec3(-200., -160., -100.), vec3(200., -12., 180.)),
        (vec3(-200., 12., -100.), vec3(200., 160., 180.)),
    ];
    for rule in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = s8_overlap_world(&boxes, rule);
        let start = vec3(0.125, 0., 0.1);
        assert_eq!(step(&world, start, Vec3::X * 104., OVERLAP_WALKER, 0).outcome,
            MoveOutcome::BlockedFall, "{rule:?}");
        world.set_actor_fences(vec![s8_fence(vec3(-100., -120., -90.), vec3(92., 120., 160.))]);
        let mut feet = start;
        let mut drops = 0;
        for _ in 0..104 {
            let next = s8_take_step(&world, feet, Vec3::X);
            let drop = feet.z - next.z;
            if drop > 1. {
                assert!((11.9..12.1).contains(&drop), "{next:?} {drop}");
                drops += 1;
            }
            feet = next;
        }
        assert_eq!(drops, 3, "{rule:?}");
        assert!(feet.x > 102. && feet.z < -35.);
        assert!(!step(&world, feet, -Vec3::X * 4., OVERLAP_WALKER, 0).moved());
    }
}

#[test]
fn s8_fix_overlap_depth_at_corners_and_across_a_whole_wall() {
    let floor = [(vec3(-160., -160., -40.), vec3(160., 160., 0.))];
    for rule in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = s8_overlap_world(&floor, rule);
        world.set_actor_fences(vec![s8_fence(vec3(-8., -8., 0.), vec3(8., 8., 160.))]);
        let start = vec3(6., 6., 0.1);
        assert!(!step(&world, start, vec3(-1., -1., 0.), OVERLAP_WALKER, 0).moved());
        let next = s8_take_step(&world, start, vec3(-1., 1., 0.));
        assert_eq!(next.truncate(), vec2(5., 7.));
        assert!(s8_take_step(&world, next, Vec3::Y * 12.).y > 18.);
        // Same initial and final depth (or an entirely clear endpoint) is not
        // enough when the middle of the stride penetrates deeper.
        let start = vec3(6., 0., 0.1);
        for distance in [12., 36.] {
            assert_eq!(step(&world, start, -Vec3::X * distance, OVERLAP_WALKER, 0),
                Walk::stay(start, MoveOutcome::Stuck));
        }
    }
}

#[test]
fn s8_fix_a_mover_overlap_is_scoped_to_the_npc_stride_not_alice() {
    let floor = [(vec3(-160., -160., -40.), vec3(160., 160., 0.))];
    let obstacle = |x: f32| s8_fence(vec3(x - 8., -80., 0.), vec3(x + 8., 80., 160.));
    for rule in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = s8_overlap_world(&floor, rule);
        let start = vec3(6., 0., 0.1);
        world.set_dynamic(vec![obstacle(40.)]);
        assert!(!step(&world, start, Vec3::X * 22., OVERLAP_WALKER, 0).moved());
        world.set_dynamic(vec![obstacle(0.), obstacle(40.)]);
        assert!(!step(&world, start, -Vec3::X, OVERLAP_WALKER, 0).moved());
        assert!(!step(&world, start, Vec3::X * 22., OVERLAP_WALKER, 0).moved());
        let next = s8_take_step(&world, start, Vec3::X * 14.);
        assert!(!step(&world, next, -Vec3::X * 4., OVERLAP_WALKER, 0).moved());
        assert!(world.locomotion_body_trace(start, next).start_solid);
        assert!(world.body_trace(start, next).start_solid);

        world.set_dynamic(vec![]);
        world.set_actor_fences(vec![obstacle(0.)]);
        assert!(!world.locomotion_body_trace(start, next).start_solid);
        world.set_weapon_obstacles(vec![Target {
            id: 800_000_000, center: Vec3::Z * 59., half: vec3(24., 24., 59.),
        }]);
        assert!(!step(&world, start, -Vec3::X, OVERLAP_WALKER, 0).moved());
        assert!(!world.locomotion_body_trace(start, start - Vec3::X).start_solid,
            "Alice keeps her original ice-only locomotion exception");
        assert!(world.body_trace(start, start - Vec3::X).start_solid,
            "Alice's generic body trace stays strict");
    }
}

#[test]
fn s8_fix_mid_overlap_save_rebuilds_stride_exclusions() {
    let floor = [(vec3(-160., -160., -40.), vec3(160., 160., 0.))];
    let fence = || s8_fence(vec3(-8., -80., 0.), vec3(8., 80., 160.));
    for rule in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = s8_overlap_world(&floor, rule);
        world.set_actor_fences(vec![fence()]);
        let mut guard = Guard::new(vec3(6., 0., 0.1), 0., 1.);
        for _ in 0..3 {
            guard.feet = s8_take_step(&world, guard.feet, Vec3::X);
        }
        let bytes = serde_json::to_vec(&guard).unwrap();
        let mut loaded: Guard = serde_json::from_slice(&bytes).unwrap();
        let mut rebuilt = s8_overlap_world(&floor, rule);
        rebuilt.set_actor_fences(vec![fence()]);
        for _ in 0..10 {
            guard.feet = s8_take_step(&world, guard.feet, Vec3::X);
            loaded.feet = s8_take_step(&rebuilt, loaded.feet, Vec3::X);
            assert_eq!(guard.feet.to_array().map(f32::to_bits), loaded.feet.to_array().map(f32::to_bits));
        }
        assert!(!step(&rebuilt, loaded.feet, -Vec3::X * 3., OVERLAP_WALKER, 0).moved());
    }
}

#[test]
fn s8_fix_overlapped_stride_has_the_normal_trace_budget() {
    use crate::collision::TEST_SWEEPS;
    let floor = [(vec3(-1500., -1500., -40.), vec3(1500., 1500., 0.))];
    let start = Vec3::Z * 0.1;
    for rule in [NpcGround::Legacy, NpcGround::Retail] {
        let mut world = s8_overlap_world(&floor, rule);
        TEST_SWEEPS.set(0);
        s8_take_step(&world, start, Vec3::Y);
        let baseline = TEST_SWEEPS.get();
        assert!((7..=12).contains(&baseline), "{rule:?}: {baseline}");
        for (n, extent) in [(1, 24.), (3, 240.), (16, 1200.)] {
            world.set_weapon_obstacles((0..n).map(|id| Target {
                id: 800_000_000 + id,
                center: vec3(-1.25 * id as f32, 0., 59.),
                half: vec3(24., extent + id as f32, 59.),
            }).collect());
            TEST_SWEEPS.set(0);
            s8_take_step(&world, start, Vec3::Y);
            assert_eq!(TEST_SWEEPS.get(), baseline, "{rule:?}, {n} ice hulls, {extent}u exit");
        }
    }
}

#[test]
fn s8_fix_recoil_stops_at_nearer_wall_or_body() {
    use crate::collision::{BodyObstacle, BodyRule, SKIN};
    for (body_x, end_x) in [(35., 25.), (80., 45.)] {
        let mut w = World::fixture(&[(vec3(55., -100., 0.), vec3(60., 100., 100.))]);
        w.set_body_rule(BodyRule { solid: true, tops: true });
        w.set_actor_bodies([BodyObstacle { id: 2, min: vec3(body_x, -16., 0.), max: vec3(body_x + 10., 16., 80.) }]);
        let _mover = w.body_mover_scope(1);
        let mut recoil = Recoil::default();
        recoil.hit(Vec3::X * 1000., 500.);
        let delta = recoil.step(0.1, &w, Target { id: 1, center: Vec3::Z * 40., half: Vec3::splat(10.) });
        assert!((delta.x - (end_x - SKIN)).abs() < 1e-4, "nearer collider at body x {body_x}: {delta:?}");
    }
}
