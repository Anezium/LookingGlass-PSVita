//! Saved sentient damage reactions. None of these clocks grants invulnerability.
use crate::{combat::DamageKind, water::Liquid};
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};

const FRAME: f64 = 0.05;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum FireSource {
    World,
    Alice,
    Demon,
    Actor(usize),
    /// A hostile actor whose producer publishes the means but not its identity.
    Enemy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FireMeans {
    Lava,
    Fire,
    FireBlockable,
    Cannon,
    EyeBeam,
    FireSword,
}

impl FireMeans {
    /// The six catch-fire means of fgame's damage dispatch. Lava arrives
    /// through the liquid clock, not a weapon kind. No producer in the port
    /// publishes `fire_blockable` yet; it keeps its own probability row.
    pub(crate) fn from_hit(kind: DamageKind) -> Option<Self> {
        Some(match kind {
            DamageKind::Fire => Self::Fire,
            DamageKind::Blunderbuss => Self::Cannon,
            DamageKind::FireSword | DamageKind::DemonFire => Self::FireSword,
            // The Eyestaff beam and comet carry `meansofdeath eyebeam`.
            DamageKind::EyeStaff => Self::EyeBeam,
            _ => return None,
        })
    }

    pub(crate) fn probability(self) -> f32 {
        match self {
            Self::Lava | Self::Cannon | Self::FireSword => 1.,
            Self::EyeBeam => 0.05,
            Self::Fire | Self::FireBlockable => 0.2,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Receiver {
    Player,
    Actor,
}

impl Receiver {
    fn burn_rules(self) -> (f32, f32) {
        match self {
            Self::Player => (0.15, 2.),
            Self::Actor => (0.30, 4.),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Burn {
    pub source: FireSource,
    pub kind: DamageKind,
    pub damage: f32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Ignition {
    active: Option<Fire>,
    seed: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Fire {
    source: FireSource,
    duration: f64,
    elapsed: f64,
    next_frame: u16,
}

impl Ignition {
    /// Start a burn when the gate passes. `com_blood` and the strict draw
    /// `(rand & 32767) / 32768 < p` come before every immunity gate, so a
    /// refused hit still consumes the draw.
    pub(crate) fn try_start(
        &mut self, receiver: Receiver, blood: bool, means: FireMeans, source: FireSource,
    ) {
        let draw = |seed: &mut u32| crate::dice::crt_draw(seed) as f32 / 32768.;
        if !blood || draw(&mut self.seed) >= means.probability() || self.active.is_some() {
            return;
        }
        let (_, base) = receiver.burn_rules();
        let _cosmetic_draw = draw(&mut self.seed);
        self.active = Some(Fire {
            source,
            duration: f64::from(base * (1. + draw(&mut self.seed))),
            elapsed: 0.,
            next_frame: 1,
        });
    }

    pub(crate) fn advance(&mut self, dt: f32, liquid: Liquid, receiver: Receiver) -> impl Iterator<Item = Burn> {
        let result = if matches!(liquid, Liquid::Water | Liquid::Slime) {
            self.clear();
            None
        } else if dt.is_finite() && dt > 0. {
            self.active.as_mut().map(|fire| {
                fire.elapsed += f64::from(dt);
                let mut count = 0;
                while f64::from(fire.next_frame) * FRAME <= fire.elapsed + 1e-7
                    && f64::from(fire.next_frame) * FRAME < fire.duration
                {
                    fire.next_frame += 1;
                    count += 1;
                }
                (fire.source, count)
            })
        } else {
            None
        };
        if self.active.as_ref().is_some_and(|fire| fire.elapsed >= fire.duration) {
            self.clear();
        }
        result.into_iter().flat_map(move |(source, count)| {
            (0..count).map(move |_| Burn {
                source, kind: DamageKind::OnFire, damage: receiver.burn_rules().0,
            })
        })
    }

    pub(crate) fn clear(&mut self) {
        self.active = None;
    }

    pub(crate) fn valid(&self) -> bool {
        self.active.as_ref().is_none_or(|fire| {
            (2. ..8.).contains(&fire.duration)
                && (0. ..fire.duration).contains(&fire.elapsed)
                && (1..=160).contains(&fire.next_frame)
                && ((fire.elapsed + 1e-7) / FRAME).floor() as u16 + 1 == fire.next_frame
        })
    }

    pub(crate) fn burning(&self) -> bool {
        self.active.is_some()
    }

    #[cfg(test)]
    pub(crate) fn source(&self) -> Option<FireSource> {
        self.active.as_ref().map(|fire| fire.source)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum PainClip {
    Front,
    Left,
    Right,
    Wet,
    StrongLeft,
    StrongRight,
    Knockdown,
}

impl PainClip {
    pub(crate) const ALL: [Self; 7] = [
        Self::Front, Self::Left, Self::Right, Self::Wet, Self::StrongLeft,
        Self::StrongRight, Self::Knockdown,
    ];

    pub(crate) fn model(self) -> &'static str {
        match self {
            Self::Front => "pain_front",
            Self::Left => "pain_left",
            Self::Right => "pain_right",
            Self::Wet | Self::StrongLeft => "pain_strong_left",
            Self::StrongRight => "pain_strong_right",
            Self::Knockdown => "pain_knockdown",
        }
    }

    pub(crate) fn duration(self) -> f32 {
        match self {
            Self::Front | Self::Left | Self::Right => 0.65,
            Self::Wet | Self::StrongLeft => 1.05,
            Self::StrongRight => 1.1,
            Self::Knockdown => 2.8,
        }
    }

    pub(crate) fn sound(self) -> &'static str {
        match self {
            Self::Front => "sound/character/alice/pain1.wav",
            Self::Left => "sound/character/alice/pain3.wav",
            Self::Right => "sound/character/alice/pain4.wav",
            Self::Wet => "sound/character/alice/pain_water1.wav",
            Self::StrongLeft => "sound/character/alice/pain_strong1.wav",
            Self::StrongRight => "sound/character/alice/pain_strong2.wav",
            Self::Knockdown => "sound/character/alice/pain_knockdown.wav",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct Pain {
    pub clip: PainClip,
    pub full_body: bool,
    pub elapsed: f32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct PainState {
    pub current: Option<Pain>,
    cooldown: f32,
    seed: u32,
    // A hit can arrive between movement steps, including before a save.
    // Old saves only carry the animation, which must not synthesize a hit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    damage_pending: bool,
}

impl PainState {
    pub(crate) fn mark_damage(&mut self) {
        self.damage_pending = true;
    }

    pub(crate) fn take_damage_signal(&mut self) -> bool {
        std::mem::take(&mut self.damage_pending)
    }

    pub(crate) fn rope_release_draw(&mut self) -> f32 {
        // fgamex86 0x100aca80 calls the CRT RNG at 0x10109fd6.
        crate::dice::crt_draw(&mut self.seed) as f32 / 32768.
    }

    pub(crate) fn request(&mut self, damage: f32, wet: bool, yaw: f32, incoming: Vec3) {
        if self.cooldown > 0. || self.current.is_some() {
            return;
        }
        let toward_source = -incoming.truncate().normalize_or_zero();
        let (sin, cos) = yaw.sin_cos();
        let facing = vec2(cos, sin);
        let forward = facing.dot(toward_source);
        let left = facing.perp_dot(toward_source);
        let side = if left.abs() > forward.abs() { left.signum() } else { 0. };
        let full_body = !wet && damage >= 23.;
        let clip = match (wet, full_body, side) {
            (true, _, _) => PainClip::Wet,
            (_, false, 1.) => PainClip::Right,
            (_, false, -1.) => PainClip::Left,
            (_, true, 1.) => PainClip::StrongRight,
            (_, true, -1.) => PainClip::StrongLeft,
            (_, true, _) if forward > 0. && crate::dice::crt_draw(&mut self.seed) < 16384 => PainClip::Knockdown,
            _ => PainClip::Front,
        };
        self.current = Some(Pain { clip, full_body, elapsed: 0. });
    }

    pub(crate) fn begin(&mut self) {
        self.cooldown = 2.5;
    }

    pub(crate) fn tick(&mut self, dt: f32) {
        self.cooldown = (self.cooldown - dt).max(0.);
    }

    pub(crate) fn clear(&mut self) {
        self.current = None;
        self.cooldown = 0.;
        self.damage_pending = false;
    }

    /// Port guard for REVIEW-W2 P2-4: a ledge or script hold resets the action
    /// layer, so a pain already playing on it ends there and cannot lock
    /// movement after the hold. A pain requested during the hold has not
    /// started; it waits for the action layer. The reaction cooldown stays.
    pub(crate) fn release_for_hold(&mut self) {
        if self.current.is_some_and(|p| p.elapsed > 0.) {
            self.current = None;
        }
    }

    pub(crate) fn valid(&self) -> bool {
        (0. ..=2.5).contains(&self.cooldown)
            && self.current.is_none_or(|p| (0. ..=p.clip.duration() + 1e-5).contains(&p.elapsed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_burn_retains_first_source_until_strict_deadline_or_extinguish() {
        let mut b = Ignition::default();
        b.try_start(Receiver::Player, false, FireMeans::Lava, FireSource::World);
        assert!(!b.burning());
        b.try_start(Receiver::Player, true, FireMeans::Cannon, FireSource::Alice);
        b.try_start(Receiver::Player, true, FireMeans::FireSword, FireSource::Actor(7));
        assert_eq!(b.advance(0.049, Liquid::Lava, Receiver::Player).count(), 0);
        let mut b: Ignition = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert!(b.valid());
        assert_eq!(b.advance(0.001, Liquid::Lava, Receiver::Player).next(), Some(Burn {
            source: FireSource::Alice, kind: DamageKind::OnFire, damage: 0.15,
        }));
        for liquid in [Liquid::Water, Liquid::Slime] {
            let mut wet = b.clone();
            assert_eq!(wet.advance(0.1, liquid, Receiver::Player).count(), 0);
            assert!(!wet.burning());
        }
        let mut actor = Ignition::default();
        actor.try_start(Receiver::Actor, true, FireMeans::Lava, FireSource::World);
        assert_eq!(actor.advance(0.05, Liquid::Dry, Receiver::Actor).next().unwrap().damage, 0.3);
        assert!(actor.advance(10., Liquid::Dry, Receiver::Actor).count() > 0);
        assert!(!actor.burning());
    }

    /// A seed whose next CRT draw is exactly `draw`.
    fn seed_for(draw: u32) -> u32 {
        (0..u32::MAX).find(|s| crate::dice::crt_draw(&mut s.clone()) == draw).unwrap()
    }

    #[test]
    fn catch_fire_gate_is_a_strict_unit_threshold_behind_com_blood() {
        for (means, p) in [
            (FireMeans::Lava, 1.), (FireMeans::Cannon, 1.), (FireMeans::FireSword, 1.),
            (FireMeans::Fire, 0.2), (FireMeans::FireBlockable, 0.2), (FireMeans::EyeBeam, 0.05),
        ] {
            assert_eq!(means.probability(), p);
            // `(rand & 32767) / 32768 < p`: the last draw below p ignites, the first at or above does not.
            let first_refused = (p * 32768_f32).ceil() as u32;
            let start = |draw: u32, blood: bool| {
                let mut b = Ignition { active: None, seed: seed_for(draw) };
                b.try_start(Receiver::Actor, blood, means, FireSource::Alice);
                b.burning()
            };
            assert!(start(first_refused - 1, true), "{means:?} below its threshold");
            if first_refused <= 32767 {
                assert!(!start(first_refused, true), "{means:?} at its threshold");
            }
            assert!(!start(0, false), "{means:?} with com_blood off");
        }
        assert_eq!(FireMeans::from_hit(DamageKind::EyeStaff), Some(FireMeans::EyeBeam));
        assert_eq!(FireMeans::from_hit(DamageKind::DemonFire), Some(FireMeans::FireSword));
        assert_eq!(FireMeans::from_hit(DamageKind::Knife), None);
        assert_eq!(FireMeans::from_hit(DamageKind::OnFire), None, "a burn never re-ignites itself");
    }

    #[test]
    fn active_fire_keeps_its_first_attacker_until_expiry() {
        let mut b = Ignition::default();
        b.try_start(Receiver::Actor, true, FireMeans::FireSword, FireSource::Actor(4));
        b.try_start(Receiver::Actor, true, FireMeans::Cannon, FireSource::Alice);
        assert_eq!(b.source(), Some(FireSource::Actor(4)));
        let ticks: Vec<_> = b.advance(10., Liquid::Dry, Receiver::Actor).collect();
        assert!(ticks.iter().all(|t| t.source == FireSource::Actor(4) && t.damage == 0.3));
        assert!(!b.burning());
        // A later hit after expiry may start a new fire with its own attacker.
        b.try_start(Receiver::Actor, true, FireMeans::Cannon, FireSource::Alice);
        assert_eq!(b.source(), Some(FireSource::Alice));
    }

    #[test]
    fn pain_chooses_native_side_threshold_and_water_override() {
        for (damage, wet, expected, whole) in [
            (22.99, false, PainClip::Right, false),
            (23., false, PainClip::StrongRight, true),
            (40., true, PainClip::Wet, false),
        ] {
            let mut pain = PainState::default();
            pain.request(damage, wet, 0., -Vec3::Y);
            let p = pain.current.unwrap();
            assert_eq!((p.clip, p.full_body), (expected, whole));
            pain.begin();
            pain.current = None;
            pain.tick(2.499);
            pain.request(1., false, 0., Vec3::ZERO);
            assert!(pain.current.is_none());
            pain.tick(0.002);
            pain.request(1., false, 0., Vec3::ZERO);
            assert_eq!(pain.current.unwrap().clip, PainClip::Front);
        }
    }
}
