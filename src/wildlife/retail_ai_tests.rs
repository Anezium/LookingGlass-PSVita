//! Stock Jabberspawn state-map order, cached sight and shared state (S71).
//! Every test except the two marked `new API` uses only interfaces that predate S71.
use super::*;

struct Clips;
impl crate::ant::Timing for Clips {
    fn duration(&self, _: &str, _: &str) -> f32 { 1.5 }
    fn frame(&self, _: &str, _: &str) -> f32 { 0.04 }
    fn speed(&self, _: &str, _: &str) -> f32 { 160. }
}
impl Rig for Clips {
    fn tag(&self, _: &str, _: f32, _: &str) -> crate::skeletal::Transform {
        crate::skeletal::Transform { translation: vec3(20., 0., 45.), rotation: Quat::IDENTITY }
    }
}

fn floor() -> World {
    World::fixture(&[(vec3(-3000., -3000., -20.), vec3(3000., 3000., 0.))])
}

fn spawn(kind: Kind) -> Creature {
    Creature::new(kind, Vec3::Z * 0.1, 0., 1., 13)
}

fn run(g: &mut Creature, world: &World, eye: Vec3, steps: usize) -> Feedback {
    let mut out = Feedback::default();
    for _ in 0..steps { g.step(world, eye, &Clips, &mut out); }
    out
}

/// The generator state after `n` draws from `seed`.
fn after(seed: u32, n: usize) -> u32 {
    (0..n).fold(seed, |r, _| r.wrapping_mul(1664525).wrapping_add(1013904223))
}

/// The 16-bit value of the draw after `seed`.
fn draw(seed: u32) -> usize {
    (after(seed, 1) >> 16) as usize
}

/// The first seed whose successive draws satisfy each predicate.
fn seed(rolls: &[&dyn Fn(usize) -> bool]) -> u32 {
    (0..100_000).find(|&s| rolls.iter().enumerate().all(|(i, roll)| roll(draw(after(s, i)))))
        .expect("seed")
}

fn chance(p: f32) -> impl Fn(usize) -> bool {
    move |v| (v as f32 / 65536.) < p
}

fn fails(p: f32) -> impl Fn(usize) -> bool {
    move |v| (v as f32 / 65536.) >= p
}

/// Acquire Alice in front, then keep her `behind` until the 0.2-0.3 s sight cache has
/// sampled her outside the 220-degree FOV while the held enemy is retained.
fn retained_behind(front: Vec3, behind: Vec3) -> Creature {
    let world = floor();
    let mut g = spawn(Kind::Jabber);
    run(&mut g, &world, front, 6);
    assert_eq!(g.phase, Phase::Wake, "acquired in front");
    run(&mut g, &world, behind, 42);
    g
}

#[test]
fn run_head_fire_needs_cached_fov_sight_not_a_fresh_clear_ray() {
    let world = floor();
    let behind = vec3(-700., 0., 48.);
    let mut g = retained_behind(vec3(700., 0., 48.), behind);
    g.set(Phase::Run);
    run(&mut g, &world, behind, 3);
    // The next think is a clip end with a passing 0.5 roll, under either the old
    // `% 2 == 0` test or the stock uniform CHANCE.
    g.time = 1.499;
    g.random = seed(&[&|v| v % 2 == 0 && chance(0.5)(v)]);
    let spent = after(g.random, 1);
    run(&mut g, &world, behind, 6);
    assert_eq!(g.phase, Phase::Run, "a target 700 units behind cannot start head-fire");
    assert_eq!(g.random, spent, "the clip-end CHANCE is still drawn before CAN_SEE_ENEMY fails");
}

/// S76 case: the held enemy moves from in front of the spawn to behind it, on open ground
/// with clear LOS. GetCloseToEnemy chases the held enemy's current origin
/// (`fgamex86.dll 0x10036318`, `0x10036369-0x1003637c`, `0x100ede13-0x100ede53`), so the
/// spawn turns back, sees Alice again and attacks. Steering to the last-seen point
/// instead left it running at x=349 with no attack for 40 s.
#[test]
fn a_held_enemy_behind_the_spawn_is_chased_and_attacked_again() {
    let world = floor();
    let vision = combat::perception::Vision::new(1000., 220.);
    for (side, attacks) in [(350., &[Phase::Melee][..]), (700., &[Phase::Windup, Phase::Leap][..])] {
        let behind = vec3(-side, 0., 48.);
        let mut g = retained_behind(vec3(side, 0., 48.), behind);
        let (mut approach, mut in_view, mut attack) = (None, None, None);
        for step in 1..=4800 {
            run(&mut g, &world, behind, 1);
            if approach.is_none() && matches!(g.phase, Phase::Walk | Phase::Run) {
                approach = Some(step);
            }
            if approach.is_some() && in_view.is_none()
                && vision.in_fov(behind - g.target(0).center, g.yaw)
            {
                in_view = Some(step);
            }
            if matches!(g.phase, Phase::Windup | Phase::Ranged | Phase::Melee | Phase::Leap | Phase::Air) {
                attack = Some(step);
                break;
            }
        }
        let approach = approach.expect("Wake and Ready hand over to APPROACH");
        let seconds = |s: Option<usize>| s.map(|s| (s - approach) as f32 * DT);
        let (in_view, attack) = (seconds(in_view), seconds(attack));
        println!("S76 pursuit {side}: APPROACH at {:.3} s; Alice in the FOV {in_view:?} s and {:?} {attack:?} s \
            later at range {:.1}", approach as f32 * DT, g.phase, g.target(0).center.distance(behind));
        // From APPROACH, Alice enters the 220-degree FOV within a 70-degree turn: 0.49 s
        // at 2.5 rad/s.
        assert!(in_view.is_some_and(|t| t <= 0.5), "{side}: Alice back in the FOV {in_view:?} s after APPROACH");
        // 8 s is a generous budget for these two pinned scenarios, not a retail bound.
        // The fixed creature seed, the `Clips` rig (every clip 1.5 s, both approach
        // speeds 160 units/s) and the 0.2-0.3 s sight cache make the outcome
        // deterministic here. Another random stream can reject several clip-end
        // CHANCE rolls in a row, so no universal attack deadline follows from this.
        assert!(attack.is_some_and(|t| t <= 8.), "{side}: first attack {attack:?} s after APPROACH, {:?} at {}",
            g.phase, g.feet);
        assert!(attacks.contains(&g.phase), "{side}: {:?}", g.phase);
    }
}

#[test]
fn ready_melee_needs_cached_fov_sight_and_an_unseen_close_enemy_starts_approach() {
    let world = floor();
    let behind = vec3(-100., 0., 48.);
    let mut g = retained_behind(vec3(100., 0., 48.), behind);
    g.set(Phase::Ready);
    g.random = seed(&[&|v| v % 3 == 0 && chance(0.333)(v)]);
    let start = g.random;
    run(&mut g, &world, behind, 6);
    assert_eq!(g.phase, Phase::Walk, "READY: !ENEMY_IN_FOV selects APPROACH");
    assert_eq!(g.random, after(start, 1), "READY draws its melee CHANCE before RANGE and sight");
}

#[test]
fn ready_draws_its_melee_chance_before_the_range_check() {
    let world = floor();
    let eye = vec3(200., 0., 48.);
    let mut g = spawn(Kind::Jabber);
    run(&mut g, &world, eye, 6);
    g.set(Phase::Ready);
    let start = g.random;
    run(&mut g, &world, eye, 6);
    assert_eq!(g.phase, Phase::Walk);
    assert_eq!(g.random, after(start, 1));
}

#[test]
fn approach_draws_each_chance_exactly_when_earlier_predicates_pass() {
    let world = floor();
    // (phase, range, clip done, cached sight, draws)
    let cases = [
        // APPROACH ATTACK_RANGED: ANIM_DONE, CHANCE, !RANGE 250, CAN_SEE_ENEMY.
        (Phase::Walk, 200., true, true, 1),
        (Phase::Walk, 300., true, false, 1),
        (Phase::Walk, 300., false, true, 0),
        // ATTACK_MELEE: RANGE 130, CHANCE 0.2, CAN_SEE_ENEMY.
        (Phase::Walk, 100., false, false, 1),
        (Phase::Walk, 131., false, true, 0),
        // APPROACH_FAST ATTACK_RANGED: ANIM_DONE, CHANCE, CAN_SEE_ENEMY.
        (Phase::Run, 700., true, false, 1),
        (Phase::Run, 700., false, true, 0),
    ];
    for (phase, range, done, visible, draws) in cases {
        let mut g = spawn(Kind::Jabber);
        g.set(phase);
        // Every CHANCE fails, so only the draw count distinguishes the order.
        g.random = seed(&[&fails(0.5), &fails(0.5)]);
        let start = g.random;
        g.time = if done { 0.8 } else { 0.1 };
        g.jabber_approach(&world, Vec3::X * range, range, visible, 0.8);
        assert_eq!(g.random, after(start, draws), "{phase:?} range {range} done {done} sight {visible}");
    }
}

#[test]
fn attack_melee_draws_tail_then_claw_then_snap_chances() {
    let world = floor();
    // (rolls after the approach's 0.2 melee chance, variant, total draws)
    let tail: [&dyn Fn(usize) -> bool; 2] = [&chance(0.2), &chance(0.333)];
    let claw: [&dyn Fn(usize) -> bool; 3] = [&chance(0.2), &fails(0.333), &chance(0.666)];
    let snap: [&dyn Fn(usize) -> bool; 3] = [&chance(0.2), &fails(0.333), &fails(0.666)];
    for (rolls, variant, draws) in [(&tail[..], 0, 2), (&claw[..], 1, 3), (&snap[..], 2, 3)] {
        let mut g = spawn(Kind::Jabber);
        g.set(Phase::Walk);
        g.random = seed(rolls);
        let start = g.random;
        g.time = 0.1;
        g.jabber_approach(&world, Vec3::X * 100., 100., true, 0.8);
        assert_eq!((g.phase, g.variant, g.clip()), (Phase::Melee, variant,
            ["attack_tail", "attack_claw", "attack_snap"][variant]));
        assert_eq!(g.random, after(start, draws));
    }
}

#[test]
fn a_heavy_hit_keeps_the_running_melee_clip_and_its_damage_frame() {
    let world = floor();
    let eye = vec3(100., 0., 48.);
    let mut g = spawn(Kind::Jabber);
    run(&mut g, &world, eye, 6);
    g.variant = 0;
    g.set(Phase::Melee);
    // A draw that the old per-hit reroll would map to the claw.
    g.random = seed(&[&|v| v % 3 == 1]);
    let start = g.random;
    run(&mut g, &world, eye, 12);
    g.hit(hit(40.));
    assert_eq!((g.phase, g.variant, g.clip()), (Phase::Melee, 0, "attack_tail"));
    assert_eq!(g.random, start, "no draw without a pain or death transition");
    let f = run(&mut g, &world, eye, 48);
    assert_eq!(f.damage, 10., "tail contact on frame 10 for 10, not the claw's 20");
    // A pain transition still picks its clip.
    g.set(Phase::Ready);
    let start = g.random;
    g.hit(hit(40.));
    assert_eq!(g.phase, Phase::Pain);
    assert_eq!(g.random, after(start, 1));
}

fn hit(damage: f32) -> Hit {
    Hit { id: 0, damage, kind: DamageKind::Blunderbuss, knockback: Vec3::ZERO }
}

#[test]
fn a_woken_sleeper_returns_to_awake_idle_and_wakes_without_the_sleep_clips() {
    let world = floor();
    let eye = vec3(200., 0., 48.);
    let mut g = spawn(Kind::Sleeping);
    assert_eq!(g.clip(), "idle_sleep");
    run(&mut g, &world, eye, 6);
    assert_eq!((g.phase, g.clip()), (Phase::Wake, "idle_sleep_2_ready"));
    run(&mut g, &world, eye, 186);
    assert!(matches!(g.phase, Phase::Ready | Phase::Walk), "{:?}", g.phase);
    g.notarget = true;
    run(&mut g, &world, eye, 6);
    assert_eq!((g.phase, g.clip()), (Phase::Idle, "idle_base"), "IDLE_AWAKE, not IDLE_SLEEP");
    let mut restored: Creature = serde_json::from_slice(&serde_json::to_vec(&g).unwrap()).unwrap();
    restored.validate().unwrap();
    for g in [&mut g, &mut restored] {
        g.notarget = false;
        // Autonomous acquisition retries every 0.8-1.2 s.
        for _ in 0..150 {
            run(g, &world, eye, 1);
            if g.phase != Phase::Idle { break; }
        }
        assert_eq!((g.phase, g.clip()), (Phase::Wake, "idle_base_2_ready"));
    }
    assert_eq!(serde_json::to_value(&g).unwrap(), serde_json::to_value(&restored).unwrap());
}

/// S76 legacy follow-up: a pre-S71 save of a woken sleeper in a combat phase has no
/// `awake` field. On enemy loss it still returns to IDLE_AWAKE.
#[test]
fn a_legacy_woken_sleeper_without_the_awake_field_returns_to_awake_idle() {
    let world = floor();
    let eye = vec3(200., 0., 48.);
    let mut g = spawn(Kind::Sleeping);
    run(&mut g, &world, eye, 192);
    assert!(matches!(g.phase, Phase::Ready | Phase::Walk), "{:?}", g.phase);
    let mut legacy = serde_json::to_value(&g).unwrap();
    assert!(legacy.as_object_mut().unwrap().remove("awake").is_some());
    let mut legacy: Creature = serde_json::from_value(legacy).unwrap();
    legacy.validate().unwrap();
    legacy.notarget = true;
    run(&mut legacy, &world, eye, 6);
    assert_eq!((legacy.phase, legacy.clip()), (Phase::Idle, "idle_base"), "IDLE_AWAKE, not IDLE_SLEEP");
}

#[test]
fn the_beam_stops_on_a_retail_weapon_clip_brush_that_actor_sight_crosses() {
    // A clip brush with player, camera and weapon clip contents (0x000d0000), as on
    // jlair1, hedge3 and facade. Actor sight crosses it; the retail beam mask does not.
    let wall = (vec3(80., -100., 0.), vec3(96., 100., 200.), 0x000d_0000);
    let world = World::contents_fixture(&[
        (vec3(-3000., -3000., -20.), vec3(3000., 3000., 0.), 1), wall]);
    let eye = vec3(240., 0., 58.);
    let mut g = spawn(Kind::Jabber);
    let mut out = Feedback::default();
    // Acquire in the open: outside the actor query scope, sight would meet the player clip.
    for _ in 0..6 { g.step(&floor(), eye, &BeamClips, &mut out); }
    assert_eq!(g.phase, Phase::Wake);
    g.set(Phase::Ranged);
    for _ in 0..6 { g.step(&world, eye, &BeamClips, &mut out); }
    let (from, to) = g.jabber_beam.expect("released");
    assert_eq!(out.damage, 0., "the clip shields Alice");
    assert!((to.x - 80.).abs() < 0.05 && from.x < 80., "beam ends on the clip face: {to}");
}

struct BeamClips;
impl crate::ant::Timing for BeamClips {
    fn duration(&self, _: &str, _: &str) -> f32 { 0.8 }
    fn frame(&self, _: &str, _: &str) -> f32 { 0.05 }
    fn speed(&self, _: &str, _: &str) -> f32 { 0. }
}
impl Rig for BeamClips {
    fn tag(&self, _: &str, _: f32, _: &str) -> crate::skeletal::Transform {
        crate::skeletal::Transform { translation: vec3(20., 0., 45.), rotation: Quat::IDENTITY }
    }
}

/// New API: other actor hulls reach the release through `step_with_bodies`.
#[test]
fn the_beam_stops_on_the_first_actor_hull_and_only_damages_alice_or_the_summon() {
    let world = floor();
    let eye = vec3(240., 0., 58.);
    let shoot = |bodies: &[Target], own| {
        let mut g = spawn(Kind::Jabber);
        let mut out = Feedback::default();
        for _ in 0..6 { g.step(&world, eye, &BeamClips, &mut out); }
        g.set(Phase::Ranged);
        for _ in 0..6 {
            g.step_with_bodies(&world, eye, &BeamClips, Difficulty::Normal, bodies, own, &mut out);
        }
        (out, g.jabber_beam.unwrap().1)
    };
    let between = Target { id: 7, center: vec3(130., 0., 40.), half: vec3(20., 20., 40.) };
    let (out, end) = shoot(&[between], None);
    assert_eq!((out.damage, out.actor_hits.len()), (0., 0));
    assert!((end.x - 110.).abs() < 0.01, "stops on the nearer hull: {end}");
    let (out, end) = shoot(&[between], Some(7));
    assert_eq!(out.damage, 5., "the shooter's own entry is skipped");
    assert!(end.x > 220.);
    let aside = Target { center: vec3(130., 200., 40.), ..between };
    assert_eq!(shoot(&[aside], None).0.damage, 5.);
}
