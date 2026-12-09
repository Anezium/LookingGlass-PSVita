//! EC-03: one static world answers player and actor queries; each query names its mask.
use super::*;
use crate::sim_maps::{with_sweep_blocked, with_sweep_memo, with_test_switches};

fn bits(t: Trace) -> [u32; 6] {
    sah::bits(t)
}

const FLOOR: (Vec3, Vec3) = (Vec3::new(-1000., -1000., -20.), Vec3::new(1000., 1000., 0.));
const PLAYER_CLIP: (Vec3, Vec3) = (Vec3::new(100., -200., 0.), Vec3::new(110., 200., 200.));
const MONSTER_CLIP: (Vec3, Vec3) = (Vec3::new(-110., -200., 0.), Vec3::new(-100., 200., 200.));

/// A floor, a player-only clip wall at +x and a monster-only clip wall at -x, laid out as
/// `map_hulls` lays out a map: the player clip in `hulls` with its contents, the monster
/// clip in `actor_clips`.
fn clipped_world(sah: bool) -> World {
    World::clip_fixture(&[FLOOR], &[PLAYER_CLIP], &[MONSTER_CLIP], sah)
}

impl World {
    /// A fixture laid out as `map_hulls` lays out a map: solid boxes, then player-only clips,
    /// in `hulls` with their contents; monster-only clips in `actor_clips`.
    pub(crate) fn clip_fixture(
        solid: &[(Vec3, Vec3)], player_clips: &[(Vec3, Vec3)], monster_clips: &[(Vec3, Vec3)], sah: bool,
    ) -> World {
        let mut world = World::fixture(&[]);
        let hulls = World::box_hulls(&[solid, player_clips].concat());
        let mut materials = SolidMaterials::default();
        for i in 0..hulls.len() {
            materials.retain_contents(i, if i < solid.len() { 1 } else { 0x0001_0000 });
        }
        let tree = Some(Node::build(&hulls, &mut (0..hulls.len()).collect::<Vec<_>>()));
        let mut geometry = StaticGeometry::with_materials(
            hulls, tree, false, materials, Vec::new(), World::box_hulls(monster_clips),
        );
        if sah {
            geometry.sah = geometry.tree.as_ref().map(|t| sah::Hierarchy::build(&geometry.hulls, t));
        }
        world.static_geometry = std::sync::Arc::new(geometry);
        world
    }
}

impl World {
    /// A fixture whose boxes keep their BSP contents, as `map_hulls` keeps the hulls of a
    /// player world.
    pub(crate) fn contents_fixture(boxes: &[(Vec3, Vec3, i32)]) -> World {
        assert!(boxes.iter().all(|b| b.2 & PLAYER_MASK != 0), "player-world hulls only");
        let mut world = World::fixture(&[]);
        let hulls = World::box_hulls(&boxes.iter().map(|b| (b.0, b.1)).collect::<Vec<_>>());
        let mut materials = SolidMaterials::default();
        for (i, b) in boxes.iter().enumerate() {
            materials.retain_contents(i, b.2);
        }
        let tree = Some(Node::build(&hulls, &mut (0..hulls.len()).collect::<Vec<_>>()));
        let geometry = StaticGeometry::with_materials(hulls, tree, false, materials, Vec::new(), Vec::new());
        world.static_geometry = std::sync::Arc::new(geometry);
        world
    }
}

/// Retail's beam mask 0x06180001 stops on weapon clip (0x80000) and shootable-only
/// (0x100000) brushes and crosses player and monster clips.
#[test]
fn jabberspawn_beam_meets_weapon_clip_brushes_and_crosses_player_clips() {
    let along = |y: f32| (Vec3::new(0., y, 40.), Vec3::new(300., y, 40.));
    let world = World::contents_fixture(&[
        (FLOOR.0, FLOOR.1, 1),
        (Vec3::new(100., -50., 0.), Vec3::new(110., 50., 200.), 0x000d_0000),
        (Vec3::new(100., 150., 0.), Vec3::new(110., 250., 200.), 0x0001_0000),
        (Vec3::new(100., 350., 0.), Vec3::new(110., 450., 200.), 0x0011_0000),
    ]);
    for (y, stops) in [(0., true), (200., false), (400., true)] {
        let (a, b) = along(y);
        let beam = world.jabberspawn_beam_trace(a, b);
        assert_eq!(blocked(beam), stops, "y={y}");
        if stops { assert!((beam.fraction * 300. - 100.).abs() < 0.05); }
        if y == 200. {
            assert!(!blocked(world.with_actor_queries(|| world.shot_sweep(a, b, Vec3::ZERO))));
        }
    }
}

/// Every stock `0x000d0000` clip brush on the maps that place Jabberspawn (jlair1 28,
/// hedge3 56, facade 9) stops the beam where the port's actor shot query crosses it.
#[test]
fn stock_clip_brushes_stop_the_jabberspawn_beam() -> anyhow::Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
    let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
    for (name, expected) in [("jlair1", 28), ("hedge3", 56), ("facade", 9)] {
        let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        let world = World::from_bsp(&map)?;
        let (mut clips, mut crossed) = (0, 0);
        for index in map.world_brushes.clone() {
            let brush = &map.brushes[index];
            if map.shaders[brush.shader].contents != 0x000d_0000 { continue; }
            clips += 1;
            let (mut min, mut max) = (Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY));
            for &p in &map.side_planes[brush.sides.clone()] {
                let plane = map.planes[p];
                for axis in 0..3 {
                    if (plane.normal[axis].abs() - 1.).abs() < 1e-5 {
                        if plane.normal[axis] > 0. { max[axis] = max[axis].min(plane.distance); }
                        else { min[axis] = min[axis].max(-plane.distance); }
                    }
                }
            }
            // Cross the brush horizontally on a small grid of lines through its bounds and
            // keep the first line the actor shot query crosses unobstructed.
            let size = max - min;
            let mut line = None;
            'lines: for axis in [Vec3::X, Vec3::Y] {
                let side = if axis == Vec3::X { Vec3::Y } else { Vec3::X };
                for u in [0.5, 0.25, 0.75] {
                    for v in [0.5, 0.25, 0.75, 0.1, 0.9] {
                        let at = min + size * (side * u + Vec3::Z * v) + axis * size.dot(axis) * 0.5;
                        // Only lines through the convex brush itself, not just its bounds.
                        if map.side_planes[brush.sides.clone()].iter()
                            .any(|&p| map.planes[p].normal.dot(at) > map.planes[p].distance - 0.5) { continue; }
                        let reach = size.dot(axis) + 8.;
                        let (a, b) = (at + axis * (min.dot(axis) - at.dot(axis) - 4.),
                            at + axis * (min.dot(axis) - at.dot(axis) - 4. + reach));
                        let shot = world.with_actor_queries(|| world.shot_sweep(a, b, Vec3::ZERO));
                        if !blocked(shot) && !world.sweep(a, a, Vec3::ZERO).start_solid {
                            line = Some((a, b));
                            break 'lines;
                        }
                    }
                }
            }
            let Some((a, b)) = line else { continue };
            crossed += 1;
            let beam = world.jabberspawn_beam_trace(a, b);
            // Some clip brushes are not boxes, so the beam may meet a slanted face
            // inside the axial bounds rather than the near bound itself.
            let at = a.lerp(b, beam.fraction);
            assert!(blocked(beam) && at.cmpge(min - Vec3::ONE).all() && at.cmple(max + Vec3::ONE).all(),
                "{name} brush {index}: beam {beam:?} across {a} -> {b}");
        }
        assert_eq!(clips, expected, "{name} clip brush count");
        assert!(crossed > 0, "{name}: no clip brush with a clear actor shot across it");
        println!("{name}: {crossed}/{clips} clip brushes crossed by actor shots stop the beam");
    }
    Ok(())
}

const EAST: (Vec3, Vec3) = (Vec3::new(0., 0., 40.), Vec3::new(200., 0., 40.));
const WEST: (Vec3, Vec3) = (Vec3::new(0., 0., 40.), Vec3::new(-200., 0., 40.));
const BODY: Vec3 = Vec3::new(16., 16., 32.);

fn blocked(t: Trace) -> bool {
    t.start_solid || t.fraction < 1.
}

#[test]
fn player_and_actor_queries_each_meet_only_their_clips() {
    for sah in [false, true] {
        let world = clipped_world(sah);
        assert_eq!(world.static_geometry.actor_skip, vec![0b10]);
        for half in [Vec3::ZERO, BODY] {
            let player = |(a, b): (Vec3, Vec3)| world.sweep(a, b, half);
            let actor = |(a, b): (Vec3, Vec3)| world.actor_sweep_with_navigation(a, b, half, None);
            assert!(blocked(player(EAST)) && !blocked(player(WEST)), "sah={sah} half={half}");
            assert!(!blocked(actor(EAST)) && blocked(actor(WEST)), "sah={sah} half={half}");
            // The monster clip's near face stops the actor exactly where a solid wall would.
            let solid = World::fixture(&[FLOOR, MONSTER_CLIP]);
            assert_eq!(bits(actor(WEST)), bits(solid.sweep(WEST.0, WEST.1, half)));
            for any in [false, true] {
                crate::sim_maps::with_sweep_any(any, || with_sweep_blocked(true, || {
                    assert!(world.sweep_blocked(EAST.0, EAST.1, half));
                    assert!(!world.sweep_blocked(WEST.0, WEST.1, half));
                    assert!(!world.actor_sweep_blocked_with_navigation(EAST.0, EAST.1, half, None));
                    assert!(world.actor_sweep_blocked_with_navigation(WEST.0, WEST.1, half, None));
                }));
            }
        }
    }
}

#[test]
fn sweep_memo_never_answers_one_mask_with_the_other() {
    with_sweep_memo(true, || {
        let world = clipped_world(true);
        for player_first in [true, false] {
            let _scope = world.sweep_memo_scope();
            let (hits, misses) = (world.sweep_memo_counts().1, world.sweep_memo_counts().2);
            let mut answers = Vec::new();
            for round in 0..2 {
                for player in if player_first { [true, false] } else { [false, true] } {
                    let t = if player {
                        world.sweep(WEST.0, WEST.1, BODY)
                    } else {
                        world.actor_sweep_with_navigation(WEST.0, WEST.1, BODY, None)
                    };
                    assert_eq!(blocked(t), !player, "round {round}");
                    answers.push(t);
                }
            }
            let (_, h, m) = world.sweep_memo_counts();
            assert_eq!((h - hits, m - misses), (2, 2), "each mask misses once, then hits its own entry");
            // The yes/no path reads the same memo.
            with_sweep_blocked(true, || {
                assert!(!world.sweep_blocked(WEST.0, WEST.1, BODY));
                assert!(world.actor_sweep_blocked_with_navigation(WEST.0, WEST.1, BODY, None));
            });
        }
    });
}

#[test]
fn npc_query_cache_and_nav_windows_never_cross_masks() {
    with_test_switches([false, false, true, false], || {
        let world = clipped_world(true);
        // One window cache, alternating masks: each answer is its own mask's.
        let mut nav = NavSweepCache::default();
        for _ in 0..2 {
            assert!(blocked(world.actor_sweep_with_navigation(WEST.0, WEST.1, BODY, Some(&mut nav))));
            assert!(!blocked(world.sweep_with_navigation(WEST.0, WEST.1, BODY, Some(&mut nav))));
            assert!(blocked(world.sweep_with_navigation(EAST.0, EAST.1, BODY, Some(&mut nav))));
            assert!(!blocked(world.actor_sweep_with_navigation(EAST.0, EAST.1, BODY, Some(&mut nav))));
        }
        // The NPC query cache keys both masks apart.
        world.with_npc_queries(|| {
            for _ in 0..2 {
                assert!(blocked(world.actor_sweep_with_navigation(WEST.0, WEST.1, BODY, None)));
                assert!(!blocked(world.sweep(WEST.0, WEST.1, BODY)));
                assert!(blocked(world.sweep(EAST.0, EAST.1, BODY)));
                assert!(!blocked(world.actor_sweep_with_navigation(EAST.0, EAST.1, BODY, None)));
            }
            assert_eq!(world.query_cache.borrow().len(), 4);
        });
    });
}

/// A Card Guard step: a gravity sweep under the player mask, then the walk's sweeps and a
/// corner probe under the actor mask, from one `NavSweepCache`. The windows hold candidates
/// only, so the mask switch keeps them: each window gathers once over many steps, and every
/// answer still matches the uncached sweep of its own mask.
#[test]
fn card_guard_nav_windows_are_reused_across_masks() {
    with_test_switches([false, false, true, false], || {
        let world = clipped_world(true);
        let mut nav = NavSweepCache::default();
        let mut feet = vec3(-40., 0., 0.1);
        for _ in 0..16 {
            let center = feet + Vec3::Z * (BODY.z + 0.1);
            let fall = world.sweep_with_navigation(center, center - Vec3::Z * 4., BODY, Some(&mut nav));
            assert_eq!(bits(fall), bits(world.sweep(center, center - Vec3::Z * 4., BODY)));
            let step = center + Vec3::X * 2.;
            let walk = world.actor_sweep_with_navigation(center, step, BODY, Some(&mut nav));
            assert_eq!(bits(walk), bits(world.actor_sweep_with_navigation(center, step, BODY, None)));
            let corner = step + vec3(8., 8., -BODY.z);
            let probe = world.actor_sweep_with_navigation(corner, corner - Vec3::Z * 18., Vec3::ZERO, Some(&mut nav));
            assert_eq!(bits(probe), bits(world.actor_sweep_with_navigation(corner, corner - Vec3::Z * 18., Vec3::ZERO, None)));
            feet.x += 2.;
        }
        assert!(nav.has_candidates());
        assert_eq!(nav.gathers(), 2, "one body and one point window over 16 steps and two masks");
    });
}

#[test]
fn actor_query_scope_switches_every_unnamed_query_and_restores_the_player_mask() {
    let world = clipped_world(true);
    assert_eq!(world.query_mask(), QueryMask::Player);
    world.with_actor_queries(|| {
        assert_eq!(world.query_mask(), QueryMask::Actor);
        assert!(blocked(world.sweep(WEST.0, WEST.1, BODY)));
        assert!(!blocked(world.sweep(EAST.0, EAST.1, BODY)));
        assert!(world.sweep_except(WEST.0, WEST.1, Vec3::ZERO, None).fraction < 1.);
        assert!(world.flight_blocked(WEST.0, WEST.1, BODY));
        // Sight is the one named exception: it crosses both clips (A1).
        assert_eq!(world.npc_sight(WEST.0, WEST.1).fraction, 1.);
        assert_eq!(world.npc_sight(EAST.0, EAST.1).fraction, 1.);
        world.with_actor_queries(|| assert_eq!(world.query_mask(), QueryMask::Actor));
        assert_eq!(world.query_mask(), QueryMask::Actor);
    });
    assert_eq!(world.query_mask(), QueryMask::Player);
    // The sight cache keyed the actor answer under the sight mask only.
    assert!(world.npc_sight(EAST.0, EAST.1).fraction < 1.);
    assert_eq!(world.npc_sight(WEST.0, WEST.1).fraction, 1.);
    assert!(!world.flight_blocked(WEST.0, WEST.1, BODY));
}

const NORTH: (Vec3, Vec3) = (Vec3::new(0., 0., 40.), Vec3::new(0., 200., 40.));
const SOLID_WALL: (Vec3, Vec3) = (Vec3::new(-200., 100., 0.), Vec3::new(200., 110., 200.));

/// Wave 3 review A1: inside the actor scope an actor sees and shoots across a monster-only
/// clip and across a player-only clip, a solid wall still stops both, and the walk, gravity
/// and every other unnamed query still stop on the monster clip.
#[test]
fn actor_sight_and_shots_cross_both_clips_and_stop_on_solid() {
    for sah in [false, true] {
        let world = World::clip_fixture(&[FLOOR, SOLID_WALL], &[PLAYER_CLIP], &[MONSTER_CLIP], sah);
        let sees = |t: Trace| !t.start_solid && t.fraction >= 1.;
        for memo in [false, true] {
            with_sweep_memo(memo, || world.with_actor_queries(|| {
                let _memo = world.sweep_memo_scope();
                for half in [Vec3::ZERO, Vec3::splat(0.5), Vec3::splat(8.)] {
                    for (line, clear) in [(EAST, true), (WEST, true), (NORTH, false)] {
                        let at = format!("sah={sah} memo={memo} half={half} {line:?}");
                        assert_eq!(sees(world.shot_sweep(line.0, line.1, half)), clear, "{at}");
                        assert_eq!(sees(world.shot_sweep_except(line.0, line.1, half, None)), clear, "{at}");
                        assert_eq!(sees(world.sight_sweep(line.0, line.1, half)), clear, "{at}");
                        assert_eq!(!world.sight_blocked(line.0, line.1, half), clear, "{at}");
                    }
                    // The walk and every unnamed query keep the monster clip.
                    assert!(blocked(world.actor_sweep_with_navigation(WEST.0, WEST.1, half, None)));
                    assert!(blocked(world.sweep(WEST.0, WEST.1, half)));
                    assert!(!blocked(world.sweep(EAST.0, EAST.1, half)));
                }
                for (line, clear) in [(EAST, true), (WEST, true), (NORTH, false)] {
                    assert_eq!(sees(world.npc_sight(line.0, line.1)), clear, "sah={sah} {line:?}");
                }
            }));
        }
        // Outside the scope the shot queries are the player's.
        assert!(blocked(world.shot_sweep(EAST.0, EAST.1, Vec3::ZERO)));
        assert!(!blocked(world.shot_sweep(WEST.0, WEST.1, Vec3::ZERO)));
        assert!(blocked(world.shot_sweep(NORTH.0, NORTH.1, Vec3::ZERO)));
    }
}

/// A1 through a real actor: a Diamond under the cast scope sees Alice and its bolt hits her
/// across a monster-only fence and across a player-only clip. A solid wall hides her.
#[test]
fn a_diamond_shoots_alice_across_either_clip_but_not_through_a_wall() {
    let timing = crate::combat::Timing { sever: None, alert: 0.3, attack: 0.8, hit: 0.4, pain: 0.3, death: 1. };
    let fence = (Vec3::new(100., -200., 0.), Vec3::new(110., 200., 200.));
    for (name, kind) in [("monster clip", 0), ("player clip", 1), ("solid wall", 2)] {
        for sah in [false, true] {
            let world = match kind {
                0 => World::clip_fixture(&[FLOOR], &[], &[fence], sah),
                1 => World::clip_fixture(&[FLOOR], &[fence], &[], sah),
                _ => World::clip_fixture(&[FLOOR, fence], &[], &[], sah),
            };
            let eye = vec3(300., 0., 48.);
            let mut diamond = crate::combat::Guard::diamond(Vec3::Z * 0.1, 0., 1.);
            let mut damage = 0.;
            for _ in 0..240 {
                damage += world.with_cast_queries(|| diamond.advance(1. / 60., &world, eye, timing)).damage;
            }
            let hits = damage > 0.;
            assert_eq!(hits, kind != 2, "{name} sah={sah}: damage {damage}");
            // The Diamond never walked into the fence.
            assert!(diamond.feet.x < 100. - 24., "{name}: {}", diamond.feet);
        }
    }
}

/// Wave 3 review A3: with EC-03 off the cast scope leaves the player mask in place and the
/// walk uses it, as before EC-03; the grounds2 scope (`with_actor_queries`) keeps the actor
/// mask for everything, sight included, as the former grounds2 actor world did.
#[test]
fn ec03_off_keeps_the_cast_on_the_player_mask() {
    for sah in [false, true] {
        let mut world = clipped_world(sah);
        world.set_actor_query_masks(false);
        assert!(!world.actor_query_masks());
        world.with_cast_queries(|| {
            assert_eq!(world.query_mask(), QueryMask::Player);
            assert!(!blocked(world.actor_sweep_with_navigation(WEST.0, WEST.1, BODY, None)));
            assert!(blocked(world.actor_sweep_with_navigation(EAST.0, EAST.1, BODY, None)));
            assert!(world.npc_sight(EAST.0, EAST.1).fraction < 1.);
            let _guard = world.cast_queries();
            assert_eq!(world.query_mask(), QueryMask::Player);
        });
        world.with_actor_queries(|| {
            assert!(blocked(world.actor_sweep_with_navigation(WEST.0, WEST.1, BODY, None)));
            assert!(world.npc_sight(WEST.0, WEST.1).fraction < 1.);
            assert!(blocked(world.shot_sweep(WEST.0, WEST.1, Vec3::ZERO)));
        });
        // On, the guard form restores the mask it replaced, early returns included.
        world.set_actor_query_masks(true);
        fn early_return(w: &World) -> QueryMask {
            let _guard = w.cast_queries();
            w.query_mask()
        }
        assert_eq!(early_return(&world), QueryMask::Actor);
        assert_eq!(world.query_mask(), QueryMask::Player);
    }
}

/// Wave 3 review A5: actor flight keeps its own witness. A player-clip witness never answers
/// an actor, and every answer equals the full sweep of its mask.
#[test]
fn actor_flight_keeps_its_own_witness_and_matches_the_sweep() {
    let world = World::clip_fixture(&[FLOOR, SOLID_WALL], &[PLAYER_CLIP], &[MONSTER_CLIP], true);
    let long_east = (EAST.0, EAST.1 + Vec3::X * 100.);
    // The player's witness lands on the player clip.
    assert!(world.flight_blocked(long_east.0, long_east.1, BODY));
    assert!(world.flight_hint.borrow().is_some());
    world.with_actor_queries(|| {
        assert!(world.actor_flight_hint.borrow().is_none());
        assert!(!world.flight_blocked(long_east.0, long_east.1, BODY));
        // A long blocked actor query stores the actor's witness on the solid wall, and the
        // next query re-tests it first.
        let north = (NORTH.0, NORTH.1 + Vec3::Y * 100.);
        assert!(world.flight_blocked(north.0, north.1, BODY));
        assert!(world.actor_flight_hint.borrow().is_some());
        assert!(world.flight_blocked(north.0, north.1, BODY));
        // Seeded segments: the hinted answer equals the full sweep under the actor mask.
        let mut seed = 0x1234_5678u32;
        let mut next = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed as f32 / u32::MAX as f32 - 0.5 };
        for _ in 0..2000 {
            let a = vec3(next() * 500., next() * 500., 40. + next() * 60.);
            let b = a + vec3(next(), next(), next() * 0.2) * 600.;
            let full = world.sweep(a, b, BODY);
            assert_eq!(world.flight_blocked(a, b, BODY), full.start_solid || full.fraction < 1., "{a} {b}");
        }
    });
}

/// A stock map's world with EC-03 on whatever `LOOKING_GLASS_ACTOR_QUERY_MASKS` says: these
/// tests measure the actor mask itself. Tests of the flag-off path turn it off explicitly.
fn stock_world(assets: &mut crate::assets::Assets, name: &str) -> anyhow::Result<(Bsp, World)> {
    let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
    let mut world = World::from_bsp(&map)?;
    world.set_actor_query_masks(true);
    Ok((map, world))
}

/// A straight walk across `hull` when it is a fence (thin across x or y, long and tall) with
/// a floor near its foot: start feet, direction, length.
fn fence_crossing(world: &World, hull: &Hull) -> Option<(Vec3, Vec3, f32)> {
    let half = vec3(16., 16., 40.);
    {
        let size = hull.bounds.max - hull.bounds.min;
        let center = (hull.bounds.min + hull.bounds.max) * 0.5;
        let axis = if size.x <= size.y { 0 } else { 1 };
        if size[axis] > 48. || size[1 - axis] < 48. || size.z < 64. {
            return None;
        }
        let mut dir = Vec3::ZERO;
        dir[axis] = 1.;
        let reach = size[axis] * 0.5 + half[axis] + 24.;
        for sign in [-1., 1.] {
            let d = dir * sign;
            let probe = center - d * reach;
            // A floor beside the fence, with the fence standing taller than the body above it.
            let top = vec3(probe.x, probe.y, hull.bounds.max.z - 8.);
            let bottom = vec3(probe.x, probe.y, hull.bounds.min.z - 32.);
            let floor = world.ledge_trace(top, bottom, Vec3::ZERO);
            if floor.start_solid || floor.fraction >= 1. {
                continue;
            }
            let feet = top.lerp(bottom, floor.fraction) + Vec3::Z * 0.25;
            if feet.z + 16. < hull.bounds.min.z || feet.z + 2. * half.z + 16. > hull.bounds.max.z {
                continue;
            }
            return Some((feet, d, reach * 2.));
        }
    }
    None
}

/// wchess2 and skool2: a walking actor stops at a monster-only fence and walks through a
/// player-only clip; Alice is the other way round. Before EC-03 NPCs walked in the player
/// world on both maps.
#[test]
fn stock_actor_walk_meets_monster_clips_and_ignores_player_clips() -> anyhow::Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
    let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
    let half = vec3(16., 16., 40.);
    for (name, monster) in [("wchess2", true), ("skool2", false)] {
        let (_, world) = stock_world(&mut assets, name)?;
        let g = &world.static_geometry;
        let clips: Vec<&Hull> = if monster {
            g.actor_clips.iter().collect()
        } else {
            (0..g.hulls.len()).filter(|&i| sah::skipped(&g.actor_skip, i as u32)).map(|i| &g.hulls[i]).collect()
        };
        assert!(!clips.is_empty(), "{name} has no clip hulls of that kind");
        let mut checked = 0;
        for &hull in &clips {
            let Some((feet, dir, length)) = fence_crossing(&world, hull) else { continue; };
            let fence = (hull.bounds.min + hull.bounds.max) * 0.5;
            let thickness = (hull.bounds.max - hull.bounds.min).dot(dir.abs());
            let near = fence - dir * (thickness * 0.5);
            let far = fence + dir * (thickness * 0.5);
            let mut npc = feet;
            for _ in 0..(length / 8.).ceil() as usize {
                npc = crate::combat::walk_body(&world, npc, dir * 8., half);
            }
            // Alice walks from the actor's start to just past the far face, at its height.
            let past = feet + dir * ((far - feet).dot(dir) + PLAYER_HALF.x + 4.);
            let alice = world.body_trace(feet, past);
            // How far each body's front got past the clip's near face.
            let actor_in = (npc - near).dot(dir) + half.dot(dir.abs());
            let alice_in = (feet.lerp(past, alice.fraction) - near).dot(dir) + PLAYER_HALF.x;
            if monster {
                // The fence stopped the actor within one step of its face; Alice walked into it.
                if !(-8.5..=0.).contains(&actor_in) || alice_in < 4. { continue; }
            } else {
                // The actor walked into the clip; Alice stopped at its face.
                if actor_in < 4. || !(-1. ..=0.).contains(&alice_in) { continue; }
            }
            println!("{name}: clip at {fence}, actor front {actor_in:+.2}, Alice front {alice_in:+.2} past the face");
            checked += 1;
            if checked == 3 { break; }
        }
        println!("{name}: {checked} fences checked of {}", clips.len());
        assert!(checked > 0, "{name}: no usable fence");
    }
    Ok(())
}

/// The player's static world is unchanged by EC-03: the same hulls in the same tree, and a
/// fixed sweep set gives the same bits through the SAH, the legacy tree, the sweep memo and
/// the NPC query cache. The digest per map is printed so two builds can be compared.
#[test]
fn stock_player_sweeps_are_unchanged_and_memo_hits_match_fresh_sweeps() -> anyhow::Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
    let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { set_sah_enabled_for_test(None); } }
    let _reset = Reset;
    set_sah_enabled_for_test(Some(true));
    let mut names: Vec<String> = assets.names()
        .filter(|n| n.starts_with("maps/") && n.ends_with(".bsp") && !n[5..].contains('/'))
        .map(|n| n[5..n.len() - 4].to_owned())
        .collect();
    names.sort();
    names.dedup();
    assert!(names.len() >= 36, "{names:?}");
    let (mut monster, mut player_only) = (0, 0);
    for name in &names {
        let (map, world) = stock_world(&mut assets, name)?;
        let g = &world.static_geometry;
        // Every hull of the player's tree carries a player contents bit; monster-only clips stay out.
        assert!((0..g.hulls.len()).all(|i| g.materials.contents(i) & PLAYER_MASK != 0), "{name}");
        monster += g.actor_clips.len();
        player_only += g.actor_skip.iter().map(|w| w.count_ones() as usize).sum::<usize>();
        let (min, max) = (map.world_min, map.world_max);
        let mut seed = 0x9E37_79B9u32;
        let mut next = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed as f32 / u32::MAX as f32 };
        let mut queries = Vec::new();
        for i in 0..400 {
            let a = min + (max - min) * vec3(next(), next(), next());
            let b = a + vec3(next() - 0.5, next() - 0.5, next() - 0.5) * 1024.;
            let half = [Vec3::ZERO, PLAYER_HALF, vec3(24., 24., 40.), Vec3::splat(0.5)][i % 4];
            queries.push((a, b, half));
        }
        let mut digest = 0xcbf2_9ce4_8422_2325u64;
        let mut eat = |t: Trace| for w in bits(t) { digest = (digest ^ u64::from(w)).wrapping_mul(0x100_0000_01b3); };
        for &(a, b, h) in &queries {
            let reference = g.legacy_trace(a, b, h, &SweepBounds::new(a, b, h), &mut sah::Counts::default());
            let fresh = world.sweep(a, b, h);
            assert_eq!(bits(fresh), bits(world.ledge_trace(a, b, h)), "{name}");
            assert_eq!(bits(fresh), bits(reference), "{name} {a} {b} {h}");
            eat(fresh);
            // The actor's answer through the SAH filter equals the legacy filter plus the clips.
            let q = SweepBounds::new(a, b, h);
            let mut actor = g.legacy_trace_mask(a, b, h, &q, &mut sah::Counts::default(), QueryMask::Actor);
            g.clip_actor_clips(a, b, h, &q, QueryMask::Actor, &mut actor);
            assert_eq!(bits(world.actor_sweep_with_navigation(a, b, h, None)), bits(actor), "{name} actor {a} {b} {h}");
        }
        with_sweep_memo(true, || with_test_switches([false, false, true, false], || {
            let _scope = world.sweep_memo_scope();
            world.with_npc_queries(|| {
                for _ in 0..2 {
                    for &(a, b, h) in &queries {
                        assert_eq!(bits(world.sweep(a, b, h)), bits(world.sweep_except(a, b, h, None)), "{name}");
                    }
                }
            });
        }));
        println!("{name}: hulls {} monster-only {} player-only {} digest {digest:016x}",
            g.hulls.len(), g.actor_clips.len(), g.actor_skip.iter().map(|w| w.count_ones()).sum::<u32>());
    }
    println!("all maps: monster-only clip hulls {monster}, player-only clip hulls {player_only}");
    Ok(())
}

/// grounds2's cast used to run in a second World built for actors, because the map's
/// player-only clip floor (z 520 to 576) covers the whole battlefield. It now runs in the one
/// map world under `with_actor_queries`. Every query the cast makes must answer the same bits
/// in both: sweeps, yes/no sweeps, sight, footing, flight and the walk.
#[test]
fn stock_grounds2_actor_scope_answers_as_the_former_actor_world() -> anyhow::Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
    let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { set_sah_enabled_for_test(None); } }
    let _reset = Reset;
    for sah in [false, true] {
        set_sah_enabled_for_test(Some(sah));
        let (map, mut world) = stock_world(&mut assets, "grounds2")?;
        // EC-03 off: the grounds2 scope answers every query, sight included, as the former
        // actor world. With it on, only sight and shots differ (A1), checked below.
        world.set_actor_query_masks(false);
        let actors = World::actor_world(&map)?;
        let (min, max) = (map.world_min, map.world_max);
        let mut seed = 0x2545_F491u32;
        let mut next = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed as f32 / u32::MAX as f32 };
        let mut queries = Vec::new();
        for i in 0..3000 {
            let a = min + (max - min) * vec3(next(), next(), next());
            let b = a + vec3(next() - 0.5, next() - 0.5, next() - 0.5) * 1024.;
            queries.push((a, b, [Vec3::ZERO, vec3(24., 24., 40.), Vec3::splat(8.), Vec3::splat(0.5)][i % 4]));
        }
        // The authored guards and spawners, and Alice's start.
        let spots = [
            vec3(-3320., 1528., 632.), vec3(4940., -468., -632.), vec3(-3336., -40., 576.),
            vec3(-3400., 32., 576.), vec3(-3256., 160., 576.), vec3(-3504., 56., 576.),
            vec3(5156., -476., -632.), vec3(-3792., 1136., 648.), vec3(256., 2368., 640.),
            map.spawn_feet().0 .0,
        ];
        let half = vec3(24., 24., 40.);
        // Traces, then plain words (yes/no answers, footings, walk positions).
        let answers = |w: &World| {
            let (mut traces, mut words) = (Vec::new(), Vec::new());
            for &(a, b, h) in &queries {
                traces.push(w.sweep(a, b, h));
                traces.push(w.sweep_except(a, b, h, None));
                traces.push(w.npc_sight(a, b));
                traces.push(w.sight_sweep(a, b, h));
                words.push(u32::from(w.flight_blocked(a, b, h)));
                for blocked in [false, true] {
                    with_sweep_blocked(blocked, || words.push(u32::from(w.sweep_blocked(a, b, h))));
                }
            }
            for &spot in &spots {
                let feet = w.actor_footing(spot, Vec3::Z * half.z, half, 1024.);
                words.extend(feet.map_or([u32::MAX; 3], |f| f.to_array().map(f32::to_bits)));
                let mut walker = feet.unwrap_or(spot);
                for step in 0..64 {
                    let angle = step as f32 * 0.7;
                    walker = crate::combat::walk_body(w, walker, vec3(angle.cos(), angle.sin(), 0.) * 12., half);
                    words.extend(walker.to_array().map(f32::to_bits));
                }
            }
            (traces, words)
        };
        let (former, former_words) = answers(&actors);
        let (scoped, scoped_words) = world.with_actor_queries(|| answers(&world));
        assert_eq!(former_words, scoped_words, "sah={sah}");
        // The two worlds order their hulls differently (the former one interleaved the monster
        // clips), so a box that starts inside two hulls may keep a different one's normal.
        // Every other bit must match.
        let mut inside = 0;
        for (i, (a, b)) in former.iter().zip(&scoped).enumerate() {
            if a.start_solid && b.start_solid && a.all_solid == b.all_solid && a.fraction.to_bits() == b.fraction.to_bits() {
                inside += usize::from(bits(*a) != bits(*b));
                continue;
            }
            assert_eq!(bits(*a), bits(*b), "sah={sah} trace {i} of query {:?}", queries[i / 4]);
        }
        println!("sah={sah}: {} traces, {} words match; {inside} start-in-solid normals differ", former.len(), former_words.len());
        world.set_actor_query_masks(true);
        let (shots, shot_words) = world.with_actor_queries(|| answers(&world));
        assert_eq!(former_words, shot_words, "sah={sah}: EC-03 on");
        for (i, (a, b)) in scoped.iter().zip(&shots).enumerate() {
            match i % 4 {
                0 | 1 => assert_eq!(bits(*a), bits(*b), "sah={sah} trace {i}: movement is unchanged by A1"),
                _ => {
                    let (s, e, h) = queries[i / 4];
                    let h = if i % 4 == 2 { Vec3::splat(0.5) } else { h };
                    assert_eq!(bits(*b), bits(world.with_actor_queries(|| world.shot_sweep(s, e, h))), "sah={sah} trace {i}");
                }
            }
        }
        // The Diamond guard falls through the player-only floor, as in the actor world.
        let diamond = world.with_actor_queries(|| world.actor_footing(spots[0], Vec3::Z * half.z, half, 1024.));
        assert!(diamond.is_some_and(|f| f.z < 0.), "{diamond:?}");
        assert!(world.actor_footing(spots[0], Vec3::Z * half.z, half, 1024.).is_some_and(|f| f.z > 500.));
        assert_eq!(world.query_mask(), QueryMask::Player);
    }
    Ok(())
}

/// EC-03 H1: the whole cast update runs under the actor mask on every map, so an actor whose
/// walk took it into a player-only clip (a skool2 clip) still falls, finds its footing and
/// sees Alice; on the player mask each of those queries starts inside the clip. Flyers in the
/// same scope keep the flight grid: a grid proof clears the shared hulls and only the monster
/// clips are tested after it.
#[test]
fn actors_inside_a_player_clip_keep_gravity_footing_sight_and_the_flight_grid() {
    for sah in [false, true] {
        let mut world = clipped_world(sah);
        let geometry = std::sync::Arc::get_mut(&mut world.static_geometry).unwrap();
        geometry.flight_grid = flight_grid::FlightGrid::build(&geometry.hulls);
        assert!(geometry.flight_grid.is_some());
        // Feet inside the player clip (x 100..110), 30 units above the floor.
        let feet = vec3(105., 0., 30.);
        let center = feet + Vec3::Z * BODY.z;
        let eye = vec3(400., 0., 40.);
        let queries = || {
            let fall = world.sweep(center, center - Vec3::Z * 60., BODY);
            let footing = world.actor_footing(feet, Vec3::Z * BODY.z, BODY, 1024.);
            let sight = world.sweep(center, eye, Vec3::splat(0.5));
            let npc_sight = world.npc_sight(center, eye);
            (fall, footing, sight, npc_sight)
        };
        let (fall, footing, sight, npc_sight) = queries();
        assert!(fall.start_solid && sight.start_solid && npc_sight.start_solid, "sah={sah}: the player mask");
        let (fall, footing_actor, sight, npc_sight) = world.with_actor_queries(queries);
        assert!(!fall.start_solid && fall.fraction < 1., "sah={sah}: {fall:?}");
        let landed = center.z - 60. * fall.fraction - BODY.z;
        assert!(landed.abs() < 0.5, "sah={sah}: lands on the floor at {landed}");
        assert!(footing_actor.is_some_and(|f| f.z.abs() < 0.5), "sah={sah}: {footing_actor:?} (player {footing:?})");
        assert!(!sight.start_solid && sight.fraction >= 1., "sah={sah}: {sight:?}");
        assert!(!npc_sight.start_solid && npc_sight.fraction >= 1., "sah={sah}: {npc_sight:?}");

        world.with_actor_queries(|| {
            let proofs = World::flight_grid_proofs();
            // Open air far from every clip: the grid proves it clear.
            assert!(!world.flight_blocked(vec3(-600., -600., 400.), vec3(-500., -600., 400.), BODY));
            assert!(World::flight_grid_proofs() > proofs, "sah={sah}: the grid answers actor flight");
            // A short axial hop through the monster clip, where the grid sees nothing: the grid
            // proves it clear of the shared hulls and the monster clip still blocks it.
            let proofs = World::flight_grid_proofs();
            assert!(world.flight_blocked(vec3(-50., 0., 100.), vec3(-150., 0., 100.), BODY));
            assert!(World::flight_grid_proofs() > proofs, "sah={sah}: grid proof, then the monster clips");
            // Through the player clip: the grid cannot prove it, the masked sweep lets it pass.
            assert!(!world.flight_blocked(EAST.0 + Vec3::Z * 60., EAST.1 + Vec3::Z * 60., BODY));
        });
        assert!(world.flight_blocked(EAST.0 + Vec3::Z * 60., EAST.1 + Vec3::Z * 60., BODY));
        assert!(!world.flight_blocked(vec3(-50., 0., 100.), vec3(-150., 0., 100.), BODY));
    }
}
