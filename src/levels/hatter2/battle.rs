use super::*;
use crate::combat;
pub(super) const STEP: f32 = 1. / 120.;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    Idle,
    Ready,
    Walk,
    WalkCane,
    Run,
    Cane,
    Slap,
    RocketDraw,
    Rocket,
    RocketBack,
    CupOpen,
    Cup,
    CupClose,
    Pain,
    Stand,
    DeathStart,
    Malfunction,
    DeathEnd,
    Gone,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Shot {
    pub at: Vec3,
    pub velocity: Vec3,
    pub age: f32,
    pub syringe: bool,
    pub id: u32,
    pub ended: Option<f32>,
}
impl Shot {
    /// `prj_syringe` carries `ignore_deadtime`; `prj_teacup` does not.
    pub(super) fn deadtime(&self) -> crate::powerups::Deadtime {
        if self.syringe {
            crate::powerups::Deadtime::Exempt
        } else {
            crate::powerups::Deadtime::Shifted
        }
    }
    fn splash(&self, w: &World, target: Target, direct: Option<usize>, out: &mut Feedback) {
        let (damage, radius) = if self.syringe { (90., 150.) } else { (40., 100.) };
        combat::splash(&combat::Context { world: w, targets: &[target] }, self.at, direct,
            radius, damage, 100., combat::DamageKind::Other, out);
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Boss {
    pub at: Vec3,
    pub yaw: f32,
    pub health: f32,
    pub action: Action,
    pub time: f32,
    pub malfunctions: u8,
    pub shots: Vec<Shot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) impact_fx: Vec<super::art::ImpactFx>,
    pub serial: u32,
    pub repeats: u8,
    random: u32,
    pain: f32,
    pain_wait: f32,
}
impl Boss {
    pub fn new(p: Transform) -> Self {
        Self {
            at: p.translation,
            yaw: p.rotation.to_euler(EulerRot::ZYX).0,
            health: 2600.,
            action: Action::Idle,
            time: 0.,
            malfunctions: 0,
            shots: vec![],
            impact_fx: vec![],
            serial: 0,
            repeats: 0,
            random: 0x4a77e2,
            pain: 0.,
            pain_wait: 0.,
        }
    }
    pub fn pose(&self) -> Transform {
        Transform {
            translation: self.at,
            rotation: Quat::from_rotation_z(self.yaw),
        }
    }
    pub fn set(&mut self, a: Action) {
        self.action = a;
        self.time = 0.;
    }
    /// The two melee clips and all six ranged clips use Watch in c_madhatter.st.
    /// Watch takes the live target at entry and updates body yaw each 50 ms think.
    /// Its 360 degree limit covers any shortest turn (fgame 1002ece0, 1002ed20,
    /// 100ea650, 10003140). Sampling the saved clip clock needs no new save state.
    fn face_enemy(&mut self, to: Vec3, old: f32, clear: bool) {
        if to.x == 0. && to.y == 0. {
            return;
        }
        match self.action {
            Action::Cane | Action::Slap
            | Action::RocketDraw | Action::Rocket | Action::RocketBack
            | Action::CupOpen | Action::Cup | Action::CupClose => {
                // Six 120 Hz substeps per think. Looking at the current enemy
                // continues under cover. Damage still requires a clear trace.
                if ((old / STEP).round() as u32).is_multiple_of(6) {
                    self.yaw = to.y.atan2(to.x);
                }
            }
            Action::Idle | Action::Ready | Action::Walk | Action::WalkCane | Action::Run if clear => {
                let yaw = to.y.atan2(to.x);
                let delta = (yaw - self.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                    - std::f32::consts::PI;
                self.yaw += delta.clamp(-6. * STEP, 6. * STEP);
            }
            _ => {}
        }
    }

    fn rand(&mut self) -> f32 {
        self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.random >> 8) as f32 / 16777216.
    }
    pub fn dying(&self) -> bool {
        matches!(
            self.action,
            Action::DeathStart | Action::Malfunction | Action::DeathEnd | Action::Gone
        )
    }
    pub fn clip(&self) -> &'static str {
        match self.action {
            Action::Idle | Action::Gone => "stand_base",
            Action::Ready => "ready",
            Action::Walk => "walk",
            Action::WalkCane => "walk_cane",
            Action::Run => "run",
            Action::Cane => "attack_cane",
            Action::Slap => "attack_bitchslap",
            Action::RocketDraw => "attack_rockets_draw",
            Action::Rocket => "attack_rockets_fire",
            Action::RocketBack => "attack_rockets_return",
            Action::CupOpen => "attack_saucer_open",
            Action::Cup => "attack_saucer_fire",
            Action::CupClose => "attack_saucer_close",
            Action::Pain => "pain_front",
            Action::Stand => "ready_2_stand",
            Action::DeathStart => "death_start",
            Action::Malfunction => "death_malfunction",
            Action::DeathEnd => "death_end",
        }
    }
    pub fn loops(&self) -> bool {
        matches!(
            self.action,
            Action::Idle | Action::Ready | Action::Walk | Action::WalkCane | Action::Run
        )
    }
    pub fn target(&self) -> Target {
        Target {
            id: BASE,
            center: self.at + Vec3::Z * 124.,
            half: vec3(36., 36., 124.),
        }
    }
    // HatterGrow restores the 248-high body. PC RANGE with no height arguments
    // uses the centres of both live boxes, including Z (10064e30, 10006f90).
    fn alice_center(eye: Vec3) -> Vec3 {
        eye - Vec3::Z * crate::movement::STANDING_EYE_HEIGHT + crate::collision::PLAYER_CENTER
    }

    fn melee_range(delta: Vec3) -> bool {
        delta.length_squared() < 150. * 150.
    }

    /// The small steps in both attack tracks move his body even though the
    /// displacement of the complete clip is almost zero. Consume each authored
    /// delta once, in his current heading, and respect the arena floor and walls.
    fn melee_step(&mut self, d: &Data, clip: &str, old: f32) {
        let rig = d.boss();
        let animation = &rig.clips[clip];
        let ticks = (animation.frame_time / STEP).round().max(1.) as usize;
        let tick = (old / STEP).round() as usize + 1;
        if !tick.is_multiple_of(ticks) {
            return;
        }
        let Some(frame) = animation.frames.get(tick / ticks - 1) else { return };
        let delta = frame.delta * rig.def.scale;
        if delta.x == 0. && delta.y == 0. {
            return;
        }
        let (s, c) = self.yaw.sin_cos();
        let movement = vec3(c * delta.x - s * delta.y, s * delta.x + c * delta.y, 0.);
        self.at = combat::walk_body(&d.arena, self.at, movement, self.target().half);
    }

    /// PC melee (10015440, 100fe6e0, 1007c810). The sixth argument tracks
    /// pitch while keeping the body's yaw. The default 50-unit end offset
    /// contributes to the length before re-aiming. Width pads BOTH world axes.
    fn melee_contact(&self, world: &World, alice: Vec3) -> Option<Vec3> {
        let size = match self.action {
            Action::Cane => vec3(96., 128., 64.),
            Action::Slap => Vec3::splat(48.),
            _ => return None,
        };
        let from = self.target().center;
        let delta = alice - from;
        let horizontal = delta.truncate().length();
        let (s, c) = self.yaw.sin_cos();
        let aim = vec3(c * horizontal, s * horizontal, delta.z).normalize_or_zero();
        let end = from + aim * (size.y * size.y + 50. * 50.).sqrt();
        let trace = world.sweep(from, end, Vec3::ZERO);
        if trace.start_solid {
            return None;
        }
        let half = crate::collision::PLAYER_HALF + vec3(size.x, size.x, size.z);
        combat::segment_box(from, from.lerp(end, trace.fraction), alice, half).map(|_| aim)
    }

    pub fn hit(&mut self, h: Hit) {
        if self.dying() || !h.damage.is_finite() || h.damage <= 0. {
            return;
        }
        self.health = (self.health - h.damage).max(0.);
        if self.health == 0. {
            self.set(Action::DeathEnd);
            self.shots.clear();
            return;
        }
        if matches!(self.action, Action::Walk | Action::WalkCane | Action::Run)
            && combat::pain::roll(&mut self.random, h.damage, 75.) {
            self.set(Action::Pain);
        }
    }
    fn check_malfunction(&mut self) -> bool {
        if self.health < 100. && matches!(self.action,
            Action::Idle | Action::Ready | Action::Walk | Action::WalkCane | Action::Run | Action::Pain)
        {
            self.set(Action::DeathStart);
            true
        } else {
            false
        }
    }
    pub fn projectile_step(
        &mut self,
        dt: f32,
        w: &World,
        eye: Vec3,
        stopped: bool,
        out: &mut Feedback,
    ) {
        let target = Target {
            id: crate::dice::ALICE,
            center: eye - Vec3::Z * 20.,
            half: crate::collision::PLAYER_HALF,
        };
        let fx = &mut self.impact_fx;
        super::art::ImpactFx::advance(fx, dt, stopped);
        self.shots.retain_mut(|s| {
            if s.deadtime().waits(stopped) {
                return true;
            }
            s.age += dt;
            if let Some(end) = s.ended {
                return s.age - end < 0.4;
            }
            if s.syringe {
                let desired = (target.center - s.at).normalize_or_zero();
                let dir = s.velocity.normalize_or_zero();
                let angle = dir.dot(desired).clamp(-1., 1.).acos();
                if angle > 0.00001 {
                    s.velocity = dir
                        .lerp(desired, (90_f32.to_radians() * dt / angle).min(1.))
                        .normalize_or_zero()
                        * 500.;
                }
            } else {
                s.velocity.z -= 640. * dt;
            }
            let next = s.at + s.velocity * dt;
            let wall = w.sweep(s.at, next, Vec3::splat(8.));
            let hit = combat::contact_box(
                &combat::Context {
                    world: w,
                    targets: &[target],
                },
                s.at,
                next,
                Vec3::splat(8.),
            );
            if let Some((id, f)) = hit {
                s.at = s.at.lerp(next, f);
                s.ended = Some(s.age);
                out.strike(id, if s.syringe { 20. } else { 10. }, Vec3::ZERO,
                    if s.syringe { combat::DamageKind::Poison } else { combat::DamageKind::Other });
                s.splash(w, target, Some(id), out);
            } else if wall.start_solid
                || wall.fraction < 1.
                || s.age >= if s.syringe { 5. } else { 3. }
            {
                s.at = s.at.lerp(next, wall.fraction);
                s.ended = Some(s.age);
                if !wall.start_solid {
                    s.splash(w, target, None, out);
                }
            } else {
                s.at = next;
            }
            if s.ended.is_some() {
                super::art::ImpactFx::record(fx, s);
            }
            true
        });
    }
    pub fn step(
        &mut self,
        w: &World,
        eye: Vec3,
        active: bool,
        mobile: bool,
        notarget: bool,
        d: &Data,
        out: &mut Feedback,
    ) {
        if self.action == Action::Gone {
            return;
        }
        if active {
            self.check_malfunction();
        }
        let dt = STEP;
        let clip = self.clip();
        let rig = d.boss();
        let duration = rig.duration(clip);
        let old = self.time;
        self.time += dt;
        // Legacy save fields are read but no longer used as gameplay cooldowns.
        self.pain_wait = (self.pain_wait - dt).max(0.);
        for cue in rig.audio.between(
            clip,
            crate::audio::events::Span {
                start: old,
                end: self.time,
                duration,
                frame_time: rig.frame(clip),
                looping: self.loops(),
                entered: old == 0.,
            },
        ) {
            out.cue_sounds.push((cue.path, self.at));
        }
        if self.dying() {
            if self.time >= duration {
                match self.action {
                    Action::DeathStart => self.set(Action::Malfunction),
                    Action::Malfunction => {
                        self.malfunctions += 1;
                        if self.malfunctions == 3 {
                            self.health = 0.;
                            self.set(Action::DeathEnd);
                        } else {
                            self.set(Action::Malfunction);
                        }
                    }
                    Action::DeathEnd => self.set(Action::Gone),
                    _ => {}
                }
            }
            return;
        }
        if !active {
            if self.action == Action::Idle {
                self.time = self.time % duration;
            }
            if self.action != Action::Idle && self.action != Action::Stand {
                self.set(Action::Idle);
            }
            if self.action == Action::Stand && self.time >= duration {
                self.set(Action::Idle);
            }
            return;
        }
        let alice = Self::alice_center(eye);
        let to = alice - self.target().center;
        let distance_sq = to.length_squared();
        let close = Self::melee_range(to);
        let trace = w.sweep(self.at + Vec3::Z * 110., eye, Vec3::ZERO);
        let clear = !notarget && !trace.start_solid && trace.fraction >= 1.;
        if !notarget {
            self.face_enemy(to, old, clear);
        }
        if mobile && matches!(self.action, Action::Cane | Action::Slap) {
            self.melee_step(d, clip, old);
        }
        let event = match self.action {
            Action::Cane => Some(12.),
            Action::Slap => Some(14.),
            Action::Rocket => Some(1.),
            Action::Cup => Some(6.),
            _ => None,
        };
        if event.is_some_and(|f| old < f * rig.frame(clip) && self.time >= f * rig.frame(clip))
            && clear
        {
            if matches!(self.action, Action::Cane | Action::Slap) {
                if let Some(aim) = self.melee_contact(w, alice) {
                    out.strike(crate::dice::ALICE, 15., aim * 300., combat::DamageKind::Other);
                }
            } else if self.shots.len() < 24 {
                let syringe = self.action == Action::Rocket;
                let start = rig
                    .tag(
                        if syringe { "tag_finger" } else { "tag_saucer" },
                        clip,
                        self.time,
                        self.pose(),
                        false,
                    )
                    .translation;
                let mut velocity =
                    (eye - start).normalize_or_zero() * if syringe { 500. } else { 600. };
                if !syringe {
                    velocity.z += 320. * (eye - start).truncate().length() / 600.;
                }
                self.serial = self.serial.wrapping_add(1);
                self.shots.push(Shot {
                    at: start,
                    velocity,
                    age: 0.,
                    syringe,
                    id: self.serial,
                    ended: None,
                });
            }
        }
        // A 135-unit horizontal stop left him outside RANGE forever on level
        // ground. Continue approaching until the same test can start a swing.
        if mobile && clear && !close && matches!(self.action, Action::Walk | Action::WalkCane | Action::Run) {
            use crate::ant::Timing;
            self.at = combat::walk_body(
                &d.arena,
                self.at,
                to.truncate().normalize_or_zero().extend(0.)
                    * d.speed("c_madhatter", clip).clamp(40., 240.)
                    * dt,
                vec3(36., 36., 124.),
            );
        }
        if matches!(self.action, Action::Walk | Action::WalkCane) && mobile && !notarget {
            if distance_sq >= 400. * 400. { self.set(Action::Run); return; }
            if clear && close {
                let next = if self.rand() < 0.4 { Action::Cane } else { Action::Slap };
                self.set(next);
                return;
            }
        }
        if self.time < duration {
            return;
        }
        match self.action {
            Action::RocketDraw => {
                self.repeats = 0;
                self.set(Action::Rocket);
            }
            Action::CupOpen => {
                self.repeats = 0;
                self.set(Action::Cup);
            }
            Action::Rocket | Action::Cup => {
                self.repeats = self.repeats.saturating_add(1);
                let again = self.rand() < 0.333;
                self.set(if again {
                    self.action
                } else if self.action == Action::Rocket {
                    Action::RocketBack
                } else {
                    Action::CupClose
                });
            }
            Action::Cane | Action::Slap | Action::RocketBack | Action::CupClose => self.set(Action::Walk),
            Action::Walk | Action::WalkCane | Action::Run if mobile && !notarget => {
                let next = if (self.action == Action::Run || !close) && self.rand() < 0.4 {
                    if self.rand() < 0.5 { Action::CupOpen } else { Action::RocketDraw }
                } else if self.action == Action::Run && distance_sq < 350. * 350. {
                    Action::Walk
                } else if self.action == Action::Walk && self.rand() < 0.5 {
                    Action::WalkCane
                } else if self.action == Action::WalkCane && self.rand() < 0.2 {
                    Action::Walk
                } else { self.action };
                self.set(next);
            }
            _ => {
                let next = if !clear {
                    Action::Ready
                } else if close && mobile {
                    if self.rand() < 0.4 {
                        Action::Cane
                    } else {
                        Action::Slap
                    }
                } else if !mobile || self.rand() < 0.4 {
                    if self.rand() < 0.5 {
                        Action::CupOpen
                    } else {
                        Action::RocketDraw
                    }
                } else if distance_sq >= 400. * 400. {
                    Action::Run
                } else {
                    Action::Walk
                };
                self.set(next);
            }
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.at.is_finite() && self.at.abs().max_element() < 20000. && self.yaw.is_finite(),
            "Invalid Hatter position"
        );
        for (n, t, max) in [
            ("boss", self.time, 60.),
            ("pain", self.pain, 2600.),
            ("pain wait", self.pain_wait, 1.),
        ] {
            state::clock(n, t, max)?;
        }
        ensure!(
            (0. ..=2600.).contains(&self.health)
                && self.malfunctions <= 3
                && self.shots.len() <= 24,
            "Invalid Hatter resources"
        );
        ensure!(
            if self.dying() {
                if matches!(self.action, Action::DeathEnd | Action::Gone) {
                    self.health == 0. && matches!(self.malfunctions, 0 | 3)
                } else {
                    self.health > 0. && self.health <= 100. && self.malfunctions < 3
                }
            } else {
                self.health > 0.
            },
            "Invalid death sequence"
        );
        super::art::ImpactFx::validate(&self.impact_fx)?;
        let mut ids = std::collections::BTreeSet::new();
        for s in &self.shots {
            ensure!(
                s.at.is_finite()
                    && s.at.abs().max_element() < 100000.
                    && s.velocity.is_finite()
                    && s.velocity.length() < 5000.
                    && (0. ..=6.).contains(&s.age)
                    && s.ended
                        .is_none_or(|t| t.is_finite() && t >= 0. && t <= s.age)
                    && ids.insert(s.id),
                "Invalid Hatter projectile"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    fn still_boss() -> Boss {
        Boss::new(Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY })
    }

    #[test]
    fn hatter_range_uses_both_body_centres_and_a_strict_radius() {
        let b = still_boss();
        let offset = |x, height| {
            let eye = vec3(x, 0., height + crate::movement::STANDING_EYE_HEIGHT);
            Boss::alice_center(eye) - b.target().center
        };
        assert_eq!(offset(0., 0.), vec3(0., 0., -92.));
        assert!(Boss::melee_range(offset(118., 0.)));
        assert!(!Boss::melee_range(offset(119., 0.)));
        assert!(!Boss::melee_range(offset(135., 0.)));
        assert!(Boss::melee_range(offset(149., 92.)));
        assert!(!Boss::melee_range(offset(150., 92.)));
    }

    #[test]
    fn pc_melee_reaches_a_retreating_player_but_still_has_direction_and_cover() {
        let w = World::fixture(&[]);
        let mut b = still_boss();
        let player = |x, y| vec3(x, y, 32.);
        b.set(Action::Cane);
        let aim = b.melee_contact(&w, player(149., 0.)).unwrap();
        assert!(aim.x > 0.8 && aim.z < -0.5);
        assert!(b.melee_contact(&w, player(0., 149.)).is_none());
        assert!(b.melee_contact(&w, player(-149., 0.)).is_none());
        assert!(b.melee_contact(&w, player(270., 0.)).is_none());
        let wall = World::fixture(&[(vec3(16., -200., -10.), vec3(24., 200., 260.))]);
        assert!(b.melee_contact(&wall, player(149., 0.)).is_none());
        b.set(Action::Slap);
        assert!(b.melee_contact(&w, player(105., 0.)).is_some());
        assert!(b.melee_contact(&w, player(149., 0.)).is_none());
        // A world-aligned volume also admits a diagonal corner.
        b.yaw = std::f32::consts::FRAC_PI_4;
        assert!(b.melee_contact(&w, player(95., 95.)).is_some());
        assert!(b.melee_contact(&w, player(130., 130.)).is_none());
    }

    #[test]
    fn watch_faces_a_live_enemy_on_all_eight_attack_clips() {
        for action in [
            Action::Cane, Action::Slap,
            Action::RocketDraw, Action::Rocket, Action::RocketBack,
            Action::CupOpen, Action::Cup, Action::CupClose,
        ] {
            let mut b = still_boss();
            b.set(action);
            let mut elapsed = 0.;
            for i in 0..180 {
                let expected = if (i / 6) % 2 == 0 { -Vec3::X } else { -Vec3::Y };
                let target = if i % 6 == 0 { expected } else { Vec3::X };
                b.face_enemy(target, elapsed, (i / 6) % 2 == 1);
                let forward = b.pose().rotation * Vec3::X;
                assert!(forward.dot(expected) > 0.99999, "{action:?} substep {i}");
                elapsed += STEP;
            }
            b.face_enemy(Vec3::Y, elapsed, true);
            assert!(b.yaw.sin() > 0.99999, "{action:?}");
            assert_eq!(b.at, Vec3::ZERO);
        }
    }

    #[test]
    fn watch_resumes_on_the_same_think_after_a_restore() {
        let mut b = still_boss();
        b.set(Action::Slap);
        for _ in 0..5 { b.time += STEP; }
        let mut saved: Boss = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
        for (i, dir) in [-Vec3::X, Vec3::Y, Vec3::X].into_iter().enumerate() {
            for actor in [&mut b, &mut saved] {
                actor.face_enemy(dir, actor.time, true);
                actor.time += STEP;
            }
            assert_eq!(b.yaw.to_bits(), saved.yaw.to_bits());
            if i == 0 { assert_eq!(b.yaw, 0.); } else { assert!(b.yaw.sin() > 0.99999); }
        }
        b.set(Action::Cane);
        b.face_enemy(Vec3::Z, 0., true);
        assert!(b.yaw.sin() > 0.99999);
    }

    #[test]
    fn watch_does_not_override_other_states() {
        let mut b = still_boss();
        for action in [Action::Pain, Action::Stand, Action::DeathStart, Action::Malfunction, Action::DeathEnd, Action::Gone] {
            b.set(action);
            b.face_enemy(-Vec3::X, 0., true);
            assert_eq!(b.yaw, 0.);
        }
        for action in [Action::Idle, Action::Ready, Action::Walk, Action::WalkCane, Action::Run] {
            b.yaw = 0.;
            b.set(action);
            b.face_enemy(Vec3::Y, 0., false);
            assert_eq!(b.yaw, 0.);
            b.face_enemy(Vec3::Y, 0., true);
            assert_eq!(b.yaw, 6. * STEP);
        }
    }

    fn shot(syringe: bool) -> Shot {
        Shot { at: Vec3::ZERO, velocity: Vec3::X * 500., age: 0., syringe, id: 1, ended: None }
    }

    #[test]
    fn syringe_and_cup_use_native_splash_radius_falloff_and_exclusion() {
        let w = World::fixture(&[]);
        let cover = World::fixture(&[(vec3(19., -10., -10.), vec3(21., 10., 10.))]);
        for (syringe, radius, damage) in [(true, 150., 90.), (false, 100., 40.)] {
            let s = shot(syringe);
            let mut target = Target { id: crate::dice::ALICE, center: Vec3::X * radius * 0.5, half: Vec3::ONE };
            let mut out = Feedback::default();
            s.splash(&w, target, Some(target.id), &mut out);
            s.splash(&cover, target, None, &mut out);
            assert_eq!(out.damage, 0.);
            s.splash(&w, target, None, &mut out);
            assert_eq!(out.damage, damage * 0.5);
            assert_eq!(out.impulse, Vec3::X * 50.);
            target.center.x = radius;
            s.splash(&w, target, None, &mut out);
            assert_eq!(out.damage, damage * 0.5);
        }
    }

    /// D21: the syringe carries `ignore_deadtime`, the teacup does not. A save
    /// on either side of the stop and of the thaw continues identically.
    #[test]
    fn deadtime_holds_teacups_but_not_syringes_across_stop_and_thaw_saves() {
        let w = World::fixture(&[]);
        let eye = vec3(5000., 0., 20.);
        // (stopped, steps): running, stopped, thawed.
        let frames = [(false, 6), (true, 24), (false, 12)];
        let run = |b: &mut Boss, from: usize| {
            let mut out = Feedback::default();
            for &(stopped, steps) in &frames[from..] {
                for _ in 0..steps {
                    b.projectile_step(STEP, &w, eye, stopped, &mut out);
                }
            }
        };
        let start = || {
            let mut b = Boss::new(Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY });
            b.shots.push(Shot { velocity: Vec3::X * 300., ..shot(false) });
            b.shots.push(Shot { id: 2, at: Vec3::Y * 200., ..shot(true) });
            b
        };
        let mut whole = start();
        run(&mut whole, 0);
        let mut cup = start();
        let mut out = Feedback::default();
        for _ in 0..6 {
            cup.projectile_step(STEP, &w, eye, false, &mut out);
        }
        let before = (cup.shots[0].at, cup.shots[0].age, cup.shots[1].age);
        for _ in 0..24 {
            cup.projectile_step(STEP, &w, eye, true, &mut out);
        }
        assert_eq!((cup.shots[0].at, cup.shots[0].age), (before.0, before.1), "the teacup waits");
        assert!(cup.shots[1].age > before.2, "the syringe keeps real time");
        for cut in 1..frames.len() {
            let mut b = start();
            let mut out = Feedback::default();
            for &(stopped, steps) in &frames[..cut] {
                for _ in 0..steps {
                    b.projectile_step(STEP, &w, eye, stopped, &mut out);
                }
            }
            let mut b: Boss = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
            run(&mut b, cut);
            assert_eq!(
                serde_json::to_value(&b.shots).unwrap(),
                serde_json::to_value(&whole.shots).unwrap(),
                "save before frame {cut}"
            );
        }
    }

    #[test]
    fn direct_projectile_contacts_do_not_double_hit() {
        let w = World::fixture(&[]);
        for (syringe, direct) in [(true, 20.), (false, 10.)] {
            let mut b = Boss::new(Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY });
            b.shots.push(shot(syringe));
            let mut out = Feedback::default();
            b.projectile_step(STEP, &w, vec3(22., 0., 20.), false, &mut out);
            assert_eq!(out.damage, direct);
            assert!(b.shots[0].ended.is_some());
        }
    }

    #[test]
    fn hatter_accepts_full_pain_from_current_hit_without_legacy_cooldown() {
        let mut b = Boss::new(Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY });
        b.set(Action::Rocket);
        b.random = 57;
        let mut h = Hit { id: BASE, damage: 38., kind: crate::combat::DamageKind::Other, knockback: Vec3::ZERO };
        b.hit(h);
        b.hit(h);
        assert_eq!(b.action, Action::Rocket);
        h.damage = 75.;
        b.pain_wait = 0.7;
        b.hit(h);
        assert_eq!(b.action, Action::Rocket);
        b.set(Action::Walk);
        b.hit(h);
        assert_eq!(b.action, Action::Pain);
    }

    #[test]
    fn malfunction_is_strict_and_only_starts_on_a_checked_state() {
        let mut b = Boss::new(Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY });
        b.health = 100.;
        assert!(!b.check_malfunction());
        b.set(Action::Cup);
        let mut h = Hit { id: BASE, damage: 1., kind: combat::DamageKind::Knife, knockback: Vec3::ZERO };
        b.hit(h);
        assert_eq!(b.health, 99.);
        assert!(!b.check_malfunction());
        b.set(Action::Walk);
        assert!(b.check_malfunction());
        assert_eq!(b.action, Action::DeathStart);
        assert_eq!(b.health, 99.);

        let mut b = Boss::new(Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY });
        h.damage = 3000.;
        b.hit(h);
        assert_eq!(b.action, Action::DeathEnd);
        assert_eq!(b.malfunctions, 0);
    }
}
