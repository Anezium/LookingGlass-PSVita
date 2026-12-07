//! Eye Staff and cannon simulation. Values are observations of the local TIKIs
//! and native class events; no original code is executed by this implementation.
use super::{blast, trail::Trail};
use crate::{
    combat::{self, Context, Hit, Target},
    inventory::Stats,
    skeletal::Transform,
};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};

pub(super) const CHARGE: &str = "sound/weapon/staff/charge1.wav";
pub(super) const BEAM: &str = "sound/weapon/staff/beam_loop.wav";
pub(super) const OFF: &str = "sound/weapon/staff/charge_off.wav";
pub(super) const LIFT: &str = "sound/weapon/staff/liftoff.wav";
pub(super) const EXPLODE: &str = "sound/weapon/staff/explode1.wav";
pub(super) const BUSS: &str = "sound/weapon/blunderbuss/bb_fire.wav";
pub(super) const BUSS_LOOP: &str = "sound/weapon/blunderbuss/bb_loop.wav";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Kind {
    Spiral,
    Comet,
    Cannon,
}
impl Kind {
    /// The projectile TIKI, the owner of this shot's `impactmarkshader`.
    pub(super) fn tiki(self) -> &'static str {
        match self {
            Self::Spiral => "fx_eyestaff_spiral",
            Self::Comet => "prj_eyestaff_comet",
            Self::Cannon => "prj_blunderbuss",
        }
    }
    /// The `earthquake` its `explosionmodel` calls on spawn: `fx_blunderboom_wall`
    /// `0 earthquake 1 0.5 2000 1`, `fx_eyestaff_splode` `0 earthquake 0.25 0.5 2000 1`.
    pub(super) fn explosion_quake(self) -> (&'static str, crate::camera::scene::Earthquake) {
        use crate::camera::scene::Earthquake;
        match self {
            Self::Cannon => ("fx_blunderboom_wall", Earthquake::new(1., 0.5, Some(2000.), true)),
            Self::Spiral | Self::Comet => {
                ("fx_eyestaff_splode", Earthquake::new(0.25, 0.5, Some(2000.), true))
            }
        }
    }
    /// D21: `fx_eyestaff_spiral` (`ignore_deadtime 0`), `prj_eyestaff_comet`
    /// and `prj_blunderbuss` all opt out of the Deadtime shift.
    pub(super) fn deadtime(self) -> crate::powerups::Deadtime {
        match self {
            Self::Spiral | Self::Comet | Self::Cannon => crate::powerups::Deadtime::Exempt,
        }
    }
}
#[derive(Serialize, Deserialize)]
pub(super) struct Shot {
    pub id: u32,
    pub kind: Kind,
    pub position: Vec3,
    pub velocity: Vec3,
    pub age: f64,
    pub trail: Trail,
}
impl Shot {
    fn valid(&self) -> bool {
        self.position.is_finite()
            && self.velocity.is_finite()
            && (self.velocity.length()
                - if self.kind == Kind::Cannon {
                    2500.
                } else {
                    1000.
                })
            .abs()
                < 1.
            && (0. ..=self.life()).contains(&self.age)
            && self.trail.valid(self.age)
    }
    pub fn pose(&self) -> Transform {
        Transform {
            translation: self.position,
            rotation: Quat::from_rotation_arc(Vec3::X, self.velocity.normalize_or_zero())
                * Quat::from_rotation_x(
                    self.age as f32
                        * match self.kind {
                            Kind::Cannon => {
                                let seed = self.id.wrapping_mul(214013).wrapping_add(2531011);
                                ((((seed >> 16) & 32767) as f32 / 16384. - 1.) * 200.).to_radians()
                            }
                            Kind::Spiral => 1100_f32.to_radians(),
                            Kind::Comet => 0.,
                        },
                ),
        }
    }
    fn life(&self) -> f64 {
        if self.kind == Kind::Cannon {
            5.
        } else {
            2.5
        }
    }
}
#[derive(Serialize, Deserialize)]
pub(super) struct Charge {
    pub id: u32,
    pub alternate: bool,
    pub age: f64,
    pub tick: u32,
    pub pose: Transform,
    pub end: Vec3,
    pub trail: Trail,
    pub ground: Vec3,
    #[serde(default)]
    armed: Option<bool>,
    #[serde(default)]
    muzzle: Option<Transform>,
}
impl Charge {
    fn armed(&self) -> bool {
        self.armed.unwrap_or(!self.alternate && self.tick > 0)
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Volley {
    pub id: u32,
    pub origin: Vec3,
    pub duration: f64,
    pub age: f64,
    pub next: u32,
    pub previous: Option<usize>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Impact {
    pub id: u32,
    pub kind: Kind,
    pub origin: Vec3,
    pub normal: Vec3,
    pub actor: bool,
    pub age: f64,
    #[serde(default)]
    pub source: Option<Shot>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct State {
    pub charge: Option<Charge>,
    pub volleys: Vec<Volley>,
    pub shots: Vec<Shot>,
    pub impacts: Vec<Impact>,
    pub ignition: Option<(f64, Transform)>,
    serial: u32,
    seed: u32,
}
#[derive(Default)]
pub(super) struct Events {
    pub hits: Vec<Hit>,
    pub sounds: Vec<(&'static str, Vec3)>,
    pub impacts: u64,
    /// World hits that leave the projectile TIKI's mark: TIKI, point, normal.
    pub marks: Vec<(&'static str, Vec3, Vec3)>,
}
fn valid_pose(p: Transform) -> bool {
    p.translation.is_finite()
        && p.rotation.is_finite()
        && (p.rotation.length_squared() - 1.).abs() < 0.01
}
impl State {
    /// Each fresh explosion's `earthquake` call, measured from the explosion
    /// entity (36 units back along the shot) to the player origin.
    pub(super) fn earthquakes(&self, feed: &mut crate::camera::quake::Feed, player: Vec3) {
        for p in &self.impacts {
            let (model, quake) = p.kind.explosion_quake();
            let back = p.source.as_ref().map_or(Vec3::ZERO, |s| s.velocity.normalize_or_zero() * 36.);
            let distance = (p.origin - back).distance(player);
            feed.call(crate::camera::quake::owner(model), p.id, p.age as f32, quake, distance);
        }
    }
    fn id(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.charge.as_ref().is_none_or(|c| c.age.is_finite()
                && c.age >= 0.
                && c.age < 86400.
                && c.tick < 2_000_000
                && c.ground.is_finite()
                && (if c.alternate {
                    (c.tick + 1) as f64 * 0.05
                } else {
                    2.3 + c.tick as f64 * 0.05
                }) >= c.age - 0.00001
                && (if c.alternate {
                    (c.tick + 1) as f64 * 0.05
                } else {
                    2.3 + c.tick as f64 * 0.05
                }) <= (c.age + 0.051).max(2.3)
                && valid_pose(c.pose)
                && c.muzzle.is_none_or(valid_pose)
                && (!c.armed() || !c.alternate && c.age + 1e-7 >= 2.3)
                && c.end.is_finite()
                && c.trail.valid(c.age)),
            "Invalid Staff charge"
        );
        ensure!(
            self.volleys.len() <= 32
                && self
                    .volleys
                    .iter()
                    .all(|v| (0.5..86400.).contains(&v.duration)
                        && (0. ..=v.duration + 7.5).contains(&v.age)
                        && (1..=(3. * v.duration).ceil() as u32).contains(&v.next)
                        && v.origin.is_finite()),
            "Invalid Staff volley"
        );
        ensure!(
            self.shots.len() <= 128 && self.shots.iter().all(Shot::valid),
            "Invalid heavy projectile"
        );
        ensure!(
            self.impacts.len() <= 128
                && self.impacts.iter().all(|p| p.origin.is_finite()
                    && p.normal.is_finite()
                    && (0. ..=5.).contains(&p.age)
                    && p.source.as_ref().is_none_or(Shot::valid)),
            "Invalid heavy impact"
        );
        ensure!(
            self.ignition
                .is_none_or(|(age, p)| (0. ..=4.).contains(&age) && valid_pose(p)),
            "Invalid cannon ignition"
        );
        Ok(())
    }
    pub fn start(&mut self, alternate: bool, pose: Transform) {
        if self.charge.is_some() {
            return;
        }
        let id = self.id();
        let mut trail = Trail::default();
        trail.record(0., pose);
        self.charge = Some(Charge {
            id,
            alternate,
            age: 0.,
            tick: 0,
            pose,
            end: pose.translation,
            trail,
            ground: pose.translation,
            armed: Some(false),
            muzzle: None,
        });
    }
    pub fn release(&mut self) -> Vec<(&'static str, Vec3)> {
        let Some(c) = self.charge.take() else {
            return vec![];
        };
        let mut sounds = vec![(OFF, c.pose.translation)];
        if c.alternate {
            let frame_time = (c.age * 20.).round() / 20.;
            let charge = if (c.age - frame_time).abs() <= 0.000001 { frame_time } else { c.age };
            if charge > 0.5 {
                self.volleys.push(Volley {
                    id: c.id,
                    origin: c.ground,
                    duration: charge,
                    age: 0.,
                    next: 1,
                    previous: None,
                });
            }
        } else if c.armed() {
            let muzzle = c.muzzle.unwrap_or(c.pose);
            self.launch(Kind::Spiral, muzzle.translation, muzzle.rotation * Vec3::X);
            sounds.push((LIFT, muzzle.translation));
        }
        sounds
    }
    pub fn launch(&mut self, kind: Kind, origin: Vec3, direction: Vec3) {
        let id = self.id();
        let mut p = Shot {
            id,
            kind,
            position: origin,
            velocity: direction.try_normalize().unwrap_or(Vec3::X)
                * if kind == Kind::Cannon { 2500. } else { 1000. },
            age: 0.,
            trail: Default::default(),
        };
        p.trail.record(0., p.pose());
        self.shots.push(p);
    }
    pub fn advance(
        &mut self,
        dt: f32,
        ctx: &Context<'_>,
        owner: Target,
        pose: Transform,
        stopped: bool,
        mut wallet: Option<&mut Stats>,
    ) -> Events {
        let mut out = Events::default();
        if !dt.is_finite() || dt <= 0. {
            return out;
        }
        let mut remaining = dt as f64;
        // Fixed boundaries, including births, keep combat independent of render rate.
        while remaining > 1e-8 {
            let mut step = remaining.min(1. / 120.);
            if let Some(c) = &self.charge {
                let next = if c.alternate {
                    (c.tick + 1) as f64 * 0.05
                } else {
                    2.3 + c.tick as f64 * 0.05
                };
                step = step.min((next - c.age).max(0.));
            }
            for v in &self.volleys {
                if (v.next as f64) < v.duration * 3. {
                    step = step.min((5. + v.next as f64 * 0.333 - v.age).max(0.));
                }
            }
            for p in &mut self.impacts {
                p.age += step;
            }
            self.impacts.retain(|p| p.age < 4.);
            if let Some((age, _)) = &mut self.ignition {
                *age += step;
                if *age >= 4. {
                    self.ignition = None;
                }
            }
            for p in &mut self.shots {
                if p.kind.deadtime().waits(stopped) {
                    continue;
                }
                let t = step.min(p.life() - p.age).max(0.);
                let end = p.position + p.velocity * t as f32;
                let half = if p.kind == Kind::Cannon {
                    Vec3::splat(8.)
                } else {
                    Vec3::ZERO
                };
                let wall = ctx.world.sweep(p.position, end, half);
                let contact = super::projectile::contact_except(ctx, p.position, end, half, Some(owner.id));
                p.age += t;
                p.position = p.position.lerp(
                    end,
                    contact.map_or(wall.fraction, |(_, f)| f),
                );
                p.trail.record(p.age as f32, p.pose());
                let expired = p.age + 1e-8 >= p.life();
                if contact.is_some() || wall.start_solid || wall.fraction < 1. || expired {
                    let dir = p.velocity.normalize_or_zero();
                    // Cannonball::Touch bypasses Projectile::Touch, so its TIKI
                    // hitdamage 8 is unused. The explosion excludes its OWNER.
                    if let Some((id, _)) = contact.filter(|_| p.kind != Kind::Cannon) {
                        out.hits.push(Hit {
                            id,
                            damage: if p.kind == Kind::Spiral { 150. } else { 100. },
                            kind: combat::DamageKind::EyeStaff,
                            knockback: dir * 400.,
                        });
                    }
                    let origin = p.position - dir * 36.;
                    let kind = if p.kind == Kind::Cannon {
                        blast::Kind::Cannon
                    } else {
                        blast::Kind::Staff
                    };
                    let excluded = if p.kind == Kind::Cannon && !expired {
                        Some(owner.id)
                    } else {
                        contact.map(|(id, _)| id)
                    };
                    out.hits
                        .extend(blast::Blast::new(kind, origin, p.id).damage(ctx, owner, excluded));
                    self.impacts.push(Impact {
                        id: p.id,
                        kind: p.kind,
                        origin: p.position,
                        normal: if contact.is_some() || wall.start_solid || expired {
                            -dir
                        } else {
                            wall.normal
                        },
                        actor: contact.is_some(),
                        age: 0.,
                        source: Some(p.clone()),
                    });
                    // A world touch leaves the mark; an actor hit or a timed-out
                    // shot in open air has no surface to mark.
                    if contact.is_none() && !wall.start_solid && wall.fraction < 1. {
                        out.marks.push((p.kind.tiki(), p.position, wall.normal));
                    }
                    out.sounds.push((
                        if p.kind == Kind::Cannon {
                            "sound/weapon/blunderbuss/bb_explode.wav"
                        } else {
                            EXPLODE
                        },
                        origin,
                    ));
                    out.impacts += 1;
                    p.age = p.life();
                }
            }
            self.shots.retain(|p| p.age + 1e-8 < p.life());
            for v in &mut self.volleys {
                v.age += step;
            }
            for i in 0..self.volleys.len() {
                let v = &mut self.volleys[i];
                if v.next as f64 >= v.duration * 3.
                    || v.age + 1e-7 < 5. + v.next as f64 * 0.333
                {
                    continue;
                }
                let direction = pose.rotation * Vec3::X;
                let origin = owner.center - Vec3::Z * owner.half.z;
                let targets = super::projectile::aim_candidates(
                    ctx, origin, direction.with_z(0.), super::projectile::AimOrder::Angle,
                );
                let next = v
                    .previous
                    .and_then(|id| targets.iter().position(|t| t.id == id))
                    .map_or(0, |i| i + 1);
                let target = (!targets.is_empty()).then(|| targets[next % targets.len()]);
                v.previous = target.map(|t| t.id);
                v.next += 1;
                let (point, spawn, down) = comet_path(ctx, origin, direction, target, &mut self.seed);
                if let Some(spawn) = spawn {
                    self.launch(Kind::Comet, spawn, down);
                    out.sounds.push((LIFT, point));
                }
            }
            // Keep the last upward cosmetic comet and its 2.5 s smoke tail
            // after all damaging comet births have completed.
            self.volleys.retain(|v| v.age < v.duration + 7.5);
            let mut release = false;
            if let Some(c) = &mut self.charge {
                c.age += step;
                c.ground = owner.center - Vec3::Z * 28.;
                c.pose = pose;
                c.trail.record(c.age as f32, pose);
                let next = if c.alternate {
                    (c.tick + 1) as f64 * 0.05
                } else {
                    2.3 + c.tick as f64 * 0.05
                };
                if c.age + 1e-7 >= next {
                    let cost: f32 = if c.alternate { 1. } else { 0.4 };
                    if !c.alternate {
                        c.armed = Some(true);
                        if c.muzzle.is_none() || c.tick % 3 == 0 {
                            c.muzzle = Some(pose);
                        }
                    }
                    let accepted = wallet.as_deref_mut().is_none_or(|s| s.spend_will(cost));
                    if accepted {
                        c.tick += 1;
                        if !c.alternate {
                            let pose = c.muzzle.unwrap_or(pose);
                            let end = pose.translation + pose.rotation * Vec3::X * 2000.;
                            let wall = ctx.world.sweep(pose.translation, end, Vec3::ZERO);
                            let hit = combat::contact(ctx, pose.translation, end, 0.);
                            c.end = pose
                                .translation
                                .lerp(end, hit.map_or(wall.fraction, |(_, f)| f));
                            if let Some((id, _)) = hit {
                                out.hits.push(Hit {
                                    id,
                                    damage: 5.,
                                    kind: combat::DamageKind::EyeStaff,
                                    knockback: pose.rotation * Vec3::X * 5.,
                                });
                            }
                        }
                    } else {
                        release = true;
                    }
                    if wallet.as_deref().is_some_and(|s| !s.god && s.will() < cost)
                    {
                        release = true;
                    }
                }
            }
            if release {
                out.sounds.extend(self.release());
            }
            remaining -= step;
        }
        out
    }
}

/// Native delayed comet construction: distinct player-origin probe, target
/// origin, and ceiling trace. Negative fallback pitch is clamped before the
/// probe, not after calculating the random displacement.
fn comet_path(
    ctx: &Context<'_>, origin: Vec3, aim: Vec3, target: Option<Target>, seed: &mut u32,
) -> (Vec3, Option<Vec3>, Vec3) {
    // Comet random displacements use rand / 32767 (both endpoints inclusive),
    // unlike the roll probability comparison and most other CRT callers.
    fn centered(seed: &mut u32) -> f32 {
        (f64::from(crate::dice::crt_draw(seed)) / 32767. * 2. - 1.) as f32
    }
    let point = if let Some(t) = target {
        t.center - Vec3::Z * t.half.z
    } else {
        let aim = aim.with_z(aim.z.max(0.)).normalize_or_zero();
        let f = ctx.world.sweep(origin, origin + aim * 800., Vec3::ZERO).fraction;
        let x = centered(seed) * 200.;
        let y = centered(seed) * 200.;
        origin + aim * (750. * f) + vec3(x, y, 0.)
    };
    // This callback stores Y before X.
    let y = centered(seed) * 0.7;
    let x = centered(seed) * 0.7;
    let down = vec3(x, y, -1.).normalize();
    let ceiling = ctx.world.sweep(point, point - down * 1000., Vec3::ZERO);
    let at = (!ceiling.start_solid).then(|| point - down * (ceiling.fraction * 950.));
    (point, at, down)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::World;
    fn pose() -> Transform {
        Transform {
            translation: vec3(0., 0., 50.),
            rotation: Quat::IDENTITY,
        }
    }
    fn owner() -> Target {
        Target {
            id: crate::dice::ALICE,
            center: Vec3::Z * 15.1,
            half: Vec3::splat(15.),
        }
    }
    fn roundtrip(s: &State) -> State {
        let s: State = serde_json::from_str(&serde_json::to_string(s).unwrap()).unwrap();
        s.validate().unwrap();
        s
    }
    #[test]
    fn staff_charge_release_pulses_cost_and_restart_are_rate_independent() {
        let world = World::fixture(&[]);
        let targets = [Target {
            id: 1,
            center: vec3(300., 0., 50.),
            half: Vec3::splat(10.),
        }];
        let ctx = Context {
            world: &world,
            targets: &targets,
        };
        for hz in [30, 60, 144] {
            let mut s = State::default();
            let mut wallet = Stats::weapon_preview();
            s.start(false, pose());
            let mut damage = 0.;
            for i in 0..hz * 3 {
                let e = s.advance(
                    1. / hz as f32,
                    &ctx,
                    owner(),
                    pose(),
                    false,
                    Some(&mut wallet),
                );
                damage += e.hits.iter().map(|h| h.damage).sum::<f32>();
                if i % 17 == 0 {
                    s = roundtrip(&s);
                }
            }
            assert!((damage - 75.).abs() < 0.01, "{hz}: {damage}");
            assert!(
                (wallet.will() - 94.).abs() < 0.002,
                "{hz}: {}",
                wallet.will()
            );
            let before = serde_json::to_value(&s).unwrap();
            assert!(s
                .advance(0., &ctx, owner(), pose(), false, Some(&mut wallet))
                .hits
                .is_empty());
            assert_eq!(before, serde_json::to_value(&s).unwrap());
            s.release();
            assert_eq!(s.shots.len(), 1);
            s.release();
            assert_eq!(s.shots.len(), 1);
            let e = s.advance(0.4, &ctx, owner(), pose(), false, Some(&mut wallet));
            assert_eq!(e.hits.iter().find(|h| h.id == 1).unwrap().damage, 150.);
        }
        let mut s = State::default();
        s.start(false, pose());
        s.advance(2.29, &ctx, owner(), pose(), false, None);
        s.release();
        assert!(s.shots.is_empty());
    }
    #[test]
    fn wall_explosions_mark_and_shake_once_with_their_explosion_tiki() {
        use crate::camera::quake::{Feed, Quakes};
        let world = World::fixture(&[(vec3(300., -1000., -1000.), vec3(310., 1000., 1000.))]);
        let ctx = Context { world: &world, targets: &[] };
        for (kind, tiki, bound) in [(Kind::Cannon, "prj_blunderbuss", 1.), (Kind::Comet, "prj_eyestaff_comet", 0.25)] {
            let mut s = State::default();
            s.launch(kind, pose().translation, Vec3::X);
            let mut marks = vec![];
            for _ in 0..10 { marks.extend(s.advance(0.05, &ctx, owner(), pose(), true, None).marks); }
            assert_eq!(s.impacts.len(), 1, "{tiki}");
            assert_eq!(marks.len(), 1, "{tiki}");
            assert_eq!((marks[0].0, marks[0].2), (tiki, -Vec3::X));
            // The explosion is 0.45 s old by now; replay its call from a fresh impact.
            s.impacts[0].age = 0.02;
            let mut feed = Feed::default();
            s.earthquakes(&mut feed, Vec3::Z * 50.);
            let mut quakes = Quakes::default();
            let shake = quakes.step(0.05, &feed);
            assert!(shake != Vec3::ZERO, "{tiki}");
            assert!(shake.abs().cmple(vec3(2., 2., 3.) * bound).all(), "{tiki}: {shake:?}");
            // Out of the 2,000-unit range, and once the call is stale, nothing shakes.
            for (age, player) in [(0.02, Vec3::X * 4000.), (0.3, Vec3::Z * 50.)] {
                s.impacts[0].age = age;
                let mut feed = Feed::default();
                s.earthquakes(&mut feed, player);
                assert_eq!(Quakes::default().step(0.05, &feed), Vec3::ZERO, "{tiki} {age}");
            }
        }
        // A cannonball that times out in open air explodes and shakes but marks nothing.
        let open = World::fixture(&[]);
        let ctx = Context { world: &open, targets: &[] };
        let mut s = State::default();
        s.launch(Kind::Cannon, pose().translation, Vec3::X);
        let mut marks = vec![];
        for _ in 0..120 { marks.extend(s.advance(0.05, &ctx, owner(), pose(), true, None).marks); }
        assert!(marks.is_empty());
    }
    #[test]
    fn cannon_is_one_ball_with_owner_excluded_radius_damage_and_no_pellets() {
        let world = World::fixture(&[(vec3(300., -1000., -1000.), vec3(310., 1000., 1000.))]);
        let targets = [Target {
            id: 1,
            center: vec3(280., 0., 50.),
            half: Vec3::splat(5.),
        }];
        let ctx = Context {
            world: &world,
            targets: &targets,
        };
        let mut s = State::default();
        s.launch(Kind::Cannon, pose().translation, Vec3::X);
        s.advance(0.05, &ctx, owner(), pose(), true, None);
        assert!((s.shots[0].position.x - 125.).abs() < 0.01);
        s = roundtrip(&s);
        let e = s.advance(0.1, &ctx, owner(), pose(), true, None);
        assert_eq!(e.impacts, 1);
        assert!(s.shots.is_empty());
        assert_eq!(e.hits.len(), 1);
        assert_eq!(e.hits[0].id, 1);
        assert!(e.hits[0].damage > 900.);
        assert!(e.hits[0].knockback.length() > 700.);
        assert!(s
            .advance(1., &ctx, owner(), pose(), true, None)
            .hits
            .is_empty());
    }
    #[test]
    fn comets_charge_cost_delay_and_saved_randomness_without_local_cap() {
        let world = World::fixture(&[(vec3(-5000., -5000., -20.), vec3(5000., 5000., 0.))]);
        let targets = [Target {
            id: 1,
            center: vec3(300., 0., 50.),
            half: Vec3::splat(25.),
        }];
        let ctx = Context {
            world: &world,
            targets: &targets,
        };
        let mut s = State::default();
        let mut wallet = Stats::weapon_preview();
        s.start(true, pose());
        s.advance(2., &ctx, owner(), pose(), true, Some(&mut wallet));
        assert_eq!(wallet.will(), 60.);
        s.release();
        assert_eq!(s.volleys.len(), 1);
        s.advance(5.2, &ctx, owner(), pose(), true, None);
        assert!(s.shots.is_empty());
        let mut loaded = roundtrip(&s);
        let mut damage = 0.;
        for _ in 0..180 {
            let e = s.advance(1. / 60., &ctx, owner(), pose(), true, None);
            damage += e
                .hits
                .iter()
                .filter(|h| h.id == 1)
                .map(|h| h.damage)
                .sum::<f32>();
            loaded.advance(1. / 60., &ctx, owner(), pose(), true, None);
        }
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::to_value(&loaded).unwrap()
        );
        assert_eq!(damage, 500.);
        s = State::default();
        s.start(true, pose());
        s.advance(5.1, &ctx, owner(), pose(), false, None);
        assert!(s.charge.is_some());
        s.release();
        assert!(s.charge.is_none());
        assert_eq!(s.volleys.len(), 1);
        assert!(s.volleys[0].duration > 5.05);
    }
    #[test]
    fn staff_arms_on_native_beat_and_keeps_muzzle_for_three_pulses() {
        let world = World::fixture(&[]);
        let ctx = Context { world: &world, targets: &[] };
        let mut s = State::default();
        s.start(false, pose());
        s.advance(2.29, &ctx, owner(), pose(), false, None);
        assert!(!s.charge.as_ref().unwrap().armed());
        s = roundtrip(&s);
        s.advance(0.010001, &ctx, owner(), pose(), false, None);
        assert!(s.charge.as_ref().unwrap().armed());
        let moved = Transform { translation: pose().translation + Vec3::Y * 40., ..pose() };
        s.advance(0.10, &ctx, owner(), moved, false, None);
        assert_eq!(s.charge.as_ref().unwrap().muzzle.unwrap().translation, pose().translation);
        s.advance(0.05, &ctx, owner(), moved, false, None);
        assert_eq!(s.charge.as_ref().unwrap().muzzle.unwrap().translation, moved.translation);
        s = roundtrip(&s);
        s.release();
        assert_eq!(s.shots[0].position, moved.translation);
    }
    #[test]
    fn staff_comet_release_uses_strict_half_second_and_integer_count() {
        let world = World::fixture(&[]);
        let ctx = Context { world: &world, targets: &[] };
        for (elapsed, expected) in [(0.5, 0), (0.50001, 1), (2., 5), (2.00001, 6)] {
            let mut s = State::default();
            s.start(true, pose());
            s.advance(elapsed, &ctx, owner(), pose(), false, None);
            s.release();
            let out = s.advance(7.5, &ctx, owner(), pose(), false, None);
            assert_eq!(out.sounds.iter().filter(|(sound, _)| *sound == LIFT).count(), expected);
        }
    }
    #[test]
    fn wall_blocks_beam_god_is_free_and_spiral_continues_during_watch() {
        let world = World::fixture(&[(vec3(100., -1000., -1000.), vec3(110., 1000., 1000.))]);
        let targets = [Target {
            id: 1,
            center: vec3(300., 0., 50.),
            half: Vec3::splat(5.),
        }];
        let ctx = Context {
            world: &world,
            targets: &targets,
        };
        let mut s = State::default();
        let mut wallet = Stats::weapon_preview();
        wallet.god = true;
        s.start(false, pose());
        assert!(s
            .advance(3., &ctx, owner(), pose(), true, Some(&mut wallet))
            .hits
            .is_empty());
        assert_eq!(wallet.will(), 100.);
        assert!(s.charge.as_ref().unwrap().end.x <= 100.);
        s.release();
        assert_eq!(s.advance(1., &ctx, owner(), pose(), true, None).impacts, 1);
        assert!(s.shots.is_empty());
        assert_eq!(
            s.advance(0.2, &ctx, owner(), pose(), false, None).impacts,
            0
        );
    }
    #[test]
    fn lifetime_explosions_are_saved_once_and_empty_will_stops_channels() {
        let world = World::fixture(&[]);
        let ctx = Context {
            world: &world,
            targets: &[],
        };
        for (kind, life) in [(Kind::Spiral, 2.5), (Kind::Comet, 2.5), (Kind::Cannon, 5.)] {
            let mut s = State::default();
            s.launch(kind, vec3(0., 0., 3000.), Vec3::X);
            s.advance(life - 0.01, &ctx, owner(), pose(), false, None);
            s = roundtrip(&s);
            assert_eq!(
                s.advance(0.02, &ctx, owner(), pose(), false, None).impacts,
                1
            );
            s = roundtrip(&s);
            assert_eq!(
                s.advance(0.1, &ctx, owner(), pose(), false, None).impacts,
                0
            );
        }
        for alternate in [false, true] {
            let mut s = State::default();
            let mut wallet = Stats::weapon_preview();
            s.start(alternate, pose());
            s.advance(
                if alternate { 0.75 } else { 2.5 },
                &ctx,
                owner(),
                pose(),
                false,
                Some(&mut wallet),
            );
            wallet.spend_will(wallet.will());
            s.advance(0.1, &ctx, owner(), pose(), false, Some(&mut wallet));
            assert!(s.charge.is_none());
            assert_eq!(wallet.will(), 0.);
            assert_eq!(s.volleys.len(), usize::from(alternate));
            assert_eq!(s.shots.len(), usize::from(!alternate));
        }
    }
    #[test]
    fn comet_path_uses_entity_origin_and_clamps_fallback_pitch_before_draws() {
        let world = World::fixture(&[]);
        let ctx = Context { world: &world, targets: &[] };
        let t = Target { id: 2, center: vec3(400., 0., 64.), half: Vec3::splat(24.) };
        let mut seed = 12;
        let (point, spawn, down) = comet_path(&ctx, Vec3::ZERO, Vec3::X, Some(t), &mut seed);
        assert_eq!(point, vec3(400., 0., 40.));
        assert_eq!(spawn, Some(point - down * 950.));
        let mut expected = 12;
        let y = (f64::from(crate::dice::crt_draw(&mut expected)) / 32767. * 2. - 1.) as f32;
        let x = (f64::from(crate::dice::crt_draw(&mut expected)) / 32767. * 2. - 1.) as f32;
        assert_eq!(down, vec3(x * 0.7, y * 0.7, -1.).normalize());
        assert_eq!(seed, expected);
        let mut other = 12;
        let (a, _, _) = comet_path(&ctx, Vec3::ZERO, vec3(1., 0., -3.), None, &mut other);
        let mut flat = 12;
        let (b, _, _) = comet_path(&ctx, Vec3::ZERO, Vec3::X, None, &mut flat);
        assert_eq!(a, b);
        assert_eq!(other, flat);
    }

    #[test]
    fn comets_cycle_aim_ranked_visible_enemies_after_restoration() {
        let world = World::fixture(&[(vec3(80., 40., -100.), vec3(90., 300., 300.))]);
        let target = |id, x, y| Target {
            id,
            center: vec3(x, y, 50.),
            half: Vec3::splat(5.),
        };
        let targets = [
            target(1, 300., -100.), // eligible, but less aligned
            target(2, 300., 0.),
            target(3, 300., 300.), // occluded
            target(4, -300., 0.),  // behind
            target(5, 2500., 0.),  // too far
            target(crate::dice::SUMMON, 100., 0.),
            target(crate::interaction::SHOT_BASE, 90., 0.),
        ];
        let ctx = Context {
            world: &world,
            targets: &targets,
        };
        let mut s = State::default();
        s.start(true, pose());
        s.advance(2., &ctx, owner(), pose(), false, None);
        s.release();
        s.advance(5.34, &ctx, owner(), pose(), false, None);
        assert_eq!(s.volleys[0].previous, Some(2));
        s = roundtrip(&s);
        s.advance(0.333, &ctx, owner(), pose(), false, None);
        assert_eq!(s.volleys[0].previous, Some(1));
        s = roundtrip(&s);
        s.advance(0.333, &ctx, owner(), pose(), false, None);
        assert_eq!(s.volleys[0].previous, Some(2));
    }
    #[test]
    fn cannon_overlapped_by_moving_world_explodes_once() {
        let world = World::fixture(&[(vec3(-100., -100., -100.), vec3(100., 100., 100.))]);
        let ctx = Context {
            world: &world,
            targets: &[],
        };
        let mut s = State::default();
        s.launch(Kind::Cannon, pose().translation, Vec3::X);
        assert_eq!(
            s.advance(0.05, &ctx, owner(), pose(), false, None).impacts,
            1
        );
        assert!(s.shots.is_empty());
        s = roundtrip(&s);
        assert_eq!(
            s.advance(0.05, &ctx, owner(), pose(), false, None).impacts,
            0
        );
    }
}

/// Owned per-effect render values, without simulation owner or graphics resources.
#[derive(Default)]
pub(super) struct RenderInput {
    pub(super) charge: Option<Charge>,
    pub(super) volleys: Vec<Volley>,
    pub(super) shots: Vec<Shot>,
    pub(super) impacts: Vec<Impact>,
    pub(super) ignition: Option<(f64, Transform)>,
}
pub(super) struct RenderView<'a> {
    pub(super) charge: &'a Option<Charge>,
    pub(super) volleys: &'a [Volley],
    pub(super) shots: &'a [Shot],
    pub(super) impacts: &'a [Impact],
    pub(super) ignition: Option<(f64, Transform)>,
}
impl RenderInput {
    pub(super) fn records(&self)->usize { self.volleys.len()+self.shots.len()+self.impacts.len() }
    pub(super) fn heap_bytes(&self)->usize { self.volleys.len()*std::mem::size_of::<Volley>() + self.shots.len()*std::mem::size_of::<Shot>() + self.impacts.len()*std::mem::size_of::<Impact>() + self.charge.as_ref().map_or(0,|c|c.trail.bytes()) + self.shots.iter().map(|s|s.trail.bytes()).sum::<usize>() + self.impacts.iter().filter_map(|i|i.source.as_ref()).map(|s|s.trail.bytes()).sum::<usize>() }
    pub(super) fn view(&self) -> RenderView<'_> { RenderView {charge: &self.charge,volleys: &self.volleys,shots: &self.shots,impacts: &self.impacts,ignition: self.ignition} }
}
impl State {
    pub(super) fn render_records(&self)->usize { self.volleys.len()+self.shots.len()+self.impacts.len() }
    pub(super) fn render_view(&self) -> RenderView<'_> { RenderView {charge: &self.charge,volleys: &self.volleys,shots: &self.shots,impacts: &self.impacts,ignition: self.ignition} }
    pub(super) fn extract_render(&self, out:&mut RenderInput) {
        out.charge.clone_from(&self.charge);
        out.volleys.clone_from(&self.volleys);
        out.shots.clone_from(&self.shots);
        out.impacts.clone_from(&self.impacts);
        out.ignition=self.ignition;
    }
}

impl Clone for Shot {
    fn clone(&self)->Self { Self {id:self.id.clone(),kind:self.kind.clone(),position:self.position.clone(),velocity:self.velocity.clone(),age:self.age.clone(),trail:self.trail.clone()} }
    fn clone_from(&mut self,other:&Self) {self.id.clone_from(&other.id);self.kind.clone_from(&other.kind);self.position.clone_from(&other.position);self.velocity.clone_from(&other.velocity);self.age.clone_from(&other.age);self.trail.clone_from(&other.trail);}
}

impl Clone for Charge {
    fn clone(&self)->Self { Self {id:self.id,alternate:self.alternate,age:self.age,tick:self.tick,pose:self.pose,end:self.end,trail:self.trail.clone(),ground:self.ground,armed:self.armed,muzzle:self.muzzle} }
    fn clone_from(&mut self,other:&Self) {self.id=other.id;self.alternate=other.alternate;self.age=other.age;self.tick=other.tick;self.pose=other.pose;self.end=other.end;self.trail.clone_from(&other.trail);self.ground=other.ground;self.armed=other.armed;self.muzzle=other.muzzle;}
}

impl Clone for Impact {
    fn clone(&self)->Self { Self {id:self.id.clone(),kind:self.kind.clone(),origin:self.origin.clone(),normal:self.normal.clone(),actor:self.actor.clone(),age:self.age.clone(),source:self.source.clone()} }
    fn clone_from(&mut self,other:&Self) {self.id.clone_from(&other.id);self.kind.clone_from(&other.kind);self.origin.clone_from(&other.origin);self.normal.clone_from(&other.normal);self.actor.clone_from(&other.actor);self.age.clone_from(&other.age);self.source.clone_from(&other.source);}
}
