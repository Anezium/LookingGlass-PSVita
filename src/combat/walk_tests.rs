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
