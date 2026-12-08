//! Behavioral fixtures use the production owner, combat and save loader.
use super::*;
use crate::{
    combat::{DamageKind, Hit},
    movement::FIXED_DT,
};
fn settle(r: &mut Realm, map: &Bsp, w: &mut World, p: &mut Player, seconds: f32) -> Result<()> {
    for _ in 0..(seconds / FIXED_DT).ceil() as usize {
        r.advance(FIXED_DT, map, w, p, &[])?;
    }
    Ok(())
}
fn roundtrip(a: &mut Assets, map: &Bsp, r: &Realm) -> Result<Realm> {
    let bytes = serde_json::to_vec(&r.snapshot())?;
    let mut other = Realm::load(a, map)?;
    other.restore(&serde_json::from_slice(&bytes)?, map)?;
    ensure!(r.snapshot() == other.snapshot(), "Chess JSON changed state");
    Ok(other)
}
pub(super) fn run(a: &mut Assets) -> Result<()> {
    let map = Bsp::parse(&a.read("maps/wchess1.bsp")?)?;
    clock_hands(a, &map)?;
    // Continuous campaign regression: Alice can enter beneath the descending lift.
    // Its underside must stop at contact, including after restoring the moving lift.
    for hz in [30., 60., 144.] {
        let mut r = Realm::load(a, &map)?;
        r.saved.pending = None;
        r.saved.intro = true;
        // Replay the same underside clearance with today's 64-unit standing
        // hull. At the old lift pose the gap only admitted the 56-unit hull.
        // This straight segment descends 112 units in 1.5 seconds.
        let extra_height = crate::collision::PLAYER_HALF.z * 2. - 56.;
        r.saved.elevator = motion::Lift {
            phase: 0,
            time: 2.2833356 - extra_height * (1.5 / 112.),
            height: -135.82239 + extra_height,
        };
        r.rebuild(&map)?;
        let mut p = Player::new(vec3(-755.6678, -459.48755, 56.146362));
        let mut w = World::from_bsp(&map)?;
        w.set_dynamic(r.colliders());
        ensure!(w.body_clear(p.feet), "Lift contact fixture starts embedded");
        let mut restored = roundtrip(a, &map, &r)?;
        let mut q = p.clone();
        let mut v = World::from_bsp(&map)?;
        v.set_dynamic(restored.colliders());
        let before = r.saved.elevator.height;
        for _ in 0..3 {
            r.advance(1. / hz, &map, &mut w, &mut p, &[])?;
            restored.advance(1. / hz, &map, &mut v, &mut q, &[])?;
            ensure!(w.body_clear(p.feet) && v.body_clear(q.feet), "Lift crushed a non-rider");
            ensure!(r.saved.elevator.height == before && r.snapshot() == restored.snapshot(), "Blocked lift or restored clock diverged");
        }
        // Once Alice leaves its swept space, the same lift continues normally.
        p = Player::new(r.data.point("wchess1_start1").translation);
        r.advance(1. / hz, &map, &mut w, &mut p, &[])?;
        ensure!(r.saved.elevator.height < before, "Lift stayed stuck after clearance");
    }
    println!("PASS descending lift non-rider clearance and restored motion at 30/60/144 Hz");
    // Check the actual origin-bone attachment, which turns downward-authored
    // chess TAN coordinates upright. A raw feet transform buries the disguise.
    let def = crate::skeletal::Definition::load(a, "models/alice.tik")?;
    let rig = crate::skeletal::Skeleton::parse(&a.read(&format!("{}/{}", def.path, def.model))?)?;
    let idle = crate::skeletal::Animation::parse(
        &a.read(&format!("{}/{}", def.path, def.animations["idle"]))?,
        rig.bones.len(),
    )?;
    let origin = rig
        .bones
        .iter()
        .position(|b| b.name == "ORIGIN")
        .context("Alice origin missing")?;
    let tag = rig.global_pose(&idle.sample(0., false))[origin];
    for model in ["bishop", "knight"] {
        let tan = crate::tan::Model::parse(&a.read(&format!("models/{model}/notmoving.tan"))?)?;
        let (lo, hi) = tan
            .surfaces
            .iter()
            .flat_map(|s| &s.frames[0])
            .map(|p| tag.point(*p))
            .fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(lo, hi), p| (lo.min(p), hi.max(p)),
            );
        ensure!(
            lo.z >= -2. && hi.z > 70. && hi.z < 150.,
            "Incorrect {model} attachment {lo:?} {hi:?}"
        );
    }
    println!("PASS supplied chess TANs on Alice origin attachment");
    for kind in [
        scene::Kind::Intro,
        scene::Kind::Bishop,
        scene::Kind::Knight,
        scene::Kind::Bell,
        scene::Kind::Water,
    ] {
        for skip in [false, true] {
            let mut r = Realm::load(a, &map)?;
            r.saved.pending = Some(kind);
            r.saved.intro = kind != scene::Kind::Intro;
            if kind == scene::Kind::Knight {
                r.saved.bishop_done = true;
                r.saved.knight_gate = true;
            }
            let start = match kind {
                scene::Kind::Bishop => "alice_bishop_puzzle_dest1",
                scene::Kind::Knight => "alice_knight_puzzle_dest1",
                _ => "wchess1_start1",
            };
            let mut p = Player::new(r.data.point(start).translation);
            let mut w = World::from_bsp(&map)?;
            settle(&mut r, &map, &mut w, &mut p, 1.)?;
            let snapshot = r.snapshot();
            r.advance(0., &map, &mut w, &mut p, &[])?;
            ensure!(snapshot == r.snapshot(), "Pause advanced a scene");
            let mut other = roundtrip(a, &map, &r)?;
            let mut q = p.clone();
            let mut v = World::from_bsp(&map)?;
            for tick in 0..24000 {
                if skip {
                    r.skip_scene(&map, &mut w, &mut p)?;
                    other.skip_scene(&map, &mut v, &mut q)?;
                }
                r.advance(FIXED_DT, &map, &mut w, &mut p, &[])?;
                other.advance(FIXED_DT, &map, &mut v, &mut q, &[])?;
                if tick % 120 == 0 {
                    ensure!(
                        r.snapshot() == other.snapshot() && p.feet == q.feet,
                        "Restored scene diverged"
                    );
                }
                if !r.scripted() && !r.controlled() {
                    break;
                }
            }
            ensure!(
                !r.scripted() && !r.controlled(),
                "Scene failed to hand off {kind:?}"
            );
            if kind == scene::Kind::Water {
                ensure!(r.saved.age >= 4.7, "Water skip bypassed staging");
                settle(&mut r, &map, &mut w, &mut p, 8.)?;
                ensure!(r.water_ready(), "Water never released exit");
                let water = r.objects.iter().find(|o| o.name == "water").unwrap();
                ensure!(
                    (water.pose.translation.z - water.base.translation.z - 96.).abs() < 0.01,
                    "Wrong water height"
                );
                ensure!(
                    r.objects
                        .iter()
                        .find(|o| o.name == "water_exit_block")
                        .is_some_and(|o| !o.solid),
                    "Exit block remains"
                );
            }
            ensure!(
                w.body_clear(p.feet),
                "Scene handoff overlaps {kind:?} at {:?}",
                p.feet
            );
            roundtrip(a, &map, &r)?;
        }
    }
    println!("PASS five scenes: watched/skipped, paused, mid-scene JSON restore and safe handoffs");
    for gang in [false, true] {
        let mut r = Realm::load(a, &map)?;
        r.saved.pending = None;
        r.saved.intro = true;
        r.saved.bishop_done = true;
        let mut w = World::from_bsp(&map)?;
        let mut p = Player::new(vec3(-2496., 128., -128.));
        for name in [
            "rook_guard1_attacked_thread",
            "red_knight3_thread",
            "red_pawns3_thread",
        ] {
            r.event(name);
        }
        if gang {
            r.event("white_pawn_bullied_thread");
        }
        let mut stats = Stats::for_level("wchess1", None);
        let mut story = Story::load(a, "wchess1");
        let hit = |id| Hit {
            id,
            damage: 1000.,
            kind: DamageKind::Other,
            knockback: Vec3::ZERO,
        };
        for _ in 0..1200 {
            r.advance(FIXED_DT, &map, &mut w, &mut p, &[])?;
            r.fight(&mut crate::level::Combat {
                dt: FIXED_DT,
                world: &w,
                player: &mut p,
                stats: &mut stats,
                story: &mut story,
                notarget: true,
                summon: None,
                threatens: &|_| false,
            });
        }
        let rook = r.actor("rook_guard1").unwrap().id();
        r.cast_hit(hit(rook));
        ensure!(
            r.actor("rook_guard1").unwrap().piece.health >= 180.,
            "Rook minhealth failed"
        );
        let ids: Vec<_> = r
            .saved
            .cast
            .iter()
            .filter(|c| c.counted)
            .map(|c| c.id())
            .collect();
        let threshold = if gang { 8 } else { 4 };
        let chosen: Vec<_> = ids
            .into_iter()
            .filter(|id| r.saved.cast.iter().any(|c| c.id() == *id && c.piece.active))
            .collect();
        ensure!(
            chosen.len() == threshold,
            "Incorrect counted activation roster"
        );
        for (n, id) in chosen.iter().enumerate() {
            r.cast_hit(hit(*id));
            r.fight(&mut crate::level::Combat {
                dt: FIXED_DT,
                world: &w,
                player: &mut p,
                stats: &mut stats,
                story: &mut story,
                notarget: true,
                summon: None,
                threatens: &|_| false,
            });
            ensure!(
                r.saved.knight_gate == (n + 1 == threshold),
                "Gate threshold {threshold}, death {}",
                n + 1
            );
        }
        r.event("white_pawn_bullied_thread");
        ensure!(r.saved.knight_gate, "Late gang closed gate");
        roundtrip(a, &map, &r)?;
    }
    println!(
        "PASS actual damage/death callbacks: four/eight gate thresholds, late latch and rook floor"
    );
    for skip in [false, true] {
        let mut r = Realm::load(a, &map)?;
        r.saved.pending = Some(scene::Kind::Water);
        let mut w = World::from_bsp(&map)?;
        let mut p = Player::new(r.data.point("wchess1_start1").translation);
        while r.saved.age < 12.65 {
            if skip {
                r.skip_scene(&map, &mut w, &mut p)?;
            }
            r.advance(FIXED_DT, &map, &mut w, &mut p, &[])?;
            if r.saved.age < 12.65 {
                ensure!(!r.water_ready(), "Early water exit on skip={skip}");
            }
        }
        settle(&mut r, &map, &mut w, &mut p, 0.12)?;
        ensure!(r.water_ready(), "Late water raise on skip={skip}");
    }
    for (piece, square) in [(Piece::Bishop, 4), (Piece::Knight, 10)] {
        let mut r = Realm::load(a, &map)?;
        r.saved.pending = None;
        r.saved.intro = true;
        if piece == Piece::Knight {
            r.saved.bishop_done = true;
            r.saved.knight_gate = true;
        }
        let mut p = Player::new(r.data.square(piece, square));
        let mut w = World::from_bsp(&map)?;
        for _ in 0..120 {
            r.advance(FIXED_DT, &map, &mut w, &mut p, &[])?;
        }
        ensure!(
            r.saved.damage == 1000.,
            "Crusher square {square} did not damage"
        );
    }
    println!("PASS exact water timing on watch/skip and real crusher volumes");
    let mut binding = Interactions::load(&map)?;
    binding.set_entry(a, &map, "wchess1", Some("wchess1_start1"))?;
    {
        let r = owner(&mut binding)?;
        r.saved.pending = None;
        r.saved.intro = true;
        r.saved.bishop_done = true;
    }
    binding.triggers(FIXED_DT, vec3(-384., 1700., 256.), vec3(-384., 1632., 256.));
    ensure!(
        owner(&mut binding)?
            .saved
            .fired
            .contains("red_pawns2_thread"),
        "Placed-NPC fallback swallowed owned trigger"
    );
    let shot = binding
        .switch_target("white_pawn_bullied_thread")
        .context("Bully shot volume missing")?;
    binding.shoot(Hit {
        id: shot.id,
        damage: 1.,
        kind: DamageKind::Knife,
        knockback: Vec3::ZERO,
    });
    let before = owner(&mut binding)?.snapshot();
    binding.triggers(
        FIXED_DT,
        vec3(2020., 1664., -224.),
        vec3(2080., 1664., -224.),
    );
    ensure!(
        before == owner(&mut binding)?.snapshot(),
        "Shot and touch duplicated the gang"
    );
    ensure!(
        binding.switch_target("white_pawn_bullied_thread").is_none(),
        "Consumed shot volume remains live"
    );
    println!("PASS real trigger ownership and gang shot/touch one-shot binding");

    // Bad-square fixtures still use the real mover, contact and recovery paths.
    for (piece, from_name, d) in [
        (Piece::Bishop, "bishop_3_5_thread", 1),
        (Piece::Knight, "knight_3_2_thread", 0),
        (Piece::Knight, "knight_2_11_thread", 1),
    ] {
        let mut r = Realm::load(a, &map)?;
        r.saved.pending = None;
        r.saved.intro = true;
        if piece == Piece::Knight {
            r.saved.bishop_done = true;
            r.saved.knight_gate = true;
        }
        let node = piece
            .nodes()
            .iter()
            .position(|n| n.name == from_name)
            .context("Bad-square predecessor missing")?;
        r.saved.board = Some(Board {
            piece,
            node,
            moving: None,
        });
        let mut p = Player::new(
            r.data.square(piece, piece.nodes()[node].square) + Vec3::Z * crate::collision::SKIN,
        );
        let mut w = World::from_bsp(&map)?;
        r.rebuild(&map)?;
        w.set_dynamic(r.colliders());
        r.direction(d, &p);
        for _ in 0..1200 {
            r.advance(FIXED_DT, &map, &mut w, &mut p, &[])?;
            if r.saved.board.is_none() {
                break;
            }
        }
        // A crusher may release immediately; a drop releases at the hazard square.
        if r.saved.board.is_some() {
            settle(&mut r, &map, &mut w, &mut p, 2.)?;
            ensure!(
                r.saved.damage == 1000.,
                "Crusher did not inflict lethal damage"
            );
            let mut dead = Stats::for_level("wchess1", None);
            dead.damage(1000.);
            r.prepare_player(&mut dead, &mut p);
        }
        ensure!(
            r.saved.board.is_none() && r.saved.retry == Some(piece),
            "Bad square did not release {piece:?}"
        );
        roundtrip(a, &map, &r)?;
        let (feet, yaw) = r.recovery_entry((Vec3::ZERO, 0.));
        p = Player::new(feet);
        p.script_facing = yaw;
        for _ in 0..180 {
            r.advance(FIXED_DT, &map, &mut w, &mut p, &[])?;
            if r.scripted() {
                break;
            }
            p.tick(
                &w,
                Controls {
                    wish: Vec2::Y,
                    run: true,
                    ..Default::default()
                },
            );
        }
        ensure!(
            r.scripted(),
            "Retry failed to restart {piece:?} at {feet:?}"
        );
    }
    let mut undef = Realm::load(a, &map)?;
    undef.saved.pending = None;
    undef.saved.bishop_done = true;
    undef.saved.knight_gate = true;
    let node = graph::KNIGHT
        .iter()
        .position(|n| n.name == "knight_25_26_thread")
        .unwrap();
    undef.saved.board = Some(Board {
        piece: Piece::Knight,
        node,
        moving: None,
    });
    let p = Player::new(undef.data.square(Piece::Knight, 26));
    let before = undef.snapshot();
    undef.direction(2, &p);
    ensure!(
        before == undef.snapshot(),
        "Undefined knight direction started a move"
    );
    println!(
        "PASS pit/crusher disguise release, saved retry and blocked undefined knight direction"
    );
    let mut duel = Realm::load(a, &map)?;
    duel.saved.pending = None;
    duel.saved.intro = true;
    duel.saved.bishop_done = true;
    duel.warp_actor("rook_guard1", "rook_guard1_dest2");
    duel.event("rook_guard1_attacked_thread");
    let mut w = World::from_bsp(&map)?;
    let mut p = Player::new(vec3(-2496., 128., -128.));
    let mut stats = Stats::for_level("wchess1", None);
    let mut story = Story::load(a, "wchess1");
    let mut fought = false;
    for _ in 0..24000 {
        duel.advance(FIXED_DT, &map, &mut w, &mut p, &[])?;
        duel.fight(&mut crate::level::Combat {
            dt: FIXED_DT,
            world: &w,
            player: &mut p,
            stats: &mut stats,
            story: &mut story,
            notarget: true,
            summon: None,
            threatens: &|_| false,
        });
        let h = duel.actor("red_bishop2").unwrap().piece.health;
        fought |= duel.actor("rook_guard1").unwrap().piece.health < 200.;
        if h == 0. {
            break;
        }
    }
    ensure!(
        fought
            && duel.actor("red_bishop2").unwrap().piece.health == 0.
            && duel.actor("rook_guard1").unwrap().piece.health >= 180.,
        "Authored faction duel stalled"
    );
    println!("PASS scripted bishop damage to rook, health floor and enemy-loss death callback");
    let mut i = Interactions::load(&map)?;
    let old = i.snapshot();
    i.set_entry(a, &map, "wchess1", Some("wchess1_start1"))?;
    i.restore(&old, &map)?;
    let r = owner(&mut i)?;
    ensure!(
        r.scripted() && !r.water_ready() && !r.saved.knight_gate,
        "Legacy save skipped new gates"
    );
    let before = r.snapshot();
    let mut bad = before.clone();
    bad["board"] = serde_json::json!({"piece":"Bishop","node":10000,"moving":null});
    ensure!(
        r.restore(&bad, &map).is_err() && before == r.snapshot(),
        "Bad state changed live owner"
    );
    let mut old = Interactions::load(&map)?;
    for at in [vec3(-1856., 304., -128.), vec3(-384., 1632., 256.)] {
        old.triggers(FIXED_DT, at, at);
    }
    let mut legacy = serde_json::to_value(old.snapshot())?;
    for t in legacy["triggers"].as_array_mut().unwrap() {
        if [292, 938].contains(&t["id"].as_u64().unwrap_or(0)) {
            ensure!(t["fired"] == true, "Legacy contact fixture missed trigger");
            t["reported"] = false.into();
        }
    }
    let mut loaded = Interactions::load(&map)?;
    loaded.set_entry(a, &map, "wchess1", Some("wchess1_start1"))?;
    loaded.restore(&serde_json::from_value(legacy)?, &map)?;
    let migrated = serde_json::to_value(loaded.snapshot())?;
    for t in migrated["triggers"].as_array().unwrap() {
        if [292, 938].contains(&t["id"].as_u64().unwrap_or(0)) {
            ensure!(
                t["fired"] == false && t["reported"] == false,
                "Consumed legacy thread was not rearmed"
            );
        }
    }
    println!("PASS legacy entrance/consumed-trigger migration and atomic rejection");
    Ok(())
}

fn clock_hands(a: &mut Assets, map: &Bsp) -> Result<()> {
    let mut r = Realm::load(a, map)?;
    let hands: Vec<_> = r
        .objects
        .iter()
        .enumerate()
        .filter(|(_, o)| matches!(o.name.as_str(), "hand_long" | "hand_short"))
        .map(|(i, o)| {
            let vertices: Vec<_> = map.models[o.model]
                .surfaces
                .clone()
                .flat_map(|s| {
                    let f = &map.surfaces[s];
                    map.vertices[f.first_vertex..f.first_vertex + f.vertex_count]
                        .iter()
                        .map(|v| v.position)
                })
                .collect();
            (i, vertices)
        })
        .collect();
    ensure!(hands.len() == 2, "Missing clock hands");
    // Sample a whole slow-hand turn, including every fast-hand quarter turn.
    // Every real mesh vertex must keep its depth and radius about the fixed axle.
    for sample in 0..=192 {
        r.saved.age = sample as f32 * 0.25;
        r.rebuild(map)?;
        for (i, vertices) in &hands {
            let o = &r.objects[*i];
            ensure!(
                o.pose.translation == o.base.translation && o.draw && !o.solid,
                "Clock axle or visibility changed: {}",
                o.name
            );
            for &v in vertices {
                let p = o.pose.point(v) - o.base.translation;
                ensure!(
                    (p.y - v.y).abs() < 0.001,
                    "Clock hand leaves its face: {} at {}s",
                    o.name,
                    r.saved.age
                );
                ensure!(
                    (vec2(p.x, p.z).length() - vec2(v.x, v.z).length()).abs() < 0.001,
                    "Clock hand drifts from its axle: {}",
                    o.name
                );
            }
        }
    }
    r.saved.age = 1.375;
    r.rebuild(map)?;
    let mut restored = roundtrip(a, map, &r)?;
    let mut p = Player::new(r.data.point("wchess1_start1").translation);
    let mut w = World::from_bsp(map)?;
    restored.advance(0., map, &mut w, &mut p, &[])?;
    for (i, _) in &hands {
        ensure!(
            r.objects[*i].pose.rotation == restored.objects[*i].pose.rotation
                && r.objects[*i].pose.translation == restored.objects[*i].pose.translation,
            "Pause/restore changed clock phase"
        );
    }
    println!("PASS clock hands: 193 real-mesh samples over 48s keep face depth and axle; pause/restore retain phase");
    Ok(())
}

#[test]
fn s8_fix_chess_fences_publish_at_move_wait_and_lesson_exit() -> Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let map = Bsp::parse(&assets.read("maps/wchess1.bsp")?)?;
    for (piece, origin, destination, fence, bit) in [
        (Piece::Bishop, 5, "bishop_5_11_thread", "bishop11_clip", 1),
        (Piece::Knight, 2, "knight_2_5_thread", "square5_clip", 32),
    ] {
        let mut r = Realm::load(&mut assets, &map)?;
        let node = piece.nodes().iter().position(|n| n.square == origin && n.next.iter().flatten()
            .any(|&i| piece.nodes()[i].name == destination)).unwrap();
        let direction = piece.nodes()[node].next.iter().position(|n|
            n.is_some_and(|i| piece.nodes()[i].name == destination)).unwrap();
        r.saved.intro = true;
        r.saved.pending = None;
        r.saved.bishop_done = piece == Piece::Knight;
        r.saved.knight_gate = piece == Piece::Knight;
        r.saved.board = Some(Board { piece, node, moving: None });
        // Use the stock mover and graph, but isolate its named collision output from the
        // surrounding BSP. The stationary points sample interiors of the real brushes.
        for o in &mut r.objects {
            o.actor_fence = if o.name == fence {
                Collider::monster_fence(&map, o.model, o.pose.translation, o.pose.rotation)?
            } else { None };
        }
        r.rebuild(&map)?;
        let o = r.objects.iter().find(|o| o.name == fence).unwrap();
        let c = o.actor_fence.as_ref().unwrap();
        let (lo, hi) = c.bounds_for_review().unwrap();
        let sample = (lo + hi) * 0.5;
        assert!(c.trace(sample, sample, Vec3::ZERO).start_solid, "{fence} sample not in brush");
        let mut p = Player::new(r.data.square(piece, origin) + Vec3::Z * crate::collision::SKIN);
        let mut w = World::fixture(&[]);
        w.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        w.set_actor_query_masks(true);
        let solid = |w: &World| w.with_cast_queries(|| w.sweep(sample, sample, Vec3::ZERO).start_solid);
        let mut owner = Interactions::empty();
        owner.levels.push(crate::level::Slot { reg: &REGISTRATION, ctl: Box::new(r) });
        owner.sync(&mut w);
        assert!(solid(&w), "{fence} missing at lesson start");
        let r = owner.levels[0].ctl.as_any_mut().downcast_mut::<Realm>().unwrap();
        r.direction(direction, &p);
        assert_eq!(r.saved.actor_fences_disabled & bit, 0, "{fence} disabled before move wait");
        owner.advance_school(FIXED_DT, &map, &mut w, &mut p)?;
        assert!(solid(&w), "{fence} missing during movement");
        for _ in 0..600 {
            owner.advance_school(FIXED_DT, &map, &mut w, &mut p)?;
            if !owner.levels[0].ctl.controlled() { break; }
        }
        let r = owner.levels[0].ctl.as_any().downcast_ref::<Realm>().unwrap();
        assert!(!r.controlled() && r.saved.board.is_none(), "lesson did not exit for {destination}");
        assert_eq!(r.saved.actor_fences_disabled & bit, bit, "arrival did not execute {fence} notsolid");
        assert!(!solid(&w), "{fence} still published on lesson exit");
    }
    Ok(())
}

/// Logic replay of a stock pawn chasing Alice across the real bishop brush. The
/// test corridor isolates that fence from the other lesson geometry.
#[test]
fn s8_fix_stock_chess_fence_npc_replay() -> Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let map = Bsp::parse(&assets.read("maps/wchess1.bsp")?)?;
    let mut r = Realm::load(&mut assets, &map)?;
    let (node, direction) = Piece::Bishop.nodes().iter().enumerate().find_map(|(i, n)| {
        (n.square == 5).then(|| n.next.iter().position(|n| n.is_some_and(|j|
            Piece::Bishop.nodes()[j].name == "bishop_5_11_thread"))).flatten().map(|d| (i, d))
    }).unwrap();
    r.saved.intro = true;
    r.saved.pending = None;
    r.saved.board = Some(Board { piece: Piece::Bishop, node, moving: None });
    let load_probe = |r: &mut Realm| -> Result<Collider> {
        let mut fence = None;
        for o in &mut r.objects {
            o.actor_fence = if o.name == "bishop11_clip" {
                Collider::monster_fence(&map, o.model, o.pose.translation, o.pose.rotation)?
            } else { None };
            if o.actor_fence.is_some() { fence = o.actor_fence.clone(); }
        }
        fence.context("stock bishop11_clip missing")
    };
    let fence = load_probe(&mut r)?;
    r.rebuild(&map)?;
    let pawn_slot = r.saved.cast.iter().position(|a| !a.white && a.piece.kind == crate::chess::Kind::Pawn)
        .context("no red pawn in stock cast")?;
    let mut pawn = r.saved.cast[pawn_slot].clone();
    let half = pawn.piece.target(pawn.id()).half;
    let (lo, hi) = fence.bounds_for_review().unwrap();
    let point = (lo + hi) * 0.5;
    let axis = if hi.x - lo.x < hi.y - lo.y { Vec3::X } else { Vec3::Y };
    let span = (hi - lo).dot(axis) * 0.5 + half.dot(axis) + 2.;
    let from = point - axis * span - Vec3::Z * half.z;
    let to = from + axis * (2. * span);
    assert!(fence.trace(from + Vec3::Z * half.z, to + Vec3::Z * half.z, half).fraction < 1.);
    let pawn_id = pawn.id();
    pawn.piece = crate::chess::Piece::new(crate::chess::Kind::Pawn,
        from + Vec3::Z * crate::collision::SKIN, axis.y.atan2(axis.x), pawn.piece.scale, pawn_id);
    pawn.pad = None;
    pawn.flight = None;
    pawn.walk = None;
    pawn.foe = None;
    // Keep every stock roster identity so the production save loader can restore it.
    for actor in &mut r.saved.cast {
        actor.piece.active = false;
        actor.piece.spawn_delay = None;
    }
    r.saved.cast[pawn_slot] = pawn;
    let snap = serde_json::to_vec(&r.snapshot())?;
    let side = Vec3::Z.cross(axis).abs();
    let lo = from.min(to) - axis * 400.;
    let hi = from.max(to) + axis * 400.;
    let side_gap = half.dot(side) + 10.;
    let corridor = [
        Collider::box_bounds(lo - side * 64. - Vec3::Z * 40., hi + side * 64.),
        Collider::box_bounds(lo - side * 64., hi - side * side_gap + Vec3::Z * 180.),
        Collider::box_bounds(lo + side * side_gap, hi + side * 64. + Vec3::Z * 180.),
    ];
    let bait = Player::new(to + axis * 135. + Vec3::Z * crate::collision::SKIN);
    let mut samples = Vec::new();
    for pass in 0..3 {
        let held_solid = pass == 2;
        let mut owner = Interactions::empty();
        let mut r = Realm::load(&mut assets, &map)?;
        // Replay starts from serialized owner state. Use its registered wrapper
        // for publication rather than feeding fence states into the sweep test.
        r.restore(&serde_json::from_slice(&snap)?, &map)?;
        load_probe(&mut r)?;
        r.rebuild(&map)?;
        let mut p = Player::new(r.data.square(Piece::Bishop, 5) + Vec3::Z * crate::collision::SKIN);
        r.direction(direction, &p);
        owner.levels.push(crate::level::Slot { reg: &REGISTRATION, ctl: Box::new(r) });
        let mut w = World::fixture(&[]);
        w.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        w.set_actor_query_masks(true);
        owner.sync(&mut w);
        assert!(w.with_cast_queries(|| w.sweep(point, point, Vec3::ZERO).start_solid), "restore missed active fence");
        let mut bait = bait.clone();
        let mut stats = Stats::for_level("wchess1", None);
        let mut story = Story::load(&mut assets, "wchess1");
        let mut rows = Vec::new();
        let (mut blocked_before, mut opened, mut crossed) = (0, None, None);
        for tick in 0..1200 {
            owner.advance_school(FIXED_DT, &map, &mut w, &mut p)?;
            // Stage only the walk corridor for the combat phase. The preceding
            // mover phase still uses the real board graph and its regular props.
            w.set_dynamic(corridor.to_vec());
            if held_solid { w.set_actor_fences(vec![fence.clone()]); }
            let solid = w.with_cast_queries(|| w.sweep(point, point, Vec3::ZERO).start_solid);
            let r = owner.levels[0].ctl.as_any_mut().downcast_mut::<Realm>().unwrap();
            let before = r.saved.cast[pawn_slot].piece.feet;
            r.fight(&mut crate::level::Combat {
                dt: FIXED_DT, world: &w, player: &mut bait, stats: &mut stats,
                story: &mut story, notarget: false, summon: None, threatens: &|_| false,
            });
            let actor = &r.saved.cast[pawn_slot].piece;
            if solid && (actor.feet - before).dot(axis) == 0.
                && actor.phase == crate::chess::Phase::Chase
            {
                blocked_before += 1;
            }
            if solid {
                assert!((actor.feet - point).dot(axis) < 0., "pawn crossed an active fence");
            } else {
                opened.get_or_insert(tick);
            }
            rows.push((solid, actor.phase, actor.feet.to_array().map(f32::to_bits)));
            w.set_dynamic(vec![]);
            if (to - actor.feet).dot(axis) <= 0. {
                crossed = Some(tick);
                break;
            }
        }
        assert!(blocked_before > 0, "pawn never touched the solid brush");
        if held_solid {
            assert!(opened.is_none() && crossed.is_none() && rows.len() == 1200,
                "pawn should remain on the near side in the permanently solid control");
        } else {
            assert!(opened.zip(crossed).is_some_and(|(o, c)| c > o), "pawn never crossed after toggle");
        }
        println!("S8_FENCE_REPLAY pass={pass} held_solid={held_solid} pawn={} blocked_ticks={blocked_before} opened={opened:?} crossed={crossed:?} frames={}", pawn_id, rows.len());
        samples.push(rows);
    }
    assert_eq!(samples[0], samples[1]);
    let before_toggle = samples[0].iter().take_while(|r| r.0).count();
    assert_eq!(samples[0][..before_toggle], samples[2][..before_toggle]);
    Ok(())
}

#[test]
fn s8_fix_chess_fence_state_survives_mid_move_checkpoint() -> Result<()> {
    use crate::route::{Checkpoint, Route};
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
    if !crate::collision::BodyRule::configured().solid { return Ok(()); }
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let mut route = Route::new(&mut assets, "wchess1", None)?;
    let piece = Piece::Bishop;
    let node = piece.nodes().iter().position(|n| n.name == "bishop_3_5_thread").unwrap();
    let direction = piece.nodes()[node].next.iter().position(|n|
        n.is_some_and(|i| piece.nodes()[i].name == "bishop_5_11_thread")).unwrap();
    let r = route.interactions.levels.iter_mut().find_map(|s| s.ctl.downcast_mut::<Realm>()).unwrap();
    r.saved.intro = true;
    r.saved.pending = None;
    r.saved.board = Some(Board { piece, node, moving: None });
    r.rebuild(&route.map)?;
    let named_fence = r.objects.iter().find(|o| o.name == "bishop11_clip").unwrap();
    let (lo, hi) = named_fence.actor_fence.as_ref().unwrap().bounds_for_review().unwrap();
    let sample = (lo + hi) * 0.5;
    let solid = |w: &World| w.with_actor_queries(|| w.sweep(sample, sample, Vec3::ZERO).start_solid);
    route.player = Player::new(r.data.square(piece, 5) + Vec3::Z * crate::collision::SKIN);
    r.direction(direction, &route.player);
    route.interactions.sync(&mut route.world);
    let advance = |route: &mut Route| route.interactions.advance_school(
        FIXED_DT, &route.map, &mut route.world, &mut route.player,
    );
    for _ in 0..12 { advance(&mut route)?; }
    let r = route.interactions.levels.iter().find_map(|s| s.ctl.downcast_ref::<Realm>()).unwrap();
    let leg = r.saved.board.as_ref().and_then(|b| b.moving.as_ref()).context("no in-progress leg to save")?;
    assert!(leg.elapsed > 0. && leg.elapsed < leg.duration && solid(&route.world));
    let resume = |route: &Route, assets: &mut Assets| {
        let bytes = serde_json::to_vec(&route.checkpoint())?;
        Route::resume(assets, &serde_json::from_slice::<Checkpoint>(&bytes)?)
    };
    let mut restored = resume(&route, &mut assets)?;
    assert!(solid(&restored.world), "reload dropped the active fence before arrival");
    for tick in 0..600 {
        advance(&mut route)?;
        advance(&mut restored)?;
        assert_eq!(restored.player.feet, route.player.feet, "feet at resumed tick {tick}");
        assert_eq!(solid(&restored.world), solid(&route.world), "fence at resumed tick {tick}");
        if !solid(&route.world) {
            let loaded_off = resume(&route, &mut assets)?;
            assert!(!solid(&loaded_off.world), "reload resurrected the disabled fence");
            let r = loaded_off.interactions.levels.iter().find_map(|s| s.ctl.downcast_ref::<Realm>()).unwrap();
            assert_eq!(r.saved.actor_fences_disabled & 1, 1);
            assert_eq!(serde_json::to_value(restored.interactions.snapshot())?,
                serde_json::to_value(route.interactions.snapshot())?);
            println!("S8_FENCE_CHECKPOINT opened_after_resume={} fixed_hz=120", tick + 1);
            return Ok(());
        }
    }
    anyhow::bail!("restored bishop move never reached notsolid")
}
