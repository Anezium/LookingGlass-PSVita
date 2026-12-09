use super::*;
struct Clips;
impl crate::ant::Timing for Clips {
    fn duration(&self, _: &str, _: &str) -> f32 {
        1.5
    }
    fn frame(&self, _: &str, _: &str) -> f32 {
        0.04
    }
    fn speed(&self, _: &str, _: &str) -> f32 {
        160.
    }
}
impl Rig for Clips {
    fn tag(&self, _: &str, _: f32, _: &str) -> crate::skeletal::Transform {
        crate::skeletal::Transform {
            translation: vec3(20., 0., 45.),
            rotation: Quat::IDENTITY,
        }
    }
}
fn floor() -> World {
    World::fixture(&[(vec3(-3000., -3000., -20.), vec3(3000., 3000., 0.))])
}
fn wall() -> World {
    World::fixture(&[
        (vec3(-3000., -3000., -20.), vec3(3000., 3000., 0.)),
        (vec3(60., -1000., 0.), vec3(65., 1000., 400.)),
    ])
}
#[test]
fn spider_pursues_last_seen_position_but_does_not_attack_through_cover() {
    let mut g=make(Kind::Spider);
    let eye = vec3(700., 0., 48.);
    run(&mut g, &floor(), eye, 5);
    assert!(g.last_seen.is_none());
    run(&mut g, &floor(), eye, 1);
    assert_eq!(g.last_seen, Some(eye));
    g.set(Phase::Run);
    let cover=World::fixture(&[(vec3(-3000.,-3000.,-20.),vec3(3000.,3000.,0.)),(vec3(300.,-3000.,0.),vec3(320.,3000.,300.))]);
    let before=g.feet;
    let f=run(&mut g,&cover,vec3(700.,0.,48.),120);
    assert!(g.feet.x>before.x+50.,"Spider forgot target on losing sight");
    assert_eq!(f.damage,0.);
    let mut r:Creature=serde_json::from_value(serde_json::to_value(&g).unwrap()).unwrap();
    run(&mut g,&cover,vec3(700.,0.,48.),300);
    run(&mut r,&cover,vec3(700.,0.,48.),300);
    assert_eq!(serde_json::to_value(&g).unwrap(),serde_json::to_value(r).unwrap());
    assert_eq!(g.last_seen, Some(eye));
    for _ in 0..31 * 120 {
        g.step(&cover, eye, &Clips, &mut Feedback::default());
    }
    assert_eq!(g.phase, Phase::Idle);
    g.validate().unwrap();
    let mut legacy=serde_json::to_value(g).unwrap();
    for key in ["detour","last_seen","memory","perception"] {legacy.as_object_mut().unwrap().remove(key);}
    serde_json::from_value::<Creature>(legacy).unwrap().validate().unwrap();
}
fn make(k: Kind) -> Creature {
    Creature::new(k, Vec3::Z * 0.1, 0., 1., 13)
}
fn run(g: &mut Creature, w: &World, eye: Vec3, n: usize) -> Feedback {
    let mut f = Feedback::default();
    for _ in 0..n {
        g.step(w, eye, &Clips, &mut f);
    }
    f
}
fn hit(damage: f32, kind: DamageKind) -> Hit {
    Hit {
        id: 0,
        damage,
        kind,
        knockback: Vec3::ZERO,
    }
}
#[test]
fn source_melee_cues_are_consumed_once() {
    for k in [
        Kind::Spider,
        Kind::WallSpider,
        Kind::Jabber,
        Kind::Sleeping3,
    ] {
        for v in 0..3 {
            let mut g = make(k);
            g.variant = v;
            g.set(Phase::Melee);
            let f = run(&mut g, &floor(), vec3(90., 0., 48.), 175);
            assert_eq!(f.damage, if k.spider() { 10. } else { [10., 20., 10.][v] }, "{k:?}/{v}");
            assert_eq!(f.player_hits.len(), usize::from(k.spider()));
            assert!(f.player_hits.iter().all(|hit| hit.kind == DamageKind::Poison));
        }
    }
}
#[test]
fn gas_hits_each_body_only_once_and_restore_keeps_victim_bits() {
    for k in [Kind::Spider, Kind::WallSpider] {
        let mut g = make(k);
        g.set(Phase::Ranged);
        let f = run(&mut g, &floor(), vec3(190., 0., 48.), 50);
        assert_eq!(f.damage, 10.);
        assert!(f.player_hits.is_empty(), "gas spray must not trigger DrugFade");
        let mut restored: Creature =
            serde_json::from_value(serde_json::to_value(&g).unwrap()).unwrap();
        assert_eq!(
            run(&mut restored, &floor(), vec3(190., 0., 48.), 120).damage,
            0.
        );
        run(&mut g, &floor(), vec3(190., 0., 48.), 120);
        assert_eq!(
            serde_json::to_value(g).unwrap(),
            serde_json::to_value(restored).unwrap()
        );
    }
}
#[test]
fn cover_blocks_cues_and_missed_attacks_do_not_replay() {
    for k in [Kind::Spider, Kind::Jabber, Kind::Phantom] {
        let mut g = make(k);
        g.set(Phase::Melee);
        let f = run(&mut g, &wall(), vec3(90., 0., 48.), 150);
        assert_eq!(f.damage + f.will_drain, 0.);
        let f = run(&mut g, &floor(), vec3(90., 0., 48.), 20);
        assert_eq!(f.damage + f.will_drain, 0.);
    }
}
#[test]
fn phantom_drains_will_and_chain_releases_on_cover_or_death() {
    let mut g = make(Kind::Phantom);
    g.set(Phase::Melee);
    let f = run(&mut g, &floor(), vec3(90., 0., 48.), 160);
    assert_eq!(f.will_drain, 10.);
    assert_eq!(f.damage, 0.);
    g.set(Phase::Ranged);
    assert!(run(&mut g, &floor(), vec3(250., 0., 48.), 30).impulse.x < 0.);
    assert_eq!(
        run(&mut g, &wall(), vec3(250., 0., 48.), 1).impulse,
        Vec3::ZERO
    );
    assert!(g.beam.is_none());
    g.hit(hit(1000., DamageKind::Knife));
    assert!(g.beam.is_none());
    let f = run(&mut g, &floor(), vec3(90., 0., 48.), 900);
    assert_eq!(f.damage + f.will_drain, 0.);
    assert_eq!(g.phase, Phase::Dead);
    assert_eq!(g.visual_scale(&Clips), 0.);
}
#[test]
fn sleeping_jabber_wakes_and_beam_is_a_bounded_pulse() {
    let mut g = make(Kind::Sleeping3);
    assert_eq!(g.health, 250.);
    assert_eq!(g.clip(), "idle_sleep");
    run(&mut g, &wall(), vec3(190., 0., 48.), 100);
    assert_eq!(g.phase, Phase::Idle);
    for _ in 0..145 {
        run(&mut g, &floor(), vec3(190., 0., 48.), 1);
        if g.phase == Phase::Wake { break; }
    }
    assert_eq!(g.phase, Phase::Wake);
    assert_eq!(g.clip(), "idle_sleep_2_ready");
    g.set(Phase::Ranged);
    assert_eq!(run(&mut g, &floor(), vec3(300., 0., 48.), 175).damage, 5.);
    assert!(g.beam.is_none());
}
#[test]
fn wall_spider_waits_for_clear_departure_and_lands_without_crossing_walls() {
    let mut g = make(Kind::WallSpider);
    g.hit(hit(1000., DamageKind::Knife));
    assert_eq!(g.health, 150.);
    run(&mut g, &wall(), vec3(150., 0., 48.), 100);
    assert_eq!(g.phase, Phase::Wall);
    g.feet.z = 180.;
    let start = g.feet;
    for _ in 0..145 {
        run(&mut g, &floor(), vec3(300., 0., 48.), 1);
        if g.phase == Phase::WallJump { break; }
    }
    assert_eq!(g.phase, Phase::WallJump);
    let mut peak = g.feet.z;
    for _ in 0..300 {
        run(&mut g, &floor(), vec3(300., 0., 48.), 1);
        peak = peak.max(g.feet.z);
    }
    assert!(peak > start.z);
    assert!(g.feet.z < 50.);
    let mut g = make(Kind::Jabber);
    g.leap(Vec3::X, false);
    run(&mut g, &wall(), vec3(300., 0., 48.), 180);
    assert!(g.feet.x < 60.);
    g.validate().unwrap();
}
#[test]
fn rocks_flee_settle_never_take_damage_and_respect_cliffs() {
    for k in [Kind::Rock, Kind::SmallRock] {
        let mut g = make(k);
        g.hit(hit(99999., DamageKind::Ice));
        assert_eq!(g.health, 10000.);
        assert!(!g.vulnerable());
        let f = run(&mut g, &floor(), vec3(60., 0., 48.), 900);
        assert_eq!(f.damage + f.will_drain, 0.);
        assert!(g.feet.x < -80.);
        assert_eq!(g.phase, Phase::Idle);
        g.validate().unwrap();
        let edge = World::fixture(&[(vec3(-40., -100., -20.), vec3(100., 100., 0.))]);
        let mut g = make(k);
        run(&mut g, &edge, vec3(60., 0., 48.), 1000);
        assert!(g.feet.x > -40. && g.feet.z >= 0.);
    }
}
#[test]
fn all_variants_save_mid_action_and_retire_after_ordinary_or_ice_death() {
    for k in Kind::ALL {
        let mut g = make(k);
        run(&mut g, &floor(), vec3(100., 0., 48.), 231);
        let mut r: Creature = serde_json::from_value(serde_json::to_value(&g).unwrap()).unwrap();
        let a = run(&mut g, &floor(), vec3(100., 0., 48.), 750);
        let b = run(&mut r, &floor(), vec3(100., 0., 48.), 750);
        assert_eq!(
            (a.damage, a.will_drain, a.impulse),
            (b.damage, b.will_drain, b.impulse)
        );
        assert_eq!(
            serde_json::to_value(g).unwrap(),
            serde_json::to_value(r).unwrap()
        );
        if k.rock() {
            continue;
        }
        for hitkind in [DamageKind::Knife, DamageKind::Ice] {
            let mut g = make(k);
            g.set(Phase::Walk);
            g.hit(hit(1000., hitkind));
            run(&mut g, &floor(), vec3(100., 0., 48.), 1500);
            assert_eq!(g.visual_scale(&Clips), 0.);
            g.validate().unwrap();
        }
    }
}
#[test]
fn demon_contacts_do_not_drain_alice() {
    for k in [Kind::Phantom, Kind::Spider, Kind::Jabber] {
        let mut g = make(k);
        g.notarget = true;
        g.opponents.demon = true;
        g.opponents.summon = Some(Target {
            id: crate::dice::SUMMON,
            center: vec3(85., 0., 40.),
            half: Vec3::splat(20.),
        });
        g.set(Phase::Melee);
        let f = run(&mut g, &floor(), vec3(-500., 0., 48.), 160);
        assert_eq!(f.damage + f.will_drain, 0.);
        assert!(!f.summon_hits.is_empty(), "{k:?}");
    }
}
#[test]
fn malformed_saves_are_rejected() {
    let mut g = make(Kind::Jabber);
    g.time = f32::NAN;
    assert!(g.validate().is_err());
    let mut g = make(Kind::Rock);
    g.set(Phase::Ranged);
    assert!(g.validate().is_err());
    let mut g = make(Kind::Spider);
    g.set(Phase::Wall);
    assert!(g.validate().is_err());
    let mut g = make(Kind::Phantom);
    g.beam = Some(Vec3::ZERO);
    assert!(g.validate().is_err());
}

#[test]
fn web_anchor_is_finite_saved_and_released_on_pain_or_leap() {
    let mut g = make(Kind::Spider);
    g.set(Phase::WebStart);
    g.web = Some(vec3(0., 0., 260.));
    g.validate().unwrap();
    let mut restored: Creature = serde_json::from_value(serde_json::to_value(&g).unwrap()).unwrap();
    run(&mut g, &floor(), vec3(350., 0., 48.), 240);
    run(&mut restored, &floor(), vec3(350., 0., 48.), 240);
    assert_eq!(
        serde_json::to_value(&g).unwrap(),
        serde_json::to_value(restored).unwrap()
    );
    assert!(matches!(g.phase, Phase::Web | Phase::Leap | Phase::Air));
    run(&mut g, &floor(), vec3(350., 0., 48.), 180);
    assert!(g.web.is_none());
    g.set(Phase::WebStart);
    g.web = Some(vec3(0., 0., 260.));
    g.hit(hit(30., DamageKind::Knife));
    assert!(g.web.is_none());
}

#[test]
fn think_switches_preserve_every_substep_across_sight_and_geometry_changes() {
    for kind in Kind::ALL {
        for arm in 0..8 {
            let mut reference = make(kind);
            let mut candidate = reference.clone();
            let mut world = floor();
            for step in 0..360 {
                if step % 40 == 0 {
                    world.set_dynamic(if step % 80 == 0 {
                        vec![crate::collision::Collider::fixture(
                            vec3(60., -200., 0.), vec3(70., 200., 200.))]
                    } else { vec![] });
                }
                let eye = match step % 120 {
                    0..=39 => vec3(90., 0., 48.),
                    40..=79 => vec3(4000., 0., 48.),
                    _ => vec3(-150., 0., 48.),
                };
                for g in [&mut reference, &mut candidate] {
                    g.notarget = (step / 30) % 2 == 1;
                    g.opponents.summon = (step % 100 < 50).then_some(Target {
                        id: crate::dice::SUMMON, center: vec3(120., 15., 60.), half: Vec3::splat(12.),
                    });
                }
                let a = crate::sim_maps::with_think_switches([false; 3], || {
                    let mut out = Feedback::default();
                    reference.step(&world, eye, &Clips, &mut out);
                    serde_json::to_vec(&out).unwrap()
                });
                let b = crate::sim_maps::with_think_switches([arm & 1 != 0, arm & 2 != 0, arm & 4 != 0], || {
                    let mut out = Feedback::default();
                    candidate.step(&world, eye, &Clips, &mut out);
                    serde_json::to_vec(&out).unwrap()
                });
                assert_eq!(a, b, "feedback {kind:?} arm={arm} step={step}");
                assert_eq!(serde_json::to_vec(&reference).unwrap(), serde_json::to_vec(&candidate).unwrap(),
                    "state {kind:?} arm={arm} step={step}");
            }
        }
    }
}

struct BeamClips;
impl crate::ant::Timing for BeamClips {
    fn duration(&self, _: &str, _: &str) -> f32 { 0.8 }
    fn frame(&self, _: &str, _: &str) -> f32 { 0.05 }
    fn speed(&self, _: &str, _: &str) -> f32 { 0. }
}
impl Rig for BeamClips {
    fn tag(&self, _: &str, time: f32, _: &str) -> crate::skeletal::Transform {
        crate::skeletal::Transform {
            translation: vec3(20., 25., 45.) + Vec3::X * time,
            rotation: Quat::IDENTITY,
        }
    }
}

fn beam_step(g: &mut Creature, world: &World, eye: Vec3, steps: usize) -> Feedback {
    let mut out = Feedback::default();
    for _ in 0..steps { g.step(world, eye, &BeamClips, &mut out); }
    out
}

fn firing_at(eye: Vec3) -> Creature {
    let mut g = make(Kind::Jabber);
    beam_step(&mut g, &floor(), eye, 6);
    assert_eq!(g.phase, Phase::Wake);
    g.set(Phase::Ranged);
    g
}

#[test]
fn jabber_beam_uses_a_point_on_the_muzzle_line_not_direct_to_eye() {
    let world = floor();
    let eye = vec3(240., 0., 58.);
    let mut g = firing_at(eye);
    assert_eq!(beam_step(&mut g, &world, eye, 5).damage, 0.);
    assert!(g.jabber_beam.is_none());
    assert_eq!(beam_step(&mut g, &world, eye, 1).damage, 0., "muzzle Y=25, hull ends at Y=15");
    let (from, to) = g.jabber_beam.unwrap();
    assert!((from.x - 20.05).abs() < 0.001);
    assert_eq!(from.y, 25.);
    assert_eq!(from.y, to.y);
    let crossing = eye + Vec3::Y * 25.;
    assert_eq!(beam_step(&mut g, &world, crossing, 24).damage, 0., "the missed frame cannot fire again");
    assert!(g.yaw > 0., "Watch continues to turn after release");
    assert_eq!(g.jabber_beam, Some((from, to)));
    beam_step(&mut g, &world, crossing, 37);
    assert!(g.jabber_beam.is_none());
}

#[test]
fn jabber_cover_on_frame_one_is_final_even_when_alice_steps_out_and_reloads() {
    let world = floor();
    let cover = World::fixture(&[(vec3(80., 15., 0.), vec3(100., 40., 120.))]);
    let eye = vec3(240., 0., 58.);
    let mut g = firing_at(eye);
    assert_eq!(beam_step(&mut g, &cover, eye, 6).damage, 0.);
    let beam = g.jabber_beam.unwrap();
    assert!(beam.1.x < 80. && beam.1.x > 79.);
    let mut restored: Creature = serde_json::from_slice(&serde_json::to_vec(&g).unwrap()).unwrap();
    restored.validate().unwrap();
    let crossing = eye + Vec3::Y * 25.;
    assert_eq!(beam_step(&mut restored, &world, crossing, 24).damage, 0.);
    assert_eq!(restored.jabber_beam, Some(beam));
    let mut hit = firing_at(eye);
    hit.time = 0.049;
    let f = beam_step(&mut hit, &world, crossing, 1);
    assert_eq!(f.damage, 5.);
    assert_eq!(f.impulse, Vec3::ZERO);
}

#[test]
fn jabber_watch_tracks_retained_enemy_through_cover_during_charge() {
    let eye = vec3(240., 0., 58.);
    let mut g = firing_at(eye);
    g.set(Phase::Windup);
    let turned = vec3(0., 240., 58.);
    beam_step(&mut g, &wall(), turned, 5);
    assert_eq!(g.yaw, 0.);
    beam_step(&mut g, &wall(), turned, 1);
    assert!((g.yaw - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
    beam_step(&mut g, &wall(), turned, 74);
    assert_eq!(g.phase, Phase::Ranged);
    // Finishing with no opponent shows the no-cooldown Ready transition.
    g.notarget = true;
    g.time = 0.799;
    beam_step(&mut g, &wall(), turned, 1);
    assert_eq!(g.phase, Phase::Ready);
    assert_eq!(g.cooldown, 0.);
}

#[test]
fn jabber_ranged_entry_respects_clip_range_sight_and_jump_priority() {
    let world = floor();
    let try_at = |phase, range, time, clear, world: &World| {
        let mut g = make(Kind::Jabber);
        g.set(phase);
        g.random = (0..100_000).find(|seed| { let mut p = g.clone(); p.random = *seed; p.chance(0.5) }).unwrap();
        g.time = time;
        g.jabber_approach(world, vec3(range, 0., 0.), range, clear, 0.8);
        g.phase
    };
    assert_eq!(try_at(Phase::Walk, 249., 0.8, true, &world), Phase::Walk);
    assert_eq!(try_at(Phase::Walk, 250., 0.79, true, &world), Phase::Walk);
    assert_eq!(try_at(Phase::Walk, 250., 0.8, false, &world), Phase::Walk);
    assert_eq!(try_at(Phase::Walk, 250., 0.8, true, &world), Phase::Leap);
    let narrow = World::fixture(&[
        (vec3(-290., -400., -20.), vec3(290., 400., 0.)),
        (vec3(160., 30., 0.), vec3(180., 100., 100.)),
    ]);
    assert_eq!(try_at(Phase::Walk, 250., 0.8, true, &narrow), Phase::Windup);
    assert_eq!(try_at(Phase::Run, 249., 0.8, true, &narrow), Phase::Windup);
    assert_eq!(try_at(Phase::Run, 600., 0.8, true, &world), Phase::Windup);
}

#[test]
fn missed_run_roll_is_not_retried_until_the_next_clip_end() {
    let world = floor();
    let mut g = make(Kind::Jabber);
    g.set(Phase::Run);
    g.random = (0..100_000).find(|seed| { let mut p = g.clone(); p.random = *seed; !p.chance(0.5) }).unwrap();
    let first = g.random;
    g.time = 0.805;
    g.jabber_approach(&world, Vec3::X * 700., 700., true, 0.8);
    assert_eq!(g.phase, Phase::Run);
    assert!(g.time < 0.01);
    let spent = g.random;
    assert_ne!(spent, first);
    g.jabber_approach(&world, Vec3::X * 700., 700., true, 0.8);
    assert_eq!(g.random, spent);
    g.time = 0.8;
    g.jabber_approach(&world, Vec3::X * 700., 700., true, 0.8);
    assert_ne!(g.random, spent);
}

#[test]
fn jabber_spread_only_applies_to_high_skill_and_elevation_uses_target_center() {
    let world = World::fixture(&[]);
    let muzzle = vec3(20., 25., 45.);
    let target = vec3(750., 0., 120.);
    let delta = target - muzzle;
    let expected = (Vec3::X * delta.length()).with_z(delta.z).normalize() * 1000.;
    let mut rays = Vec::new();
    for skill in Difficulty::ALL {
        let mut g = make(Kind::Jabber);
        let mut out = Feedback::default();
        g.notarget = true;
        let seed = g.random;
        g.jabber_release(&world, Vec3::ZERO, Some(target), muzzle, skill, &[], None, &mut out);
        let ray = g.jabber_beam.unwrap().1 - muzzle;
        assert_eq!(out.damage, 0.);
        assert!((ray.x - expected.x).abs() < 0.001);
        if matches!(skill, Difficulty::Easy | Difficulty::Normal) {
            assert!(ray.distance(expected) < 0.001);
            assert_eq!(g.random, seed);
        } else {
            assert!(ray.distance(expected) > 0.01);
            assert!((ray.y - expected.y).abs() <= 10.001);
            assert!((ray.z - expected.z).abs() <= 10.001);
            assert_ne!(g.random, seed);
        }
        rays.push(ray);
    }
    assert_eq!(rays[0], rays[1]);
    assert_eq!(rays[2], rays[3]);
}
