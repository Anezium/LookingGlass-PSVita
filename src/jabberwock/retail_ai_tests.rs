//! Lair encounter checks against the stock map and rigs (S71). They need `ALICE_BASE_DIR`
//! and use only interfaces that predate S71, so they also run on the S67 candidate.
use super::super::*;
use super::Action;

struct Fight {
    o: Encounter,
    w: World,
    p: Player,
    s: Story,
    stats: Stats,
}

impl Fight {
    fn handoff() -> Result<Option<Self>> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(None) };
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let kind = Kind::Lair;
        let map = Bsp::parse(&a.read(&format!("maps/{}.bsp", kind.map()))?)?;
        let mut o = Encounter::load(&mut a, &map, kind)?;
        let mut w = World::from_bsp(&map)?;
        let mut p = Player::spawn(&w, crate::interaction::spawn(&map, None).0).context("Blocked entry")?;
        let mut s = Story::load(&mut a, kind.map());
        for n in [kind.intro(), kind.outro()] {
            s.trigger(n);
            s.finish_sequence(n);
        }
        o.skip(&map, &mut w, &mut p, &mut s)?;
        ensure!(o.saved.phase == Phase::Fight, "no fight after the handoff");
        let mut stats = Stats::for_level(kind.map(), None);
        stats.god = true;
        Ok(Some(Self { o, w, p, s, stats }))
    }

    fn tick(&mut self, n: usize) -> Feedback {
        let mut out = Feedback::default();
        for _ in 0..n {
            out.absorb(self.o.combat(&mut Combat {
                dt: super::STEP, world: &self.w, player: &mut self.p, stats: &mut self.stats,
                story: &mut self.s, notarget: false, summon: None, threatens: &|_| false,
            }));
        }
        out
    }
}

/// Retail acquisition needs the 150-degree FOV; refreshing a held enemy does not. The
/// Lair's IDLE runs `behavior idle`, so the boss also cannot turn to find Alice.
#[test]
fn lair_boss_cannot_acquire_alice_behind_it_and_acquires_her_in_front() -> Result<()> {
    let Some(mut f) = Fight::handoff()? else { return Ok(()) };
    let to = f.p.eye() - f.o.saved.boss.at;
    let toward = to.y.atan2(to.x);
    f.o.saved.boss.yaw = toward + std::f32::consts::PI;
    f.tick(6);
    let yaw = f.o.saved.boss.yaw;
    f.tick(114);
    let boss = &f.o.saved.boss;
    assert_eq!(boss.lair_enemy_until, 0, "acquired a target behind it");
    assert_eq!(boss.action, Action::LairIdle);
    assert_eq!(boss.yaw, yaw, "turned toward Alice without an enemy");
    f.o.saved.boss.yaw = toward;
    // The next attempt is at most 1.2 s after the last failed one.
    f.tick(150);
    assert!(f.o.saved.boss.lair_enemy_until > 0, "Alice in front was not acquired");
    Ok(())
}

/// Retail's beam trace stops on the first body, so a second Jabberspawn between the
/// shooter and Alice takes the shot's place.
#[test]
fn a_jabberspawn_between_the_shooter_and_alice_stops_the_beam() -> Result<()> {
    let Some(mut f) = Fight::handoff()? else { return Ok(()) };
    let alice = f.p.feet;
    let boss = f.o.saved.boss.at;
    f.o.wave();
    f.o.saved.waves.truncate(2);
    // Line up shooter, blocker and Alice on open floor away from the boss.
    let clip = "attack_head_fire";
    let frame = crate::ant::Timing::frame(&f.o.data, "c_jabberspawn", clip);
    let mut placed = None;
    let mut rejected = Vec::new();
    'search: for (far, near) in [(360., 180.), (280., 140.), (220., 110.)] {
        for step in 0..16 {
            let angle = step as f32 * std::f32::consts::TAU / 16.;
            let away = vec3(angle.cos(), angle.sin(), 0.);
            if (alice + away * near).truncate().distance(boss.truncate()) < 200. {
                rejected.push((far, step, "boss"));
                continue;
            }
            let mut actors = [far, near].map(|d| {
                let mut a = crate::wildlife::Creature::new(crate::wildlife::Kind::Jabber,
                    alice + away * d + Vec3::Z * 8., angle + std::f32::consts::PI, 1., 1);
                a.place(&f.w);
                a
            });
            if actors.iter().any(|a| (a.feet.z - alice.z).abs() > 40.) {
                rejected.push((far, step, "floor"));
                continue;
            }
            let muzzle = actors[0].feet + Quat::from_rotation_z(actors[0].yaw)
                * crate::clockwork::Rig::tag(&f.o.data, clip, frame, "tag_beam").translation;
            let center = f.p.eye() - Vec3::Z * crate::movement::STANDING_EYE_HEIGHT
                + crate::collision::PLAYER_CENTER;
            let open = f.w.jabberspawn_beam_trace(muzzle, center);
            if open.start_solid || open.fraction < 1. {
                rejected.push((far, step, "wall"));
                continue;
            }
            let [shooter, blocker] = &mut actors;
            std::mem::swap(&mut f.o.saved.waves[0].actor, shooter);
            std::mem::swap(&mut f.o.saved.waves[1].actor, blocker);
            placed = Some(center);
            break 'search;
        }
    }
    let center = placed.with_context(|| format!("no open line on the arena floor: {rejected:?}"))?;
    for w in &mut f.o.saved.waves { w.launch = 1.5; }
    f.tick(6);
    assert_eq!(f.o.saved.waves[0].actor.phase, crate::wildlife::Phase::Wake, "shooter acquired Alice");
    f.o.saved.waves[0].actor.set(crate::wildlife::Phase::Ranged);
    f.o.saved.waves[0].actor.time = frame - 0.004;
    f.tick(1);
    let (from, to) = f.o.saved.waves[0].actor.jabber_beam.context("no release")?;
    let blocker = f.o.saved.waves[1].actor.target(0);
    assert!(from.distance(to) < from.distance(blocker.center) + 1.,
        "beam passed the nearer Jabberspawn: ends {to}, blocker {}, Alice {center}", blocker.center);
    Ok(())
}
