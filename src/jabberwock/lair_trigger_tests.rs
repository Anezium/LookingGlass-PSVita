//! Exercise the Lair controller with the shipped brush models and player movement.
use super::*;
use crate::collision::SKIN;
use crate::movement::{Controls, FIXED_DT};

struct Lair {
    map: Bsp,
    encounter: Encounter,
    world: World,
    player: Player,
    story: Story,
    stats: Stats,
}
impl Lair {
    fn load() -> Result<Self> {
        let base = std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Set LOOKING_GLASS_TEST_DATA")?;
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&assets.read("maps/jlair2.bsp")?)?;
        let mut encounter = Encounter::load(&mut assets, &map, Kind::Lair)?;
        let mut world = World::from_bsp(&map)?;
        let mut player = Player::new(crate::interaction::spawn(&map, None).0);
        let mut story = Story::load(&mut assets, "jlair2");
        assert!(encounter.skip(&map, &mut world, &mut player, &mut story)?);
        encounter.wave();
        encounter.wave();
        encounter.saved.ticks = 10800;
        let stats = Stats::for_level("jlair2", None);
        Ok(Self { map, encounter, world, player, story, stats })
    }

    fn face_west(&mut self) {
        self.player.set_gait_context(std::f32::consts::PI, 0., None, std::sync::Arc::from([]));
    }

    fn advance(&mut self, dt: f32) -> Result<()> {
        self.encounter.prepare_player(&mut self.stats, &mut self.player);
        self.encounter.advance(dt, &self.map, &mut self.world, &mut self.player, &[])
    }

    fn reload(&mut self) -> Result<()> {
        let state = self.encounter.snapshot();
        let saved = serde_json::to_vec(&(&self.stats, &self.player))?;
        (self.stats, self.player) = serde_json::from_slice::<(Stats, Player)>(&saved)?;
        self.encounter.restore(&state, &self.map)?;
        assert_eq!(self.encounter.snapshot(), state);
        Ok(())
    }

    fn end_scene(&mut self, skip: bool) -> Result<()> {
        assert_eq!(self.encounter.saved.phase, Phase::Outro);
        if skip {
            assert!(self.encounter.skip(&self.map, &mut self.world, &mut self.player, &mut self.story)?);
        } else {
            self.encounter.dialogue_complete("JLair2_Dead_Jabber");
            for _ in 0..48 {
                self.advance(1. / 16.)?;
            }
        }
        assert_eq!(self.encounter.saved.phase, Phase::Reward);
        assert!(self.encounter.eye_visible());
        assert_eq!(self.stats.copies(7), 0);
        Ok(())
    }

    fn transition(&mut self) -> Option<(String, Option<String>)> {
        self.encounter.update(&mut self.world, &self.player, Vec3::X, false).transition
    }
}

#[test]
#[ignore = "requires jlair2 and the original assets in LOOKING_GLASS_TEST_DATA"]
fn stock_trigger_boxes_include_each_touching_face() -> Result<()> {
    let f = Lair::load()?;
    for (id, brush, name, thread, first, last) in [
        (1, 944, "end_trigger", "JLair2_Dead_Jabber", vec3(-1554., -722., -11.), vec3(-150., 1410., 643.)),
        (4, 945, "pickup_eye_trigger", "pickup_eye", vec3(-962., 446., -3.), vec3(-898., 510., 139.)),
    ] {
        let e = &f.map.entities[id];
        assert_eq!(e["classname"], "trigger_once");
        assert_eq!(e["targetname"], name);
        assert_eq!(e["thread"], thread);
        let model = &f.map.models[e["model"][1..].parse::<usize>()?];
        assert_eq!(model.brushes, brush..brush + 1);
        let sides = &f.map.side_planes[f.map.brushes[brush].sides.clone()];
        assert_eq!(sides.len(), 6);
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            for sign in [-1., 1.] {
                let normal = axis * sign;
                let bound = if sign < 0. { model.min } else { model.max };
                assert!(sides.iter().any(|&i| {
                    let p = f.map.planes[i];
                    p.normal == normal && p.distance == normal.dot(bound)
                }));
            }
        }
        let trigger = &f.encounter.data.triggers[name];
        assert!(trigger.touches_player(first) && trigger.touches_player(last));
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            assert!(!trigger.touches_player(first - axis * 0.125), "{name} low {axis:?}");
            assert!(!trigger.touches_player(last + axis * 0.125), "{name} high {axis:?}");
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires jlair2 and the original assets in LOOKING_GLASS_TEST_DATA"]
fn survival_waits_for_a_live_contact_then_accepts_the_held_north_edge() -> Result<()> {
    let mut f = Lair::load()?;
    let top = vec3(-816., 1398., 66.);
    let floor = f.world.body_trace(top, top - Vec3::Z * 16.);
    f.player.feet = top - Vec3::Z * (16. * floor.fraction);
    // The north ramp of world brush 498 slopes down along +Y. The back
    // edge of Alice's footprint reaches the plane before the center does.
    let ramp = &f.map.brushes[498];
    assert!(f.map.side_planes[ramp.sides.clone()].contains(&1066));
    let plane = f.map.planes[1066];
    assert!(!floor.start_solid && floor.fraction < 1. && floor.normal.z > 0.65);
    assert!(floor.normal.distance(plane.normal) < 1e-5);
    let edge = vec3(top.x, top.y - 15., 0.);
    let at_contact = (plane.distance + SKIN - plane.normal.dot(edge)) / plane.normal.z;
    assert!(
        (f.player.feet.z - at_contact).abs() < 0.005 && f.world.body_clear(f.player.feet),
        "north approach {:?} normal {:?}, expected z={at_contact}",
        f.player.feet,
        floor.normal
    );
    let north = f.player.feet;
    f.encounter.saved.ticks = 10799;
    f.advance(FIXED_DT)?;
    assert_eq!(f.encounter.saved.phase, Phase::Fight);
    f.reload()?;
    f.encounter.combat(&mut Combat {
        dt: FIXED_DT,
        world: &f.world,
        player: &mut f.player,
        stats: &mut f.stats,
        story: &mut f.story,
        notarget: true,
        summon: None,
        threatens: &|_| false,
    });
    assert_eq!((f.encounter.saved.ticks, f.encounter.saved.waves.len()), (10800, 6));
    f.reload()?;
    let eligible = f.encounter.snapshot();
    f.advance(FIXED_DT)?;
    assert_eq!(f.player.feet, north);
    assert_eq!(f.encounter.saved.phase, Phase::Outro);
    assert!(f.encounter.saved.waves.is_empty());

    f.encounter.restore(&eligible, &f.map)?;
    f.stats.set_health(0.)?;
    f.advance(FIXED_DT)?;
    assert_eq!(f.encounter.snapshot(), eligible);
    f.stats.set_health(100.)?;
    for outside in [vec3(-816., 1411., 57.), vec3(-1555., 304., 64.125)] {
        f.player.feet = outside;
        f.advance(FIXED_DT)?;
        assert_eq!(f.encounter.saved.phase, Phase::Fight);
    }
    // Central control plus contacts observed in the original game at 20 Hz.
    for inside in [
        vec3(-816., 1386., 58.),
        vec3(-816., 1398., 57.44389),
        vec3(-809.17377, 1402.9203, 57.34149),
        vec3(-815.9999, 1408., 56.976593),
        vec3(-816., 1409.9169, 57.),
    ] {
        f.encounter.restore(&eligible, &f.map)?;
        f.player.feet = inside;
        f.advance(1. / 20.)?;
        assert_eq!(f.encounter.saved.phase, Phase::Outro);
    }

    // Run west and coast to a halt. Only the shortest approach leaves
    // Alice's center in the brush. The two gaits reach different speeds.
    let stops = if f.player.uses_retail_motion() {
        [(24, -1532.446), (30, -1543.246), (32, -1546.846)]
    } else {
        [(14, -1530.069), (17, -1543.403), (18, -1547.685)]
    };
    for (steps, stop) in stops {
        f.encounter.restore(&eligible, &f.map)?;
        f.player = Player::new(vec3(-1472., 304., 64.125));
        f.player.grounded = true;
        f.face_west();
        for tick in 0..240 {
            let wish = if tick < steps { -Vec2::X } else { Vec2::ZERO };
            f.player.tick(&f.world, Controls { wish, run: true, ..Default::default() });
        }
        assert!((f.player.feet.x - stop).abs() < 0.02, "{steps} ticks: {:?}", f.player.feet);
        f.advance(FIXED_DT)?;
        assert_eq!(f.encounter.saved.phase, Phase::Outro);
    }
    Ok(())
}

#[test]
#[ignore = "requires jlair2 and the original assets in LOOKING_GLASS_TEST_DATA"]
fn eye_contact_held_across_either_scene_ending_and_reloads_gives_one_exit() -> Result<()> {
    let mut f = Lair::load()?;
    let ready = f.encounter.snapshot();
    // B49 normally lands away from B4. For this test only, land at the
    // stopped approach and the south edge confirmed on PC at 20 Hz.
    for (skip, at) in [(false, vec3(-957.276, 474.845, 64.125)), (true, vec3(-930., 448., 64.125))] {
        f.encounter.data.points.get_mut("alice_dead_pos1").unwrap().translation = at;
        f.encounter.restore(&ready, &f.map)?;
        f.stats = Stats::for_level("jlair2", None);
        f.player.feet = at;
        f.advance(FIXED_DT)?;
        f.encounter.saved.time = 10.;
        assert!(f.encounter.eye_visible());
        f.advance(FIXED_DT)?;
        assert!(!f.encounter.saved.eye);
        f.reload()?;
        f.end_scene(skip)?;
        assert!(
            f.player.feet.distance(at.with_z(64. + SKIN)) < 0.01,
            "after landing {:?} from {at:?}",
            f.player.feet
        );
        f.reload()?;
        f.stats.set_health(0.)?;
        f.advance(FIXED_DT)?;
        assert!(!f.encounter.saved.eye);
        f.stats.set_health(100.)?;
        // Exact binary time steps put the two-second wait on a frame boundary.
        for frame in 1..=64 {
            f.advance(1. / 16.)?;
            assert_eq!(f.stats.copies(7), 1);
            assert!(f.encounter.saved.eye && !f.encounter.eye_visible());
            if frame < 32 {
                assert_eq!(f.encounter.saved.time, frame as f32 / 16.);
            }
            if frame == 1 || frame == 16 || frame == 31 {
                f.reload()?;
            }
            let request = f.transition();
            if frame == 32 {
                assert_eq!(request, Some(("wforest".into(), Some("wforest_start2".into()))));
            } else {
                assert!(request.is_none());
            }
        }
        assert_eq!(f.encounter.saved.phase, Phase::Done);
        f.reload()?;
        assert!(Kind::Lair.exit().matches(&f.transition().unwrap()));
        assert!(f.transition().is_none());
    }
    Ok(())
}

#[test]
#[ignore = "requires jlair2 and the original assets in LOOKING_GLASS_TEST_DATA"]
fn stock_altar_approaches_touch_the_eye_while_the_center_stays_outside() -> Result<()> {
    let mut f = Lair::load()?;
    f.advance(FIXED_DT)?;
    let outro = f.encounter.snapshot();
    // On PC at 20 Hz the return to wforest starts at Y=446, but Y=445
    // stays in the Lair. Step across the boundary after waiting outside.
    f.end_scene(true)?;
    f.player.feet = vec3(-930., 445., 64.125);
    for _ in 0..80 {
        f.advance(1. / 20.)?;
        assert!(!f.encounter.saved.eye && f.transition().is_none());
    }
    f.player.feet.y = 446.;
    f.advance(1. / 20.)?;
    assert!(f.encounter.saved.eye && f.stats.copies(7) == 1);

    let altar = f.encounter.data.points["eye_altar"].translation;
    assert_eq!(altar, vec3(-930., 478., 64.));
    let (x, y, rest) = (Vec2::X, Vec2::Y, Vec2::ZERO);
    // Tune the input lengths to each gait, keeping the same first raw
    // contacts. The margin path only reaches the linked box, never raw B4.
    let paths: &[(&str, &[(usize, Vec2)], Option<usize>)] = if f.player.uses_retail_motion() {
        &[
            ("passage", &[(16, y), (16, rest), (4, -y), (96, rest), (132, x)], Some(199)),
            ("narrow", &[(18, y), (11, rest), (7, -y), (96, rest), (132, x)], Some(199)),
            ("margin", &[(18, y), (9, rest), (9, -y), (96, rest), (132, x)], None),
            ("stop", &[(24, y), (95, rest), (51, x)], Some(205)),
            ("side", &[(51, x), (121, rest), (84, y)], Some(198)),
            ("center", &[(24, y), (96, rest), (72, x)], Some(187)),
            ("miss", &[(132, x)], None),
        ]
    } else {
        &[
            ("passage", &[(12, y), (19, rest), (5, -y), (119, rest), (84, x)], Some(199)),
            ("narrow", &[(15, y), (13, rest), (8, -y), (119, rest), (84, x)], Some(199)),
            ("margin", &[(14, y), (14, rest), (8, -y), (119, rest), (84, x)], None),
            ("stop", &[(14, y), (124, rest), (27, x)], Some(205)),
            ("side", &[(27, x), (151, rest), (55, y)], Some(198)),
            ("center", &[(14, y), (127, rest), (37, x)], Some(187)),
            ("miss", &[(84, x)], None),
        ]
    };
    for &(label, inputs, raw_contact) in paths {
        for stride in [1, 2, 4, 6] {
            f.stats = Stats::for_level("jlair2", None);
            f.encounter.restore(&outro, &f.map)?;
            f.end_scene(stride == 2 || stride == 6)?;
            assert_eq!(f.player.feet, vec3(-1056., 416., 96.));
            // Start at rest below B49. Run without a weapon, facing west.
            for _ in 0..120 {
                f.player.tick(&f.world, Controls::default());
            }
            assert!(
                f.player.grounded && f.player.feet.distance(vec3(-1056., 416., 64. + SKIN)) < 0.01,
                "resting position {:?}",
                f.player.feet
            );
            f.face_west();
            let mut wishes = inputs.iter().flat_map(|&(n, wish)| std::iter::repeat_n(wish, n));
            let mut closest = f32::INFINITY;
            let mut raw = None;
            let mut expected = None;
            let mut pickup = None;
            let mut exit = None;
            for step in 0..720 {
                let d = (f.player.feet - altar).truncate().abs().max_element();
                closest = closest.min(d);
                // Unpadded B4 extends 14 units from the altar, Alice another 15.
                if d <= 29. {
                    raw.get_or_insert(step);
                }
                if label != "center" {
                    // Altar half width 10 plus Alice's 15. The edge cases
                    // never need to walk through the physical altar.
                    assert!(d > 26., "{label} at {step}: {:?}", f.player.feet);
                }
                if step % stride == 0 {
                    // The linked contact reaches 32 units, including the three margins.
                    if d <= 32. {
                        expected.get_or_insert(step);
                    }
                    // The route asks for pending exits before advancing the scene clock.
                    if let Some(request) = f.transition() {
                        assert!(Kind::Lair.exit().matches(&request));
                        assert!(exit.replace(step).is_none());
                    }
                    f.advance(FIXED_DT * stride as f32)?;
                    if f.encounter.saved.eye {
                        pickup.get_or_insert(step);
                    }
                }
                let wish = wishes.next().unwrap_or(rest);
                f.player.tick(&f.world, Controls { wish, run: true, ..Default::default() });
            }
            assert_eq!(raw, raw_contact, "{label} stride {stride}, end {:?}", f.player.feet);
            let should_pick_up = label != "miss";
            assert_eq!(closest <= 14., label == "center", "{label} stride {stride}, closest {closest}");
            assert_eq!(expected.is_some(), should_pick_up, "{label} stride {stride}, closest {closest}");
            assert_eq!(pickup, expected, "{label} stride {stride}");
            assert_eq!(f.stats.copies(7), u8::from(should_pick_up));
            assert_eq!(exit.is_some(), should_pick_up);
            if let (Some(a), Some(b)) = (pickup, exit) {
                assert!((240..=240 + stride).contains(&(b - a)), "{label} stride {stride}: {a} -> {b}");
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires jlair2 and the original assets in LOOKING_GLASS_TEST_DATA"]
fn eye_gift_keeps_will_and_normal_regeneration_until_departure() -> Result<()> {
    let mut f = Lair::load()?;
    f.advance(FIXED_DT)?;
    f.end_scene(true)?;
    let reward = f.encounter.snapshot();
    for (will, owned, god) in [
        (0., false, false),
        (1., false, false),
        (37., false, false),
        (42.5, false, false),
        (97., false, false),
        (100., false, false),
        (37.375, true, false),
        (47.25, true, true),
    ] {
        f.encounter.restore(&reward, &f.map)?;
        f.stats = Stats::for_level("jlair2", None);
        if owned {
            f.stats.grant_weapons();
            assert!(f.stats.select(0));
        }
        assert!(f.stats.spend_will(100. - will));
        f.stats.god = god;
        let mut baseline = f.stats.clone();
        f.player.feet = vec3(-930., 450., 64.125);
        for frame in 0..40 {
            f.advance(1. / 20.)?;
            assert!(f.encounter.saved.eye);
            assert_eq!(f.stats.copies(7), 1);
            assert_eq!(f.stats.selected(), if owned { 0 } else { 7 });
            assert_eq!(f.stats.will(), baseline.will());
            if frame == 0 {
                assert_eq!(f.stats.will(), will);
                f.reload()?;
                f.stats.validate_save()?;
            }
            f.stats.update_for_visit(1. / 20., "jlair2");
            baseline.update_for_visit(1. / 20., "jlair2");
        }
    }
    Ok(())
}
