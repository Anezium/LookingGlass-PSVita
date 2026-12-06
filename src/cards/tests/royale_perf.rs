//! Battle Royale end-fight work cuts: each one must leave every guard state unchanged.
use super::*;

/// A floor with a step, a pillar and a ledge, built with the SAH so the movement
/// sweeps can go through the navigation windows.
fn arena() -> World {
    crate::collision::set_sah_enabled_for_test(Some(true));
    let world = World::fixture(&[
        (vec3(-1500., -1500., -30.), vec3(600., 1500., 0.)),
        (vec3(-400., 100., 0.), vec3(-200., 400., 12.)),
        (vec3(150., -60., 0.), vec3(210., 60., 300.)),
        (vec3(-900., -700., 0.), vec3(-860., 700., 300.)),
    ]);
    crate::collision::set_sah_enabled_for_test(None);
    world
}

#[test]
fn navigation_windows_leave_guard_steps_bit_identical() {
    let mut world = arena();
    for kind in [Kind::Heart, Kind::Spade] {
        for start in [vec3(-100., 0., 0.1), vec3(-600., 300., 0.1), vec3(0., -400., 0.1)] {
            let mut reference = Guard::new(kind, start, 0.4, 1., 11);
            reference.place(&world);
            reference.set(Phase::Run);
            let mut candidate = reference.clone();
            let mut nav = crate::collision::NavSweepCache::default();
            let mut filled = false;
            for step in 0..1440 {
                if step % 240 == 0 {
                    world.set_dynamic(if step % 480 == 0 {
                        vec![crate::collision::Collider::fixture(
                            vec3(-60., -200., 0.), vec3(-50., 200., 200.))]
                    } else { vec![] });
                }
                // A frame of four substeps, then the windows start empty again.
                if step % 4 == 0 {
                    nav.clear();
                }
                // Behind the pillar, behind the ledge wall, then in plain sight.
                let eye = match (step / 360) % 4 {
                    0 => vec3(500., 0., 48.),
                    1 => vec3(-1200., 0., 48.),
                    2 => vec3(-300., 250., 60.),
                    _ => vec3(400., 900., 48.),
                };
                if step % 360 == 0 {
                    reference.attack_player(eye);
                    candidate.attack_player(eye);
                }
                if step == 1000 {
                    reference.hit(hit(30., DamageKind::Other));
                    candidate.hit(hit(30., DamageKind::Other));
                }
                let mut a = Feedback::default();
                reference.step(&world, eye, &Clips, &mut a);
                let mut b = Feedback::default();
                candidate.step_with_navigation(&world, eye, &Clips, &mut b, Some(&mut nav));
                filled |= nav.has_candidates();
                assert_eq!(serde_json::to_vec(&a).unwrap(), serde_json::to_vec(&b).unwrap(),
                    "feedback {kind:?} {start} step={step}");
                assert_eq!(serde_json::to_vec(&reference).unwrap(), serde_json::to_vec(&candidate).unwrap(),
                    "state {kind:?} {start} step={step}");
            }
            assert!(filled, "the windows were used");
            assert!(reference.feet.distance(start) > 50., "the guard moved");
        }
    }
}

#[test]
fn settled_corpses_skip_only_steps_that_change_nothing() {
    for kind in [Kind::Heart, Kind::Spade] {
        for means in [DamageKind::Other, DamageKind::Knife, DamageKind::Ice] {
            let world = floor();
            let mut g = guard(kind);
            assert!(!g.settled_corpse(&Clips) && !g.draws_nothing(&Clips));
            // Die mid-volley so live shots and impacts outlast the body.
            g.set(Phase::Fire);
            tick(&mut g, &world, vec3(900., 0., 48.), 100);
            assert!(!g.shots.is_empty() || !g.impacts.is_empty());
            g.hit(hit(1000., means));
            let mut settled_at = None;
            for step in 0..2400 {
                let settled = g.settled_corpse(&Clips);
                if let Some(at) = settled_at {
                    assert!(settled, "{kind:?} {means:?} settling is final, {at} then {step}");
                } else if settled {
                    settled_at = Some(step);
                }
                if settled {
                    // Pending shots, impacts or a severed piece would have kept it stepping.
                    assert!(g.shots.is_empty() && g.impacts.is_empty() && g.dismember.fragment.is_none());
                    assert!(g.draws_nothing(&Clips));
                    let before = serde_json::to_vec(&g).unwrap();
                    let out = tick(&mut g, &world, vec3(90., 0., 48.), 1);
                    assert_eq!(before, serde_json::to_vec(&g).unwrap(), "{kind:?} {means:?} step={step}");
                    assert_eq!(serde_json::to_vec(&out).unwrap(),
                        serde_json::to_vec(&Feedback::default()).unwrap());
                } else {
                    tick(&mut g, &world, vec3(90., 0., 48.), 1);
                }
            }
            let at = settled_at.expect("the corpse settles");
            // The death clip, the two-second fade and the six-second hold all run first.
            assert!(at as f32 * STEP >= 2.5 + 2., "{kind:?} {means:?} settled at {at}");
            g.validate().unwrap();
        }
    }
}

#[test]
fn only_a_faded_corpse_without_a_piece_draws_nothing() {
    let world = floor();
    let mut g = guard(Kind::Spade);
    g.hit(hit(1000., DamageKind::Knife));
    assert!(g.cut);
    let mut saw_piece_after_fade = false;
    for _ in 0..1200 {
        let faded = !(g.fade(&Clips) > 0.);
        assert_eq!(g.draws_nothing(&Clips), faded && g.dismember.fragment.is_none());
        saw_piece_after_fade |= faded && g.dismember.fragment.is_some();
        tick(&mut g, &world, vec3(90., 0., 48.), 1);
    }
    assert!(saw_piece_after_fade, "the severed piece outlives the body fade");
    assert!(g.draws_nothing(&Clips));
}
