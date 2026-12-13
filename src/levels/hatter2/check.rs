use super::*;
use crate::movement::Controls;
fn owner(r: &crate::route::Route) -> &Encounter {
    r.interactions
        .levels
        .iter()
        .find_map(|s| s.ctl.downcast_ref::<Encounter>())
        .unwrap()
}
pub(super) fn check(a: &mut Assets) -> Result<()> {
    let map = Bsp::parse(&a.read("maps/hatter2.bsp")?)?;
    let mut o = Encounter::load(a, &map)?;
    // The recessed clock artwork lies below its walkable cover at z=0.
    for (name, floor) in [("hatter_cat", 0.), ("watch_cat", 396.)] {
        let p = o.data.points[name].translation;
        ensure!((p.z - floor).abs() < 0.2, "Cheshire floats at {name}: {p:?}");
        println!("PASS {name} grounded at {p:?}");
    }
    let mut world = World::from_bsp(&map)?;
    world.set_dynamic(o.colliders());
    let mut player = Player::spawn(&world, crate::interaction::spawn(&map, None).0)
        .context("Blocked Hatter entry")?;
    let mut stats = Stats::for_level("hatter2", None);
    let mut story = Story::load(a, "hatter2");
    for n in ["hatter_cat", "ExitTest", GRYPHON] {
        ensure!(
            if n == "ExitTest" {
                story.trigger_gated(n, "hatter2.rewards", true)
            } else {
                story.trigger(n)
            },
            "Missing reviewed Hatter dialogue {n}"
        );
        story.finish_sequence(n);
    }
    let timer = a.read("models/fx/dummy/timer.tan")?;
    let bytes = crate::skeletal::Bytes(&timer);
    ensure!(
        bytes.count(72, 10000)? == 100 && bytes.float(84)? == 5.,
        "Tea timer contract changed"
    );
    for (action, reach) in [(battle::Action::Cane, 110.), (battle::Action::Slap, 42.)] {
        for (behind, distant, notarget) in [
            (false, false, false), (true, false, false), (true, true, false), (true, false, true),
        ] {
            let mut b = battle::Boss::new(Transform {
                translation: vec3(5664., 160., 0.),
                rotation: Quat::IDENTITY,
            });
            b.set(action);
            let distance = if distant { 300. } else { reach };
            let eye = b.at + vec3(if behind { -distance } else { distance }, 0.,
                crate::movement::STANDING_EYE_HEIGHT);
            let mut out = Feedback::default();
            let clip = b.clip();
            let frame = if action == battle::Action::Cane { 12. } else { 14. };
            let contact = frame * o.data.boss().frame(clip);
            let expected = if distant || notarget { 0. } else { 15. };
            for _ in 0..(o.data.boss().duration(clip) * 120.).floor() as usize {
                let elapsed = b.time + battle::STEP;
                b.step(&world, eye, true, false, notarget, &o.data, &mut out);
                ensure!(out.damage == if elapsed < contact { 0. } else { expected },
                    "{clip} contact at {elapsed} (rear={behind}, distant={distant}, hidden={notarget}) dealt {}", out.damage);
                ensure!((b.yaw.cos() < 0.) == (behind && !notarget), "{clip} turned incorrectly");
            }
            ensure!(out.damage == expected, "{clip} delayed contact or duplicate strike");
        }
    }
    // The full-size PC actor walks through the old stop distance before
    // swinging. Move Alice to his rear during either clip as in the PC run.
    for attack in [battle::Action::Slap, battle::Action::Cane] {
        let mut b = battle::Boss::new(Transform {
            translation: vec3(5664., 160., 0.125),
            rotation: Quat::IDENTITY,
        });
        let mut out = Feedback::default();
        let eye = b.at + vec3(149., 0., crate::movement::STANDING_EYE_HEIGHT);
        b.set(battle::Action::Walk);
        b.step(&world, eye, true, true, false, &o.data, &mut out);
        ensure!(b.action == battle::Action::Walk && b.at.x > 5664.);
        for _ in 0..120 {
            if b.action != battle::Action::Walk { break; }
            b.step(&world, eye, true, true, false, &o.data, &mut out);
        }
        ensure!(matches!(b.action, battle::Action::Cane | battle::Action::Slap));
        ensure!((100.0..119.).contains(&(eye.x - b.at.x)));
        b.set(attack);
        let origin = b.at;
        let mut furthest = 0.0_f32;
        for i in 0..150 {
            let x = if i < 17 { 105. } else { -105. };
            let target = origin + vec3(x, 0., crate::movement::STANDING_EYE_HEIGHT);
            b.step(&world, target, true, true, false, &o.data, &mut out);
            furthest = furthest.max(b.at.truncate().distance(origin.truncate()));
            if i >= 18 { ensure!(b.yaw.cos() < -0.98); }
        }
        ensure!(out.damage == 15. && furthest > 2., "Rear contact or attack motion lost");
    }
    let mut b = o.saved.boss.clone();
    for syringe in [false, true] {
        b.shots.push(battle::Shot {
            at: vec3(5664., 160., 300.),
            velocity: Vec3::X * 500.,
            age: 0.,
            syringe,
            id: u32::from(syringe),
            ended: None,
        });
    }
    b.projectile_step(
        battle::STEP,
        &world,
        vec3(6000., 160., 300.),
        true,
        &mut Feedback::default(),
    );
    ensure!(
        b.shots[0].age == 0. && b.shots[1].age > 0.,
        "Watch must stop cups, but not syringes"
    );
    println!("PASS Hatter attack tracking, timing, evasion and Pocket Watch projectile behavior");
    let initial = o.snapshot();
    o.event("EndPlats");
    o.event("ExitTest");
    o.event(GRYPHON);
    ensure!(
        o.snapshot() == initial,
        "Early callback bypasses boss/rewards"
    );
    for b in &o.data.brushes {
        if matches!(b.name.as_str(), "end_plat1" | "end_plat2" | "drawbridge") {
            println!(
                "Support {} local {:?}..{:?}, pivot {:?}",
                b.name, b.min, b.max, b.pose.translation
            );
        }
    }
    o.start_fight();
    let start = o.snapshot();
    // The launcher markers are near the top of the arc, not the landing.
    // These are the PC positions at the server step boundaries. Account for
    // both the first collision and the subsequent movement along the deck.
    o.saved.cycle = 6024;
    o.saved.boss.at = o.data.points["tower_up"].translation;
    for step in 1..=216 {
        // This fixture advances combat separately from the map owner.
        // Publish the doors at their live angle before tracing each step.
        o.rebuild(&map)?;
        world.set_dynamic(o.colliders());
        o.combat(&mut Combat {
            dt: battle::STEP, world: &world, player: &mut player, stats: &mut stats,
            story: &mut story, notarget: true, summon: None, threatens: &|_| false,
        });
        ensure!(o.saved.waves.len() == 2, "Missing Clockworks at step {step}");
        if let Some((x, z)) = match step {
            6 => Some((6511.231445, 52.281052)),
            72 => Some((6326.777344, 165.922638)),
            144 => Some((6125.554688, 13.895243)),
            150 => Some((6108.786133, 0.243989)),
            156 => Some((6095.371094, 0.125)),
            216 => Some((6051.710449, 0.125)),
            _ => None,
        } {
            for (wave, expected) in o.saved.waves.iter().zip([x, 11328. - x]) {
                let at = wave.actor.feet;
                ensure!(at.distance(vec3(expected, 160., z)) < 0.003,
                    "Clockwork trajectory step {step}: {at:?}, expected ({expected}, 160, {z})");
            }
        }
        if step == 36 {
            ensure!(o.targets().iter().any(|t| t.id == BASE + 100), "Missing airborne target");
            o.hit(Hit {
                id: BASE + 100, damage: 1., kind: crate::combat::DamageKind::Other,
                knockback: Vec3::ZERO,
            });
            ensure!(o.saved.waves[0].actor.health == 399. && o.saved.waves[1].actor.health == 400.,
                "Airborne hit did not reach just the intended actor");
        }
        if step == 77 || step == 153 {
            let saved = o.snapshot();
            o.restore(&saved, &map)?;
            ensure!(o.snapshot() == saved, "Clockwork launch changed on restore");
            let mut bad = o.saved.clone();
            bad.waves[0].actor.feet.z += 50.;
            ensure!(
                o.restore(&state::save(&bad), &map).is_err() && o.snapshot() == saved,
                "Invalid Clockwork launch accepted or partially applied"
            );
        }
    }
    // Old saves lack flight. A suspended legacy launch must finish
    // using the stored endpoints, not jump into a new launch or replay it.
    o.saved.waves[0].launch = 0.75;
    let legacy = o.snapshot();
    o.restore(&legacy, &map)?;
    ensure!(
        o.saved.waves[0].flight.is_none() && !o.targets().iter().any(|t| t.id == BASE + 100),
        "Legacy launch changed on restore"
    );
    let mut feedback = Feedback::default();
    let wave = &mut o.saved.waves[0];
    for _ in 0..=90 {
        if wave.launch >= 1.5 { break; }
        wave.advance(&world, player.eye(), true, &o.data, &mut feedback);
    }
    ensure!(wave.launch == 1.5 && wave.actor.feet.distance(wave.to) < 0.002,
        "Legacy Clockwork launch failed to finish");
    println!("PASS Clockwork launch, airborne hits, landing and resume");
    // Recorded impulses from two different volleys. Only the velocity
    // change at each hit is input. Landing position and timing are observed
    // separately, including the earlier contact caused by downward kicks.
    let trials = [
        (
            [(8, vec3(41.952209, 37.096905, -21.536774)),
             (11, vec3(44.787811, 39.923534, -0.404152)),
             (18, vec3(53.086761, 19.314415, -20.217529)),
             (21, vec3(36.586716, 16.275711, -44.682343))],
            vec3(6209.641113, 223.863525, 0.289894),
        ),
        (
            [(8, vec3(50.499756, -8.30826, -31.316864)),
             (11, vec3(55.967361, -18.385468, -11.385475)),
             (13, vec3(56.934235, -18.633398, -3.359894)),
             (17, vec3(56.290894, -16.303719, -12.865631))],
            vec3(6253.346191, 125.448128, 0.375347),
        ),
    ];
    for (hits, expected) in trials {
        o.spawn_wave();
        for step in 0..144 {
            o.saved.cycle = 6024 + step;
            o.rebuild(&map)?;
            world.set_dynamic(o.colliders());
            if let Some((_, impulse)) = hits.iter().find(|(t, _)| step == 6 * t) {
                o.hit(Hit {
                    id: BASE + 100, damage: 7., kind: crate::combat::DamageKind::Other,
                    knockback: *impulse,
                });
            }
            if matches!(step, 48 | 89 | 137) {
                let saved = o.snapshot();
                o.restore(&saved, &map)?;
                ensure!(o.snapshot() == saved, "Hit on launch changed across a restore");
            }
            let mut out = Feedback::default();
            for wave in &mut o.saved.waves {
                wave.advance(&world, player.eye(), true, &o.data, &mut out);
            }
            if step == 137 {
                ensure!(o.saved.waves[0].actor.feet.z > 1., "Landed a tick early after impacts");
            }
        }
        let landed = &o.saved.waves[0].actor;
        ensure!(
            landed.health == 372. && landed.feet.distance(expected) < 0.003,
            "Clockwork after impacts at {:?}, expected {expected:?}", landed.feet,
        );
        let other = &o.saved.waves[1].actor;
        ensure!(
            other.health == 400. && (other.feet.z - 13.895243).abs() < 0.003,
            "Impulses leaked into the second launch"
        );
    }
    println!("PASS Clockwork flight under repeated impacts");
    o.restore(&start, &map)?;
    world.set_dynamic(o.colliders());
    for hz in [30, 60, 144] {
        o.restore(&start, &map)?;
        let mut waves = false;
        let mut up = false;
        for _ in 0..hz * 98 {
            o.combat(&mut Combat {
                dt: 1. / hz as f32,
                world: &world,
                player: &mut player,
                stats: &mut stats,
                story: &mut story,
                notarget: true,
                summon: None,
                threatens: &|_| false,
            });
            waves |= o.saved.waves.len() == 2;
            up |= o.saved.cycle > 6500 && o.saved.boss.at == o.data.points["tower_up"].translation;
        }
        ensure!(
            waves && up && o.saved.cycle.abs_diff(240) <= 1,
            "{hz}Hz Hatter cycle differs: {}",
            o.saved.cycle
        );
        let saved = o.snapshot();
        o.combat(&mut Combat {
            dt: 0.,
            world: &world,
            player: &mut player,
            stats: &mut stats,
            story: &mut story,
            notarget: false,
            summon: None,
            threatens: &|_| false,
        });
        ensure!(saved == o.snapshot(), "Pause advanced combat");
        o.restore(&saved, &map)?;
        println!("PASS Hatter {hz}Hz clock, two bounded reinforcements, pause and restore");
    }
    // A sub-threshold but nonlethal hit reaches malfunction on the next active state edge.
    o.saved.cycle = 6600;
    o.saved.boss.at = o.data.points["tower_up"].translation;
    o.hit(Hit {
        id: BASE,
        damage: o.saved.boss.health - 99.,
        kind: crate::combat::DamageKind::Knife,
        knockback: Vec3::ZERO,
    });
    for _ in 0..120 * 60 {
        o.combat(&mut Combat {
            dt: battle::STEP,
            world: &world,
            player: &mut player,
            stats: &mut stats,
            story: &mut story,
            notarget: true,
            summon: None,
            threatens: &|_| false,
        });
        if o.won() {
            break;
        }
    }
    ensure!(
        o.won() && o.saved.boss.malfunctions == 3,
        "Hatter death did not unlock platforms"
    );
    let saved = o.snapshot();
    for path in ["cycle", "door", "boss.health"] {
        let mut v = saved.clone();
        if path == "boss.health" {
            v["boss"]["health"] = serde_json::json!(2600.);
        } else {
            v[path] = serde_json::json!(-1);
        }
        ensure!(
            o.restore(&v, &map).is_err() && o.snapshot() == saved,
            "Invalid state mutated live encounter"
        );
    }
    println!("PASS Hatter tower death, three malfunctions, victory and atomic rejected saves");
    o.saved.lifts = 6.2;
    o.rebuild(&map)?;
    world.set_dynamic(o.colliders());
    player =
        Player::spawn(&world, vec3(5568., 988., 80.)).context("Disc support fixture blocked")?;
    for _ in 0..480 {
        o.advance(battle::STEP, &map, &mut world, &mut player, &[])?;
        player.tick(&world, Controls::default());
    }
    ensure!(
        player.feet.z > 390.,
        "Rider was not carried: {:?}, phase {}",
        player.feet,
        o.saved.lifts
    );
    let before = o.snapshot();
    let feet = player.feet;
    o.advance(0., &map, &mut world, &mut player, &[])?;
    ensure!(
        o.snapshot() == before && player.feet == feet,
        "Paused lift moved rider"
    );
    println!("PASS Hatter platform support, rider carry and pause");

    Ok(())
}
pub(super) fn route(a: &mut Assets) -> Result<()> {
    let mut r = crate::route::Route::new(a, "hatter2", None)?;
    r.skip_cinematics = std::env::var_os("LOOKING_GLASS_WATCH_SCENES").is_none();
    drive(&mut r)?;
    let next = r.depart(a, true)?;
    ensure!(
        next.world.body_clear(next.player.feet),
        "Blocked jlair1 arrival"
    );
    println!("PASS About Face production input route and onward arrival");
    Ok(())
}
pub(super) fn render(a: &mut Assets) -> super::super::BoxFuture<'_> {
    Box::pin(async move {
        if let Ok(mode) = std::env::var("LOOKING_GLASS_HATTER_SAVE") {
            return saves::run(a, mode == "write").await;
        }
        std::fs::create_dir_all("private/hatter2/captures")?;
        let crate::render::Loaded { mut scene, world: _world } = crate::render::Scene::load(a, "hatter2")?;
        let mut o = Encounter::load(a, &scene.map)?;
        let mut art = art::Art::load(a, &o)?;
        for (name, phase, t, action) in [
            ("arrival", Phase::Arrival, 0., battle::Action::Idle),
            ("clock-cat", Phase::Cat, 3., battle::Action::Idle),
            ("clock-cat-close", Phase::Cat, 3., battle::Action::Idle),
            ("watch-cat", Phase::WatchCat, 3., battle::Action::Gone),
            ("cane", Phase::Fight, 0.6, battle::Action::Cane),
            ("syringe", Phase::Fight, 0.8, battle::Action::Rocket),
            ("cups", Phase::Fight, 0.8, battle::Action::Cup),
            ("clockworks", Phase::Fight, 51., battle::Action::Idle),
            ("tea", Phase::Fight, 74.6, battle::Action::Idle),
            (
                "malfunction",
                Phase::Fight,
                0.8,
                battle::Action::Malfunction,
            ),
            ("death", Phase::Fight, 3., battle::Action::DeathEnd),
            ("platforms", Phase::Victory, 1., battle::Action::Gone),
            ("gryphon", Phase::Gryphon, 9.5, battle::Action::Gone),
            ("riding", Phase::Gryphon, 20., battle::Action::Gone),
        ] {
            o.saved.phase = phase;
            o.saved.time = t;
            o.saved.boss.set(action);
            o.saved.boss.health = match action {
                battle::Action::DeathEnd | battle::Action::Gone => 0.,
                battle::Action::Malfunction => 100.,
                _ => 2600.,
            };
            o.saved.boss.time = if t > 5. { 0. } else { t };
            o.saved.boss.at = o.data.points[if matches!(name, "arrival" | "clockworks" | "tea") {
                "tower_up"
            } else {
                "tower_down"
            }]
            .translation;
            o.saved.boss.yaw = std::f32::consts::PI;
            o.saved.cycle = if t > 5. { (t * 120.) as u32 } else { 1000 };
            o.saved.lifts = 1.;
            o.saved.talk_done = name == "riding";
            o.saved.after_talk = if name == "riding" { 4. } else { 0. };
            o.saved.scene_from = o.data.points["end_dest"];
            o.saved.waves.clear();
            if name == "clockworks" {
                o.spawn_wave();
                for w in &mut o.saved.waves {
                    w.flight = None;
                    w.actor.feet = w.to;
                }
            }
            o.rebuild(&scene.map)?;
            let camera = o.scene_camera().unwrap_or_else(|| {
                crate::cinematic::Camera::look(
                    if name == "clock-cat" {
                        vec3(5500., -40., 245.)
                    } else if name == "clock-cat-close" {
                        vec3(5630., 130., 95.)
                    } else if name == "watch-cat" {
                        vec3(5664., 1040., 475.)
                    } else if name == "platforms" {
                        vec3(5664., 650., 260.)
                    } else if name == "tea" {
                        vec3(6050., -220., 180.)
                    } else {
                        vec3(5290., 150., 155.)
                    },
                    if name == "clock-cat" {
                        vec3(5664., 205., 0.)
                    } else if name == "clock-cat-close" {
                        o.data.points["hatter_cat"].translation + Vec3::Z * 18.
                    } else if name == "watch-cat" {
                        o.data.points["watch_cat"].translation + Vec3::Z * 20.
                    } else if name == "platforms" {
                        vec3(5568., 988., 220.)
                    } else if name == "tea" {
                        vec3(5664., 160., 150.)
                    } else {
                        o.saved.boss.at + Vec3::Z * 130.
                    },
                )
            });
            for frame in 0..4 {
                clear_background(BLACK);
                let cam = Camera3D {
                    position: camera.eye,
                    target: camera.target,
                    up: camera.up,
                    fovy: 75_f32.to_radians(),
                    z_near: 2.,
                    z_far: 20000.,
                    ..Default::default()
                };
                set_camera(&cam);
                crate::render_fx::begin_view(&cam, t, &scene.atmosphere, false);
                scene.draw(camera.eye, t, false, false, &o.transforms());
                art.draw(&o, &scene.atmosphere, camera.eye, false);
                crate::render::depth_read_only(|| {
                    scene.draw(camera.eye, t, false, true, &o.transforms());
                    art.effects(&o, camera.eye, &scene.atmosphere);
                });
                let (_, dropped) = crate::render_fx::finish();
                ensure!(dropped == 0, "Hatter effect budget exceeded");
                set_default_camera();
                art.hud(&o);
                if frame == 3 {
                    crate::viewer::save_capture(std::path::Path::new(&format!(
                        "private/hatter2/captures/{name}.png"
                    )))?;
                }
                next_frame().await;
            }
        }
        println!("PASS Hatter native combat and Gryphon scene captures");
        Ok(())
    })
}

const ARENA_LANE_CENTER: Vec2 = Vec2::new(5664., 180.);
const ARENA_LANE_HALF: Vec2 = Vec2::new(265., 390.);

// Use the same movement, collision and projectile rules as the live route to
// choose a running line. Try the ordinary route heading first. A near miss
// that detonates on a wall can make a different heading safer than a sidestep.
fn dodge_projectiles(r: &crate::route::Route, wish: Vec2, collecting: bool) -> Vec2 {
    let encounter = owner(r);
    let boss = &encounter.saved.boss;
    let eye = r.player.eye();
    let near = |at: Vec3| at.distance_squared(eye) < 510. * 510.;
    let wave_in_range = |wave: &&Wave| {
        wave.launch >= 1.5
            && (wave.actor.health > 0. && near(wave.actor.feet)
                || wave.actor.fists.iter().any(|shot| near(shot.position)))
    };
    let keep_footing = collecting
        || ((r.player.feet.truncate() - ARENA_LANE_CENTER).abs() - ARENA_LANE_HALF)
            .max_element() > 0.;
    if !keep_footing && !boss.shots.iter().any(|shot| shot.ended.is_none() && near(shot.at))
        && !encounter.saved.waves.iter().any(|wave| wave_in_range(&wave))
    {
        return wish;
    }
    let score = |heading: Vec2| {
        let mut player = r.player.clone();
        let mut preview = boss.clone();
        preview.shots.retain(|shot| {
            shot.ended.is_none() && shot.at.distance_squared(eye) < 560. * 560.
        });
        let mut clockworks: Vec<_> = encounter.saved.waves.iter()
            .filter(wave_in_range)
            .cloned()
            .collect();
        let mut hits = Feedback::default();
        for _ in 0..72 {
            player.tick(
                &r.world,
                Controls { wish: heading, run: true, ..Default::default() },
            );
            preview.projectile_step(battle::STEP, &r.world, player.eye(), false, &mut hits);
            for wave in &mut clockworks {
                wave.advance(&r.world, player.eye(), false, &encounter.data, &mut hits);
            }
            if player.feet.z < r.player.feet.z - 24. {
                return 200. + hits.damage;
            }
            if !keep_footing && preview.shots.is_empty() && clockworks.is_empty() {
                break;
            }
        }
        let end = player.feet.truncate();
        // Aiming for a pickup should not pull the escape path off the
        // deck when both Clockworks close in. Reserve braking distance.
        let beyond_lane = if collecting && clockworks.is_empty() { 0. } else {
            ((end - ARENA_LANE_CENTER).abs() - ARENA_LANE_HALF).max(Vec2::ZERO).length()
        };
        let crowding = clockworks
            .iter()
            .filter(|wave| wave.actor.health > 0.)
            .map(|wave| (400. - end.distance(wave.actor.feet.truncate())).max(0.) / 45.)
            .sum::<f32>();
        hits.damage
            + crowding
            + beyond_lane / if clockworks.is_empty() { 120. } else { 32. }
            + (heading - wish).length_squared() * 0.5
    };
    let normal_score = score(wish);
    if normal_score < 1. {
        return wish;
    }
    let stopped_score = score(Vec2::ZERO);
    let mut best = if stopped_score < normal_score {
        (stopped_score, Vec2::ZERO)
    } else {
        (normal_score, wish)
    };
    let axis = if wish == Vec2::ZERO { Vec2::Y } else { wish };
    for angle in [0_f32, 30., -30., 60., -60., 90., -90., 135., -135., 180.] {
        let (sin, cos) = angle.to_radians().sin_cos();
        let heading = vec2(axis.x * cos - axis.y * sin, axis.x * sin + axis.y * cos);
        let risk = score(heading);
        if risk < best.0 {
            best = (risk, heading);
        }
    }
    best.1
}

pub(crate) fn drive(r: &mut crate::route::Route) -> Result<()> {
    r.stop_at_exit = true;
    r.tactics = true;
    r.navigate_until_scene(vec3(5664., 160., 0.))?;
    for _ in 0..24000 {
        if owner(&r).saved.phase == Phase::Fight {
            break;
        }
        r.tick(Controls::default())?;
    }
    ensure!(
        owner(&r).saved.phase == Phase::Fight,
        "Clock never started at {:?}",
        r.player.feet
    );
    // Give near misses room to detonate against the arena walls, instead of
    // running the old route along the edges of the splash radii.
    // Keep an inner path so a hit leaves room to dodge up to the lane edge.
    let goals = [
        vec2(1., -1.),
        Vec2::ONE,
        vec2(-1., 1.),
        -Vec2::ONE,
    ]
    .map(|corner| ARENA_LANE_CENTER + vec2(240., 320.) * corner);
    let mut corner = 0;
    let mut wish = Vec2::ZERO;
    for tick in 0..120 * 600 {
        if owner(&r).won() {
            break;
        }
        let encounter = owner(r);
        let tea = (8700..9000).contains(&encounter.saved.cycle);
        let player_at = r.player.feet.truncate();
        let heal = if !tea && (r.stats.sanity() < 82. || r.stats.will() < 12.) {
            encounter.saved.drops.iter()
                .map(|(at, _)| {
                    // Collect the drop from the inside of its pickup volume.
                    let at = at.truncate();
                    at + (ARENA_LANE_CENTER - at).normalize_or_zero() * 18.
                })
                .chain(encounter.saved.essence_live.then(|| encounter.essence_position().truncate()))
                .filter(|goal| {
                    let feet = r.player.feet;
                    let trace = r.world.body_trace(feet, goal.extend(feet.z));
                    !trace.start_solid && trace.fraction >= 0.95
                })
                .min_by(|a, b| a.distance_squared(player_at).total_cmp(&b.distance_squared(player_at)))
        } else {
            None
        };
        let goal = if tea {
            let at = encounter.data.points["hatter_splash"].translation.truncate();
            goals.into_iter()
                .max_by(|a, b| a.distance_squared(at).total_cmp(&b.distance_squared(at)))
                .unwrap_or(goals[corner])
        } else {
            heal.unwrap_or(goals[corner])
        };
        let d = goal - player_at;
        if heal.is_none() && !tea && d.length() < 70. {
            corner = (corner + 1) % 4;
        }
        let targets = encounter.targets();
        // Once the Hatter goes back up, fight the Automata on the floor.
        // Leave the scripted burn and the next cycle to the encounter.
        let eye = r.player.eye();
        let wave = (6000..9000).contains(&encounter.saved.cycle);
        r.aim_at = targets.iter()
            .filter(|t| t.id != BASE || encounter.saved.cycle < 5760)
            .min_by(|a, b| {
                a.center.distance_squared(eye).total_cmp(&b.center.distance_squared(eye))
            })
            .map(|t| t.id);
        // Save will for Jacks during the duel. Once the doors open, switch
        // to the usual close-range ice and ranged cards for the Automata.
        r.jacks_input = true;
        r.conserve_will = !wave;
        r.ice_stream = wave;
        if tick % 8 == 0 {
            // Slow down before a pickup so momentum cannot carry Alice off
            // the platform after she enters its collection volume.
            let head = if heal.is_some() {
                (d / 80. - r.player.velocity.truncate() / 360.).clamp_length_max(1.)
            } else if tea && d.length() < 35. {
                Vec2::ZERO
            } else {
                d.normalize_or_zero()
            };
            wish = dodge_projectiles(r, head, heal.is_some());
        }
        let sanity = r.stats.sanity();
        r.tick(Controls {
            wish,
            run: true,
            ..Default::default()
        })
        .with_context(|| {
            let b = &owner(r).saved.boss;
            format!("Hatter route tick {tick}, boss {} HP in {:?}, {} shots", b.health, b.action, r.shots)
        })?;
        if (r.stats.sanity() - sanity).abs() >= 1. {
            let s = &owner(r).saved;
            println!("Hatter t{tick} cycle {}, sanity {sanity:.1} -> {:.1}, boss {:.1} HP, {:?}",
                s.cycle, r.stats.sanity(), s.boss.health, r.player.feet);
        }
    }
    ensure!(
        owner(&r).won(),
        "Hatter survived route: {}",
        owner(&r).saved.boss.health
    );
    println!(
        "Hatter defeated: sanity {}, shots {}, feet {:?}",
        r.stats.sanity(),
        r.shots,
        r.player.feet
    );
    r.jacks_input = false;
    r.ice_stream = false;
    r.conserve_will = false;
    r.aim_at = None;
    r.navigate_until_scene(vec3(5664., 160., 0.))?;
    // The route walks onto a low disc, waits for its rise, then jumps to the Watch ledge.
    let b = owner(&r)
        .data
        .brushes
        .iter()
        .find(|b| b.name == "end_plat1")
        .unwrap();
    let centre = (b.min + b.max) * 0.5 + b.pose.translation;
    r.navigate_until_scene(vec3(centre.x, centre.y - 160., 0.))?;
    for _ in 0..2400 {
        let top = 8. + 392. * super::scene::lift(owner(&r).saved.lifts);
        if top < 9. && owner(&r).saved.lifts >= 6. && owner(&r).saved.lifts < 6.5 {
            break;
        }
        r.tick(Controls::default())?;
    }
    for tick in 0..720 {
        let d = centre.truncate() - r.player.feet.truncate();
        if tick % 60 == 0 {
            println!(
                "Boarding {tick}: {:?}, lift {}",
                r.player.feet,
                owner(&r).saved.lifts
            );
        }
        r.tick(Controls {
            jump: tick == 0,
            wish: if d.length() > 8. {
                d.normalize_or_zero()
            } else {
                Vec2::ZERO
            },
            ..Default::default()
        })?;
        if r.player.feet.z > 350. {
            break;
        }
    }
    ensure!(
        r.player.feet.z > 350.,
        "Platform ride failed at {:?}",
        r.player.feet
    );
    for _ in 0..150 {
        r.tick(Controls {
            wish: (vec2(5664., 1140.) - r.player.feet.truncate()).normalize_or_zero(),
            jump: true,
            run: true,
            ..Default::default()
        })?;
        if r.player.feet.y > 1100. {
            break;
        }
    }
    r.navigate_until_scene(vec3(5664., 1152., 392.))?;
    for _ in 0..18000 {
        r.tick(Controls::default())?;
        if owner(&r).saved.phase == Phase::ExitReady && owner(&r).saved.door >= 1.4 {
            break;
        }
    }
    ensure!(
        owner(&r).saved.watch,
        "Watch was not collected at {:?}",
        r.player.feet
    );
    r.navigate_until_scene(vec3(5664., 1234., 392.))?;
    for _ in 0..120 {
        if owner(&r).scripted() {
            break;
        }
        r.tick(Controls {
            wish: Vec2::Y,
            run: true,
            ..Default::default()
        })?;
    }
    for _ in 0..24000 {
        r.tick(Controls::default())?;
        if r.transition.is_some() {
            break;
        }
    }
    ensure!(
        r.transition.as_ref().is_some_and(|e| EXIT.matches(e)),
        "Gryphon exit did not finish: {:?} at {:?}",
        owner(&r).saved.phase,
        r.player.feet
    );
    Ok(())
}
