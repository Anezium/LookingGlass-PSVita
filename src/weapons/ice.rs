//! Continuous Ice Wand contacts, temporary walls and the underwater ice shell.
use crate::{
    assets::Assets,
    combat::{self, Context, Hit, Target},
    skeletal::Transform,
};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};

pub(crate) type Occupants<'a> = dyn Fn(Option<Target>) -> Vec<crate::collision::BodyObstacle> + 'a;

pub(crate) const WALL_BASE: usize = 800_000_000;
pub(super) const FIRE: &str = "sound/weapon/icewand/icewand_fire.wav";
pub(super) const WALL_FIRE: &str = "sound/weapon/icewand/icewand_fire2.wav";
pub(super) const FREEZE: &str = "sound/character/shared/freeze_death.wav";
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Wall {
    pub id: u32,
    pub origin: Vec3,
    pub yaw: f32,
    pub age: f64,
    pub health: f32,
    pub melt_at: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::World;
    #[test]
    fn alice_stands_and_jumps_on_rising_wall_and_falls_at_melt() {
        use crate::{collision::{BodyRule, SupportKey}, movement::{Controls, FixedClock, Player}};
        let mut world = World::fixture(&[(vec3(-100., -100., -20.), vec3(100., 100., 0.))]);
        world.set_body_rule(BodyRule { solid: true, tops: true });
        let data = Data { idle: 0.25, rise: 1., death: 1. };
        let mut s = State::default();
        s.walls.push(Wall { id: 0, origin: Vec3::ZERO, yaw: 0., age: 0.5, health: 100., melt_at: None });
        let feet = Vec3::Z * (118. + crate::collision::SKIN);
        let mut p = Player::legacy(feet);
        let mut clock = FixedClock::default();
        for dt in [0., 1.] {
            s.advance(dt, false, &data);
            world.set_weapon_obstacles(s.targets());
            let to = feet - Vec3::Z * 0.25;
            let contact = world.body_trace(feet, to);
            assert_eq!(world.body_support(feet, to, contact), Some(SupportKey::Weapon(WALL_BASE)));
            clock.advance(1. / 120., &world, &mut p, Controls::default());
            assert!(p.grounded);
        }
        let inside = Vec3::Z * crate::collision::SKIN;
        let outside = inside + Vec3::X * 80.;
        assert!(world.body_trace(inside, outside).start_solid);
        assert!(world.body_trace(outside, inside).fraction < 1.);
        clock.advance(1. / 120., &world, &mut p, Controls { jump: true, ..Default::default() });
        assert!(p.feet.z > feet.z && !p.grounded);
        p = Player::legacy(feet);
        s.advance(9.8, false, &data);
        assert!(s.targets().is_empty() && s.walls.len() == 1, "melt animation is still present");
        world.set_weapon_obstacles(s.targets());
        clock.advance(1. / 30., &world, &mut p, Controls::default());
        assert!(p.feet.z < feet.z && !p.grounded);
    }

    #[test]
    fn s8_fix_placement_rejects_muzzle_and_down_probe_overlaps() {
        let mut world = World::fixture(&[(vec3(-300., -100., -20.), vec3(300., 100., 0.))]);
        world.set_body_rule(crate::collision::BodyRule { solid: true, tops: true });
        let muzzle = vec3(0., 0., 55.);
        // Clear placement otherwise succeeds 64 units ahead.
        let place = |world: &World, from: Vec3, aim| {
            State::default().place(&Context { world, targets: &[] }, vec3(-125., 0., 55.), from, aim)
        };
        assert!(place(&world, muzzle, Vec3::X).is_some());
        world.set_weapon_obstacles(vec![Target {
            id: WALL_BASE, center: Vec3::Z * 59., half: vec3(24., 24., 59.),
        }]);
        assert!(place(&world, muzzle, Vec3::X).is_none(), "muzzle may not exit existing ice to place a wall");
        // Approach from above and stop inside the top. The downward probe must still see start-solid.
        let from = vec3(64., 0., 119.);
        let to = vec3(0., 0., 119.);
        let floor = world.sweep(to, to - Vec3::Z * 96., Vec3::splat(8.));
        assert!(floor.start_solid, "the placement floor probe starts inside ice");
        assert!(place(&world, from, -Vec3::X).is_none());
    }

    #[test]
    fn s8_fix_wall_fit_checks_published_actor_and_alice_before_spawning() {
        use crate::collision::{BodyObstacle, BodyRule};
        let mut world = World::fixture(&[(vec3(-300., -100., -20.), vec3(300., 100., 0.))]);
        world.set_body_rule(BodyRule { solid: true, tops: true });
        let muzzle = vec3(0., 0., 55.);
        let away = vec3(-64., 0., crate::movement::STANDING_EYE_HEIGHT);
        let full_hull_only = BodyObstacle {
            id: 7, min: vec3(54., 20., 0.), max: vec3(74., 40., 80.),
        };
        // Its feet overlap the wall top; the old eye-derived box started 10u higher.
        let above_wall = vec3(64., 0., 113. + crate::movement::STANDING_EYE_HEIGHT);
        let mut state = State::default();
        let mut stats = crate::inventory::Stats::weapon_preview();
        // Leave the damage target list empty to exercise actual published bodies.
        world.set_actor_bodies([full_hull_only]);
        let try_place = |world: &World, state: &mut State, eye, stats: &mut crate::inventory::Stats| {
            state.place_funded(&Context { world, targets: &[] }, eye, muzzle, Vec3::X, Some(stats), None)
        };
        assert!(try_place(&world, &mut state, away, &mut stats).is_none());
        world.sync_actor_body(full_hull_only.id, None);
        assert!(try_place(&world, &mut state, above_wall, &mut stats).is_none());
        let fence = crate::collision::Collider::box_bounds(vec3(54., 20., 0.), vec3(74., 40., 80.));
        world.set_actor_fences(vec![fence]);
        assert!(try_place(&world, &mut state, away, &mut stats).is_none(), "retail placement includes monster clips");
        assert!(state.walls.is_empty());
        assert_eq!(state.next_id, 0);
        assert_eq!(stats.will(), 100.);
        world.set_actor_fences(vec![]);
        assert!(try_place(&world, &mut state, away, &mut stats).is_some());
        assert_eq!(state.walls.len(), 1);
        assert_eq!(stats.will(), 90.);
    }

    #[test]
    fn s8_fix_placement_uses_visit_occupancy_without_a_movement_or_damage_target() {
        use crate::collision::{BodyObstacle, BodyRule};
        let mut world = World::fixture(&[(vec3(-300., -100., -20.), vec3(300., 100., 0.))]);
        let feet = vec3(-64., 0., 0.);
        let eye = feet + Vec3::Z * crate::movement::STANDING_EYE_HEIGHT;
        let muzzle = vec3(0., 0., 55.);
        let pawn = BodyObstacle { id: 7, min: vec3(54., 20., 0.), max: vec3(74., 40., 80.) };
        let occupied = |_| vec![BodyObstacle::alice(feet), pawn];
        let place = |world: &World, state: &mut State, stats: &mut crate::inventory::Stats| {
            state.place_funded(
                &Context { world, targets: &[] }, eye, muzzle, Vec3::X, Some(stats),
                Some((&occupied, None)),
            )
        };

        // Feature off still allows the prior shot. With S8 on there is no body
        // in either of the older publications, only in the visit's fit query.
        world.set_body_rule(BodyRule { solid: false, tops: true });
        assert!(place(&world, &mut State::default(), &mut crate::inventory::Stats::weapon_preview()).is_some());
        world.set_body_rule(BodyRule { solid: true, tops: true });
        let mut state = State::default();
        let mut stats = crate::inventory::Stats::weapon_preview();
        assert!(place(&world, &mut state, &mut stats).is_none());
        assert_eq!(state.next_id, 0);
        assert_eq!(stats.will(), 100.);
    }

    #[test]
    fn dry_ice_sweep_can_hit_the_terminal_wall_entity_not_alice() {
        let mut world = World::fixture(&[]);
        let ice = Target { id: WALL_BASE, center: Vec3::X * 100., half: Vec3::splat(8.) };
        let alice = Target { id: crate::dice::ALICE, center: Vec3::ZERO, half: Vec3::splat(12.) };
        world.set_weapon_obstacles(vec![ice]);
        let targets = [alice, ice];
        let ctx = Context { world: &world, targets: &targets };
        let (hit, sound) = State::default().primary(&ctx, Vec3::ZERO, Vec3::X);
        assert_eq!(hit.unwrap().id, WALL_BASE);
        assert!(sound.is_some());
    }

    #[test]
    fn stream_has_range_falloff_and_no_penetration() {
        let target = Target {
            id: 1,
            center: vec3(200., 0., 50.),
            half: Vec3::splat(5.),
        };
        for blocked in [false, true] {
            let world = World::fixture(&if blocked {
                vec![(vec3(90., -100., -100.), vec3(100., 100., 200.))]
            } else {
                vec![]
            });
            let mut state = State::default();
            let (hit, _) = state.primary(
                &Context {
                    world: &world,
                    targets: &[target],
                },
                vec3(0., 0., 50.),
                Vec3::X,
            );
            assert_eq!(hit.is_none(), blocked);
            if let Some(hit) = hit {
                assert!((hit.damage - 2.75).abs() < 0.001);
                assert_eq!(hit.kind, combat::DamageKind::Ice);
            }
        }
    }
    #[test]
    fn walls_block_actors_can_be_destroyed_and_expire_across_saves() {
        let mut world = World::fixture(&[(vec3(-1000., -1000., -20.), vec3(1000., 1000., 0.))]);
        let mut state = State::default();
        assert!(state
            .place(
                &Context {
                    world: &world,
                    targets: &[]
                },
                vec3(0., 0., 48.),
                vec3(30., 0., 45.),
                Vec3::X
            )
            .is_some());
        world.set_weapon_obstacles(state.targets());
        assert!(
            world
                .sweep(vec3(0., 0., 48.), vec3(150., 0., 48.), Vec3::splat(15.))
                .fraction
                < 1.
        );
        let target = state.targets()[0];
        let behind = Target {
            id: 5,
            center: vec3(250., 0., 50.),
            half: Vec3::splat(10.),
        };
        assert!(combat::contact(
            &Context {
                world: &world,
                targets: &[behind]
            },
            vec3(0., 0., 50.),
            behind.center,
            1.
        )
        .is_none());
        assert_eq!(
            combat::contact(
                &Context {
                    world: &world,
                    targets: &[target, behind]
                },
                vec3(0., 0., 50.),
                behind.center,
                1.
            )
            .unwrap()
            .0,
            target.id
        );
        let h = Hit {
            id: target.id,
            damage: 100.,
            kind: combat::DamageKind::Ice,
            knockback: Vec3::ZERO,
        };
        assert!(!state.hit(h));
        assert_eq!(state.walls[0].health, 100.);
        assert!(state.hit(Hit {
            kind: combat::DamageKind::Knife,
            ..h
        }));
        assert!(state.targets().is_empty());
        let data = Data {
            idle: 0.1,
            rise: 1.,
            death: 1.,
        };
        state = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        state.validate().unwrap();
        state.advance(1.01, false, &data);
        assert!(state.walls.is_empty());
        world.set_weapon_obstacles(vec![]);
        state
            .place(
                &Context {
                    world: &world,
                    targets: &[],
                },
                vec3(0., 0., 48.),
                vec3(30., 0., 45.),
                Vec3::X,
            )
            .unwrap();
        state.advance(20., true, &data);
        assert_eq!(state.walls[0].age, 0.);
        state.advance(11., false, &data);
        assert_eq!(state.targets().len(), 1);
        state.advance(0.11, false, &data);
        assert!(state.targets().is_empty());
        state.advance(1., false, &data);
        assert!(state.walls.is_empty());
    }
    #[test]
    fn wall_uses_full_pitch_and_rejects_an_obstructed_probe_before_debit() {
        let world = World::fixture(&[(vec3(-1000., -1000., -20.), vec3(1000., 1000., 0.))]);
        for pitch in [-0.24_f32, -0.35, -0.8, -1.3] {
            let mut state = State::default();
            let mut stats = crate::inventory::Stats::weapon_preview();
            let origin = state
                .place_funded(
                    &Context {
                        world: &world,
                        targets: &[],
                    },
                    vec3(0., 0., 48.),
                    vec3(30., 0., 35.),
                    vec3(pitch.cos(), 0., pitch.sin()),
                    Some(&mut stats),
                    None,
                );
            if pitch >= -0.35 {
                let origin = origin.unwrap();
                assert!((origin.x - (30. + 64. * pitch.cos())).abs() < 0.001);
                assert!(origin.z >= 0. && origin.z < 0.2);
                assert_eq!(stats.will(), 90.);
            } else {
                assert!(origin.is_none());
                assert_eq!(stats.will(), 100.);
            }
        }
    }
    #[test]
    fn narrow_wall_probe_does_not_replace_the_final_actor_fit() {
        let world = World::fixture(&[
            (vec3(-1000., -1000., -20.), vec3(1000., 1000., 0.)),
            (vec3(105., -1000., 0.), vec3(1000., 1000., 6.)),
        ]);
        let mut state = State::default();
        let origin = state
            .place(
                &Context {
                    world: &world,
                    targets: &[],
                },
                vec3(0., 0., 48.),
                vec3(30., 0., 45.),
                Vec3::X,
            );
        assert!(origin.is_none());
        assert!(state.targets().is_empty());
    }
    #[test]
    fn peripheral_contact_needs_the_damage_sweep_not_the_centre_ray() {
        let world = World::fixture(&[]);
        let target = Target { id: 1, center: vec3(200., 18., 40.), half: Vec3::splat(4.) };
        let ctx = Context { world: &world, targets: &[target] };
        let muzzle = Vec3::Z * 40.;
        assert!(combat::contact(&ctx, muzzle, muzzle + Vec3::X * 400., 0.).is_none());
        let (hit, sound) = State::default().primary(&ctx, muzzle, Vec3::X);
        assert_eq!(hit.unwrap().id, 1);
        assert!(sound.unwrap().0.ends_with("flesh1.wav"));
        let wall = World::fixture(&[(vec3(100., 12., 0.), vec3(110., 50., 100.))]);
        let (hit, sound) = State::default().primary(&Context { world: &wall, targets: &[] }, muzzle, Vec3::X);
        assert!(hit.is_none() && sound.is_none(), "surface callback must use the centre ray");
    }
    #[test]
    fn wall_rejects_overlapping_actor_and_ceiling_and_long_session_saves_work() {
        for ceiling in [false, true] {
            let mut hulls = vec![(vec3(-1000., -1000., -20.), vec3(1000., 1000., 0.))];
            if ceiling {
                hulls.push((vec3(50., -100., 80.), vec3(180., 100., 90.)));
            }
            let world = World::fixture(&hulls);
            let actor = Target {
                id: 4,
                center: vec3(94., 0., 45.),
                half: Vec3::splat(15.),
            };
            let mut state = State::default();
            assert!(state
                .place(
                    &Context {
                        world: &world,
                        targets: if ceiling {
                            &[]
                        } else {
                            std::slice::from_ref(&actor)
                        }
                    },
                    vec3(0., 0., 48.),
                    vec3(30., 0., 45.),
                    Vec3::X
                )
                .is_none());
            state.clock = 3600.123456;
            state.pulse(
                Transform {
                    translation: Vec3::ZERO,
                    rotation: Quat::IDENTITY,
                },
                false,
            );
            state.validate().unwrap();
        }
    }
    #[test]
    fn water_shell_locks_and_releases_once_after_restore() {
        let mut state = State::default();
        let data = Data {
            idle: 0.1,
            rise: 1.,
            death: 1.,
        };
        assert!(state.underwater(Vec3::ZERO, Vec3::X));
        assert!(!state.underwater(Vec3::ZERO, Vec3::X));
        assert!(!state.locked());
        assert_eq!(state.advance(0.66, false, &data).len(), 1);
        assert!(state.locked());
        state = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        state.validate().unwrap();
        assert!(state.advance(6.8, false, &data).is_empty());
        assert!(state.locked());
        assert_eq!(state.advance(0.05, false, &data).len(), 1);
        assert!(!state.locked());
        state.advance(4., false, &data);
        assert!(state.shell.is_none());
    }
}
impl Wall {
    pub fn target(&self) -> Target {
        Target {
            id: WALL_BASE + self.id as usize,
            // setsize supplies world bounds; the 1.8 model scale applies only
            // to the TAN artwork (whose standing height is about 124 units).
            center: self.origin + Vec3::Z * 59.,
            half: vec3(24., 24., 59.),
        }
    }
    pub fn pose(&self) -> Transform {
        Transform {
            translation: self.origin,
            rotation: Quat::from_rotation_z(self.yaw),
        }
    }
}
pub(super) struct Data {
    pub idle: f64,
    pub rise: f64,
    pub death: f64,
}
impl Data {
    pub fn load(assets: &mut Assets) -> Result<Self> {
        let duration = |a: &mut Assets, clip: &str| -> Result<f64> {
            let (_, m) = super::read_model_clip(a, "fx_icewall", Some(clip))?;
            Ok(m.surfaces[0].frames.len() as f64 * m.frame_time as f64)
        };
        Ok(Self {
            idle: duration(assets, "aidle")?,
            rise: duration(assets, "rise")?,
            death: duration(assets, "death")?,
        })
    }
    pub fn stage(&self, wall: &Wall) -> (usize, f32, bool) {
        if let Some(at) = wall.melt_at {
            (3, (wall.age - at) as f32, false)
        } else if wall.age < self.idle {
            (0, wall.age as f32, false)
        } else if wall.age < self.idle + self.rise {
            (1, (wall.age - self.idle) as f32, false)
        } else {
            (2, (wall.age - self.idle - self.rise) as f32, true)
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Shell {
    pub origin: Vec3,
    pub age: f64,
    pub yaw: f32,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct State {
    pub walls: Vec<Wall>,
    pub shell: Option<Shell>,
    pub clock: f64,
    pub trail: super::trail::Trail,
    /// Intervals of actual paid stream emission or alternate startup.
    pub pulses: Vec<(f64, f64, bool)>,
    next_id: u32,
    sound_at: f64,
}
impl State {
    pub fn validate(&self) -> Result<()> {
        let mut ids = std::collections::BTreeSet::new();
        ensure!(
            self.clock.is_finite()
                && self.clock >= 0.
                && self.sound_at.is_finite()
                && self.trail.valid(self.clock)
                && self.walls.len() <= 32
                && self.pulses.len() <= 200
                && self.pulses.iter().all(|&(a, b, _)| a.is_finite()
                    && b.is_finite()
                    && a >= 0.
                    && a <= b
                    && b <= self.clock + 1.1)
                && self.walls.iter().all(|w| ids.insert(w.id)
                    && w.origin.is_finite()
                    && w.yaw.is_finite()
                    && (0. ..=120.).contains(&w.age)
                    && (0. ..=100.).contains(&w.health)
                    && w.melt_at
                        .is_none_or(|a| a.is_finite() && a >= 0. && a <= w.age))
                && self.shell.as_ref().is_none_or(|s| s.origin.is_finite()
                    && s.yaw.is_finite()
                    && (0. ..=11.).contains(&s.age)),
            "Invalid saved Ice Wand state"
        );
        Ok(())
    }
    pub fn locked(&self) -> bool {
        self.shell
            .as_ref()
            .is_some_and(|s| s.age >= 0.65 && s.age < 7.5)
    }
    pub fn underwater(&mut self, origin: Vec3, aim: Vec3) -> bool {
        if self.shell.is_some() {
            return false;
        }
        self.shell = Some(Shell {
            origin,
            age: 0.,
            yaw: aim.y.atan2(aim.x),
        });
        true
    }
    pub fn pulse(&mut self, pose: Transform, alternate: bool) {
        self.trail.record(self.clock as f32, pose);
        let until = self.clock + if alternate { 1.05 } else { 0.05 };
        if let Some(last) = self
            .pulses
            .last_mut()
            .filter(|p| p.2 == alternate && p.1 + 0.00001 >= self.clock)
        {
            last.1 = until;
        } else {
            self.pulses.push((self.clock, until, alternate));
        }
    }
    pub fn flowing(&self, at: f32, alternate: bool) -> bool {
        self.pulses
            .iter()
            .any(|&(a, b, alt)| alt == alternate && at as f64 + 1e-6 >= a && (at as f64) < b)
    }
    pub fn stop(&mut self) {
        for p in &mut self.pulses {
            p.1 = p.1.min(self.clock);
        }
    }
    pub fn primary(
        &mut self,
        ctx: &Context<'_>,
        origin: Vec3,
        aim: Vec3,
    ) -> (Option<Hit>, Option<(&'static str, Vec3)>) {
        let aim = aim.normalize_or_zero();
        let end = origin + aim * 400.;
        let ray = ctx.world.sweep(origin, end, Vec3::ZERO);
        if ray.start_solid {
            return (None, None);
        }
        let hit = super::projectile::contact_except(
            ctx, origin, end, Vec3::splat(15.), Some(crate::dice::ALICE),
        );
        let damage = hit.map(|(id, f)| Hit {
            id,
            damage: 5. * (1. - f),
            kind: combat::DamageKind::Ice,
            knockback: aim * 5.,
        });
        let sound = if (hit.is_some() || ray.fraction < 1.) && self.clock + 1e-8 >= self.sound_at {
            self.sound_at = self.clock + 0.15;
            Some((
                if hit.is_some() {
                    "sound/weapon/icewand/icewand_flesh1.wav"
                } else {
                    "sound/weapon/icewand/icewand_world1.wav"
                },
                origin.lerp(end, hit.map_or(ray.fraction, |(_, f)| f)),
            ))
        } else {
            None
        };
        (damage, sound)
    }
    pub fn place_funded(
        &mut self,
        ctx: &Context<'_>,
        eye: Vec3,
        muzzle: Vec3,
        aim: Vec3,
        wallet: Option<&mut crate::inventory::Stats>,
        occupants: Option<(&Occupants<'_>, Option<Target>)>,
    ) -> Option<Vec3> {
        if wallet.as_ref().is_some_and(|s| !s.alive() || (!s.god && s.will() < 10.)) {
            return None;
        }
        let origin = self.place_checked(ctx, eye, muzzle, aim, occupants)?;
        if let Some(wallet) = wallet {
            let paid = wallet.spend_will(10.);
            debug_assert!(paid);
        }
        Some(origin)
    }
    #[cfg(test)]
    fn place(&mut self, ctx: &Context<'_>, eye: Vec3, muzzle: Vec3, aim: Vec3) -> Option<Vec3> {
        self.place_checked(ctx, eye, muzzle, aim, None)
    }

    fn place_checked(
        &mut self,
        ctx: &Context<'_>,
        eye: Vec3,
        muzzle: Vec3,
        aim: Vec3,
        occupants: Option<(&Occupants<'_>, Option<Target>)>,
    ) -> Option<Vec3> {
        use crate::collision::BodyObstacle;
        if self.walls.len() >= 32 {
            return None;
        }
        let aim = aim.try_normalize()?;
        let end = muzzle + aim * 64.;
        let clearance = ctx.world.sweep(muzzle, end, Vec3::splat(8.));
        if clearance.start_solid || clearance.fraction < 1. {
            return None;
        }
        // The narrow placement probe and the final wall hull are distinct.
        let floor = ctx
            .world
            .sweep(end, end - Vec3::Z * 96., Vec3::splat(8.));
        if floor.start_solid || floor.fraction >= 1. {
            return None;
        }
        let origin = end - Vec3::Z * (96. * floor.fraction + 8. - 0.05);
        let wall = Wall {
            id: self.next_id,
            origin,
            yaw: aim.y.atan2(aim.x),
            age: 0.,
            health: 100.,
            melt_at: None,
        };
        let t = wall.target();
        // Check the final wall hull, not the narrow aim probe.
        if !ctx.world.ice_wall_clear(t.center, t.half, eye) {
            return None;
        }
        let wall_bounds = BodyObstacle::from_target(t);
        let occupied = match occupants.filter(|_| ctx.world.solid_actor_bodies()) {
            Some((visit, summon)) => visit(summon).into_iter().any(|body| wall_bounds.penetrates(body)),
            None => {
                // Preserve key-off behavior. A standalone S8 weapon preview
                // can also exercise movement bodies without an installed visit.
                ctx.targets.iter()
                    .any(|a| (a.center - t.center).abs().cmplt(a.half + t.half).all())
                    || (ctx.world.solid_actor_bodies()
                        && (wall_bounds.penetrates(BodyObstacle::alice(
                            eye - Vec3::Z * crate::movement::STANDING_EYE_HEIGHT,
                        )) || ctx.world.published_body_overlaps(wall_bounds)))
            }
        };
        if occupied {
            return None;
        }
        self.next_id = self.next_id.wrapping_add(1);
        self.walls.push(wall);
        Some(origin)
    }
    pub fn hit(&mut self, hit: Hit) -> bool {
        let Some(w) = self
            .walls
            .iter_mut()
            .find(|w| w.id as usize + WALL_BASE == hit.id)
        else {
            return false;
        };
        if hit.kind != combat::DamageKind::Ice
            && hit.damage.is_finite()
            && hit.damage > 0.
            && w.melt_at.is_none()
        {
            w.health = (w.health - hit.damage).max(0.);
            if w.health == 0. {
                w.melt_at = Some(w.age);
                return true;
            }
        }
        false
    }
    pub fn targets(&self) -> Vec<Target> {
        self.walls
            .iter()
            .filter(|w| w.melt_at.is_none())
            .map(Wall::target)
            .collect()
    }

    pub(super) fn remove_saved_overlaps(&mut self, bodies: &[crate::collision::BodyObstacle]) {
        use crate::collision::BodyObstacle;
        // A melting wall is only a visual. Leave it and all nonintersecting walls untouched.
        self.walls.retain(|wall| {
            if wall.melt_at.is_some() {
                return true;
            }
            let bounds = BodyObstacle::from_target(wall.target());
            if let Some(body) = bodies.iter().find(|body| bounds.penetrates(**body)) {
                eprintln!("[lg/save] removed overlapping Ice Wand wall {} (occupant {})", bounds.id, body.id);
                false
            } else {
                true
            }
        });
    }
    #[cfg(test)]
    pub fn advance(&mut self, dt: f32, frozen: bool, data: &Data) -> Vec<(&'static str, Vec3)> {
        self.advance_clocks(dt, if frozen { 0. } else { dt }, data)
    }
    pub fn advance_clocks(
        &mut self,
        dt: f32,
        world_dt: f32,
        data: &Data,
    ) -> Vec<(&'static str, Vec3)> {
        let mut sounds = vec![];
        self.clock += dt as f64;
        self.pulses.retain(|p| p.1 > self.clock - 5.1);
        for w in &mut self.walls {
            let old = w.age;
            w.age += world_dt.clamp(0., dt) as f64;
            if old < data.idle && w.age >= data.idle {
                sounds.push(("sound/weapon/icewand/icewand_icewall.wav", w.origin));
            }
            if w.melt_at.is_none() && w.age >= data.idle + data.rise + 10. {
                w.melt_at = Some(data.idle + data.rise + 10.);
                w.health = 0.;
                sounds.push(("sound/weapon/icewand/icewand_icewall_death.wav", w.origin));
            }
        }
        self.walls
            .retain(|w| w.melt_at.is_none_or(|at| w.age < at + data.death));
        if let Some(s) = &mut self.shell {
            let old = s.age;
            s.age += dt as f64;
            if old < 0.65 && s.age >= 0.65 {
                sounds.push((FREEZE, s.origin));
            }
            if old < 7.5 && s.age >= 7.5 {
                sounds.push(("sound/character/shared/unfreeze.wav", s.origin));
            }
            if s.age >= 11. {
                self.shell = None;
            }
        }
        sounds
    }
}

/// Owned per-effect render values, without simulation owner or graphics resources.
#[derive(Default)]
pub(super) struct RenderInput {
    pub(super) walls: Vec<Wall>,
    pub(super) shell: Option<Shell>,
    pub(super) clock: f64,
    pub(super) trail: super::trail::Trail,
    pub(super) pulses: Vec<(f64, f64, bool)>,
}
pub(super) struct RenderView<'a> {
    pub(super) walls: &'a [Wall],
    pub(super) shell: &'a Option<Shell>,
    pub(super) clock: f64,
    pub(super) trail: &'a super::trail::Trail,
    pub(super) pulses: &'a [(f64, f64, bool)],
}
impl RenderView<'_> { pub(super) fn flowing(&self, at:f32, alternate:bool)->bool { self.pulses.iter().any(|&(a,b,alt)|alt==alternate && at as f64+1e-6>=a && (at as f64)<b) } }
impl RenderInput {
    pub(super) fn records(&self)->usize { self.walls.len()+self.pulses.len() }
    pub(super) fn heap_bytes(&self)->usize { self.walls.len()*std::mem::size_of::<Wall>() + self.pulses.len()*std::mem::size_of::<(f64,f64,bool)>() + self.trail.bytes() }
    pub(super) fn view(&self) -> RenderView<'_> { RenderView {walls: &self.walls,shell: &self.shell,clock: self.clock,trail: &self.trail,pulses: &self.pulses} }
}
impl State {
    pub(super) fn render_records(&self)->usize { self.walls.len()+self.pulses.len() }
    pub(super) fn render_view(&self) -> RenderView<'_> { RenderView {walls: &self.walls,shell: &self.shell,clock: self.clock,trail: &self.trail,pulses: &self.pulses} }
    pub(super) fn extract_render(&self, out:&mut RenderInput) {
        out.walls.clone_from(&self.walls);
        out.shell.clone_from(&self.shell);
        out.clock=self.clock;
        out.trail.clone_from(&self.trail);
        out.pulses.clone_from(&self.pulses);
    }
}
