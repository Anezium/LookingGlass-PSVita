use super::*;
use crate::{
    combat::{self, Feedback, Hit, Target},
    server_clock::ServerClock,
};
pub(super) const STEP: f32 = 1. / 120.;
// RANGE uses the stock bounds centroid, not the collision approximation or eye.
const LAIR_CENTER: Vec3 = Vec3::new(0., 0., 114.);
fn zero_ms(ms: &u64) -> bool { *ms == 0 }
fn zero_seed(seed: &u32) -> bool { *seed == 0 }
fn no_pain(pain: &bool) -> bool { !pain }
pub(super) const CLIPS: &[&str] = &[
    "idle1",
    "twitch",
    "alert1",
    "takeoff",
    "fly_1",
    "fly_2",
    "fly_glide",
    "fly_idle1",
    "fly_attack_breath",
    "fly_attack_dive",
    "fly_attack_dive_hit",
    "fly_attack_dive_miss",
    "fly_landing",
    "fly_pain1",
    "ready_idle1",
    "walk_1",
    "attack1d",
    "attack2",
    "attack3",
    "attack4a",
    "attack4b",
    "attack4c",
    "attack5a",
    "attack5b",
    "attack5c",
    "jump",
    "fall",
    "land",
    "pain1",
    "death",
    "eyeloss",
];
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    Ready,
    Walk,
    Alert,
    Takeoff,
    Engage,
    Fly,
    Climb,
    Circle,
    Search,
    FlyFire,
    Dive,
    DiveHit,
    DiveMiss,
    Descend,
    Land,
    Punch,
    Bite,
    Spit,
    FireReady,
    Fire,
    FireEnd,
    BeamReady,
    Beam,
    BeamEnd,
    Jump,
    Fall,
    JumpLand,
    Pain,
    Dead,
    LairIdle,
    LairTwitch,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Shot {
    pub at: Vec3,
    pub start: Vec3,
    pub velocity: Vec3,
    pub age: f32,
    pub ended: Option<f32>,
    pub spiral: bool,
    pub bounced: bool,
    pub id: u32,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Boss {
    pub at: Vec3,
    pub home: Vec3,
    pub yaw: f32,
    pub health: f32,
    pub flying: bool,
    pub landed: bool,
    pub action: Action,
    pub time: f32,
    pub hold: f32,
    pub velocity: Vec3,
    pub aim: Vec3,
    pub beam: Option<(Vec3, Vec3)>,
    pub shots: Vec<Shot>,
    pub serial: u32,
    #[serde(skip)]
    pub freeze_spirals: bool,
    random: u32,
    pulse: f32,
    pain_wait: f32,
    contact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lair_clock: Option<ServerClock>,
    #[serde(default, skip_serializing_if = "zero_ms")]
    lair_enemy_until: u64,
    #[serde(default, skip_serializing_if = "no_pain")]
    lair_pain: bool,
    /// Next autonomous enemy acquisition attempt, on the Lair think clock.
    #[serde(default, skip_serializing_if = "zero_ms")]
    lair_scan_at: u64,
    /// Acquisition retry jitter. Kept apart from the attack selector's generator.
    #[serde(default, skip_serializing_if = "zero_seed")]
    lair_scan_rng: u32,
    /// When the boss last entered `IDLE`, for its `STATE_TIME "12"` twitch.
    #[serde(default, skip_serializing_if = "zero_ms")]
    lair_idle_since: u64,
}
impl Boss {
    pub fn new(pose: Transform, kind: Kind) -> Self {
        Self {
            at: pose.translation,
            home: pose.translation,
            yaw: pose.rotation.to_euler(EulerRot::ZYX).0,
            health: if kind == Kind::Lair { 99999. } else { 2000. },
            flying: false,
            landed: kind == Kind::Lair,
            action: if kind == Kind::Lair {
                Action::Ready
            } else {
                Action::Alert
            },
            time: 0.,
            hold: 1.,
            velocity: Vec3::ZERO,
            aim: Vec3::ZERO,
            beam: None,
            shots: Vec::new(),
            serial: 0,
            freeze_spirals: false,
            random: 0x7abbe12,
            pulse: 0.,
            pain_wait: 0.,
            contact: false,
            lair_clock: None,
            lair_enemy_until: 0,
            lair_pain: false,
            lair_scan_at: 0,
            lair_scan_rng: 0,
            lair_idle_since: 0,
        }
    }
    pub fn set(&mut self, a: Action) {
        self.action = a;
        self.time = 0.;
        self.contact = false;
        self.serial = self.serial.wrapping_add(1);
        if !matches!(a, Action::Beam | Action::BeamEnd) {
            self.beam = None;
        }
    }
    fn rand(&mut self) -> f32 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        (self.random >> 8) as f32 / 16777216.
    }
    pub fn pose(&self) -> Transform {
        Transform {
            translation: self.at,
            rotation: Quat::from_rotation_z(self.yaw),
        }
    }
    pub fn clip(&self) -> &'static str {
        match self.action {
            Action::Ready => "ready_idle1",
            Action::LairIdle => "idle1",
            Action::LairTwitch => "twitch",
            Action::Walk => "walk_1",
            Action::Alert => "alert1",
            Action::Takeoff => "takeoff",
            Action::Fly => "fly_1",
            Action::Climb => "fly_2",
            Action::Circle | Action::Search => "fly_glide",
            Action::Engage => "fly_idle1",
            Action::FlyFire => "fly_attack_breath",
            Action::Dive => "fly_attack_dive",
            Action::DiveHit => "fly_attack_dive_hit",
            Action::DiveMiss => "fly_attack_dive_miss",
            Action::Descend => "fly_idle1",
            Action::Land => "fly_landing",
            Action::Punch => "attack1d",
            Action::Bite => "attack2",
            Action::Spit => "attack3",
            Action::FireReady => "attack4a",
            Action::Fire => "attack4b",
            Action::FireEnd => "attack4c",
            Action::BeamReady => "attack5a",
            Action::Beam => "attack5b",
            Action::BeamEnd => "attack5c",
            Action::Jump => "jump",
            Action::Fall => "fall",
            Action::JumpLand => "land",
            Action::Pain => {
                if self.flying {
                    "fly_pain1"
                } else {
                    "pain1"
                }
            }
            Action::Dead => "death",
        }
    }
    pub fn loops(&self) -> bool {
        matches!(
            self.action,
            Action::Ready
                | Action::LairIdle
                | Action::Walk
                | Action::Fly
                | Action::Climb
                | Action::Circle
                | Action::Search
                | Action::FlyFire
                | Action::Fire
                | Action::Beam
                | Action::Descend
                | Action::Fall
        )
    }
    pub fn target(&self, id: usize) -> Target {
        let (low, high) = if self.flying {
            if matches!(self.action, Action::Dive | Action::DiveHit) {
                (-96., 150.)
            } else {
                (-147., 108.)
            }
        } else {
            (0., 246.)
        };
        Target {
            id,
            center: self.at + Vec3::Z * ((low + high) * 0.5),
            half: vec3(72., 72., (high - low) * 0.5),
        }
    }
    pub fn hit(&mut self, h: Hit, kind: Kind) -> Option<&'static str> {
        if self.health <= 0. || !h.damage.is_finite() || h.damage <= 0. {
            return None;
        }
        if kind == Kind::Grounds {
            self.health = (self.health - h.damage).max(0.);
        }
        if self.health <= 0. {
            self.set(Action::Dead);
            self.shots.clear();
            // The death scene clock owns this cue, including restore suppression.
            return None;
        }
        if kind == Kind::Lair {
            // LAND_IDLE and APPROACH read PAIN before any attack predicate.
            // Ground attack states never read it or carry it into the next state.
            if matches!(self.action, Action::Ready | Action::Walk)
                && !self.lair_pain && combat::pain::roll(&mut self.random, h.damage, 80.)
            {
                self.lair_pain = true;
            }
            return Some("sound/character/jabberwock/pain1.wav");
        }
        let can_pain = if self.flying {
            matches!(self.action, Action::Fly | Action::Climb | Action::Circle | Action::Search)
        } else { !matches!(
            self.action,
            Action::Pain | Action::Descend | Action::Land | Action::DiveMiss | Action::Takeoff
                | Action::Alert | Action::Jump | Action::Fall
        ) };
        if can_pain && crate::combat::pain::roll(&mut self.random, h.damage, 80.)
        {
            self.set(Action::Pain);
        }
        Some("sound/character/jabberwock/pain1.wav")
    }
    fn move_air(&mut self, w: &World, delta: Vec3) -> bool {
        let b = self.target(0);
        let tr = w.sweep(b.center, b.center + delta, b.half);
        if !tr.start_solid {
            self.at += delta * tr.fraction;
        }
        !tr.start_solid && tr.fraction >= 1.
    }
    fn altitude(&self, world: &World) -> Option<f32> {
        let end = self.at - Vec3::Z * 8092.;
        let trace = world.sweep(self.at, end, Vec3::ZERO);
        (!trace.start_solid).then_some(8092. * trace.fraction)
    }
    fn engage(&mut self, fov: bool, range: f32, altitude: Option<f32>) {
        let phase = if self.health < 1000. {
            Action::Descend
        } else if fov && range > 450. && altitude.is_some_and(|h| h > 350.) && self.rand() < 0.333 {
            Action::Dive
        } else if fov {
            Action::Fly
        } else if !altitude.is_some_and(|h| h > 400.) {
            Action::Climb
        } else {
            Action::Search
        };
        self.set(phase);
    }
    fn follow_air(&mut self, arena: &World, eye: Vec3, speed: f32, turn: f32) {
        let delta = eye + Vec3::Z * 112. - self.at;
        if delta.length_squared() > 0.01 {
            let angle = delta.y.atan2(delta.x);
            let error = (angle - self.yaw + std::f32::consts::PI)
                .rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            self.yaw += error.clamp(-turn * STEP, turn * STEP);
        }
        let goal = eye + Vec3::Z * 112. - delta.truncate().normalize_or_zero().extend(0.) * 200.;
        self.move_air(arena, (goal - self.at).clamp_length_max(speed * STEP));
    }
    fn dive(&mut self, arena: &World, world: &World, player: Option<Target>, out: &mut Feedback) {
        let body = self.target(0);
        let delta = (self.aim - self.at).clamp_length_max(750. * STEP);
        if let Some(player) = player {
            if !self.contact && combat::contact_box(
                &combat::Context { world, targets: &[player] },
                body.center, body.center + delta, body.half,
            ).is_some() {
                out.strike(player.id, 25., delta.normalize_or_zero() * 250., combat::DamageKind::Other);
                self.contact = true;
            }
        }
        let clear = self.move_air(arena, delta);
        if !clear || self.contact || self.at.distance(self.aim) < 8. || self.time >= 2. {
            if self.contact {
                self.set(Action::DiveHit);
            } else {
                self.flying = false;
                self.set(Action::DiveMiss);
            }
        }
    }
    fn descend(&mut self, arena: &World) {
        let half = vec3(72., 72., 123.);
        let ground = arena.actor_footing(self.at, Vec3::Z * half.z, half, 8092.);
        let delta = if let Some(feet) = ground {
            feet + Vec3::Z * 148. - self.at
        } else {
            (self.home - self.at).truncate().extend(0.)
        };
        if (ground.is_some() && delta.length() < 4.) || self.time >= 2. {
            self.flying = false;
            self.landed = true;
            self.set(Action::Land);
        } else {
            self.move_air(arena, delta.clamp_length_max(400. * STEP));
        }
    }
    fn melee(&mut self, w: &World, eye: Vec3, damage: f32, push: f32, out: &mut Feedback) {
        let start = self.at + Vec3::Z * 54.;
        let end = start + Quat::from_rotation_z(self.yaw) * Vec3::X * 190.;
        let target = Target {
            id: 0,
            center: eye - Vec3::Z * 20.,
            half: crate::collision::PLAYER_HALF,
        };
        if combat::contact_box(
            &combat::Context {
                world: w,
                targets: &[target],
            },
            start,
            end,
            vec3(16., 16., 32.),
        )
        .is_some()
        {
            out.damage += damage;
            out.impulse += (eye - start).normalize_or_zero() * push;
        }
    }
    pub(super) fn emit(&mut self, d: &Data, eye: Vec3, spiral: bool) {
        if self.shots.len() >= 128 {
            return;
        }
        let mouth = d.boss().tag(
            "tag_breath",
            self.clip(),
            self.time,
            self.pose(),
            self.loops(),
        );
        let at = mouth.translation;
        let velocity = if spiral {
            (eye - at).normalize_or_zero() * 1000.
        } else {
            // Breath follows the animated mouth, including its pitch and sweep.
            // Gravity bends it after release; aiming an extra lob at Alice made
            // fire leave sideways or upward while the head faced elsewhere.
            mouth.rotation * Vec3::X * 400.
        };
        self.serial = self.serial.wrapping_add(1);
        self.shots.push(Shot {
            at,
            start: at,
            velocity,
            age: 0.,
            ended: None,
            spiral,
            bounced: false,
            id: self.serial,
        });
    }
    /// `clear` is an unobstructed ray inside the 1,000-unit vision distance; `fov` adds
    /// the default 150-degree field of view.
    fn track_lair_enemy(&mut self, now: u64, clear: bool, fov: bool, ignore: bool) {
        // A held enemy is refreshed by in-range sight without FOV, and a blocked trace
        // does not clear it before the actor's 30 s think timer expires. Acquiring a new
        // enemy needs FOV sight and retries every 0.8 + U[0, 0.4) s
        // (`fgamex86.dll 0x10022814-0x10022858`, `0x100228a7-0x100228fc`).
        if ignore {
            self.lair_enemy_until = 0;
        } else if self.lair_enemy_until > now {
            if clear {
                self.lair_enemy_until = now.saturating_add(30_000);
            }
        } else if now >= self.lair_scan_at {
            self.lair_scan_rng = self.lair_scan_rng.wrapping_mul(1664525).wrapping_add(1013904223);
            self.lair_scan_at = now + 800 + (u64::from(self.lair_scan_rng >> 8) * 400 >> 24);
            if clear && fov {
                self.lair_enemy_until = now.saturating_add(30_000);
            }
        }
    }

    fn lair_idle(&mut self, now: u64) {
        self.set(Action::LairIdle);
        self.lair_idle_since = now;
    }

    fn lair_think(&mut self, now: u64, duration: f32, to: Vec3) {
        if std::mem::take(&mut self.lair_pain) {
            self.set(Action::Pain);
            return;
        }
        if self.lair_enemy_until <= now {
            match self.action {
                // IDLE_TWITCH: STATE_TIME "12" ANIM_DONE CHANCE "0.2" (`ai/c_jabberwock.st:14`).
                Action::LairIdle if self.time >= duration => {
                    // STATE_TIME is strict: current time > entry time + 12 s
                    // (`fgamex86.dll 0x1000d785-0x1000d7ae`).
                    if now.saturating_sub(self.lair_idle_since) > 12_000 && self.rand() < 0.2 {
                        self.set(Action::LairTwitch);
                    } else {
                        self.set(Action::LairIdle);
                    }
                }
                Action::LairIdle => {}
                Action::LairTwitch if self.time < duration => {}
                _ => self.lair_idle(now),
            }
            return;
        }
        if matches!(self.action, Action::LairIdle | Action::LairTwitch) {
            // IDLE and IDLE_TWITCH: HAVE_ENEMY NAME "JLair2" selects APPROACH.
            self.set(Action::Walk);
            return;
        }
        if self.action != Action::Ready {
            // The named boss immediately returns from APPROACH to LAND_IDLE.
            self.set(Action::Ready);
            return;
        }
        let clip_done = self.time >= duration;
        let range = to.length_squared();
        // LAND_IDLE predicates in authored order, each transition stopping at its first
        // failed predicate (`ai/c_jabberwock.st:302-307`). A close failed melee at clip
        // end still draws the ranged chance before !RANGE "180" rejects it.
        if range < 180. * 180. && self.rand() < 0.2 {
            let action = if self.rand() < 0.666 { Action::Punch } else { Action::Bite };
            self.set(action);
        } else if clip_done && self.rand() < 0.333 && range >= 180. * 180. {
            // ATTACK_RANGED: SPIT's 0.333 chance is drawn before !NAME "JLair2" rejects
            // it, then FIRE's 0.666 chance, else BEAM (`ai/c_jabberwock.st:386-389`).
            self.rand();
            let action = if self.rand() < 0.666 { Action::FireReady } else { Action::BeamReady };
            self.set(action);
        } else if range >= 600. * 600. {
            self.velocity = to.with_z(0.).normalize_or_zero() * 400. + Vec3::Z * 320.;
            self.set(Action::Jump);
        } else if clip_done {
            self.set(Action::Ready);
        }
    }

    pub fn step(
        &mut self,
        kind: Kind,
        w: &World,
        eye: Vec3,
        ignore: bool,
        d: &Data,
        out: &mut Feedback,
    ) {
        let dt = STEP;
        let before = self.time;
        self.time += dt;
        self.pain_wait = (self.pain_wait - dt).max(0.);
        let duration = d.boss().duration(self.clip());
        if self.health <= 0. {
            self.time = self.time.min(duration + 1.);
            return;
        }
        let to = eye - self.at;
        let distance = to.truncate().length();
        let fov = !ignore && to.truncate().normalize_or_zero()
            .dot(vec2(self.yaw.cos(), self.yaw.sin())) >= (75_f32.to_radians()).cos();
        let sight = w.sweep(self.target(0).center, eye, Vec3::splat(0.5));
        let clear = !ignore && !sight.start_solid && sight.fraction >= 1.;
        if clear
            && !self.flying && !matches!(
                self.action,
                // The Lair's IDLE and IDLE_TWITCH run `behavior idle`, which never turns.
                Action::Beam | Action::Dive | Action::Jump | Action::Fall
                    | Action::LairIdle | Action::LairTwitch
            )
        {
            let wanted = to.y.atan2(to.x);
            let diff = (wanted - self.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            self.yaw += diff.clamp(-2.5 * dt, 2.5 * dt);
        }
        let frame_time = d.boss().frame(self.clip());
        let now = self.time;
        let crossed = |frame: f32| {
            let at = frame * frame_time;
            before < at && now >= at
        };
        for cue in d.boss().audio.between(
            self.clip(),
            crate::audio::events::Span {
                start: before,
                end: self.time,
                duration,
                frame_time,
                looping: self.loops(),
                entered: before == 0.,
            },
        ) {
            out.cue_sounds.push((cue.path, self.at));
        }
        match self.action {
            Action::Punch => {
                if crossed(4.) {
                    self.melee(w, eye, 5., 2., out);
                }
                if crossed(14.) {
                    self.melee(w, eye, 20., 400., out);
                }
            }
            Action::Bite => {
                if crossed(9.) {
                    self.melee(w, eye, 15., 50., out);
                }
            }
            Action::JumpLand => {
                if crossed(5.) {
                    self.melee(w, eye, 5., 2., out);
                }
            }
            Action::Spit => {
                if crossed(20.) {
                    self.emit(d, eye, true);
                }
            }
            Action::Fire | Action::FlyFire => {
                let frames = if self.action == Action::Fire {
                    &[3., 7., 11., 15., 19., 25., 29.][..]
                } else {
                    &[1., 5., 9., 13., 17.][..]
                };
                for frame in frames {
                    let cue = frame * d.boss().frame(self.clip());
                    let lo = (before / duration).floor() as u32;
                    let hi = (self.time / duration).floor() as u32;
                    for cycle in lo..=hi {
                        let at = cycle as f32 * duration + cue;
                        if before < at && self.time >= at {
                            self.emit(d, eye, false);
                        }
                    }
                }
            }
            _ => {}
        }
        if !ignore && matches!(self.action, Action::Beam | Action::BeamEnd) {
            let start = d
                .boss()
                .tag(
                    "tag_eye_emitter",
                    self.clip(),
                    self.time,
                    self.pose(),
                    self.loops(),
                )
                .translation;
            let direction = (self.aim - start).normalize_or_zero();
            let end = start + direction * 1600.;
            let wall = w.sweep(start, end, Vec3::splat(2.));
            self.beam = (!wall.start_solid).then_some((start, start.lerp(end, wall.fraction)));
            self.pulse -= dt;
            if self.pulse <= 0. {
                self.pulse += 0.25;
                let target = Target {
                    id: 0,
                    center: eye - Vec3::Z * 20.,
                    half: crate::collision::PLAYER_HALF,
                };
                if combat::contact(
                    &combat::Context {
                        world: w,
                        targets: &[target],
                    },
                    start,
                    end,
                    3.,
                )
                .is_some()
                {
                    out.damage += 5.;
                }
            }
        }
        let breathe = if matches!(self.action, Action::Ready | Action::Walk) && self.time >= duration {
            // Host oracle fixture only; the console build has no such branch.
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            { crate::sim_maps::probe::jabberwock_fire() }
            #[cfg(not(all(feature = "sim_maps_probe", not(target_os = "vita"))))]
            { false }
        } else {
            false
        };
        let mut lair_think = None;
        let target_center = eye - Vec3::Z * crate::movement::STANDING_EYE_HEIGHT
            + crate::collision::PLAYER_CENTER;
        if kind == Kind::Lair {
            self.lair_clock.get_or_insert_with(ServerClock::default)
                .advance(ServerClock::delivery(dt), false, |now| lair_think = Some(now));
            if let Some(now) = lair_think {
                let in_vision = (self.at + LAIR_CENTER).distance_squared(target_center) < 1000. * 1000.;
                self.track_lair_enemy(now, clear && in_vision, fov, ignore);
            }
        }
        match self.action {
            Action::Alert if self.time >= duration => {
                self.set(Action::Takeoff);
            }
            Action::Takeoff => {
                // Keep the foot-based hull until the flight origin has cleared the floor.
                self.move_air(&d.arena, Vec3::Z * (330. * dt));
                if self.at.z - self.home.z >= 148. {
                    self.flying = true;
                }
                if self.time >= duration {
                    self.set(if self.flying {
                        Action::Engage
                    } else {
                        Action::Ready
                    });
                    self.hold = 1.;
                }
            }
            Action::Engage => {
                self.engage(fov, to.length(), self.altitude(&d.arena));
                if self.action == Action::Dive { self.aim = eye - Vec3::Z * 20.; }
            }
            Action::Fly => {
                if !fov {
                    self.set(Action::Climb);
                } else if to.length() < 550. && self.rand() < 0.2 {
                    self.set(Action::FlyFire);
                    self.hold = 2. + self.rand();
                } else {
                    self.follow_air(&d.arena, eye, 330., 8.);
                }
            }
            Action::FlyFire => {
                if self.time >= self.hold { self.set(Action::Engage); }
                else if !ignore { self.follow_air(&d.arena, eye, 300., 6.); }
            }
            Action::Climb => {
                if !self.altitude(&d.arena).is_some_and(|h| h < 800.)
                    || !self.move_air(&d.arena, Vec3::Z * (330. * dt))
                {
                    if self.rand() < 0.666 {
                        self.set(Action::Circle);
                        self.hold = 2. + 2. * self.rand();
                    } else { self.set(Action::Engage); }
                }
            }
            Action::Circle => {
                if self.time >= self.hold { self.set(Action::Engage); }
                else {
                    self.yaw += dt;
                    self.move_air(&d.arena, vec3(self.yaw.cos(), self.yaw.sin(), 0.) * (270. * dt));
                }
            }
            Action::Search => {
                if fov { self.set(Action::Engage); }
                else if ignore { self.set(Action::Descend); }
                else { self.follow_air(&d.arena, eye, 270., 6.); }
            }
            Action::Dive => self.dive(&d.arena, w,
                (!ignore).then_some(Target { id: crate::dice::ALICE, center: eye - Vec3::Z * 20.,
                    half: crate::collision::PLAYER_HALF }), out),
            Action::DiveHit if self.time >= duration => self.set(Action::Engage),
            Action::DiveMiss | Action::Land => {
                // The ground hull drops under gravity after either hull swap.
                self.velocity.z = (self.velocity.z - 800. * dt).max(-800.);
                if !self.move_air(&d.arena, Vec3::Z * self.velocity.z * dt) {
                    self.velocity.z = 0.;
                }
                if self.time >= duration {
                    self.set(if self.action == Action::DiveMiss { Action::Takeoff } else { Action::Ready });
                }
            }
            Action::Descend => self.descend(&d.arena),
            Action::Ready | Action::Walk | Action::LairIdle | Action::LairTwitch if kind == Kind::Lair => {
                if breathe {
                    self.set(Action::FireReady);
                } else if let Some(now) = lair_think {
                    self.lair_think(now, duration, target_center - (self.at + LAIR_CENTER));
                }
            }
            Action::Ready | Action::Walk => {
                if self.action == Action::Walk && clear && distance > 175. {
                    self.at = combat::walk_body_boss(
                        &d.arena,
                        self.at,
                        to.truncate().normalize_or_zero().extend(0.)
                            * d.boss().clips["walk_1"].distance
                            * d.boss().def.scale
                            / duration
                            * dt,
                        vec3(72., 72., 114.),
                    );
                }
                if self.time >= duration {
                    if breathe {
                        self.set(Action::FireReady);
                    } else if !clear {
                        self.set(Action::Ready);
                    } else if distance > 600. {
                        let direction = to.truncate().normalize_or_zero().extend(0.);
                        if d.arena
                            .actor_footing(
                                self.at + direction * 320. + Vec3::Z * 64.,
                                Vec3::Z * 114.,
                                vec3(72., 72., 114.),
                                192.,
                            )
                            .is_some()
                        {
                            self.velocity = direction * 400. + Vec3::Z * 320.;
                            self.set(Action::Jump);
                        } else {
                            self.set(Action::FireReady);
                        }
                    } else if distance < 180. && self.rand() < 0.2 {
                        let action = if self.rand() < 0.666 {
                            Action::Punch
                        } else {
                            Action::Bite
                        };
                        self.set(action);
                    } else if distance >= 175. && self.rand() < 0.666 {
                        let choice = self.rand();
                        let action = if choice < 0.333 {
                            Action::Spit
                        } else {
                            Action::FireReady
                        };
                        self.set(action);
                    } else {
                        self.set(Action::Walk);
                    }
                }
            }
            // JumpAttack's launch delay is independent of the ready animation.
            Action::Jump if kind == Kind::Lair && self.time < 0.4 => {}
            Action::Jump | Action::Fall => {
                let body = self.target(0);
                let delta = self.velocity * dt;
                let trace = d.arena.sweep(body.center, body.center + delta, body.half);
                if !trace.start_solid {
                    self.at += delta * trace.fraction;
                }
                self.velocity.z -= 800. * dt;
                if self.velocity.z < 0. && trace.fraction < 1. && trace.normal.z > 0.65 {
                    self.velocity = Vec3::ZERO;
                    self.set(Action::JumpLand);
                } else if self.time > 3. {
                    self.velocity = Vec3::ZERO;
                    self.set(Action::Ready);
                } else if self.action == Action::Jump && self.time >= duration {
                    self.set(Action::Fall);
                }
            }
            Action::FireReady if self.time >= duration => {
                self.set(Action::Fire);
                self.hold = 1. + 3. * self.rand();
            }
            Action::Fire if self.time >= self.hold => self.set(Action::FireEnd),
            Action::BeamReady if self.time >= duration => {
                self.aim = eye;
                self.pulse = 0.;
                self.set(Action::Beam);
                self.hold = 1. + 2. * self.rand();
            }
            Action::Beam if self.time >= self.hold => self.set(Action::BeamEnd),
            Action::JumpLand if kind == Kind::Lair && self.time >= duration => {
                if !ignore && self.lair_clock.as_ref().is_some_and(|clock|
                    self.lair_enemy_until as f64 / 1000. > clock.elapsed_secs())
                    && (self.at + LAIR_CENTER).distance_squared(target_center) < 250. * 250.
                {
                    self.set(Action::Punch);
                } else {
                    self.set(Action::Ready);
                }
            }
            Action::Punch
            | Action::Bite
            | Action::Spit
            | Action::FireEnd
            | Action::BeamEnd
            | Action::JumpLand
            | Action::Pain
                if self.time >= duration =>
            {
                self.set(if self.flying {
                    Action::Engage
                } else if kind == Kind::Lair {
                    Action::Ready
                } else {
                    Action::Walk
                });
                self.hold = 1.;
            }
            _ => {}
        }
        let target = Target {
            id: 0,
            center: eye - Vec3::Z * 20.,
            half: crate::collision::PLAYER_HALF,
        };
        for s in &mut self.shots {
            if s.spiral && self.freeze_spirals {
                continue;
            }
            s.age += dt;
            if s.ended.is_some() {
                continue;
            }
            let end = s.at + s.velocity * dt;
            let half = if s.spiral { 8. } else { 12. };
            let hit = if ignore {
                None
            } else {
                combat::contact(
                    &combat::Context {
                        world: w,
                        targets: &[target],
                    },
                    s.at,
                    end,
                    half,
                )
            };
            let wall = w.sweep(s.at, end, Vec3::splat(half));
            if let Some((_, f)) = hit {
                out.damage += if s.spiral { 150. } else { 5. };
                out.impulse += s.velocity.normalize_or_zero() * if s.spiral { 400. } else { 20. };
                s.at = s.at.lerp(end, f);
                s.ended = Some(s.age);
            } else if wall.start_solid {
                s.ended = Some(s.age);
            } else {
                s.at = s.at.lerp(end, wall.fraction);
                if wall.fraction < 1. {
                    if !s.spiral && !s.bounced {
                        s.velocity -= 2. * wall.normal * s.velocity.dot(wall.normal);
                        s.velocity *= 0.5;
                        s.bounced = true;
                    } else {
                        s.ended = Some(s.age);
                    }
                }
            }
            if !s.spiral {
                s.velocity.z -= 800. * dt;
            }
            if s.age >= if s.spiral { 2.5 } else { 3. } {
                s.ended.get_or_insert(s.age);
            }
            if s.spiral && s.ended == Some(s.age) {
                out.spatial_sounds
                    .push(("sound/weapon/staff/explode1.wav", s.at));
                let offset = target.center - s.at;
                let fraction = (1. - offset.length() / 400.).max(0.);
                let sight = w.sweep(s.at, target.center, Vec3::ZERO);
                if !ignore
                    && hit.is_none()
                    && fraction > 0.
                    && !sight.start_solid
                    && sight.fraction >= 1.
                {
                    out.damage += 100. * fraction;
                    out.impulse += offset.normalize_or_zero() * 400. * fraction;
                }
            }
        }
        self.shots
            .retain(|s| s.ended.is_none_or(|t| s.age - t < 1.5));
    }
    pub fn validate(&self, kind: Kind) -> Result<()> {
        ensure!(
            self.at.is_finite()
                && self.home.is_finite()
                && self.at.abs().max_element() < 100000.
                && self.home.abs().max_element() < 100000.
                && self.yaw.is_finite()
                && self.velocity.is_finite()
                && self.velocity.length() < 4000.
                && self.aim.is_finite(),
            "Invalid boss transform"
        );
        ensure!(
            self.health.is_finite()
                && if kind == Kind::Lair {
                    self.health == 99999.
                } else {
                    (0. ..=2000.).contains(&self.health)
                },
            "Invalid boss health"
        );
        ensure!(
            self.time.is_finite()
                && (0. ..=120.).contains(&self.time)
                && self.hold.is_finite()
                && (0. ..=5.).contains(&self.hold)
                && self.pulse.is_finite()
                && self.pain_wait.is_finite()
                && self.shots.len() <= 128,
            "Invalid boss clock/resources"
        );
        ensure!(!self.landed || !self.flying, "Invalid boss flight phase");
        ensure!(kind == Kind::Lair || !matches!(self.action, Action::LairIdle | Action::LairTwitch),
            "Invalid lair idle state");
        ensure!(
            self.beam
                .is_none_or(|(a, b)| a.is_finite() && b.is_finite() && a.distance(b) <= 1601.),
            "Invalid eye beam"
        );
        for s in &self.shots {
            ensure!(
                s.at.is_finite()
                    && s.start.is_finite()
                    && s.velocity.is_finite()
                    && s.velocity.length() < 10000.
                    && s.age.is_finite()
                    && (0. ..=4.6).contains(&s.age)
                    && s.ended
                        .is_none_or(|e| e.is_finite() && e >= 0. && e <= s.age),
                "Invalid breath carrier"
            );
        }
        Ok(())
    }
}

/// Encounter checks on the stock map; a child of this module for the boss's private state.
#[cfg(test)]
#[path = "retail_ai_tests.rs"]
mod retail_ai_tests;

#[cfg(test)]
mod tests {
    use super::*;
    fn boss(kind: Kind) -> Boss {
        Boss::new(
            Transform {
                translation: Vec3::ZERO,
                rotation: Quat::IDENTITY,
            },
            kind,
        )
    }
    fn hit(damage: f32) -> Hit {
        Hit {
            id: 0,
            damage,
            kind: combat::DamageKind::Blunderbuss,
            knockback: Vec3::ZERO,
        }
    }
    fn ready_at(range: Vec3, clip_done: bool, clear: bool, retained: bool, seed: u32) -> Boss {
        let mut b = boss(Kind::Lair);
        b.random = seed;
        if retained { b.track_lair_enemy(50, true, true, false); }
        b.track_lair_enemy(100, clear, clear, false);
        b.time = if clip_done { 1.5 } else { 0.1 };
        b.lair_think(100, 1.5, range);
        b
    }

    #[test]
    fn lair_uses_strict_3d_ranges_and_does_not_gate_retained_enemies_on_sight() {
        for clear in [true, false] {
            let pick = |range, done| ready_at(range, done, clear, !clear, 1).action;
            assert_eq!(pick(Vec3::X * 179., false), Action::Punch);
            let at_180 = vec3(108., 0., 144.);
            assert_eq!(pick(at_180, false), Action::Ready);
            assert_eq!(pick(at_180, true), Action::FireReady);
            assert_eq!(pick(Vec3::X * 400., false), Action::Ready);
            assert_eq!(pick(Vec3::X * 400., true), Action::FireReady);
            assert_eq!(pick(Vec3::X * 599., false), Action::Ready);
            assert_eq!(pick(Vec3::X * 599., true), Action::FireReady);
            for range in [vec3(480., 0., 360.), Vec3::X * 601.] {
                assert_eq!(pick(range, false), Action::Jump);
                assert_eq!(pick(range, true), Action::FireReady);
                assert_eq!(ready_at(range, true, clear, !clear, 0x7abbe12).action, Action::Jump);
            }
        }
        assert_eq!(ready_at(Vec3::X * 601., false, false, false, 1).action, Action::LairIdle);
    }

    /// The generator state after `n` selector draws from `seed`.
    fn drawn(seed: u32, n: usize) -> u32 {
        let mut b = boss(Kind::Lair);
        b.random = seed;
        for _ in 0..n { b.rand(); }
        b.random
    }

    #[test]
    fn lair_selector_draws_in_stock_predicate_order() {
        // S70 case: seed 3, 400 units, completed Ready clip. Ranged chance 0.00019
        // passes, the rejected spit chance spends 0.04701, and fire's 0.70441 fails.
        let mut probe = boss(Kind::Lair);
        probe.random = 3;
        let draws = [probe.rand(), probe.rand(), probe.rand()];
        for (got, want) in draws.iter().zip([0.00019, 0.04701, 0.70441]) {
            assert!((got - want).abs() < 5e-6, "{draws:?}");
        }
        let b = ready_at(Vec3::X * 400., true, true, false, 3);
        assert_eq!(b.action, Action::BeamReady);
        assert_eq!(b.random, drawn(3, 3));
        // A close failed melee at clip end still draws the ranged chance.
        let seed = (1..).find(|&s| {
            let mut p = boss(Kind::Lair);
            p.random = s;
            p.rand() >= 0.2
        }).unwrap();
        let b = ready_at(Vec3::X * 100., true, true, false, seed);
        assert_eq!(b.action, Action::Ready);
        assert_eq!(b.random, drawn(seed, 2));
        let b = ready_at(Vec3::X * 100., false, true, false, seed);
        assert_eq!(b.random, drawn(seed, 1));
        // Beyond 180 before the clip ends nothing is drawn.
        assert_eq!(ready_at(Vec3::X * 400., false, true, false, seed).random, seed);
    }

    #[test]
    fn lair_idle_has_the_authored_twitch_opportunity_after_twelve_seconds() {
        let mut b = boss(Kind::Lair);
        b.random = 1;
        let mut clips = Vec::new();
        for tick in 0..=600u64 {
            let now = tick * 50;
            b.lair_think(now, 1.5, Vec3::X * 100.);
            clips.push((now, b.clip()));
            b.time += 0.05;
        }
        let first = clips.iter().find(|c| c.1 == "twitch").map(|c| c.0);
        assert!(first.is_some_and(|t| t > 12_000), "first twitch at {first:?}");
        assert!(clips.iter().all(|c| matches!(c.1, "idle1" | "twitch")));
    }

    #[test]
    fn lair_idle_state_time_is_strictly_greater_than_twelve_seconds() {
        let mut b = boss(Kind::Lair);
        b.lair_think(0, 1.5, Vec3::X * 100.);
        assert_eq!(b.action, Action::LairIdle);
        let seed = b.random;
        // A clip that ends exactly 12 s after entering IDLE does not draw the twitch CHANCE.
        b.time = 1.5;
        b.lair_think(12_000, 1.5, Vec3::X * 100.);
        assert_eq!((b.action, b.random), (Action::LairIdle, seed));
        b.time = 1.5;
        b.lair_think(12_050, 1.5, Vec3::X * 100.);
        assert_eq!(b.random, drawn(seed, 1), "one CHANCE once STATE_TIME 12 has passed");
    }

    #[test]
    fn lair_acquisition_needs_fov_and_retries_while_a_held_enemy_refreshes_without_it() {
        let mut b = boss(Kind::Lair);
        b.track_lair_enemy(0, true, false, false);
        assert_eq!(b.lair_enemy_until, 0, "clear but outside the FOV");
        let retry = b.lair_scan_at;
        assert!((800..1200).contains(&retry), "{retry}");
        b.track_lair_enemy(retry - 50, true, true, false);
        assert_eq!(b.lair_enemy_until, 0, "no attempt before the retry time");
        b.track_lair_enemy(retry, true, true, false);
        assert_eq!(b.lair_enemy_until, retry + 30_000);
        b.track_lair_enemy(retry + 50, true, false, false);
        assert_eq!(b.lair_enemy_until, retry + 30_050, "in-range sight refreshes without FOV");
        b.track_lair_enemy(retry + 100, false, false, false);
        assert_eq!(b.lair_enemy_until, retry + 30_050, "cover does not clear the enemy");
        let lost = retry + 30_050;
        b.track_lair_enemy(lost, true, false, false);
        assert_eq!(b.lair_enemy_until, lost, "reacquisition needs FOV again");
        assert!((lost + 800..lost + 1200).contains(&b.lair_scan_at));
        let mut legacy = serde_json::to_value(&b).unwrap();
        for key in ["lair_scan_at", "lair_scan_rng", "lair_idle_since"] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        let legacy: Boss = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.lair_scan_at, 0, "a legacy save attempts at once");
        b.track_lair_enemy(lost + 10, true, true, true);
        assert_eq!(b.lair_enemy_until, 0);
    }

    #[test]
    fn lair_pain_is_prioritized_at_ready_and_cannot_interrupt_a_ground_attack() {
        let mut b = boss(Kind::Lair);
        b.random = 1;
        b.hit(hit(120.), Kind::Lair);
        assert_eq!(b.action, Action::Ready);
        b.lair_think(50, 1.5, Vec3::X * 601.);
        assert_eq!(b.action, Action::Pain, "pain precedes enemy loss and attack selection");
        for action in [Action::Punch, Action::Bite, Action::FireReady, Action::Fire, Action::FireEnd,
            Action::BeamReady, Action::Beam, Action::BeamEnd, Action::Jump, Action::Fall, Action::JumpLand]
        {
            let mut b = boss(Kind::Lair);
            b.set(action);
            let seed = b.random;
            b.hit(hit(120.), Kind::Lair);
            assert_eq!(b.action, action);
            assert!(!b.lair_pain);
            assert_eq!(b.random, seed);
        }
    }

    #[test]
    fn lair_is_survival_and_cannot_be_killed_by_any_weapon() {
        let mut b = boss(Kind::Lair);
        b.hit(hit(999999.), Kind::Lair);
        assert_eq!(b.health, 99999.);
        assert_ne!(b.action, Action::Dead);
        b.validate(Kind::Lair).unwrap();
    }
    #[test]
    fn strict_health_gate_is_only_checked_on_engage_and_does_not_interrupt_breath() {
        let mut b = boss(Kind::Grounds);
        b.flying = true;
        b.set(Action::FlyFire);
        b.hit(hit(1000.), Kind::Grounds);
        assert_eq!(b.action, Action::FlyFire);
        b.engage(true, 450., Some(800.));
        assert_eq!(b.action, Action::Fly);
        b.set(Action::Dive);
        b.hit(hit(1.), Kind::Grounds);
        assert_eq!(b.action, Action::Dive);
        b.engage(true, 1000., Some(800.));
        assert_eq!(b.action, Action::Descend);
    }
    #[test]
    fn aerial_gate_orders_floor_altitude_before_rng() {
        let mut b = boss(Kind::Grounds);
        let w = World::fixture(&[(vec3(-800., -800., -40.), vec3(800., 800., 0.))]);
        b.at.z = 350.;
        let rng = b.random;
        b.engage(true, 800., b.altitude(&w));
        assert_eq!(b.action, Action::Fly);
        assert_eq!(b.random, rng);
        b.engage(false, 600., Some(400.));
        assert_eq!(b.action, Action::Climb);
        b.engage(false, 600., Some(401.));
        assert_eq!(b.action, Action::Search);
    }

    #[test]
    fn dive_hit_and_blocked_miss_use_distinct_hulls_and_landing_is_bounded() {
        let mut b = boss(Kind::Grounds);
        b.flying = true;
        b.set(Action::Dive);
        b.aim = Vec3::X * 100.;
        let empty = World::fixture(&[]);
        let player = Target { id: crate::dice::ALICE, center: vec3(85., 0., 27.), half: Vec3::splat(12.) };
        let mut feedback = Feedback::default();
        b.dive(&empty, &empty, Some(player), &mut feedback);
        assert_eq!(b.action, Action::DiveHit);
        assert_eq!(feedback.damage, 25.);
        assert_eq!(b.target(0).center.z, 27.);

        let blocked = World::fixture(&[(vec3(73., -200., -200.), vec3(90., 200., 260.))]);
        let mut b = boss(Kind::Grounds);
        b.flying = true;
        b.set(Action::Dive);
        b.aim = Vec3::X * 100.;
        let mut feedback = Feedback::default();
        b.dive(&blocked, &blocked, Some(player), &mut feedback);
        assert_eq!(feedback.damage, 0.);
        assert_eq!(b.action, Action::DiveMiss);
        assert!(!b.flying && b.target(0).center.z == 123.);
        b.flying = true;
        b.set(Action::Descend);
        b.time = 2.;
        let at = b.at;
        b.descend(&blocked);
        assert_eq!(b.action, Action::Land);
        assert!(!b.flying && b.landed && b.at == at);
    }
    #[test]
    fn only_eligible_current_hits_interrupt_jabberwock() {
        let mut b = boss(Kind::Grounds);
        b.set(Action::Fire);
        b.random = 57;
        b.hit(hit(40.), Kind::Grounds);
        b.hit(hit(40.), Kind::Grounds);
        assert_eq!(b.action, Action::Fire);
        b.set(Action::Land);
        b.hit(hit(80.), Kind::Grounds);
        assert_eq!(b.action, Action::Land);
        b.set(Action::Fire);
        b.pain_wait = 0.9; // Old checkpoint cooldown is not an immunity gate.
        b.hit(hit(80.), Kind::Grounds);
        assert_eq!(b.action, Action::Pain);
    }
    #[test]
    fn death_is_final_and_retires_attacks() {
        let mut b = boss(Kind::Grounds);
        b.beam = Some((Vec3::ZERO, Vec3::X));
        assert!(b.hit(hit(2000.), Kind::Grounds).is_none());
        let serial = b.serial;
        b.hit(hit(10.), Kind::Grounds);
        assert_eq!(b.serial, serial);
        assert_eq!(b.action, Action::Dead);
        assert!(b.beam.is_none() && b.shots.is_empty());
        b.validate(Kind::Grounds).unwrap();
    }
    #[test]
    fn non_finite_hits_and_corrupt_positions_do_not_enter_simulation() {
        let mut b = boss(Kind::Grounds);
        b.hit(hit(f32::NAN), Kind::Grounds);
        assert_eq!(b.health, 2000.);
        b.at.x = f32::INFINITY;
        assert!(b.validate(Kind::Grounds).is_err());
    }
}
