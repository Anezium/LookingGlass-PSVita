//! Live normal-start input route; authored cinematic transfers are counted explicitly.
use crate::{assets::Assets, route::Route};
use anyhow::Result;
use macroquad::prelude::*;
pub fn check(assets: &mut Assets, skip: bool) -> Result<()> {
    let mut r = Route::new(assets, "pandemonium", None)?;
    r.skip_cinematics = skip;
    drive(&mut r)?;
    let next = Route::new(assets, "fortress1", Some("fortress1_start1"))?;
    anyhow::ensure!(
        next.world.body_clear(next.player.feet),
        "Fortress entrance obstructed"
    );
    println!("Fortress 1 normal arrival {:?}", next.player.feet);
    for a in &r.interactions.encounters.as_ref().unwrap().actors {
        if let crate::encounters::Enemy::Guard(g) = &a.enemy {
            println!("Guard {} active={} health={}", a.name, a.active, g.health);
        }
    }
    println!("Cinematic skipping: {skip}");
    println!(
        "PASS Pandemonium normal route: {} ticks, {} jumps, {} throws, {} teleports, sanity {}",
        r.ticks,
        r.jumps,
        r.shots,
        r.teleports,
        r.stats.sanity()
    );
    Ok(())
}
/// The normal start to the departure exit. The caller sets `skip_cinematics` for the skipped run.
pub fn drive(r: &mut Route) -> Result<()> {
    r.wait(0.5)?;
    println!("Pandemonium normal start {:?}", r.player.feet);
    // The slow walk stops at the drop under retail movement. Approach
    // the vine at running speed so Alice can step down to the takeoff.
    let approach = vec3(-3400., 2190., -32.);
    let retail = r.player.uses_retail_motion();
    if retail {
        r.run_to(approach)?;
    } else {
        r.walk(approach, false)?;
    }
    let target = vec2(-3552., 2032.);
    let launch = if r.player.uses_retail_motion() {
        // The narrow vine must intersect the upright body while the player is
        // still above its lower end. Check running takeoff on the actual lip.
        (0..100).find(|&launch| {
            let mut probe = r.player.clone();
            for frame in 0..200 {
                let wish = (target - probe.feet.truncate()).normalize_or_zero();
                if let Some(rope) = probe.swings.available(&r.world, &probe, wish, true) {
                    if probe.swings.mount(&r.world, rope, &mut probe.feet).is_some() { return true; }
                }
                probe.tick(&r.world, crate::movement::Controls { wish, run: true,
                    jump: frame == launch, ..Default::default() });
                if probe.feet.z < -180. { break; }
            }
            false
        }).ok_or_else(|| anyhow::anyhow!("No running takeoff reaches the first Pandemonium rope from {:?}", r.player.feet))?
    } else { 0 };
    for tick in 0..400 {
        let can_grab = r
            .interactions
            .pandemonium
            .as_ref()
            .unwrap()
            .prompt(&r.world, r.player.eye(), r.player.uses_retail_motion())
            .is_some();
        r.use_pressed = can_grab && !r.player.uses_retail_motion();
        r.tick(crate::movement::Controls {
            wish: (target - r.player.feet.truncate()).normalize_or_zero(),
            run: true,
            jump: tick == launch,
            ..Default::default()
        })?;
        if r.interactions.pandemonium.as_ref().unwrap().controlled() {
            println!("ROPE GRABBED {:?}", r.player.feet);
            break;
        }
    }
    anyhow::ensure!(
        r.interactions.pandemonium.as_ref().unwrap().controlled(),
        "Rope not grabbed"
    );
    for _ in 0..120 {
        r.tick(crate::movement::Controls {
            rise: -1.,
            ..Default::default()
        })?;
    }
    r.use_pressed = true;
    r.tick(crate::movement::Controls::default())?;
    r.navigate(vec3(-3920., 2300., -280.))?;
    r.navigate(vec3(-4152., 2544., -280.))?;
    r.wait(10.)?;
    r.walk(vec3(-4500., 2560., -264.), false)?;
    r.walk(vec3(-5000., 2560., -240.), false)?;
    // The village starts at 80. Take the small health pickup on the bank
    // before boarding the cart, using the same walking controls as the climb.
    if r.stats.sanity() < 100. {
        r.walk(vec3(-5088., 2560., -240.), false)?;
        r.walk(vec3(-5000., 2560., -240.), false)?;
    }
    r.navigate(vec3(-5024., 2200., -160.))?;
    r.navigate(vec3(-5024., 2080., -133.))?;
    r.navigate(vec3(-5024., 1840., -92.))?;
    r.navigate(vec3(-5024., 1600., -25.))?;
    r.walk(vec3(-5024., 1368., 32.), false)?;
    r.wait(65.)?;
    println!("CART END {:?}", r.player.feet);
    anyhow::ensure!(
        r.interactions.pandemonium.as_ref().unwrap().state.rides == 1,
        "Cart did not finish"
    );
    r.walk(vec3(-3264., -560., 440.), false)?;
    r.wait(8.)?;
    r.navigate(vec3(-3378., -1040., 424.))?;
    r.walk(vec3(-3378., -1234., 448.), false)?;
    r.wait(3.)?;
    r.walk(vec3(-3412., -1036., 440.), false)?;
    for id in [598, 601, 599, 600, 602, 603, 604, 605, 606, 607, 608, 609] {
        let point = crate::interaction::vector(&r.map.entities[id]["origin"]).unwrap();
        if retail {
            r.run_to(point)?;
        } else {
            r.walk(point, false)?;
        }
    }
    for _ in 0..240 {
        if r.interactions.pandemonium.as_ref().unwrap().state.key {
            break;
        }
        r.tick(crate::movement::Controls {
            wish: (vec2(-4312., -2528.) - r.player.feet.truncate()).normalize_or_zero(),
            ..Default::default()
        })?;
    }
    r.wait(3.)?;
    println!(
        "KEY {} at {:?}",
        r.interactions.pandemonium.as_ref().unwrap().state.key,
        r.player.feet
    );
    anyhow::ensure!(
        r.interactions.pandemonium.as_ref().unwrap().state.key,
        "Key was not collected"
    );
    for id in [610, 611, 612, 613, 614, 615, 616, 617, 618, 619] {
        let point = crate::interaction::vector(&r.map.entities[id]["origin"]).unwrap();
        if retail {
            r.run_to(point)?;
        } else {
            r.walk(point, false)?;
        }
    }
    for _ in 0..600 {
        if r.teleports > 0 {
            break;
        }
        r.tick(crate::movement::Controls {
            wish: (vec2(-3674., -2276.) - r.player.feet.truncate()).normalize_or_zero(),
            ..Default::default()
        })?;
    }
    anyhow::ensure!(r.teleports == 1, "Return portal not reached");
    r.wait(3.)?;
    println!("RETURN {:?} teleports {}", r.player.feet, r.teleports);
    r.walk_xy(vec2(-3600., 1100.))?;
    // Cross the return basin on a physics-input path. The old tape waded
    // straight into a shoreline corner before it allowed the planner to steer.
    r.navigate(vec3(-3920., 2300., -280.))?;
    r.walk(vec3(-3968., 2560., -232.), false)?;
    r.walk(vec3(-3968., 2624., -232.), false)?;
    for _ in 0..600 {
        if r.interactions.pandemonium.as_ref().unwrap().state.departure {
            break;
        }
        r.tick(crate::movement::Controls {
            wish: Vec2::Y,
            ..Default::default()
        })?;
    }
    r.wait(30.)?;
    anyhow::ensure!(
        r.transition == Some(("fortress1".into(), Some("fortress1_start1".into()))),
        "Departure transition missing"
    );
    anyhow::ensure!(
        r.stats.copies(1) > 0 && r.shots > 0,
        "Route missed Cards or combat"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_strict_chain_reaches_the_fortress_within_the_slime_budget() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let (legs, arrival) = crate::campaign_route::chain(
            &mut assets, 0..2, crate::powerups::Difficulty::Normal, true, false,
        )?;
        let authored = &crate::campaign_route::LEGS[1];
        assert!(legs[1].hazard_ticks <= authored.slime);
        assert_eq!(legs[1].teleports, authored.portals);
        assert!(arrival.world.body_clear(arrival.player.feet));
        assert!(arrival.stats.copies(1) > 0);
        Ok(())
    }
}
