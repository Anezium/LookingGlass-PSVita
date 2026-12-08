//! The Dry Landing rope transfers, isolated from fights between the vines.
//! Each leg starts just outside an authored rope in the stock collision world.
use super::*;
use crate::movement::{Controls, Player};

struct Leg {
    entity: usize,
    grab_z: f32,
    goal: Vec3,
    rise: f32,
    climb_ticks: usize,
    pump_ticks: usize,
    pump_turns: &'static [usize],
    pump_yaw_offset: f32,
}

fn garden() -> anyhow::Result<Option<crate::route::Route>> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(None); };
    let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
    Ok(Some(crate::route::Route::new(&mut assets, "garden1", Some("garden1_start1"))?))
}

#[test]
fn garden1_rope_transfers_to_the_next_surfaces() -> anyhow::Result<()> {
    let Some(route) = garden()? else { return Ok(()); };
    let world = &route.world;
    // Ordered as in the Garden1 route. *33 receives Alice in an active launch
    // pad; the other targets are first foot contact on playable surfaces.
    let legs = [
        Leg {
            entity: 482, grab_z: -350., goal: vec3(-2410., -360., -5.),
            rise: 1., climb_ticks: 920, pump_ticks: 4239,
            pump_turns: &[164, 328, 493, 658, 824, 990, 1157, 1325, 1493, 1662, 1832, 2002,
                         2172, 2343, 2514, 2686, 2858, 3030, 3202, 3375, 3548, 3721, 3894, 4067],
            pump_yaw_offset: 0.,
        },
        Leg {
            entity: 614, grab_z: 670., goal: vec3(-1300., -330., 672.),
            rise: 1., climb_ticks: 484, pump_ticks: 3276,
            pump_turns: &[0, 160, 320, 480, 641, 802, 964, 1126, 1289, 1452, 1616, 1781,
                         1946, 2111, 2277, 2443, 2609, 2776, 2943, 3110],
            pump_yaw_offset: 0.,
        },
        Leg {
            entity: 334, grab_z: 350., goal: vec3(312., -640., 88.),
            rise: -1., climb_ticks: 664, pump_ticks: 526,
            pump_turns: &[0, 268],
            pump_yaw_offset: 0.,
        },
        Leg {
            entity: 353, grab_z: -680., goal: vec3(1944., -1736., -704.),
            rise: 1., climb_ticks: 43, pump_ticks: 915,
            pump_turns: &[307, 616],
            pump_yaw_offset: 0.,
        },
        Leg {
            entity: 354, grab_z: -550., goal: vec3(2056., -2392., -704.),
            rise: -1., climb_ticks: 31, pump_ticks: 805,
            pump_turns: &[270, 541],
            pump_yaw_offset: 0.,
        },
        Leg {
            entity: 123, grab_z: -480., goal: vec3(2795., -3175., -144.),
            rise: 1., climb_ticks: 964, pump_ticks: 2640,
            pump_turns: &[218, 437, 656, 876, 1097, 1287, 1496, 1676, 1879, 2058, 2261, 2440],
            pump_yaw_offset: -0.32,
        },
        Leg {
            entity: 351, grab_z: 320., goal: vec3(424., 488., 336.),
            rise: 1., climb_ticks: 313, pump_ticks: 949,
            pump_turns: &[0, 237, 475, 714],
            pump_yaw_offset: 0.,
        },
        Leg {
            entity: 352, grab_z: 300., goal: vec3(-96., 976., 800.),
            rise: 1., climb_ticks: 1555, pump_ticks: 409,
            pump_turns: &[0, 207],
            pump_yaw_offset: 0.,
        },
    ];
    for leg in legs {
        let id = crate::entity::Id(leg.entity);
        let rope = world.traversal.rope(id).expect("missing authored vine");
        let bearing = (leg.goal - rope.anchor).truncate().normalize();
        // Approaches are camera-relative forward input aligned with the vine.
        let grab = Vec2::from_angle(bearing.to_angle());
        let start = (rope.anchor.truncate() - grab * 18.).extend(leg.grab_z);
        let mut player = Player::retail(start);
        player.tick(world, Controls { wish: grab, use_pressed: true, ..Default::default() });
        assert_eq!(player.rope.as_ref().map(|g| g.id), Some(id));
        for _ in 0..leg.climb_ticks {
            player.tick(world, Controls { rise: leg.rise, ..Default::default() });
        }
        let pump = Vec2::from_angle(bearing.to_angle() + leg.pump_yaw_offset);
        // Use the recorded reversal times, rather than asking the controller
        // for its current rate to decide which input to feed it next.
        let mut turns = leg.pump_turns.iter().copied().peekable();
        let mut wish = pump;
        for tick in 0..leg.pump_ticks {
            if turns.peek() == Some(&tick) {
                turns.next();
                wish = -wish;
            }
            player.tick(world, Controls { wish, ..Default::default() });
        }
        let swing = &player.swings.ropes[&id];
        assert!(swing.rate.dot(pump).abs() <= 0.0025 && swing.angle.dot(pump) > 0.075,
            "vine {id:?}: release missed the turn: {swing:?}");
        assert_eq!(player.rope.as_ref().map(|g| g.id), Some(id));
        player.validate_world(world)?;
        let release = player.feet;
        let aim = (leg.goal - release).truncate().normalize();
        player.tick(world, Controls { wish: aim, jump: true, ..Default::default() });
        assert!(player.rope.is_none() && player.rope_locked(id));
        assert!(player.velocity.z > 285., "lost rope takeoff on {:?}", id);
        let launch_pad = leg.entity == 123;
        let ground = world.body_trace(leg.goal + Vec3::Z * 28., leg.goal - Vec3::Z * 80.);
        assert!(!ground.start_solid && ground.fraction < 1. && ground.normal.z > 0.7);
        let floor_z = leg.goal.z + 28. - ground.fraction * 108.;
        let mut landed = false;
        for _ in 0..260 {
            let near_target = player.feet.truncate().distance(leg.goal.truncate()) < 50.;
            if launch_pad && near_target && player.velocity.z > 500. {
                landed = true;
                break;
            }
            if player.grounded {
                landed = !launch_pad && near_target && (player.feet.z - floor_z).abs() < 26.;
                break;
            }
            if player.feet.z < floor_z - 60. || player.rope.is_some() {
                break;
            }
            player.tick(world, Controls { wish: aim, ..Default::default() });
        }
        assert!(landed && world.body_clear(player.feet), "vine {id:?}: {release:?} -> {:?}, wanted {:?}", player.feet, leg.goal);
        println!("Garden1 vine *{} {id:?}: launch {release:?}, contact {:?}", rope.model, player.feet);
    }
    Ok(())
}

#[test]
fn garden1_rope_neutral_decay_in_stock_collision() -> anyhow::Result<()> {
    let Some(route) = garden()? else { return Ok(()); };
    let world = &route.world;
    let id = crate::entity::Id(352);
    let rope = world.traversal.rope(id).expect("missing upper Garden1 vine");
    let mut p = Player::retail(vec3(-84., 744., 540.));
    p.tick(world, Controls { wish: Vec2::X, ..Default::default() });
    assert_eq!(p.rope.as_ref().map(|g| g.id), Some(id));
    let swing = p.swings.ropes.get_mut(&id).unwrap();
    assert_eq!(swing.span, 500.);
    swing.rate = vec2(0.02, 0.);
    let mut peak = [0f32; 6];
    let mut error = 0f32;
    for i in 0..720 {
        p.tick(world, Controls::default());
        assert_eq!(p.rope.as_ref().map(|g| g.id), Some(id));
        let arm = p.rope_hand() - rope.anchor;
        error = error.max((arm.length() - 500.).abs());
        peak[i / 120] = peak[i / 120].max(arm.truncate().length());
    }
    let first = peak[..3].iter().copied().fold(0., f32::max);
    let last = peak[3..].iter().copied().fold(0., f32::max);
    println!("Garden1 vine *52 neutral peaks {peak:?}, span error {error:.6}");
    assert!(error < 0.02 && last < first * 0.9 && first < 180.);
    Ok(())
}
