//! Continuous movement and combat through both Fortress of Doors visits.
use crate::{assets::Assets, interaction::Interactions, movement::Controls, route::Route};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
/// Plan and walk to `goal`, then deal with whatever woke up on the way.
fn go(r: &mut Route, goal: Vec3) -> Result<()> {
    r.navigate(goal)?;
    r.clear(900.)
}
fn enter_portal(r: &mut Route) -> Result<()> {
    let before = r.teleports;
    for _ in 0..300 {
        r.tick(Controls {
            // Navigation stops within a small radius of its waypoint. Aim into
            // the actual doorway instead of assuming that leaves Y aligned.
            wish: (vec2(-3098., 3068.) - r.player.feet.truncate()).normalize_or_zero(),
            ..Default::default()
        })?;
        if r.teleports > before {
            break;
        }
    }
    ensure!(r.teleports == before + 1, "Fortress portal was not reached");
    Ok(())
}
/// Choose the launch point against the swinging school window. The route
/// samples ordinary run/jump inputs with a copy of Alice at her current feet;
/// the real trigger and moving school still decide whether the jump succeeds.
fn school_window(r: &mut Route) -> Result<()> {
    use crate::collision::{Collider, PLAYER_CENTER, PLAYER_HALF};
    let entity = r
        .map
        .entities
        .iter()
        .find(|e| e.get("targetname").is_some_and(|s| s == "s1_changelevel"))
        .ok_or_else(|| anyhow::anyhow!("Missing school window trigger"))?;
    let base = entity
        .get("origin")
        .and_then(|s| crate::interaction::vector(s))
        .context("Invalid school window origin")?;
    let model: usize = entity
        .get("model")
        .and_then(|s| s.strip_prefix('*'))
        .context("School window has no inline brush")?
        .parse()?;
    for _ in 0..96 {
        let (goal, rotation) = r
            .interactions
            .fortress
            .as_ref()
            .unwrap()
            .trigger_pose("s1_changelevel", base)
            .unwrap();
        let window = Collider::model(&r.map, model, goal, rotation, false)?;
        let wish = (goal - r.player.feet).truncate().normalize_or_zero();
        let input = |jump| Controls {
            wish,
            run: true,
            jump,
            ..Default::default()
        };
        let mut best = None;
        for launch in (0..60).step_by(2) {
            let mut probe = r.player.clone();
            for frame in 0..150 {
                let before = probe.feet;
                probe.tick(&r.world, input(frame == launch));
                if probe.feet.z < 360. {
                    break;
                }
                if window.touches(
                    before + PLAYER_CENTER,
                    probe.feet + PLAYER_CENTER,
                    PLAYER_HALF,
                ) {
                    let distance = (probe.feet + PLAYER_CENTER).distance_squared(goal);
                    if best.is_none_or(|(_, score)| distance < score) {
                        best = Some((launch, distance));
                    }
                }
            }
        }
        if let Some((launch, _)) = best {
            for frame in 0..160 {
                r.tick(input(frame == launch))?;
                if r.exited() {
                    return Ok(());
                }
            }
            anyhow::bail!(
                "School jump missed from predicted launch {launch} toward {goal:?} at {:?}",
                r.player.feet
            );
        }
        for _ in 0..15 {
            r.tick(Controls::default())?;
        }
    }
    anyhow::bail!(
        "No swept approach to moving school window at {:?}",
        r.player.feet
    )
}

fn finish_exit(r: &mut Route) -> Result<()> {
    let approach = r.player.feet;
    let mut last_launch = None;
    let goal = vec3(-360., -2680., 132.);
    for t in 0..600 {
        let before = (r.ticks, r.player.feet, r.player.jumps);
        r.tick(Controls {
            wish: (goal - r.player.feet).truncate().normalize_or_zero(),
            run: true,
            jump: t % 120 == 0,
            ..Default::default()
        })?;
        if r.player.jumps != before.2 {
            last_launch = Some((before.0, before.1));
        }
        if r.transition.is_some() {
            return Ok(());
        }
    }
    let fortress = &r.interactions.fortress.as_ref().unwrap().state;
    anyhow::bail!("Fortress exit not reached from {approach:?} after 600 ticks, last launch {last_launch:?}, last target {goal:?}, feet {:?}, shutters {}, split {}",
        r.player.feet, fortress.shutters, fortress.split)
}
fn state_checks(assets: &mut Assets) -> Result<()> {
    for entry in [None, Some("fortress1_start2")] {
        let mut r = Route::new(assets, "fortress1", entry)?;
        // Upgrade a pre-controller snapshot using the old generic event registry.
        let old = Interactions::load(&r.map)?.snapshot();
        r.interactions.restore(&old, &r.map)?;
        let before = serde_json::to_value(r.interactions.snapshot())?;
        r.interactions
            .advance_school(0., &r.map, &mut r.world, &mut r.player)?;
        ensure!(
            before == serde_json::to_value(r.interactions.snapshot())?,
            "Paused fortress advanced"
        );
        let school = vec3(-3872., 3598., 460.);
        let teleport = vec3(-3098., 3068., 118.);
        if entry.is_none() {
            ensure!(
                r.interactions
                    .triggers(0.01, school, school)
                    .transition
                    .is_none(),
                "Early school exit"
            );
            r.interactions
                .fortress
                .as_mut()
                .unwrap()
                .event("Fortress1_Start_Split");
            for _ in 0..20 {
                r.interactions
                    .advance_school(0.1, &r.map, &mut r.world, &mut r.player)?;
            }
            ensure!(
                r.interactions.fortress.as_ref().unwrap().state.split > 0.19,
                "Room did not move"
            );
        } else {
            ensure!(
                r.interactions
                    .triggers(0.01, teleport, teleport)
                    .teleport
                    .is_none(),
                "Return portal remained open"
            );
        }
        let saved = r.interactions.snapshot();
        let poses = r.interactions.transforms();
        let mut restored = Interactions::load(&r.map)?;
        restored.set_entry(assets, &r.map, "fortress1", entry)?;
        restored.restore(&saved, &r.map)?;
        ensure!(
            poses == restored.transforms(),
            "Fortress pose changed after restore"
        );
        ensure!(
            serde_json::to_value(saved)? == serde_json::to_value(restored.snapshot())?,
            "Fortress state changed after restore"
        );
    }
    println!(
        "PASS fortress visit gates, pause, partial split save/restore and pre-controller migration"
    );
    Ok(())
}
pub fn check(assets: &mut Assets) -> Result<()> {
    state_checks(assets)?;
    let mut r = Route::new(assets, "fortress1", None)?;
    drive_first(&mut r)?;
    println!("PASS fortress arrival to Beyond the Wall: {} ticks, {} jumps, {} blade throws, {} swings, {} cards, {} combat damage, {} Sanity; no flight or recovery",r.ticks,r.player.jumps,r.shots,r.swings,r.cards,r.damage,r.stats.sanity());
    let mut r = Route::new(assets, "fortress1", Some("fortress1_start2"))?;
    drive_return(&mut r)?;
    println!("PASS fortress return to school: {} ticks, {} jumps, {} blade throws, {} swings, {} cards, {} combat damage, {} Sanity; no flight or recovery",r.ticks,r.player.jumps,r.shots,r.swings,r.cards,r.damage,r.stats.sanity());
    Ok(())
}
/// The first visit: arrival, the portal, the split room and the exit to Beyond the Wall.
pub fn drive_first(r: &mut Route) -> Result<()> {
    r.tactics = true;
    r.wait(1.)?;
    go(r, vec3(-3500.0, 2140.0, 0.0))?;
    go(r, vec3(-3600.0, 2430.0, 0.0))?;
    go(r, vec3(-3500.0, 2550.0, 48.0))?;
    go(r, vec3(-3450.0, 2600.0, 48.0))?;
    go(r, vec3(-3380.0, 2700.0, 0.0))?;
    go(r, vec3(-3230.0, 2730.0, 0.0))?;
    go(r, vec3(-3230.0, 3050.0, 0.0))?;
    enter_portal(r)?;
    r.wait(1.0)?;
    go(r, vec3(-360.0, -2410.0, -192.0))?;
    r.navigate(vec3(-400., -2240., -192.))?;
    // This combat begins on the seam as the room splits. The approach
    // coordinate can be over open air by the time the last guard falls.
    crate::route::fight::clear_from(r, 900., false)?;
    r.wait(12.)?;
    if r.exited() { return Ok(()); }
    // Climb the stairs on the far side, then cross the raised room.
    r.navigate(vec3(-160., -1500., -192.))?;
    r.navigate(vec3(-16., -1232., -80.))?;
    r.navigate(vec3(-80., -1176., 32.))?;
    go(r, vec3(-448.0, -1810.0, 32.0))?;
    go(r, vec3(-30.0, -1900.0, 36.0))?;
    go(r, vec3(-20.0, -2190.0, 52.0))?;
    go(r, vec3(-5.0, -2430.0, 32.0))?;
    go(r, vec3(-150.0, -2630.0, 32.0))?;
    go(r, vec3(-300.0, -2610.0, 32.0))?;
    finish_exit(r)?;
    ensure!(
        r.transition == Some(("fortress2".into(), None))
            && r.teleports == 1
            && r.interactions.fortress.as_ref().unwrap().state.split == 1.,
        "First fortress visit did not complete"
    );
    Ok(())
}
/// The return visit: the Boojum reveal and the jump to the school.
pub fn drive_return(r: &mut Route) -> Result<()> {
    r.tactics = true;
    r.wait(1.)?;
    go(r, vec3(-4300.0, 2250.0, 510.0))?;
    go(r, vec3(-3800.0, 2250.0, 405.0))?;
    go(r, vec3(-3350.0, 2250.0, 390.0))?;
    go(r, vec3(-3060.0, 2250.0, 376.0))?;
    go(r, vec3(-3060.0, 2520.0, 376.0))?;
    r.walk(vec3(-3060.0, 2660.0, 376.0), true)?;
    go(r, vec3(-3060.0, 2780.0, 376.0))?;
    go(r, vec3(-3060.0, 3340.0, 376.0))?;
    go(r, vec3(-3060.0, 3890.0, 376.0))?;
    go(r, vec3(-3620.0, 3900.0, 398.0))?;
    go(r, vec3(-3810.0, 3850.0, 407.0))?;
    go(r, vec3(-3840.0, 3788.0, 452.0))?;
    r.walk_xy(vec2(-3840., 3788.))?;
    school_window(r)?;
    ensure!(
        r.transition == Some(("skool1".into(), Some("skool1_start1".into()))) && r.teleports == 0,
        "Fortress return did not reach school"
    );
    ensure!(
        r.interactions.fortress.as_ref().unwrap().state.shutters,
        "Return route missed the Boojum event"
    );
    ensure!(
        r.interactions
            .encounters
            .as_ref()
            .unwrap()
            .actors
            .iter()
            .filter(|a| a.name.starts_with("s1_booj"))
            .all(|a| a.active),
        "School ambush never activated"
    );
    Ok(())
}
