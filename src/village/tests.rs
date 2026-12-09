use super::*;
use crate::collision::Trace;

fn fixture() -> (Bsp, Village) {
    let mut map = crate::interaction::tests::fixture();
    for axis in 0..3 {
        let half = [48., 48., 4.][axis];
        map.planes[6 + axis * 2].distance = half;
        map.planes[7 + axis * 2].distance = half;
    }
    let objects = [
        ("cam_piston", vec3(0., 0., 100.), 0.1),
        ("spinrod1", vec3(1000., 0., 100.), 0.1),
        ("spinrod1_arm", vec3(1000., 200., 100.), 1.4),
        ("openthis", vec3(0., 300., 100.), 0.),
        ("cam_wheel", vec3(1000., 500., 100.), 0.1),
    ]
    .into_iter()
    .map(|(name, base, time)| {
        let pose = sample(name, base, time, 0.);
        let shape = Template::brush_model(&map, 1).unwrap();
        let collider = shape.at_eager(pose.origin, pose.rotation());
        Object {
            name: name.into(),
            model: 1,
            base,
            pose,
            time,
            solid: !name.starts_with("spinrod"),
            shape,
            collider,
        }
    })
    .collect();
    let village = Village {
        placement_tick: 0,
        cinema: cinema::Cinema::fixture(),
        objects,
        emitters: Vec::new(),
        hatch_open: false,
        hatch_time: 0.,
    };
    (map, village)
}

fn trace_bits(t: Trace) -> [u32; 6] {
    [
        t.fraction.to_bits(),
        t.normal.x.to_bits(),
        t.normal.y.to_bits(),
        t.normal.z.to_bits(),
        u32::from(t.start_solid),
        u32::from(t.all_solid),
    ]
}

#[test]
fn nonsolid_poses_preserve_publications_contacts_transport_and_restore() {
    let mut transports = 0;
    let mut rejected = 0;
    let mut omitted = 0;
    for scenario in 0..3 {
        let (map, mut old) = fixture();
        let (_, mut new) = fixture();
        let initial = old.snapshot();
        let feet = if scenario == 2 {
            vec3(-200., 0., 80.03125)
        } else {
            vec3(0., 0., 80.03125)
        };
        let mut a = Player::new(feet);
        let mut b = a.clone();
        let fixed = if scenario == 1 {
            vec![Collider::fixture(
                vec3(-100., -100., 60.),
                vec3(100., 100., 80.),
            )]
        } else {
            Vec::new()
        };
        let mut wa = World::fixture(&[]);
        let mut wb = World::fixture(&[]);
        for tick in 0..180 {
            if tick == 10 || tick == 100 {
                assert!(old.event("openthis").is_some());
                assert!(new.event("openthis").is_some());
            }
            if tick == 80 {
                // A stale open-hatch collider must be rebuilt before becoming solid.
                old.restore(&initial, &map).unwrap();
                new.restore(&initial, &map).unwrap();
                a = Player::new(feet);
                b = a.clone();
            }
            wa.dynamic_publications = Some(Vec::new());
            wb.dynamic_publications = Some(Vec::new());
            let dt = [1. / 120., 0.05, 0.002, 0.][tick % 4];
            let before_feet = a.feet;
            let before_time = old.objects[0].time;
            old.advance_legacy(dt, &map, &mut wa, &mut a, &fixed)
                .unwrap();
            new.advance_publication_config(dt, &map, &mut wb, &mut b, &fixed, &crate::vita_sim::Config::default(), false).unwrap();
            transports += usize::from(a.feet != before_feet);
            rejected += usize::from(dt > 0. && old.objects[0].time == before_time);
            assert_eq!(
                serde_json::to_value(&a).unwrap(),
                serde_json::to_value(&b).unwrap()
            );
            assert_eq!(
                serde_json::to_value(old.snapshot()).unwrap(),
                serde_json::to_value(new.snapshot()).unwrap()
            );
            let legacy = wa.dynamic_publications.take().unwrap();
            let optimized = wb.dynamic_publications.take().unwrap();
            let full_len = fixed.len() + old.colliders().count();
            // Non-solid visits publish all solids but do no world queries. Only
            // those unused calls disappear; every solid-visit and final list is exact.
            let meaningful = legacy
                .iter()
                .enumerate()
                .filter(|(i, list)| *i + 1 == legacy.len() || list.len() < full_len)
                .map(|(_, list)| list)
                .collect::<Vec<_>>();
            omitted += legacy.len() - meaningful.len();
            assert_eq!(meaningful.len(), optimized.len());
            for (left, right) in meaningful.into_iter().zip(&optimized) {
                assert_eq!(
                    left.iter().map(Collider::geometry_bits).collect::<Vec<_>>(),
                    right
                        .iter()
                        .map(Collider::geometry_bits)
                        .collect::<Vec<_>>()
                );
            }
            for (left, right) in old.colliders().zip(new.colliders()) {
                assert_eq!(left.geometry_bits(), right.geometry_bits());
            }
            for center in [
                a.feet + PLAYER_CENTER,
                vec3(0., 300., 100.),
                vec3(1000., 0., 100.),
            ] {
                for half in [Vec3::ZERO, PLAYER_HALF] {
                    for delta in [Vec3::ZERO, Vec3::Z * 150., Vec3::X * 150.] {
                        assert_eq!(
                            trace_bits(wa.sweep(center + delta, center - delta, half)),
                            trace_bits(wb.sweep(center + delta, center - delta, half))
                        );
                    }
                }
            }
        }
    }
    assert!(transports > 0 && rejected > 0 && omitted > 0);
}

/// Same rider, obstruction, hatch and restore sequences as the sim8 oracle.
/// Serialize the actual saved player/village components after every step.
pub(crate) fn assert_config_contacts_and_save(config: crate::vita_sim::Config) {
    let mut transported = 0;
    for scenario in 0..3 {
        let (map, mut old) = fixture();
        let (_, mut new) = fixture();
        let initial = old.snapshot();
        let feet = if scenario == 2 { vec3(-200., 0., 80.03125) }
            else { vec3(0., 0., 80.03125) };
        let mut a = Player::new(feet);
        let mut b = a.clone();
        let fixed = if scenario == 1 {
            vec![Collider::fixture(vec3(-100., -100., 60.),vec3(100., 100., 80.))]
        } else { Vec::new() };
        let mut wa = World::fixture(&[]);
        let mut wb = World::fixture(&[]);
        let mut steam = crate::particles::tests::world_test_steam();
        for tick in 0..180 {
            if tick == 10 || tick == 100 {
                old.event("openthis"); new.event("openthis");
            }
            if tick == 80 {
                old.restore(&initial, &map).unwrap();
                new.restore(&initial, &map).unwrap();
                a = Player::new(feet); b = a.clone();
            }
            let dt = [1. / 120., 0.05, 0.002, 0.][tick % 4];
            let before = a.feet;
            old.advance_legacy(dt, &map, &mut wa, &mut a, &fixed).unwrap();
            new.advance_config(dt, &map, &mut wb, &mut b, &fixed, &config).unwrap();
            steam.update_clocks_config(0.05, dt, b.feet, &wb, &config);
            transported += usize::from(before != a.feet);
            assert_eq!(crate::save::simulation_save_bytes(&a,old.snapshot()),
                crate::save::simulation_save_bytes(&b,new.snapshot()), "scenario {scenario}, tick {tick}");
            for center in [a.feet + PLAYER_CENTER,vec3(0.,300.,100.),vec3(1000.,0.,100.)] {
                for half in [Vec3::ZERO,PLAYER_HALF] {
                    for delta in [Vec3::ZERO,Vec3::Z * 150.,Vec3::X * 150.] {
                        assert_eq!(trace_bits(wa.sweep(center+delta,center-delta,half)),
                            trace_bits(wb.sweep(center+delta,center-delta,half)));
                    }
                }
            }
        }
    }
    assert!(transported > 0);
}
#[test]
fn puff_cap_preserves_player_contacts_transport_and_save_bytes() {
    assert_config_contacts_and_save(crate::vita_sim::Config { puff_cap: 8, ..Default::default() });
}
#[test]
fn puff_collision_modes_preserve_player_contacts_transport_and_save_bytes() {
    for mode in [crate::vita_sim::PuffCollide::Moving,crate::vita_sim::PuffCollide::None] {
        assert_config_contacts_and_save(crate::vita_sim::Config { puff_collide: mode, ..Default::default() });
    }
}
#[test]
fn puff_cadence_preserves_player_contacts_transport_and_save_bytes() {
    assert_config_contacts_and_save(crate::vita_sim::Config { puff_sweep_every: 4, ..Default::default() });
}

#[test]
fn mover_cadences_preserve_player_contacts_transport_and_save_bytes() {
    for every in [2,4,16,120] {
        assert_config_contacts_and_save(crate::vita_sim::Config { mover_far_every: every, ..Default::default() });
    }
}
#[test]
fn deferred_colliders_keep_current_pose_and_resume_exactly_on_range_entry() {
    let (map,mut old) = fixture();
    let (_,mut new) = fixture();
    let mut a = Player::new(Vec3::splat(5000.));
    let mut b = a.clone();
    let mut wa = World::fixture(&[]);
    let mut wb = World::fixture(&[]);
    let config = crate::vita_sim::Config { mover_far_every: 120,..Default::default() };
    old.advance_legacy(1./120.,&map,&mut wa,&mut a,&[]).unwrap();
    new.advance_config(1./120.,&map,&mut wb,&mut b,&[],&config).unwrap();
    assert!(new.objects[0].collider.placement_pending());
    assert_eq!(serde_json::to_vec(&old.snapshot()).unwrap(),serde_json::to_vec(&new.snapshot()).unwrap());
    // A projectile/body query at the far object's CURRENT position builds the
    // exact hull on demand. No earlier pose or delayed movement is published.
    for (left,right) in old.colliders().zip(new.colliders()) {
        for x in [-100.,0.,100.,1000.] {
            assert_eq!(trace_bits(left.trace(vec3(x,0.,200.),vec3(x,0.,0.),PLAYER_HALF)),
                trace_bits(right.trace(vec3(x,0.,200.),vec3(x,0.,0.),PLAYER_HALF)));
        }
    }
    assert!(!new.objects[0].collider.placement_pending());
    a = Player::new(vec3(0.,0.,80.03125)); b = a.clone();
    for _ in 0..120 {
        old.advance_legacy(1./120.,&map,&mut wa,&mut a,&[]).unwrap();
        new.advance_config(1./120.,&map,&mut wb,&mut b,&[],&config).unwrap();
        assert!(!new.objects[0].collider.placement_pending());
        assert_eq!(serde_json::to_vec(&(&a,old.snapshot())).unwrap(),serde_json::to_vec(&(&b,new.snapshot())).unwrap());
    }
}
#[test]
fn all_compromises_preserve_player_contacts_transport_and_save_bytes() {
    assert_config_contacts_and_save(crate::vita_sim::Config {
        puff_cap:128,puff_collide:crate::vita_sim::PuffCollide::None,puff_sweep_every:4,
        anim_cull:true,anim_far_distance:Some(800.),anim_far_every:4,mover_far_every:4,
        ai_server_clock:false,
    });
}

#[test]
fn lazy_publication_preserves_riders_blocking_interacting_movers_and_final_queries() {
    let (mut eliminated, mut carried, mut blocked) = (0, 0, 0);
    for every in [1, 4] { for scenario in 0..4 {
        let (map, mut old) = fixture(); let (_, mut new) = fixture();
        // Current versions of all other movers must be queried in original order.
        if scenario == 3 { for village in [&mut old, &mut new] {
            village.objects[1].solid = true; village.objects[1].base = vec3(0., 0., 150.);
        } }
        let initial = old.snapshot();
        let feet = if scenario == 2 { vec3(-200., 0., 80.03125) } else { vec3(0., 0., 80.03125) };
        let mut a = Player::new(feet); let mut b = a.clone();
        let fixed = if scenario == 1 { vec![Collider::fixture(vec3(-100., -100., 60.), vec3(100., 100., 80.))] } else { vec![] };
        let mut wa = World::fixture(&[]); let mut wb = World::fixture(&[]);
        let config = crate::vita_sim::Config { mover_far_every: every, ..Default::default() };
        for tick in 0..180 {
            if tick == 10 || tick == 100 { old.event("openthis"); new.event("openthis"); }
            if tick == 80 { old.restore(&initial, &map).unwrap(); new.restore(&initial, &map).unwrap(); a = Player::new(feet); b = a.clone(); }
            wa.dynamic_publications = Some(Vec::new()); wb.dynamic_publications = Some(Vec::new());
            let before = a.feet; let before_time = old.objects[0].time;
            let dt = [1. / 120., 0.05, 0.002, 0.][tick % 4];
            old.advance_publication_config(dt, &map, &mut wa, &mut a, &fixed, &config, false).unwrap();
            new.advance_publication_config(dt, &map, &mut wb, &mut b, &fixed, &config, true).unwrap();
            carried += usize::from(a.feet != before);
            blocked += usize::from(dt > 0. && old.objects[0].time == before_time);
            assert_eq!(crate::save::simulation_save_bytes(&a, old.snapshot()), crate::save::simulation_save_bytes(&b, new.snapshot()));
            let legacy = wa.dynamic_publications.take().unwrap(); let lazy = wb.dynamic_publications.take().unwrap();
            assert!(lazy.len() <= legacy.len()); eliminated += legacy.len() - lazy.len();
            if dt > 0. {
                assert_eq!(legacy.last().unwrap().iter().map(Collider::geometry_bits).collect::<Vec<_>>(), lazy.last().unwrap().iter().map(Collider::geometry_bits).collect::<Vec<_>>());
                if scenario == 2 { assert_eq!(lazy.len(), 1, "non-riders only publish the final world"); }
            }
            for center in [a.feet + PLAYER_CENTER, vec3(0., 300., 100.), vec3(1000., 0., 100.)] {
                for half in [Vec3::ZERO, PLAYER_HALF] { for delta in [Vec3::ZERO, Vec3::Z * 150., Vec3::X * 150.] {
                    assert_eq!(trace_bits(wa.sweep(center + delta, center - delta, half)), trace_bits(wb.sweep(center + delta, center - delta, half)));
                } }
            }
        }
    } }
    assert!(eliminated > 0 && carried > 0 && blocked > 0);
}

#[test]
fn far_lazy_every_substep_preserves_range_entry_riders_restore_and_queries() {
    let (mut deferred, mut carried, mut blocked) = (0, 0, 0);
    for every in [1, 4, 120] { for scenario in 0..4 {
        let (map, mut old) = fixture(); let (_, mut new) = fixture();
        if scenario == 3 { for v in [&mut old, &mut new] {
            v.objects[1].solid = true; v.objects[1].base = vec3(0.,0.,150.);
        } }
        let initial = old.snapshot();
        let fixed = if scenario == 1 { vec![Collider::fixture(vec3(-100.,-100.,60.),vec3(100.,100.,80.))] } else { vec![] };
        let config = crate::vita_sim::Config { mover_far_every: every, ..Default::default() };
        let mut a = Player::new(Vec3::splat(5000.)); let mut b = a.clone();
        let mut wa = World::fixture(&[]); let mut wb = World::fixture(&[]);
        for tick in 0..240 {
            if tick == 60 || tick == 180 {
                let feet = if scenario == 2 { vec3(-200.,0.,80.03125) } else { vec3(0.,0.,80.03125) };
                a = Player::new(feet); b = a.clone();
            }
            if tick == 120 {
                old.restore(&initial, &map).unwrap(); new.restore(&initial, &map).unwrap();
                a = Player::new(Vec3::splat(5000.)); b = a.clone();
            }
            if tick == 10 || tick == 130 { old.event("openthis"); new.event("openthis"); }
            let dt = [1./120., 0.05, 0.002, 0.][tick%4];
            let before = a.feet; let before_time = old.objects[0].time;
            old.advance_mover_config(dt,&map,&mut wa,&mut a,&fixed,&config,true,false).unwrap();
            new.advance_mover_config(dt,&map,&mut wb,&mut b,&fixed,&config,true,true).unwrap();
            carried += usize::from(a.feet != before);
            blocked += usize::from(dt > 0. && old.objects[0].time == before_time && tick >= 60);
            if dt > 0. && (tick < 60 || (120..180).contains(&tick)) {
                assert!(new.objects[0].collider.placement_pending(), "every={every} tick={tick}");
                deferred += 1;
            }
            assert_eq!(crate::save::simulation_save_bytes(&a,old.snapshot()),crate::save::simulation_save_bytes(&b,new.snapshot()));
            // Projectile/particle and body queries force exact CURRENT hulls.
            for center in [a.feet+PLAYER_CENTER,vec3(0.,300.,100.),vec3(1000.,500.,100.)] {
                for half in [Vec3::ZERO, PLAYER_HALF] { for delta in [Vec3::ZERO, Vec3::Z*150., Vec3::X*150.] {
                    assert_eq!(trace_bits(wa.sweep(center+delta,center-delta,half)),trace_bits(wb.sweep(center+delta,center-delta,half)));
                } }
            }
            for (left,right) in old.colliders().zip(new.colliders()) {
                // Lazy placement uses a conservative transformed template AABB;
                // eager placement unions exact hull AABBs. Those broad-phase
                // envelopes may differ. All materialized hulls/planes are exact.
                assert_eq!(left.geometry_bits()[7..],right.geometry_bits()[7..]);
            }
        }
    } }
    assert!(deferred > 0 && carried > 0 && blocked > 0);
}
