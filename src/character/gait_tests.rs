use super::*;
use crate::{
    audio::events,
    collision::{Collider, SKIN},
    movement::{Controls, FIXED_DT},
};

#[test]
#[ignore = "requires ALICE_BASE_DIR retail clips and sound events"]
fn retail_flat_floor_run_footsteps_and_lift_passenger() -> Result<()> {
    let base = std::env::var_os("ALICE_BASE_DIR").context("ALICE_BASE_DIR is required")?;
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let def = Definition::alice(&mut assets)?;
    let rig = Skeleton::parse(&assets.read(&format!("{}/{}", def.path, def.model))?)?;
    let mut clips = Vec::new();
    for name in CLIPS {
        clips.push(Animation::parse(
            &assets.read(&format!("{}/{name}.ska", def.path))?,
            rig.bones.len(),
        )?);
    }
    let mut sounds = events::Model::load(&mut assets, "models/alice.tik")?;
    retain_motion_sounds(&mut sounds);
    let mut a = Animator::new(clips);
    a.unarmed = true;
    a.scale = def.scale;
    let world = World::fixture(&[(vec3(-2048., -128., -32.), vec3(2048., 128., 0.))]);
    let mut p = Player::retail(Vec3::Z * SKIN);
    p.set_gait_context(0., 0., None, a.clips.clone());
    p.grounded = true;
    a.reset(&p);
    let walk = Controls {
        wish: Vec2::X,
        ..Default::default()
    };
    let run = Controls { run: true, ..walk };
    // Finish partway through a walk cycle. The first run slice must not wrap
    // the outgoing walk phase through a full run cycle of sound commands.
    for _ in 0..31 {
        p.tick(&world, walk);
        a.update(FIXED_DT, &p, true); // presentation input can lead the fixed controller
        assert_eq!((a.motion, a.sound_clip), (Motion::Walk, Some(1)));
    }
    let start = p.feet;
    let mut cues = Vec::new();
    let ticks = (2. * a.duration(2) / FIXED_DT).round() as usize;
    for tick in 1..=ticks {
        p.tick(&world, run);
        a.update(FIXED_DT, &p, false);
        assert!(p.grounded);
        assert_eq!(p.velocity, Vec3::ZERO);
        assert_eq!((a.motion, a.sound_clip), (Motion::Run, Some(2)));
        a.take_audio(&sounds, &mut cues);
        if tick == 120 {
            assert!((p.feet.x - start.x - 180.4439).abs() < 0.01);
            println!(
                "G01 at 120 ticks: dx={:.4} phase={:.7} clip={}",
                p.feet.x - start.x,
                a.time,
                CLIPS[2]
            );
        }
        // Delivery with no new physics tick must not repeat a sound.
        a.update(FIXED_DT * 0.5, &p, false);
        assert_eq!(a.sound_clip, Some(2));
        a.take_audio(&sounds, &mut cues);
    }
    let distance = p.feet.x - start.x;
    assert!(
        (distance - 2. * a.clips[2].distance).abs() < 0.05,
        "{distance}"
    );
    let names: Vec<_> = cues
        .iter()
        .map(|cue| cue.path.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "footstep1.wav",
            "footstep2.wav",
            "footstep1.wav",
            "footstep2.wav"
        ]
    );
    println!(
        "G01 clip={} ticks={ticks} travel={distance:.4} terminal_velocity={:?} events={names:?}",
        CLIPS[2], p.velocity
    );

    p.tick(&world, Controls::default());
    a.update(FIXED_DT, &p, true);
    assert_eq!((p.gait_pose(), a.motion), (None, Motion::Idle));
    let mut lift = World::fixture(&[]);
    let stopped = p.feet;
    cues.clear();
    for i in 1..=120 {
        // Publish the translated support and its passenger displacement together.
        let top = stopped + vec3(i as f32, 0., i as f32 * 0.25 - SKIN);
        lift.set_dynamic(vec![Collider::fixture(
            top - vec3(100., 100., 16.),
            top + vec3(100., 100., 0.),
        )]);
        p.feet += vec3(1., 0., 0.25);
        let before_controller = p.feet;
        p.tick(&lift, Controls::default());
        // The distance-based walk fallback samples controller travel after carry.
        assert_eq!((p.feet - before_controller).truncate(), Vec2::ZERO);
        a.update(FIXED_DT, &p, true);
        assert!(p.grounded && p.gait_pose().is_none());
        assert_eq!((a.motion, a.sound_clip), (Motion::Idle, Some(0)));
        a.take_audio(&sounds, &mut cues);
    }
    assert_eq!(p.feet.x - stopped.x, 120.);
    assert!(cues.iter().all(|c| !c.path.contains("/footstep")));
    println!(
        "G01 lift ticks=120 travel_x=120 clip={} footsteps=0",
        CLIPS[0]
    );

    p.tick(&lift, Controls { jump: true, ..run });
    a.update(FIXED_DT, &p, true);
    assert_eq!(a.motion, Motion::RunTakeoff);
    // A vanished support cancels the request even if presentation was saved
    // mid-anticipation. It should go straight to the falling family silently.
    let saved = a.snapshot();
    let mut cancelled = p.clone();
    let empty = World::fixture(&[]);
    cancelled.tick(&empty, run);
    assert!(cancelled.jump_pose().is_none() && !cancelled.grounded);
    a.restore(&saved);
    a.update(FIXED_DT, &cancelled, true);
    assert_eq!((a.motion, a.sound_clip), (Motion::Air, Some(4)));
    a.take_audio(&sounds, &mut cues);
    assert!(cues.is_empty());
    a.restore(&saved);
    for _ in 0..5 {
        p.tick(&lift, run);
        a.update(FIXED_DT, &p, true);
        assert_eq!(a.motion, Motion::RunTakeoff);
        a.take_audio(&sounds, &mut cues);
    }
    assert_eq!(a.sound_clip, Some(2));
    p.tick(&lift, run);
    a.update(FIXED_DT, &p, true);
    assert_eq!((a.motion, a.sound_clip), (Motion::Air, Some(4)));
    assert!(p.running_launch);
    a.take_audio(&sounds, &mut cues);
    a.update(FIXED_DT * 0.5, &p, true);
    a.take_audio(&sounds, &mut cues);
    assert_eq!(cues.iter().filter(|c| c.path.ends_with("/jump2.wav")).count(), 1);
    assert_eq!(p.jumps, 1);
    assert!(!p.grounded && p.velocity.z > 0.);
    assert!(cues.iter().all(|c| !c.path.contains("/footstep")));
    Ok(())
}
