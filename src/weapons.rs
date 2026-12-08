//! Weapon presentation with swept contacts for supported Rust combat actors.
use crate::mesh::Mesh;
mod blast;
mod bomb;
mod bomb_art;
pub mod check;
mod croquet_check;
pub mod dice_watch_check;
mod heavy;
mod heavy_art;
pub(crate) use heavy_art::EnemyBeam;
pub mod heavy_check;
mod ice;
pub(crate) use ice::Occupants as IceOccupants;
mod ice_jacks_art;
pub mod ice_jacks_check;
mod jacks;
mod lights;
pub mod mallet_jack_check;
mod projectile;
pub mod route_heavy;
mod skool_check;
mod trail;
use crate::{
    assets::Assets,
    collision::World,
    combat::{self, Context as CombatContext, Hit},
    inventory::WEAPONS,
    skeletal::{Animation, Definition, Transform},
    tan, texture,
};
use anyhow::{ensure, Context, Result};
use crate::powerups::reaction::PainClip;
use macroquad::{
    miniquad::{BlendFactor, BlendState, Equation, ShaderSource},
    prelude::*,
};
pub(crate) use projectile::Projectile;
use std::sync::Arc;

/// The Vorpal Blade's melee volume (40 units, native +-15 X/Y and 0..24 Z) for
/// headless route drivers, which use the same contact rules as the live weapon.
pub(crate) fn blade_melee(ctx: &CombatContext<'_>, origin: Vec3, aim: Vec3) -> Vec<Hit> {
    projectile::melee(ctx, origin, aim)
}

/// The dry primary stream has no persistent damage state. Replay drivers use
/// this same contact function after the ordinary action has paid for a pulse.
pub(crate) fn ice_primary(ctx: &CombatContext<'_>, origin: Vec3, aim: Vec3) -> Option<Hit> {
    ice::State::default().primary(ctx, origin, aim).0
}

/// The enemy a fired card locks onto: Alice's 90-degree, 2,048-unit acquisition cone.
pub(crate) fn acquire_target(ctx: &CombatContext<'_>, eye: Vec3, aim: Vec3) -> Option<usize> {
    projectile::target(ctx, eye - Vec3::Z * crate::movement::EYE_HEIGHT, aim)
}

pub(crate) fn trace_candidate(ctx: &CombatContext<'_>, origin: Vec3, target: combat::Target) -> bool {
    projectile::can_trace_target(ctx, origin, target)
}
pub(crate) fn enemy_candidate(target: &combat::Target) -> bool {
    projectile::enemy_candidate(target)
}

pub const ACTION_CLIPS: [&str; 20] = [
    "wep_switch",
    "knife_att_1_prim_01",
    "knife_att_1_prim_02",
    "knife_att_1_prim_03",
    "knife_att_1_alt",
    "cards_att_prim",
    "cards_att_1_alt",
    "mallet_att_3_prim_01",
    "mallet_att_3_prim_02",
    "mallet_att_3_alt",
    "dice_att",
    "deadtime_watch",
    "wand_att_2_prim",
    "wand_att_2_alt",
    "staff_att_prim_middle",
    "staff_att_prim_end",
    "staff_att_alt_start",
    "staff_att_alt_middle",
    "staff_att_alt_end",
    "buss_att",
];
pub(crate) const KNIFE_SPIN: &str = "sound/weapon/knife/knife_spin.wav";
pub(crate) const WEAPON_REAPPEAR: &str = "sound/weapon/shared/weapon_reappear.wav";

const EXTRA_MODELS: [&str; 7] = [
    "w_card_loose",
    "croquetball",
    "w_throwndice",
    "prj_knife",
    "w_playingcard",
    "prj_cardmirv",
    "prj_carddrunk",
];
pub fn supported(weapon: usize) -> bool {
    weapon < 10
}
fn one() -> u8 {
    1
}
fn already_paid() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Action {
    Equip(usize),
    Attack { alternate: bool },
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Playing {
    pub action: Action,
    pub clip: usize,
    pub time: f32,
    pub duration: f32,
    pub frame_time: f32,
    pub aim: Vec3,
    fired: bool,
    sounded: bool,
    // Old saves charged at click, before their release. Never debit them again.
    #[serde(default = "already_paid")]
    paid: bool,
    #[serde(default)]
    stage: crate::weapon_rules::Stage,
}
#[derive(Default, Debug)]
pub struct Events {
    pub fire: bool,
    pub sound: bool,
    emissions: Vec<Emission>,
    pub notice: Option<&'static str>,
    pub stops: usize,
    stop_times: Vec<f32>,
    pub blade_return: bool,
    root_motion_local: Vec3,
    pain_sound: Option<&'static str>,
}
#[derive(Debug)]
struct Emission {
    weapon: usize,
    play: Playing,
    fire: bool,
    sound: bool,
    charge_wall: bool,
    at: f32,
    pose: Vec<Transform>,
    anchors: Option<[Transform; 3]>,
}
/// Audio loop-cue id for a weapon source (`namespace` 1..=4).
///
/// 64-bit targets keep the original layout: each source owns a 2^32-wide range above the
/// level ids. On 32-bit targets (`usize` is 32 bits wide) the same four ranges are packed
/// at `namespace * 0x1000_0000`, still above every level-defined cue id (all below
/// `0x1000_0000`), so loop cues of different sources and levels never collide.
fn weapon_loop_id(namespace: usize, id: u32) -> usize {
    if cfg!(target_pointer_width = "64") {
        (((namespace as u64) << 32) | id as u64) as usize
    } else {
        namespace * 0x1000_0000 + (id as usize & 0x0FFF_FFFF)
    }
}

impl Events {
    /// Authored local-space translation over this update's attack phase.
    /// The caller rotates it with Alice's body yaw and sweeps her collision body.
    pub fn blunderbuss_recoil_local(&self) -> Vec3 {
        self.root_motion_local
    }
    pub fn attach_contacts(&mut self, mut anchors: impl FnMut(&[Transform]) -> [Transform; 3]) {
        for e in &mut self.emissions {
            if !e.pose.is_empty() {
                e.anchors = Some(anchors(&e.pose));
            }
        }
    }
}
/// A pain clip's length is combat timing and its pose is cosmetic. A missing,
/// malformed or retimed clip is replaced by a clip of the authored length that
/// poses no bone and moves no root, so Alice still loads, keeps her current
/// pose, and pain lasts exactly as long.
fn load_pain_clip(assets: &mut Assets, p: PainClip, bones: usize) -> Animation {
    let path = format!("models/alice/{}.ska", p.model());
    let loaded = assets.read(&path).and_then(|bytes| Animation::parse(&bytes, bones)).and_then(|clip| {
        ensure!((clip.duration() - p.duration()).abs() < 1e-5,
            "changed timing: {} s instead of {} s", clip.duration(), p.duration());
        Ok(clip)
    });
    loaded.unwrap_or_else(|e| {
        eprintln!("[lg/weapons] Alice pain animation {path} fallback to a timing-only clip: {e:#}");
        timing_only_pain_clip(p)
    })
}

fn timing_only_pain_clip(p: PainClip) -> Animation {
    Animation {
        frames: vec![crate::skeletal::Frame {
            pose: Vec::new(),
            delta: Vec3::ZERO,
            min: Vec3::ZERO,
            max: Vec3::ZERO,
        }],
        frame_time: p.duration(),
        distance: 0.,
    }
}

fn attack_root_delta(clip: &Animation, from: f32, to: f32) -> Vec3 {
    let start = from / clip.frame_time;
    let end = to / clip.frame_time;
    let mut delta = Vec3::ZERO;
    // The final SKA sample has no following segment and contributes no root delta.
    for frame in start.floor() as usize..(end.ceil() as usize).min(clip.frames.len().saturating_sub(1)) {
        let frame_start = frame as f32;
        let fraction = (end.min(frame_start + 1.) - start.max(frame_start)).max(0.);
        delta += clip.frames[frame].delta * fraction;
    }
    delta
}
impl Playing {
    pub fn frame(&self) -> f32 {
        self.time / self.frame_time
    }
    #[cfg(test)]
    fn advance(&mut self, dt: f32) -> Events {
        if dt <= 0. {
            return Events::default();
        }
        self.time = (self.time + dt).min(self.duration);
        let (fire, sound) = match self.clip {
            0 => (5., 4.),
            1..=3 => (7., 5.),
            4 => (8., 6.),
            5 => (0., 0.),
            6 => (7., 7.),
            7 | 8 => (7., 0.),
            9 => (13., 2.),
            10 => (7., 7.),
            11 => (22., 22.),
            _ => unreachable!(),
        };
        let e = Events {
            fire: !self.fired && self.frame() >= fire,
            sound: !self.sounded && self.frame() >= sound,
            ..Default::default()
        };
        self.fired |= e.fire;
        self.sounded |= e.sound;
        e
    }
    pub fn alternate(&self) -> bool {
        matches!(self.action, Action::Attack { alternate: true })
    }
}
pub struct Actions {
    clips: Arc<[Animation]>,
    pain_clips: Arc<[Animation]>,
    pub playing: Option<Playing>,
    pub selected: usize,
    pub pose: Vec<Transform>,
    start: Vec<Transform>,
    variation: usize,
    cooldowns: [f32; 10],
    blade_clock: Option<f32>,
    jack_clock: Option<[f32; 2]>,
    jacks_clock: Option<[f32; 2]>,
    return_pending: bool,
    pub time_stopped: bool,
    // Backend capability gate. Rules for unfinished toys can be exercised by
    // headless checks without enabling pretend attacks in gameplay.
    available: [bool; 10],
}
/// Internal presentation slot, distinct from any weapon/prop in the archives.
pub const UNARMED: usize = 10;
#[derive(Default, Clone)]
pub struct WeaponInput {
    pub dice: u8,
    pub selected: usize,
    /// Current held mode (false primary / true alternate); None is release.
    /// A one-frame Some is a tap, not a request queued through a busy action.
    pub click: Option<bool>,
    pub aim: Vec3,
    pub first_person: bool,
}
impl Actions {
    pub fn movement_locked(&self) -> bool {
        self.playing.as_ref().is_some_and(|p| {
            matches!(p.action, Action::Attack { .. })
                && (self.selected == 8
                    || (self.selected == 7
                        && p.alternate()
                        && p.stage != crate::weapon_rules::Stage::End))
        })
    }
    fn end_staff(&mut self) {
        if self.selected == 7 {
            if let Some(p) = &self.playing {
                if matches!(p.action, Action::Attack { .. })
                    && p.stage != crate::weapon_rules::Stage::End
                {
                    self.begin(
                        if p.alternate() { 18 } else { 15 },
                        p.action,
                        p.aim,
                        crate::weapon_rules::Stage::End,
                    );
                }
            }
        }
    }
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            playing: self.playing.clone(),
            selected: self.selected,
            pose: self.pose.clone(),
            start: self.start.clone(),
            variation: self.variation,
            cooldowns: self.cooldowns,
            blade_clock: self.blade_clock,
            jack_clock: self.jack_clock,
            jacks_clock: self.jacks_clock,
        }
    }
    pub(crate) fn validate_snapshot(&self, s: &Snapshot) -> Result<()> {
        ensure!(
            s.selected <= UNARMED
                && s.pose.len() == self.pose.len()
                && s.start.len() == self.start.len(),
            "Invalid saved weapon pose"
        );
        if let Some(p) = &s.playing {
            let clip = self
                .clips
                .get(p.clip)
                .context("Invalid saved weapon action")?;
            ensure!(
                p.time >= 0.
                    && p.time <= p.duration
                    && (p.frame_time - clip.frame_time).abs() < 0.00001
                    && p.aim.is_finite()
                    && (p.duration
                        - action_duration(s.selected, p.stage, clip.duration(), p.alternate()))
                    .abs()
                        < 0.00001,
                "Invalid saved weapon action time"
            );
            if let Action::Equip(i) = p.action {
                ensure!(i <= UNARMED, "Invalid saved equipped toy");
                ensure!(p.clip == 0, "Invalid saved equip clip");
            } else {
                ensure!(
                    s.selected < 10 && self.available[s.selected],
                    "Unsupported saved attack"
                );
                let valid_clip = match p.stage {
                    crate::weapon_rules::Stage::Shot => (0..3).any(|v| {
                        crate::weapon_rules::rule(s.selected, p.alternate(), v).clip == p.clip
                    }),
                    crate::weapon_rules::Stage::Charge => {
                        s.selected == 7 && p.clip == if p.alternate() { 16 } else { 14 }
                    }
                    crate::weapon_rules::Stage::Sustain => {
                        s.selected == 7 && p.clip == if p.alternate() { 17 } else { 14 }
                    }
                    crate::weapon_rules::Stage::End => {
                        s.selected == 7 && p.clip == if p.alternate() { 18 } else { 15 }
                    }
                };
                ensure!(
                    valid_clip && (!p.fired || p.paid),
                    "Invalid saved attack phase"
                );
            }
            ensure!(
                s.selected != UNARMED,
                "An unarmed pose cannot have a weapon action"
            );
        }
        ensure!(
            s.cooldowns
                .iter()
                .all(|t| t.is_finite() && (0.0..=360.).contains(t)),
            "Invalid saved weapon cooldown"
        );
        ensure!(
            s.blade_clock
                .is_none_or(|t| t.is_finite() && (0. ..=4.8).contains(&t)),
            "Invalid saved Blade recovery"
        );
        ensure!(
            s.jack_clock
                .is_none_or(|[age, cycle]| (cycle == 3. || cycle == 8.)
                    && (0. ..=cycle + 1.3).contains(&age)),
            "Invalid saved Jackbomb recovery"
        );
        ensure!(
            s.jacks_clock
                .is_none_or(|[a, c]| (c == 2.5 || c == 6.5) && (0. ..=c + 1.3).contains(&a)),
            "Invalid saved Jacks recovery"
        );
        Ok(())
    }
    pub fn restore(&mut self, s: &Snapshot) -> Result<()> {
        self.validate_snapshot(s)?;
        self.restore_validated(s);
        Ok(())
    }
    pub(crate) fn restore_validated(&mut self, s: &Snapshot) {
        let Self { clips: _, pain_clips: _, playing, selected, pose, start, variation, cooldowns,
            blade_clock, jack_clock, jacks_clock, return_pending, time_stopped: _, available: _ } = self;
        *playing = s.playing.clone();
        *selected = s.selected;
        *pose = s.pose.clone();
        *start = s.start.clone();
        *variation = s.variation;
        *blade_clock = s.migrated_blade_clock();
        *return_pending = false;
        *jack_clock = s.jack_clock;
        *jacks_clock = s.jacks_clock;
        *cooldowns = s.cooldowns;
    }
    pub fn ready_to_attack(&self, selected: usize) -> bool {
        selected < 10
            && self.available[selected]
            && self.selected == selected
            && self.playing.is_none()
            && self.cooldowns[selected] <= 0.00001
    }
    pub fn load(assets: &mut Assets, bones: usize, pose: &[Transform]) -> Result<Self> {
        let clips: Vec<_> = ACTION_CLIPS
            .iter()
            .map(|name| Animation::parse(&assets.read(&format!("models/alice/{name}.ska"))?, bones))
            .collect::<Result<_>>()?;
        let pain_clips = PainClip::ALL.iter().map(|&p| load_pain_clip(assets, p, bones)).collect::<Vec<_>>();
        Ok(Self {
            clips: clips.into(),
            pain_clips: pain_clips.into(),
            playing: None,
            selected: 0,
            pose: pose.to_vec(),
            start: pose.to_vec(),
            variation: 0,
            cooldowns: [0.; 10],
            blade_clock: None,
            jack_clock: None,
            jacks_clock: None,
            return_pending: false,
            time_stopped: false,
            available: std::array::from_fn(supported),
        })
    }
    pub fn reset(&mut self, pose: &[Transform]) {
        self.playing = None;
        self.pose = pose.to_vec();
        self.start = self.pose.clone();
    }
    pub fn unarm(&mut self, pose: &[Transform]) {
        self.selected = UNARMED;
        self.reset(pose);
    }
    /// Unmetered harness for route/render fixtures. The interactive game uses
    /// update_funded; both paths execute the same scheduler and event ledger.
    pub fn update(
        &mut self,
        dt: f32,
        input: WeaponInput,
        base: &[Transform],
        upper: &[bool],
        full_body: bool,
    ) -> Events {
        self.update_funded(dt, input, base, upper, full_body, None)
    }
    pub fn update_funded(
        &mut self,
        dt: f32,
        input: WeaponInput,
        base: &[Transform],
        upper: &[bool],
        full_body: bool,
        mut stats: Option<&mut crate::inventory::Stats>,
    ) -> Events {
        use crate::weapon_rules::{canonical_mode, rule, Stage};
        let mut events = Events::default();
        if input.selected == UNARMED
            && stats.as_deref().is_none_or(|s| s.pain.current.is_none())
        {
            self.unarm(base);
            return events;
        }
        if !dt.is_finite() || dt <= 0. {
            return events;
        }
        if stats.as_deref().is_some_and(|s| !s.alive()) {
            self.reset(base);
            return events;
        }
        if input.selected > UNARMED || !input.aim.is_finite() {
            return events;
        }
        let mut selected = input.selected;
        let mut remaining = dt.min(1.);
        // At most twenty stream ticks per second plus transitions; retain the
        // remaining time across boundaries rather than adding a render-frame gap.
        for _ in 0..128 {
            // The authored attack states defer PAIN to ANIMDONE. It wins
            // that transition over another attack or a queued weapon switch.
            if let Some(stats) = stats.as_deref_mut() {
                let ready = self.playing.as_ref().is_none_or(|p| p.time + 0.000001 >= p.duration);
                if ready {
                    if let Some(mut pain) = stats.pain.current {
                        if self.selected == 7 && self.playing.as_ref().is_some_and(|p| {
                            matches!(p.action, Action::Attack { .. }) && p.stage != Stage::End
                        }) {
                            events.stops += 1;
                            events.stop_times.push(dt.min(1.) - remaining);
                        }
                        self.playing = None;
                        let clip = self.pain_clips.get(pain.clip as usize).unwrap_or(&self.clips[0]);
                        if pain.elapsed == 0. {
                            stats.pain.begin();
                            events.pain_sound = Some(pain.clip.sound());
                        }
                        let step = remaining.min((clip.duration() - pain.elapsed).max(0.));
                        if pain.full_body {
                            events.root_motion_local += attack_root_delta(clip, pain.elapsed, pain.elapsed + step);
                        }
                        pain.elapsed += step;
                        let done = pain.elapsed + 0.000001 >= clip.duration();
                        let sample = clip.sample(pain.elapsed, false);
                        self.tick_cooldowns(step);
                        remaining -= step;
                        if done {
                            stats.pain.current = None;
                            if remaining > 0.000001 { continue; }
                        } else {
                            stats.pain.current = Some(pain);
                        }
                        self.pose.clone_from_slice(base);
                        for (i, sample) in sample.into_iter().enumerate() {
                            if pain.full_body || upper[i] {
                                self.pose[i] = sample;
                            }
                        }
                        events.blade_return = std::mem::take(&mut self.return_pending);
                        return events;
                    }
                }
            }
            if self
                .playing
                .as_ref()
                .is_some_and(|p| p.time + 0.000001 >= p.duration)
            {
                let previous = self.playing.take().unwrap();
                if self.selected == 7 && matches!(previous.action, Action::Attack { .. }) {
                    let alt = previous.alternate();
                    if previous.stage == Stage::Charge && input.click == Some(alt) {
                        self.begin(
                            if alt { 17 } else { 14 },
                            previous.action,
                            input.aim,
                            Stage::Sustain,
                        );
                    } else if previous.stage != Stage::End {
                        events.stops += 1;
                        events.stop_times.push(dt.min(1.) - remaining);
                        self.begin(
                            if alt { 18 } else { 15 },
                            previous.action,
                            input.aim,
                            Stage::End,
                        );
                    }
                }
            }
            if self.playing.is_none() {
                if selected == UNARMED {
                    self.unarm(base);
                    break;
                }
                if selected != self.selected {
                    let old = self.selected;
                    self.selected = selected;
                    self.begin(0, Action::Equip(old), input.aim, Stage::Shot);
                } else if let Some(held) = input.click {
                    if !self.available[selected]
                        || stats.as_deref().is_some_and(|s| s.copies(selected) == 0)
                    {
                        break;
                    }
                    let wait = self.cooldowns[selected];
                    if wait > 0.000001 {
                        let step = remaining.min(wait);
                        self.tick_cooldowns(step);
                        remaining -= step;
                        if remaining <= 0.000001 {
                            break;
                        }
                        continue;
                    }
                    let alt = canonical_mode(selected, held);
                    let variation =
                        self.variation.wrapping_mul(214013).wrapping_add(2531011) & 0xffff_ffff;
                    let r = rule(selected, alt, (variation >> 16) & 0x7fff);
                    let affordable = stats.as_deref().is_none_or(|s| {
                        s.god
                            || (s.will() >= r.cost
                                && (selected != 7
                                    || if alt { s.will() >= 1. } else { s.will() > 20. }))
                    });
                    if !affordable {
                        events.notice = Some("Not enough Will / switching to Vorpal Blade");
                        if let Some(s) = stats.as_deref_mut() {
                            if s.select(0) {
                                selected = 0;
                                continue;
                            }
                        }
                        break;
                    }
                    if selected == 9 && stats.as_deref().is_some_and(|s| s.powers.recharge > 0.) {
                        break;
                    }
                    self.variation = variation;
                    self.begin(
                        r.clip,
                        Action::Attack { alternate: alt },
                        input.aim,
                        if selected == 7 {
                            Stage::Charge
                        } else {
                            Stage::Shot
                        },
                    );
                } else {
                    break;
                }
            }
            let p = self.playing.as_ref().unwrap();
            let attack = matches!(p.action, Action::Attack { .. });
            // Discrete attacks ignore release and finish before a queued switch.
            // Staff primary can cancel its charge; alternate finishes startup,
            // then enters its authored ending when its button is no longer held.
            if attack
                && self.selected == 7
                && p.stage != Stage::End
                && (input.click != Some(p.alternate())
                    || stats.as_deref().is_some_and(|s| !s.god && s.will() < if p.alternate() { 1. } else { 0.4 }))
                && (p.stage == Stage::Sustain || !p.alternate())
            {
                let alt = p.alternate();
                events.stops += 1;
                events.stop_times.push(dt.min(1.) - remaining);
                self.begin(
                    if alt { 18 } else { 15 },
                    Action::Attack { alternate: alt },
                    input.aim,
                    Stage::End,
                );
                continue;
            }
            let p = self.playing.as_ref().unwrap();
            if !attack && p.time == 0. {
                events.emissions.push(Emission {
                    weapon: self.selected, play: p.clone(), fire: false, sound: true,
                    at: dt.min(1.) - remaining, charge_wall: false, pose: Vec::new(), anchors: None,
                });
            }
            let mut r = if attack {
                rule(self.selected, p.alternate(), 0)
            } else {
                crate::weapon_rules::Rule {
                    clip: 0,
                    release: 5. * p.frame_time,
                    debit: 5. * p.frame_time,
                    sound: 4. * p.frame_time,
                    cost: 0.,
                    cycle: 0.,
                }
            };
            // Staff's custom effect starts once. Repeated middle animation events
            // do not start extra beams or charge another startup price.
            if p.stage == Stage::Sustain || p.stage == Stage::End {
                r.release = f32::INFINITY;
                r.debit = f32::INFINITY;
                r.sound = f32::INFINITY;
            }
            let mut until = p.duration - p.time;
            for (done, time) in [
                (p.paid, r.debit),
                (p.fired, r.release),
                (p.sounded, r.sound),
            ] {
                if !done {
                    until = until.min((time - p.time).max(0.));
                }
            }
            let step = remaining.min(until.max(0.));
            if attack && matches!((self.selected, p.clip), (8, 19) | (7, 16)) {
                events.root_motion_local += attack_root_delta(&self.clips[p.clip], p.time, p.time + step);
            }
            self.tick_cooldowns(step);
            remaining -= step;
            let p = self.playing.as_mut().unwrap();
            p.time += step;
            let mut paid_now = false;
            if !p.paid && p.time + 0.000001 >= r.debit {
                let accepted = stats.as_deref_mut().is_none_or(|s| {
                    if !attack {
                        true
                    } else if self.selected == 9 {
                        s.watch().is_ok()
                    } else {
                        r.cost == 0. || (self.selected == 4 && p.alternate()) || s.spend_will(r.cost)
                    }
                });
                if !accepted {
                    events.notice = Some("Attack cancelled / resource unavailable");
                    self.playing = None;
                    break;
                }
                p.paid = true;
                paid_now = true;
                if attack && self.selected == 9 {
                    events.notice = Some("Pocket Watch / time stopped for 20 seconds");
                }
            }
            let fire = !p.fired && p.paid && p.time + 0.000001 >= r.release;
            let sound = !p.sounded && p.time + 0.000001 >= r.sound;
            if fire {
                p.fired = true;
            }
            if sound {
                p.sounded = true;
            }
            if fire || sound {
                if attack {
                    p.aim = input.aim;
                }
                events.emissions.push(Emission {
                    weapon: self.selected,
                    play: p.clone(),
                    charge_wall: paid_now,
                    at: dt.min(1.) - remaining,
                    anchors: None,
                    pose: if fire && attack {
                        let sample = self.clips[p.clip].sample(p.time, false);
                        let incoming = if self.selected == 4 && p.clip == 12 {
                            1.
                        } else {
                            (p.time / 0.08).min(1.)
                        };
                        let outgoing = if self.selected == 4 && p.clip == 12 {
                            1.
                        } else {
                            ((p.duration - p.time) / 0.1).clamp(0., 1.)
                        };
                        base.iter()
                            .zip(sample)
                            .enumerate()
                            .map(|(i, (&b, a))| {
                                if full_body
                                    || self.selected == 8
                                    || (self.selected == 7 && p.alternate())
                                    || upper[i]
                                {
                                    b.blend(self.start[i].blend(a, incoming), outgoing)
                                } else {
                                    b
                                }
                            })
                            .collect()
                    } else {
                        Vec::new()
                    },
                    fire,
                    sound,
                });
                events.fire |= fire;
                events.sound |= sound;
            }
            if attack && (fire || (paid_now && self.selected == 8)) {
                self.cooldowns[self.selected] = self.cooldowns[self.selected].max(r.cycle);
                if self.selected == 0 && p.alternate() && fire {
                    self.blade_clock = Some(0.);
                }
                if self.selected == 3 && fire {
                    self.jack_clock = Some([0., r.cycle]);
                }
                if self.selected == 5 && fire {
                    self.jacks_clock = Some([0., r.cycle]);
                }
            }
            if self.selected == 7 && attack {
                p.aim = input.aim;
                // A held middle state stays alive; its native effect owns pulses.
                if p.stage == Stage::Sustain
                    && stats.as_deref().is_none_or(|s| s.pain.current.is_none())
                {
                    p.time %= p.duration;
                }
            }
            if remaining <= 0.000001 {
                break;
            }
            // A sustain state with no events consumes the rest in one pass.
        }
        self.tick_cooldowns(remaining);
        events.blade_return = std::mem::take(&mut self.return_pending);
        self.pose = base.to_vec();
        if let Some(play) = &self.playing {
            let incoming = if self.selected == 4 && play.clip == 12 {
                1.
            } else {
                (play.time / 0.08).min(1.)
            };
            let outgoing = if self.selected == 4 && play.clip == 12 {
                1.
            } else if play.stage == Stage::Shot || play.stage == Stage::End {
                ((play.duration - play.time) / 0.10).clamp(0., 1.)
            } else {
                1.
            };
            let sample = self.clips[play.clip].sample(
                play.time,
                play.stage == Stage::Sustain || (self.selected == 7 && play.clip == 14),
            );
            for (i, (&b, a)) in base.iter().zip(sample).enumerate() {
                if full_body
                    || self.selected == 8
                    || (self.selected == 7 && play.alternate())
                    || upper[i]
                {
                    self.pose[i] = b.blend(self.start[i].blend(a, incoming), outgoing);
                }
            }
        }
        events
    }
    fn begin(&mut self, clip: usize, action: Action, aim: Vec3, stage: crate::weapon_rules::Stage) {
        self.start.clone_from(&self.pose);
        let alternate = matches!(action, Action::Attack { alternate: true });
        self.playing = Some(Playing {
            action,
            clip,
            time: 0.,
            duration: action_duration(self.selected, stage, self.clips[clip].duration(), alternate),
            frame_time: self.clips[clip].frame_time,
            aim,
            fired: false,
            sounded: false,
            paid: false,
            stage,
        });
    }
    fn tick_cooldowns(&mut self, dt: f32) {
        if let Some([age, cycle]) = &mut self.jack_clock {
            self.return_pending |= *age < *cycle - 0.5 && *age + dt >= *cycle - 0.5;
            *age += dt;
            if *age >= *cycle + 1.3 {
                self.jack_clock = None;
            }
        }
        if let Some([age, cycle]) = &mut self.jacks_clock {
            self.return_pending |= *age < *cycle - 0.5 && *age + dt >= *cycle - 0.5;
            *age += dt;
            if *age >= *cycle + 1.3 {
                self.jacks_clock = None;
            }
        }
        for t in &mut self.cooldowns {
            *t = (*t - dt).max(0.);
        }
        if let Some(t) = &mut self.blade_clock {
            let next = *t + dt;
            self.return_pending |= *t < 3. && next >= 3.;
            *t = next;
            if next >= 4.8 {
                self.blade_clock = None;
            }
        }
    }
    fn return_age(&self) -> Option<f32> {
        if self.selected == 3 || self.selected == 5 {
            (if self.selected == 3 {
                self.jack_clock
            } else {
                self.jacks_clock
            })
            .filter(|[a, c]| *a >= *c - 0.5)
            .map(|[a, c]| a - c + 0.5)
        } else {
            self.blade_clock.filter(|t| *t >= 3.).map(|t| t - 3.)
        }
    }
    // Keep the last action available through effect dispatch on its terminal frame.
    pub fn finish_frame(&mut self) {
        if self.playing.as_ref().is_some_and(|p| {
            p.time >= p.duration
                && matches!(
                    p.stage,
                    crate::weapon_rules::Stage::Shot | crate::weapon_rules::Stage::End
                )
        }) {
            self.playing = None;
        }
    }
    pub fn equipment(&self) -> (usize, f32) {
        let (weapon, scale) = match &self.playing {
            Some(p) if matches!(p.action, Action::Equip(_)) => {
                let Action::Equip(old) = p.action else { unreachable!() };
                // changeweapon in alice.tik uses discrete server events,
                // including a full authored frame with neither toy active.
                let frame = ((p.time + 0.000001) / p.frame_time).floor() as usize;
                match frame {
                    0..=3 => (old, [0.75, 0.5, 0.25, 0.1][frame]),
                    4 => (UNARMED, 0.),
                    5..=7 => (self.selected, [0.1, 0.25, 0.7][frame - 5]),
                    _ => (self.selected, 1.),
                }
            }
            Some(p) if [4, 10].contains(&p.clip) && p.fired => (self.selected, 0.),
            Some(p) if [7, 8].contains(&p.clip) => {
                let size = if p.frame() < 8. {
                    ((p.time - 0.2) / 0.25).clamp(0., 1.)
                } else {
                    (1. - (p.time - 0.4) / 0.5).clamp(0., 1.)
                };
                (self.selected, 1. + size * 0.5)
            }
            _ if self.selected == 0 && self.cooldowns[0] > 0. => (self.selected, 0.),
            _ => (self.selected, 1.),
        };
        (
            weapon,
            if [0, 3, 5].contains(&weapon) && self.cooldowns[weapon] > 0. {
                0.
            } else {
                scale
            },
        )
    }
}

fn action_duration(weapon: usize, stage: crate::weapon_rules::Stage, clip: f32, alt: bool) -> f32 {
    if weapon == 7 && stage == crate::weapon_rules::Stage::Charge && !alt {
        2.30
    } else {
        clip
    }
}

pub(crate) struct Prop {
    _material_layers: Vec<std::rc::Rc<crate::render_fx::Surface>>,
    geometry: Arc<PropGeometry>,
    meshes: Vec<Mesh>,
    occurrences: PropOccurrences,
    /// The ordinary scratch mesh is also valid for another view in this frame.
    mirror_frame: Option<(u64, [u32; 11])>,
    /// Model-space box of every vertex of every frame, for `prop_frustum_cull`.
    bounds: (Vec3, Vec3),
    /// The last draw_frame was cut by `prop_frustum_cull`: no mesh holds this frame's vertices.
    culled: bool,
}
thread_local! {
    static MIRROR_PROP_FRAME: std::cell::Cell<Option<(u64, bool)>> = const { std::cell::Cell::new(None) };
    static MIRROR_CULL: std::cell::RefCell<Option<crate::render::MirrorCull>> = const { std::cell::RefCell::new(None) };
}
pub(crate) fn with_mirror_cull<T>(cull: crate::render::MirrorCull, draw: impl FnOnce() -> T) -> T {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) { MIRROR_CULL.with(|scope| { scope.take(); }); }
    }
    MIRROR_CULL.with(|scope| { assert!(scope.replace(Some(cull)).is_none()); });
    let _restore = Restore;
    draw()
}
pub(crate) fn with_mirror_prop_frame<T>(view: (u64, bool), draw: impl FnOnce() -> T) -> T {
    struct Restore(Option<(u64, bool)>);
    impl Drop for Restore {
        fn drop(&mut self) { MIRROR_PROP_FRAME.with(|scope| scope.set(self.0)); }
    }
    let _restore = Restore(MIRROR_PROP_FRAME.with(|scope| scope.replace(Some(view))));
    draw()
}
struct PropGeometry {
    model: crate::assets::Parsed<tan::Model>,
    scale: f32,
    /// Single-frame positions after the original interpolation and authored scale.
    /// Draw-time scale and pose are deliberately not folded into this data.
    rigid: Vec<Option<Vec<Vec3>>>,
}
fn rigid_prop_frames(model: &tan::Model, scale: f32) -> Vec<Option<Vec<Vec3>>> {
    model.surfaces.iter().map(|s| {
        if let [positions] = s.frames.as_slice() {
            if positions.iter().all(|p| p.is_finite()) && scale.is_finite() {
                return Some(positions.iter().map(|&p| p.lerp(p, 0.) * scale).collect());
            }
        }
        None
    }).collect()
}
impl PropGeometry {
    fn point(&self, attachment: Transform, tag: &str, scale: f32) -> Vec3 {
        attachment.point(self.model.tags.get(tag).map_or(Vec3::ZERO, |v| v[0]) * self.scale * scale)
    }
}
/// The world box of every vertex `animate_meshes` can write for this placement: the model box's
/// eight corners through the same linear map, `attachment.point(p * scale)`.
fn placed_box((lo, hi): (Vec3, Vec3), scale: f32, attachment: Transform) -> (Vec3, Vec3) {
    let (mut a, mut b) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for i in 0..8 {
        let corner = vec3(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z });
        let p = attachment.point(corner * scale);
        a = a.min(p);
        b = b.max(p);
    }
    (a, b)
}
/// Model-space box of every vertex of every frame. Empty (min above max) for a model without one.
fn model_bounds(model: &tan::Model) -> (Vec3, Vec3) {
    model.surfaces.iter().flat_map(|s| s.frames.iter().flatten())
        .fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(lo, hi), &p| (lo.min(p), hi.max(p)))
}
/// Bound on the draws of one Prop per frame that get their own copy.
#[cfg(feature="vita_renderer")]
const PROP_OCCURRENCES: usize = 8;
/// prop_occurrence_reuse: the n-th draw_frame of a Prop in a frame. A draw whose exact inputs
/// repeated from the previous frame gets its own animated copy, so a Prop placed several
/// times no longer overwrites one mesh and re-publishes it per placement every frame.
#[derive(Default)]
struct PropOccurrence {
    /// Attachment bits, scale bits, fullbright.
    pose: [u32; 9],
    /// Per surface: the two frames and the lerp factor, 0 when both frames are the same one.
    frames: Vec<[u32; 3]>,
    inputs_known: bool,
    /// Empty until the inputs first repeat.
    meshes: Vec<Mesh>,
}
#[derive(Default)]
struct PropOccurrences {
    epoch: u64,
    next: usize,
    entries: Vec<PropOccurrence>,
    /// The entry holding the vertices last written; None is Prop::meshes.
    last: Option<usize>,
}
/// Default on since r25. Tests: a scoped override, else the shipped default;
/// LOOKING_GLASS_TEST_PROP_OCCURRENCE_REUSE=off runs the whole suite with it off.
#[cfg(feature="vita_renderer")]
fn prop_occurrence_reuse() -> bool {
    #[cfg(test)]
    { PROP_REUSE_TEST.with(std::cell::Cell::get).unwrap_or_else(|| match std::env::var("LOOKING_GLASS_TEST_PROP_OCCURRENCE_REUSE").as_deref() {
        Ok("off") => false,
        Err(std::env::VarError::NotPresent) | Ok("on") => true,
        _ => panic!("LOOKING_GLASS_TEST_PROP_OCCURRENCE_REUSE must be off or on"),
    }) }
    #[cfg(not(test))]
    { crate::render::vita_renderer::config().prop_occurrence_reuse }
}
#[cfg(all(test,feature="vita_renderer"))]
thread_local! { static PROP_REUSE_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) }; }
/// The frame position of one surface, as the animation reads it.
fn surface_frame(s: &tan::Surface, frame_time: f32, time: f32, looping: bool) -> (f32, usize, usize) {
    let frame = time.max(0.) / frame_time.max(0.001);
    let frame = if looping {
        frame % s.frames.len() as f32
    } else {
        frame.min((s.frames.len() - 1) as f32)
    };
    let a = frame.floor() as usize;
    let b = if looping {
        (a + 1) % s.frames.len()
    } else {
        (a + 1).min(s.frames.len() - 1)
    };
    (frame, a, b)
}
#[allow(clippy::too_many_arguments)]
fn animate_meshes(geometry: &PropGeometry, meshes: &mut [Mesh], attachment: Transform,
    scale: f32, fullbright: bool, time: f32, looping: bool) {
    let model = &geometry.model;
    // Retail grid path (DR-08): props and pickups are non-Sentient models, so one
    // lump 16 light-grid sample at the model origin lights the whole model.
    let grid = if fullbright { None } else { Some(crate::lighting::grid_sample(attachment.translation)) };
    for (i, (s, m)) in model.surfaces.iter().zip(meshes).enumerate() {
        let m = &mut **m;
        let (frame, a, b) = surface_frame(s, model.frame_time, time, looping);
        let rigid = geometry.rigid.get(i).and_then(Option::as_ref);
        // For finite one-frame data p - p is +0. The sign guard preserves the
        // original signed-zero behavior even for a negative-zero frame input.
        if let Some(positions) = rigid.filter(|_| frame.is_finite() && !frame.is_sign_negative()) {
            for (v, &p) in m.vertices.iter_mut().zip(positions) {
                v.position = attachment.point(p * scale);
                v.normal = Vec4::ZERO;
            }
        } else {
            for ((v, &p), &q) in m.vertices.iter_mut().zip(&s.frames[a]).zip(&s.frames[b]) {
                let p = p.lerp(q, frame.fract());
                v.position = attachment.point(p * geometry.scale * scale);
                v.normal = Vec4::ZERO;
            }
        }
        for tri in m.indices.chunks_exact(3) {
            let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            let n = (m.vertices[b].position - m.vertices[a].position)
                .cross(m.vertices[c].position - m.vertices[a].position);
            for i in [a, b, c] {
                m.vertices[i].normal += n.extend(0.);
            }
        }
        for (v, &uv) in m.vertices.iter_mut().zip(&s.uv) {
            v.uv = uv;
            // Retail per-vertex colour on the grid path (0x498db0); fullbright
            // draws the identity byte.
            let rgb = if fullbright {
                [255; 3]
            } else {
                grid.unwrap_or(crate::lighting::fallback_grid()).shade(
                    v.normal.truncate().normalize_or_zero(),
                )
            };
            v.color = [rgb[0], rgb[1], rgb[2], 255];
        }
    }
}
fn draw_mesh(mesh: &Mesh) {
    crate::render_fx::effect(mesh, crate::materials::Blend::AlphaAdd);
}
impl Prop {
    pub(crate) fn draw_electric(&self, art: &crate::electric::Art, remaining: f32) {
        for mesh in self.last_meshes() {
            art.draw(mesh, remaining);
        }
    }
    /// The vertices of the last draw that wrote any, wherever they live. None after a draw that
    /// `prop_frustum_cull` cut: that draw, and an overlay on it, could not reach the view.
    fn last_meshes(&self) -> &[Mesh] {
        if self.culled { return &[]; }
        self.occurrences.last.map_or(&self.meshes, |i| &self.occurrences.entries[i].meshes)
    }
    /// `prop_frustum_cull`: true when every vertex this draw could write lies outside the view.
    /// Vertices are `attachment.point(frame position * scale)`, frame positions sit in the model
    /// box (a blend of two frames stays in it), and the map is linear, so the eight transformed
    /// corners bound them. The view is the one the retained actor pass will draw with.
    #[cfg(feature = "vita_renderer")]
    fn outside_view(&self, attachment: Transform, scale: f32) -> bool {
        if !crate::render::vita_renderer::config().prop_frustum_cull || !crate::render_fx::retained_active() { return false; }
        if !self.bounds.0.cmple(self.bounds.1).all() { return false; }
        let (a, b) = placed_box(self.bounds, self.geometry.scale * scale, attachment);
        crate::render::outside_bounds(a, b)
    }
    /// Centre world pickup art independently of the first-person hand anchor.
    pub(crate) fn draw_pickup(&mut self, center: Vec3, angle: f32) {
        let (lo, hi) = self
            .geometry.model
            .surfaces
            .iter()
            .flat_map(|s| s.frames[0].iter())
            .fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(lo, hi), &p| (lo.min(p), hi.max(p)),
            );
        let size = 32. / (hi - lo).max_element().max(0.001);
        let rotation = Quat::from_rotation_z(angle);
        let attachment = Transform {
            translation: center - rotation * ((lo + hi) * 0.5 * size),
            rotation,
        };
        self.draw(attachment, size / self.geometry.scale, true);
    }
    pub(crate) fn load(
        assets: &mut Assets,
        name: &str,
        specs: &std::collections::BTreeMap<String, texture::MaterialSpec>,
    ) -> Result<Self> {
        let (def, model) = read_model_clip_inner(assets, name, None, true)?;
        Self::build_parsed(assets, def, model, specs, texture::Sampler::Clamp)
    }
    pub(crate) fn load_animation(
        assets: &mut Assets,
        name: &str,
        clip: &str,
        specs: &std::collections::BTreeMap<String, texture::MaterialSpec>,
    ) -> Result<Self> {
        let (def, model) = read_model_clip_inner(assets, name, Some(clip), true)?;
        Self::build_parsed(assets, def, model, specs, texture::Sampler::Clamp)
    }
    pub(crate) fn build(
        assets: &mut Assets,
        def: Definition,
        model: tan::Model,
        specs: &std::collections::BTreeMap<String, texture::MaterialSpec>,
    ) -> Result<Self> {
        Self::build_sampled(assets, def, model, specs, texture::Sampler::Clamp)
    }
    /// Build with the base skins uploaded for `sampler`. A caller that samples its
    /// base texture with repeat wrap must ask for [`texture::Sampler::Repeat`]: a
    /// shared upload's wrap is set at upload and never changed afterwards.
    pub(crate) fn build_sampled(
        assets: &mut Assets,
        def: Definition,
        model: tan::Model,
        specs: &std::collections::BTreeMap<String, texture::MaterialSpec>,
        sampler: texture::Sampler,
    ) -> Result<Self> {
        Self::build_parsed(assets, def, crate::assets::Parsed::Owned(model), specs, sampler)
    }
    fn build_parsed(
        assets: &mut Assets,
        def: Definition,
        model: crate::assets::Parsed<tan::Model>,
        specs: &std::collections::BTreeMap<String, texture::MaterialSpec>,
        sampler: texture::Sampler,
    ) -> Result<Self> {
        let mut meshes = Vec::new();
        let mut material_layers = Vec::new();
        for s in &model.surfaces {
            let skin = def
                .skins
                .get(&s.name)
                .or_else(|| def.skins.get("all"))
                .with_context(|| format!("Weapon surface skin missing: {}/{}", def.path, s.name))?;
            let path = texture::resolve(assets, &format!("{}/{skin}", def.path), specs)
                .or_else(|| texture::resolve(assets, skin, specs))
                .with_context(|| format!("Weapon texture {skin}"))?;
            let tex = texture::decode_upload_keyed(assets, &path, sampler)?;
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            let _census = crate::sim_maps::probe::draw_query::prop_scope();
            material_layers.push(crate::render_fx::register_identified(
                assets,
                &tex.texture, Some(tex.upload_identity),
                &[format!("{}/{skin}", def.path), skin.clone()],
                specs,
            )?);
            meshes.push(Mesh::new(crate::mesh::MeshData { upload_identity: Some(tex.upload_identity), surface: material_layers.last().cloned(),
                vertices: s
                    .uv
                    .iter()
                    .map(|&uv| Vertex {
                        position: Vec3::ZERO,
                        uv,
                        color: [255; 4],
                        normal: Vec4::ZERO,
                    })
                    .collect(),
                indices: s.indices.clone(),
                texture: Some(tex.texture),
            }));
        }
        #[cfg(feature = "vita_renderer")]
        let rigid = if crate::render::vita_renderer::config().actor_cpu_fast {
            rigid_prop_frames(&model, def.scale)
        } else { Vec::new() };
        #[cfg(not(feature = "vita_renderer"))]
        let rigid = Vec::new();
        Ok(Self {
            bounds: model_bounds(&model),
            culled: false,
            geometry: Arc::new(PropGeometry { model, scale: def.scale, rigid }),
            _material_layers: material_layers,
            meshes,
            occurrences: PropOccurrences::default(),
            mirror_frame: None,
        })
    }
    pub(crate) fn reset_render_cache(&mut self) {
        // Every draw that uses the scratch meshes animates them first.
        let Self { _material_layers, geometry: _, meshes: _, occurrences, bounds: _, culled, mirror_frame } = self;
        *occurrences = PropOccurrences::default();
        *mirror_frame = None;
        *culled = false;
        for layer in _material_layers {
            layer.reset_actor_cache();
        }
    }
    pub(crate) fn point(&self, attachment: Transform, tag: &str, scale: f32) -> Vec3 {
        self.geometry.point(attachment, tag, scale)
    }
    fn point_at(&self, attachment: Transform, tag: &str, time: f32) -> Vec3 {
        let position = self.geometry.model.tags.get(tag).map_or(Vec3::ZERO, |v| {
            let f = (time.max(0.) / self.geometry.model.frame_time).min((v.len() - 1) as f32);
            let a = f as usize;
            v[a].lerp(v[(a + 1).min(v.len() - 1)], f.fract())
        });
        attachment.point(position * self.geometry.scale)
    }
    pub(crate) fn may_reflect(&self, attachment: Transform, scale: f32, cull: &crate::render::MirrorCull) -> bool {
        self.expanded_may_reflect(attachment, scale, 0., cull)
    }

    pub(crate) fn expanded_may_reflect(&self, attachment: Transform, scale: f32, extra: f32,
        cull: &crate::render::MirrorCull) -> bool {
        if scale <= 0. { return false; }
        if !self.bounds.0.cmple(self.bounds.1).all() { return true; }
        let (lo, hi) = placed_box(self.bounds, self.geometry.scale * scale, attachment);
        // All TAN frames are enclosed, including their interpolations. Pad the
        // transformed box for interpolation and quaternion rounding.
        let pad = (lo.abs().max(hi.abs()) + attachment.translation.abs() + 1.) * (64. * f32::EPSILON) + extra;
        !cull.excludes(lo - pad, hi + pad)
    }

    pub(crate) fn may_reflect_in_scope(&self, attachment: Transform, scale: f32, extra: f32) -> bool {
        MIRROR_CULL.with(|scope| scope.borrow().as_ref()
            .is_none_or(|cull| self.expanded_may_reflect(attachment, scale, extra, cull)))
    }

    pub(crate) fn draw(&mut self, attachment: Transform, scale: f32, fullbright: bool) {
        self.draw_frame(attachment, scale, fullbright, 0., false);
    }
    pub(crate) fn draw_frame(
        &mut self,
        attachment: Transform,
        scale: f32,
        fullbright: bool,
        time: f32,
        looping: bool,
    ) {
        if crate::character::skinning::overlap::gather_only() { return; }
        let shared_view = MIRROR_PROP_FRAME.with(std::cell::Cell::get);
        if shared_view.is_some_and(|(_, reflected)| reflected) && !self.may_reflect_in_scope(attachment, scale, 0.) {
            return;
        }
        #[cfg(feature="vita_renderer")]
        {
            self.culled = self.outside_view(attachment, scale);
            if self.culled {
                crate::sim_maps::count("prop_draws_cut_outside", 1);
                return;
            }
        }
        if let Some((frame, _)) = shared_view.filter(|_| scale > 0.) {
            let [x, y, z] = attachment.translation.to_array().map(f32::to_bits);
            let [qx, qy, qz, qw] = attachment.rotation.to_array().map(f32::to_bits);
            let key = (frame, [x, y, z, qx, qy, qz, qw, scale.to_bits(), time.to_bits(),
                u32::from(fullbright), u32::from(looping)]);
            if self.mirror_frame != Some(key) {
                if shared_view.is_some_and(|(_, reflected)| reflected) { crate::render_fx::mirror_prop_update(); }
                self.animate(attachment, scale, fullbright, time, looping);
                self.mirror_frame = Some(key);
            }
            // Same map light grid, transform and frame. tcMods and fog are
            // prepared afresh by each view's render_fx::skin.
            for mesh in &self.meshes { crate::render_fx::skin(mesh); }
            return;
        }
        #[cfg(feature="vita_renderer")]
        if self.draw_occurrence(attachment, scale, fullbright, time, looping) { return; }
        for mesh in self.animate(attachment, scale, fullbright, time, looping) {
            crate::render_fx::skin(mesh);
        }
    }
    /// Returns false when the draw is the plain one: lever off, outside single preparation,
    /// a faded draw, a non-finite animation position, past the occurrence bound or inputs that
    /// do not repeat. A faded draw skips the layer cache, so it leaves the memo untouched: the
    /// copy and the cache stay in step, which is what skin_unchanged() vouches for.
    #[cfg(feature="vita_renderer")]
    fn draw_occurrence(&mut self, attachment: Transform, scale: f32, fullbright: bool, time: f32, looping: bool) -> bool {
        if !prop_occurrence_reuse() || scale <= 0. || !crate::render_fx::skin_fully_opaque()
            || !crate::character::skinning::overlap::single_preparing() {
            return false;
        }
        let memo = &mut self.occurrences;
        let epoch = crate::render_fx::actor_publication::frame_epoch();
        if memo.epoch != epoch {
            memo.epoch = epoch;
            memo.next = 0;
        }
        let index = memo.next;
        if index >= PROP_OCCURRENCES {
            return false;
        }
        memo.next += 1;
        if index == memo.entries.len() {
            memo.entries.push(PropOccurrence::default());
        }
        let entry = &mut memo.entries[index];
        let [tx, ty, tz] = attachment.translation.to_array().map(f32::to_bits);
        let [rx, ry, rz, rw] = attachment.rotation.to_array().map(f32::to_bits);
        let pose = [tx, ty, tz, rx, ry, rz, rw, scale.to_bits(), u32::from(fullbright)];
        let mut repeated = entry.inputs_known && entry.pose == pose && entry.frames.len() == self.geometry.model.surfaces.len();
        entry.pose = pose;
        entry.frames.resize(self.geometry.model.surfaces.len(), [0; 3]);
        for (slot, s) in entry.frames.iter_mut().zip(&self.geometry.model.surfaces) {
            let (frame, a, b) = surface_frame(s, self.geometry.model.frame_time, time, looping);
            if !frame.is_finite() {
                entry.inputs_known = false;
                return false;
            }
            // p.lerp(q, f) is p + (q - p) * f, so with q == p the factor cannot reach the result.
            let key = [a as u32, b as u32, if a == b { 0 } else { frame.fract().to_bits() }];
            repeated &= *slot == key;
            *slot = key;
        }
        entry.inputs_known = true;
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        let repeated = repeated || crate::sim_maps::probe::negative_control() == Some("prop-pose");
        if repeated && !entry.meshes.is_empty() {
            memo.last = Some(index);
            for mesh in &entry.meshes {
                crate::sim_maps::count("prop_occurrence_reused_vertices", mesh.vertices.len() as u64);
                crate::render_fx::skin_unchanged(mesh);
            }
            return true;
        }
        if !repeated && entry.meshes.is_empty() {
            return false;
        }
        if entry.meshes.is_empty() {
            entry.meshes = self.meshes.iter().map(|m| Mesh::new(crate::mesh::MeshData { upload_identity: m.upload_identity, surface: m.surface.clone(),
                vertices: m.vertices.clone(), indices: m.indices.clone(), texture: m.texture.clone() })).collect();
            crate::sim_maps::count("prop_occurrence_copied_vertices", entry.meshes.iter().map(|m| m.vertices.len() as u64).sum());
        }
        animate_meshes(&self.geometry, &mut entry.meshes, attachment, scale, fullbright, time, looping);
        memo.last = Some(index);
        for mesh in &entry.meshes {
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            if crate::sim_maps::probe::negative_control() == Some("prop-observe") {
                crate::render_fx::skin_unchanged(mesh);
                continue;
            }
            crate::render_fx::skin(mesh);
        }
        true
    }
    /// Animate once; callers with layered materials may draw the same geometry
    /// several times. Always reset authored UVs before applying per-pass tcMods.
    pub(crate) fn meshes_at(
        &mut self,
        attachment: Transform,
        scale: f32,
        fullbright: bool,
        time: f32,
        looping: bool,
    ) -> &mut [Mesh] {
        // The caller may keep editing these meshes (per-pass UVs, textures). The occurrence
        // copies were taken from them, so copies from before this call are forgotten.
        let writes = scale > 0. && !crate::character::skinning::overlap::gather_only();
        if writes && !self.occurrences.entries.is_empty() {
            self.occurrences = PropOccurrences::default();
        }
        self.animate(attachment, scale, fullbright, time, looping)
    }
    fn animate(&mut self, attachment: Transform, scale: f32, fullbright: bool, time: f32, looping: bool) -> &mut [Mesh] {
        if scale <= 0. || crate::character::skinning::overlap::gather_only() {
            return &mut self.meshes[..0];
        }
        self.culled = false;
        self.mirror_frame = None;
        animate_meshes(&self.geometry, &mut self.meshes, attachment, scale, fullbright, time, looping);
        self.occurrences.last = None;
        &mut self.meshes
    }
}
pub(crate) fn read_model(assets: &mut Assets, name: &str) -> Result<(Definition, tan::Model)> {
    read_model_clip(assets, name, None)
}
pub(crate) fn read_model_clip(
    assets: &mut Assets,
    name: &str,
    selected: Option<&str>,
) -> Result<(Definition, tan::Model)> {
    let (definition, model) = read_model_clip_inner(assets, name, selected, false)?;
    let crate::assets::Parsed::Owned(model) = model else { unreachable!("uncached prop read") };
    Ok((definition, model))
}
fn read_model_clip_inner(
    assets: &mut Assets, name: &str, selected: Option<&str>, reuse: bool,
) -> Result<(Definition, crate::assets::Parsed<tan::Model>)> {
    let def = Definition::load(assets, &format!("models/{name}.tik"))?;
    let selected = selected
        .map(|clip| {
            def.animations
                .get(clip)
                .or_else(|| {
                    def.animations
                        .iter()
                        .find(|(name, _)| {
                            name.strip_prefix(clip).is_some_and(|tail| {
                                !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit())
                            })
                        })
                        .map(|(_, file)| file)
                })
                .with_context(|| format!("Missing prop animation {name}/{clip}"))
        })
        .transpose()?;
    // Some original attachments (notably the Hatter's cane) use SKB/SKA.
    // Bake their authored frames into the shared animated-prop representation.
    if !def.model.is_empty() {
        let skeleton = crate::skeletal::Skeleton::parse(
            &assets.read(&format!("{}/{}", def.path, def.model))?,
        )?;
        let file = selected
            .or_else(|| {
                def.animations
                    .get("idle")
                    .or_else(|| def.animations.get("notmoving"))
                    .or_else(|| def.animations.values().find(|f| f.ends_with(".ska")))
            })
            .context("Skeletal prop animation missing")?;
        let clip = Animation::parse(
            &assets.read(&format!("{}/{file}", def.path))?,
            skeleton.bones.len(),
        )?;
        let poses: Vec<_> = clip
            .frames
            .iter()
            .map(|f| skeleton.global_pose(&f.pose))
            .collect();
        let model = tan::Model {
            surfaces: skeleton
                .surfaces
                .iter()
                .map(|s| tan::Surface {
                    detail: Vec::new(),
                    name: s.name.clone(),
                    uv: s.vertices.iter().map(|v| v.uv).collect(),
                    indices: s.indices.clone(),
                    frames: poses
                        .iter()
                        .map(|pose| s.vertices.iter().map(|v| v.position(pose)).collect())
                        .collect(),
                })
                .collect(),
            tags: skeleton
                .bones
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    (
                        b.name.clone(),
                        poses.iter().map(|p| p[i].translation).collect(),
                    )
                })
                .collect(),
            tag_rotations: skeleton
                .bones
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    (
                        b.name.clone(),
                        poses.iter().map(|p| p[i].rotation).collect(),
                    )
                })
                .collect(),
            frame_time: clip.frame_time,
        };
        return Ok((def, crate::assets::Parsed::Owned(model)));
    }
    let file = selected
        .or_else(|| {
            def.animations
                .get("idle")
                .filter(|file| file.ends_with(".tan"))
                .or_else(|| def.animations.values().find(|file| file.ends_with(".tan")))
        })
        .context("Prop TAN model missing")?;
    let path = format!("{}/{file}", def.path);
    let model = if reuse {
        assets.parsed_tan(&path).with_context(|| path)?
    } else {
        crate::assets::Parsed::Owned(tan::Model::parse(&assets.read(&path)?).with_context(|| path)?)
    };
    Ok((def, model))
}

fn launch_from_eye(
    world: &World,
    eye: Vec3,
    raw: Vec3,
    direction: Vec3,
    first_person: bool,
    radius: f32,
) -> (Vec3, Vec3) {
    let reach = world.sweep(eye, raw, Vec3::splat(radius));
    let origin = eye.lerp(raw, reach.fraction);
    if !first_person {
        return (origin, direction);
    }
    let end = eye + direction * 2000.;
    // Aim at the surface, not the swept projectile's clearance plane. The latter
    // can coincide with the blocked hand and make a close shot run along the wall.
    let sight = world.sweep(eye, end, Vec3::ZERO);
    let target = eye.lerp(end, sight.fraction);
    (
        origin,
        (target - origin).try_normalize().unwrap_or(direction),
    )
}
#[derive(Clone)]
struct Spark {
    position: Vec3,
    velocity: Vec3,
    life: f32,
    color: Color,
}
#[derive(Clone)]
struct Trail {
    a: Vec3,
    b: Vec3,
    life: f32,
    color: Color,
    electric: bool,
}
fn append_swing(vertices: &mut Vec<Vertex>, trail: &[Trail], electric: bool) {
    for (i, t) in trail.windows(2).enumerate() {
        if t[0].electric != electric || t[1].electric != electric {
            continue;
        }
        if t[0].a.distance_squared(t[1].a) > 80. * 80. {
            continue;
        }
        let c = Color::new(
            t[1].color.r,
            t[1].color.g,
            t[1].color.b,
            t[1].life / 0.2 * 0.6,
        );
        let u0 = i as f32 / (trail.len() - 1) as f32;
        let u1 = (i + 1) as f32 / (trail.len() - 1) as f32;
        let points = [t[0].a, t[0].b, t[1].b, t[0].a, t[1].b, t[1].a];
        let uv = [
            vec2(u0, 0.),
            vec2(u0, 1.),
            vec2(u1, 1.),
            vec2(u0, 0.),
            vec2(u1, 1.),
            vec2(u1, 0.),
        ];
        for (position, uv) in points.into_iter().zip(uv) {
            vertices.push(Vertex {
                position,
                uv: if electric { uv } else { Vec2::splat(0.5) },
                color: if electric { [255; 4] } else { c.into() },
                normal: Vec4::ZERO,
            });
        }
    }
}
/// Projectile model, its TIKI, and that TIKI's `impactmarkshader` and `impactmarkradius`.
/// Every stock projectile TIKI sets `impactmarkorientation random`.
/// `projectile_marks_match_the_stock_tikis` reads the TIKIs and fails on any drift. The card
/// variants (`prj_cardmirv`, `prj_carddrunk`) share the card's mark, and the tossed
/// croquet ball (`croquetball-toss`) has the same `markShadow` 48 as the thrown one.
///
/// The knife and croquet `markShadow` marks use the fgame `Decal` default colour, white
/// (`0x1005e790`, binary verification #8). Their `GL_ZERO GL_ONE_MINUS_SRC_COLOR` blend
/// with `rgbGen exactVertex` reads only that colour, so they hold full strength through
/// the last-second alpha fade and vanish when the 10 s mark is freed
/// (`world_marks::tests::shadow_marks_keep_full_strength_until_removed`).
const PROJECTILE_MARKS: [(usize, &str, &str, f32); 3] = [
    (0, "prj_knife", "markShadow", 8.),
    (10, "w_playingcard", "card_impact_decal", 12.),
    (11, "croquetball", "markShadow", 48.),
];
fn projectile_mark(model: usize) -> Option<(&'static str, f32)> {
    PROJECTILE_MARKS.iter().find(|m| m.0 == model).map(|m| (m.2, m.3))
}
/// Marks of the projectiles whose owners live outside the generic projectile list (Eye
/// Staff, Blunderbuss, Jackbombs and their breath, the demons' bolts): TIKI,
/// `impactmarkshader`, `impactmarkradius`, and the radius the Vita build draws.
///
/// Only the Blunderbuss differs on Vita (AUDIT-04 R7). Its 600-unit mark is a 1,200-unit
/// quad: at 200 units it covers the whole view on top of the 2.75-screen explosion
/// budget. 150 keeps it within about three quarters of a screen at that range
/// (estimated from the view width, not measured on device). The pool side of the budget
/// needs no extra cap: one contact clips into at most `world_marks::MAX_FACES` (4)
/// fragments, so a shot can take at most 4 of the 64 Vita slots.
const TIKI_MARKS: [(&str, &str, f32, f32); 8] = [
    ("prj_blunderbuss", "card_impact_decal", 600., 150.),
    ("fx_eyestaff_spiral", "card_impact_decal", 300., 300.),
    ("prj_eyestaff_comet", "card_impact_decal", 300., 300.),
    ("prj_jackbomb", "card_impact_decal", 300., 300.),
    ("prj_jackalt", "card_impact_decal", 300., 300.),
    ("prj_jackbomb_breath", "card_impact_decal", 100., 100.),
    ("prj_fireball", "card_impact_decal", 100., 100.),
    ("fx_demonking_icebreath", "boojum_impact_decal", 32., 32.),
];
const VITA_MARKS: bool = cfg!(any(feature = "vita_renderer", target_os = "vita"));
fn tiki_mark(tiki: &str) -> Option<(&'static str, f32)> {
    TIKI_MARKS.iter().find(|m| m.0 == tiki).map(|m| (m.1, if VITA_MARKS { m.3 } else { m.2 }))
}
/// The `random` mark roll of the fgame `Decal` (`0x1005ea10`): `(rand & 0x7fff) / 32767 * 360`
/// degrees. The port draws `rand` from one MSVC LCG step seeded by the impact count, so a
/// replayed run marks the same way.
fn random_mark_roll(impact: u32) -> f32 {
    let r = (impact.wrapping_mul(214_013).wrapping_add(2_531_011) >> 16) & 0x7fff;
    r as f32 / 32_767. * 360.
}
fn projectile_impact_sound(model: usize, flesh: bool) -> &'static str {
    match (model, flesh) {
        (0, true) => "sound/weapon/knife/knife_phit_flesh1.wav",
        (0, false) => "sound/weapon/knife/knife_phit_world1.wav",
        (10, true) => "sound/weapon/cards/cards_hit_flesh1.wav",
        (10, false) => "sound/weapon/cards/cards_hit_world1.wav",
        (_, true) => "sound/weapon/mallet/mallet_ball_flesh1.wav",
        (_, false) => "sound/weapon/mallet/mallet_ball_bounce.wav",
    }
}

#[derive(Default)]
pub(crate) struct HeldInput {
    commands: Vec<(usize, Transform, f32, f32, bool)>,
    cannon: Option<(Transform, f32, f32)>,
    wand: Option<(Transform, f32, f32)>,
    mist: Option<(Transform, f32, f32)>,
    returning: Option<(Transform, f32)>,
    eye: Vec3,
    view_scale: f32,
}
impl HeldInput {
    fn valid_slots(&self, props: usize) -> bool {
        self.commands.len() <= 3 && self.commands.iter().all(|&(slot, _, _, _, _)| slot < props)
    }
    pub(crate) fn bytes(&self) -> usize { std::mem::size_of::<Self>() + self.commands.len() * std::mem::size_of::<(usize, Transform, f32, f32, bool)>() }
}
#[derive(Default)]
pub(crate) struct EffectsInput {
    heavy: heavy::RenderInput, ice: ice::RenderInput, jacks: jacks::RenderInput,
    bombs: bomb::RenderInput, dice: crate::dice::RenderInput,
    projectiles: Vec<Projectile>, blasts: Vec<blast::Blast>, sparks: Vec<Spark>,
    trail: Vec<Trail>, flight_trails: Vec<Trail>, first_person: bool, view_muzzle: Option<Vec3>,
}
impl EffectsInput {
    fn valid_slots(&self, props: usize) -> bool {
        self.heavy.records() + self.ice.records() + self.jacks.records() + self.bombs.records()
            + self.dice.records() + self.projectiles.len() + self.blasts.len() + self.sparks.len()
            + self.trail.len() + self.flight_trails.len() <= 16384
            && self.projectiles.iter().all(|p| p.prop() < props)
    }
    pub(crate) fn bytes(&self)->usize {
        std::mem::size_of::<Self>() + self.heavy.heap_bytes()+self.ice.heap_bytes()+self.jacks.heap_bytes()+self.bombs.heap_bytes()+self.dice.heap_bytes()
            + self.projectiles.len()*std::mem::size_of::<Projectile>() + self.projectiles.iter().map(|p|p.trail.bytes()).sum::<usize>()
            + self.blasts.len()*std::mem::size_of::<blast::Blast>() + self.sparks.len()*std::mem::size_of::<Spark>()
            + (self.trail.len()+self.flight_trails.len())*std::mem::size_of::<Trail>()
    }
}
pub struct Visuals {
    heavy: heavy::State,
    ice: ice::State,
    ice_data: Arc<ice::Data>,
    jacks: jacks::State,
    pub ice_refund: f32,
    pub ice_drain: bool,
    pub owner_immersed: bool,
    bombs: bomb::State,
    bomb_data: Arc<bomb::Data>,
    blasts: Vec<blast::Blast>,
    pub owner_velocity: Vec3,
    pub spatial_sounds: Vec<(&'static str, Vec3)>,
    pub time_stopped: bool,
    pub world_ratio: Option<f32>,
    pub dice: crate::dice::State,
    dice_data: crate::dice::Data,
    light_data: lights::Data,
    pub dice_count: u8,
    projectiles: Vec<Projectile>,
    sparks: Vec<Spark>,
    trail: Vec<Trail>,
    flight_trails: Vec<Trail>,
    eye: Vec3,
    first_person: bool,
    view_scale: f32,
    combat_anchors: [Transform; 3],
    combat_aim: Vec3,
    pub shots: u64,
    pub impacts: u64,
    /// Typed contacts in production order (C3). `take_hits` flattens them for older callers.
    pub hits: Vec<combat::Contact>,
    /// World impacts that leave a retail mark (DR-19), bounded until the renderer drains them.
    marks: Vec<crate::world_marks::Mark>,
    /// Blood, splash and poof requests from the step, bounded until the renderer drains them.
    bursts: Vec<crate::bursts::Request>,
    prop_geometry: Vec<Arc<PropGeometry>>,
    view_muzzle: Option<Vec3>,
    selected_target: Option<usize>,
    autoaim: [bool; 10],
}
pub(crate) struct VisualArt {
    heavy_art: heavy_art::Art,
    ice_art: ice_jacks_art::Art,
    bomb_art: bomb_art::Art,
    dice_art: crate::dice::Art,
    props: Vec<Prop>,
    effect_material: Material,
    spark_texture: Texture2D,
    swipe_texture: Texture2D,
    _swipe_surface: std::rc::Rc<crate::render_fx::Surface>,
    return_texture: Texture2D,
    ice_data: Arc<ice::Data>,
    bomb_data: Arc<bomb::Data>,
}
const _: fn() = || {
    fn send<T: Send>() {}
    send::<Visuals>();
};
impl Visuals {
    /// Hand the queued world marks to the renderer.
    pub(crate) fn drain_marks(&mut self, into: &mut Vec<crate::world_marks::Mark>) {
        for mark in self.marks.drain(..) { crate::world_marks::queue(into, mark); }
    }
    /// Queue a burst for the renderer.
    pub(crate) fn queue_burst(&mut self, request: crate::bursts::Request) {
        crate::bursts::queue(&mut self.bursts, request);
    }
    /// Hand the queued bursts to the renderer.
    pub(crate) fn drain_bursts(&mut self, into: &mut Vec<crate::bursts::Request>) {
        for request in self.bursts.drain(..) { crate::bursts::queue(into, request); }
    }
    /// Queue the world mark of a projectile TIKI from `TIKI_MARKS`.
    fn queue_tiki_marks(&mut self, marks: impl IntoIterator<Item = (&'static str, Vec3, Vec3)>) {
        for (tiki, point, normal) in marks {
            if let Some((image, radius)) = tiki_mark(tiki) {
                crate::world_marks::queue(&mut self.marks, crate::world_marks::Mark {
                    point, normal, radius, image, orientation: random_mark_roll(self.impacts as u32),
                });
                self.impacts += 1;
            }
        }
    }
    /// Report the weapon explosions' and the Demon King's `earthquake` calls.
    pub(crate) fn earthquakes(&self, feed: &mut crate::camera::quake::Feed, player: Vec3) {
        self.heavy.earthquakes(feed, player);
        self.dice.earthquakes(feed);
    }
    pub fn croquet_in_flight(&self) -> bool {
        self.projectiles.iter().any(|p| p.model == 11)
    }
    pub fn cancel_staff(&mut self) {
        self.heavy.charge = None;
    }
    pub fn finish_staff(&self, actions: &mut Actions) {
        if self.heavy.charge.is_none()
            && actions.playing.as_ref().is_some_and(|p| {
                (p.fired || p.stage == crate::weapon_rules::Stage::Sustain)
                    && matches!(p.action, Action::Attack { .. })
                    && p.stage != crate::weapon_rules::Stage::End
            })
        {
            actions.end_staff();
        }
    }
    pub fn audio_loops(&self) -> Vec<crate::audio::LoopCue> {
        let ice_loop = self
            .ice
            .pulses
            .last()
            .filter(|p| p.1 + 1e-6 >= self.ice.clock)
            .map(|p| crate::audio::LoopCue {
                id: weapon_loop_id(2, 0),
                origin: self.eye,
                path: if p.2 { ice::WALL_FIRE } else { ice::FIRE },
                clock: Some((self.ice.clock - p.0) as f32),
            });
        self.projectiles
            .iter()
            .filter(|p| p.kind != projectile::Kind::Fragment)
            .take(16)
            .map(|p| crate::audio::LoopCue {
                clock: if p.model == 0 {
                    Some(p.age as f32)
                } else {
                    None
                },
                id: p.audio_id,
                origin: p.position,
                path: if p.model == 0 {
                    KNIFE_SPIN
                } else if p.model == 10 {
                    "sound/weapon/cards/cards_loop1.wav"
                } else {
                    "sound/weapon/mallet/mallet_ball_loop.wav"
                },
            })
            .chain(
                self.bombs
                    .bombs
                    .iter()
                    .filter(|b| b.alternate && b.age >= self.bomb_data.crank + self.bomb_data.open)
                    .map(|b| crate::audio::LoopCue {
                        clock: Some((b.age - self.bomb_data.crank - self.bomb_data.open) as f32),
                        id: weapon_loop_id(1, b.id),
                        origin: b.position,
                        path: bomb::BREATH,
                    }),
            )
            .chain(ice_loop)
            .chain(self.heavy.charge.iter().map(|c| crate::audio::LoopCue {
                id: weapon_loop_id(3, c.id),
                origin: c.pose.translation,
                path: if !c.alternate && c.age >= 2.15 {
                    heavy::BEAM
                } else {
                    heavy::CHARGE
                },
                clock: Some(
                    (c.age
                        - if !c.alternate && c.age >= 2.15 {
                            2.15
                        } else {
                            0.
                        }) as f32,
                ),
            }))
            .chain(
                self.heavy
                    .shots
                    .iter()
                    .filter(|p| p.kind == heavy::Kind::Cannon)
                    .map(|p| crate::audio::LoopCue {
                        id: weapon_loop_id(4, p.id),
                        origin: p.position,
                        path: heavy::BUSS_LOOP,
                        clock: Some(p.age as f32),
                    }),
            )
            .collect()
    }
    pub fn ice_locked(&self) -> bool {
        self.ice.locked()
    }
    pub fn follow_ice(&mut self, feet: Vec3) {
        if let Some(shell) = &mut self.ice.shell {
            shell.origin = feet;
        }
    }
    pub fn stop_ice(&mut self) {
        self.ice.stop();
    }
    pub fn ice_targets(&self) -> Vec<combat::Target> {
        self.ice.targets()
    }
    pub fn hit_ice(&mut self, hit: Hit) -> bool {
        if hit.id < ice::WALL_BASE {
            return false;
        }
        if self.ice.hit(hit) {
            self.spatial_sounds
                .push(("sound/weapon/icewand/icewand_icewall_death.wav", self.eye));
        }
        true
    }
    pub fn threatens(&self, world: &World, target: crate::combat::Target) -> bool {
        self.projectiles.iter().any(|p| p.threatens(world, target))
    }
    pub fn snapshot(&self) -> ProjectileSave {
        ProjectileSave {
            heavy: self.heavy.clone(),
            ice: self.ice.clone(),
            jacks: self.jacks.clone(),
            bombs: self.bombs.clone(),
            blasts: self.blasts.clone(),
            dice: self.dice.clone(),
            dice_count: self.dice_count,
            projectiles: self.projectiles.clone(),
            selected_target: self.selected_target,
            shots: self.shots,
            impacts: self.impacts,
        }
    }
    pub fn restore(&mut self, s: &ProjectileSave) -> Result<()> {
        s.validate()?;
        self.restore_validated(s);
        Ok(())
    }
    pub(crate) fn restore_validated(&mut self, s: &ProjectileSave) {
        let s = s.migrated();
        self.clear();
        self.heavy = s.heavy;
        self.ice = s.ice;
        self.jacks = s.jacks;
        self.dice = s.dice;
        self.bombs = s.bombs;
        self.blasts = s.blasts;
        self.dice_count = s.dice_count;
        self.projectiles = s.projectiles;
        self.selected_target = s.selected_target;
        self.shots = s.shots;
        self.impacts = s.impacts;
    }
    pub(crate) fn load(assets: &mut Assets) -> Result<(Self, VisualArt)> {
        let mut props = Vec::new();
        let specs = texture::read_materials(assets)?;
        for name in WEAPONS
            .iter()
            .map(|(id, _)| format!("w_{id}"))
            .chain(EXTRA_MODELS.iter().map(|s| s.to_string()))
        {
            props.push(Prop::load(assets, &name, &specs)?);
        }
        let effect_material = crate::frame_profile::load_material(
            ShaderSource::Glsl {
                vertex: crate::character::VERTEX,
                fragment: &crate::environment::fragment(EFFECT_FRAGMENT),
            },
            MaterialParams {
                uniforms: crate::environment::uniforms(),
                pipeline_params: crate::render::depth_pipeline(Some(BlendState::new(
                    Equation::Add,
                    BlendFactor::Value(macroquad::miniquad::BlendValue::SourceAlpha),
                    BlendFactor::One,
                ))),
                ..Default::default()
            },
        )
        .map_err(|e| anyhow::anyhow!("Weapon effect shader: {e:?}"))?;
        let mut pixels = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32 {
            for x in 0..32 {
                let d = vec2((x as f32 + 0.5) / 16. - 1., (y as f32 + 0.5) / 16. - 1.).length();
                pixels.extend_from_slice(&[255, 255, 255, ((1. - d).max(0.).powi(3) * 255.) as u8]);
            }
        }
        let spark_texture = crate::texture::upload_rgba8(32, 32, &pixels);
        spark_texture.set_filter(FilterMode::Linear);
        let path = texture::resolve(assets, "meta", &specs)
            .context("Missing Blade reappearance sprite")?;
        let image = texture::decode(assets, &path)?;
        let return_texture = crate::texture::upload_rgba8(image.width, image.height, &image.pixels);
        return_texture.set_filter(FilterMode::Linear);
        let swipe_name = "powerups/lightningswipe";
        let path = texture::resolve(assets, swipe_name, &specs).context("Missing Mallet swipe")?;
        let image = texture::decode(assets, &path)?;
        let swipe_texture = crate::texture::upload_rgba8(image.width, image.height, &image.pixels);
        swipe_texture.set_filter(FilterMode::Linear);
        let swipe_surface =
            crate::render_fx::register(assets, &swipe_texture, &[swipe_name.into()], &specs)?;
        let heavy_art = heavy_art::Art::load(assets, &specs)?;
        let ice_data = Arc::new(ice::Data::load(assets)?);
        let ice_art = ice_jacks_art::Art::load(assets, &specs)?;
        let bomb_data = Arc::new(bomb::Data::load(assets)?);
        let bomb_art = bomb_art::Art::load(assets, &specs)?;
        let dice_data = crate::dice::Data::load(assets)?;
        let dice_art = crate::dice::Art::load(assets, &specs)?;
        let prop_geometry = props.iter().map(|p| Arc::clone(&p.geometry)).collect();
        let mut sim = Self::with_assets(Arc::clone(&ice_data), Arc::clone(&bomb_data), dice_data, prop_geometry);
        sim.light_data = lights::Data::load(assets).unwrap_or_else(|e| {
            eprintln!("[lg/weapons] weapon lights fallback: {e:#}");
            lights::Data::default()
        });
        for (i, (name, _)) in WEAPONS.iter().enumerate() {
            let tiki = assets.read(&format!("models/w_{name}.tik"))?;
            sim.autoaim[i] = crate::targeting::weapon_autoaim(&String::from_utf8_lossy(&tiki));
        }
        let art = VisualArt {
            swipe_texture,
            _swipe_surface: swipe_surface,
            heavy_art,
            ice_art,
            bomb_art,
            dice_art,
            props,
            effect_material,
            spark_texture,
            return_texture,
            ice_data,
            bomb_data,
        };
        Ok((sim, art))
    }
    fn with_assets(
        ice_data: Arc<ice::Data>,
        bomb_data: Arc<bomb::Data>,
        dice_data: crate::dice::Data,
        prop_geometry: Vec<Arc<PropGeometry>>,
    ) -> Self {
        Self {
            time_stopped: false,
            world_ratio: None,
            heavy: Default::default(),
            ice: Default::default(),
            ice_data,
            jacks: Default::default(),
            ice_refund: 0.,
            ice_drain: false,
            owner_immersed: false,
            bombs: bomb::State::default(),
            bomb_data,
            blasts: Vec::new(),
            owner_velocity: Vec3::ZERO,
            dice: crate::dice::State::default(),
            dice_data,
            light_data: Default::default(),
            dice_count: 1,
            projectiles: Vec::new(),
            sparks: Vec::new(),
            trail: Vec::new(),
            flight_trails: Vec::new(),
            eye: Vec3::ZERO,
            first_person: false,
            view_scale: 1.,
            combat_aim: Vec3::X,
            combat_anchors: [Transform {
                rotation: Quat::IDENTITY,
                translation: Vec3::ZERO,
            }; 3],
            shots: 0,
            impacts: 0,
            spatial_sounds: Vec::new(),
            hits: Vec::new(),
            marks: Vec::with_capacity(crate::world_marks::PENDING),
            bursts: Vec::with_capacity(crate::bursts::PENDING),
            prop_geometry,
            view_muzzle: None,
            selected_target: None,
            autoaim: [false; 10],
        }
    }
    pub(crate) fn fresh_runtime(self) -> Self {
        let Self {
            ice_data, bomb_data, dice_data, light_data, prop_geometry,
            heavy: _, ice: _, jacks: _, ice_refund: _, ice_drain: _, owner_immersed: _,
            bombs: _, blasts: _, owner_velocity: _, spatial_sounds: _, time_stopped: _,
            world_ratio: _, dice: _, dice_count: _, projectiles: _, sparks: _, trail: _,
            flight_trails: _, eye: _, first_person: _, view_scale: _, combat_anchors: _,
            combat_aim: _, shots: _, impacts: _, hits: _, marks: _, bursts: _, view_muzzle: _,
            selected_target: _, autoaim,
        } = self;
        let mut runtime = Self::with_assets(ice_data, bomb_data, dice_data, prop_geometry);
        runtime.autoaim = autoaim;
        runtime.light_data = light_data;
        runtime
    }
    pub fn lights(&self) -> Vec<crate::lighting::Light> {
        let mut out = Vec::new();
        self.light_data.append(self, &mut out);
        out.extend(
                self.heavy
                    .shots
                    .iter()
                    .filter(|p| p.kind != heavy::Kind::Cannon)
                    .map(|p| crate::lighting::Light {
                        position: p.position,
                        color: if p.kind == heavy::Kind::Spiral {
                            vec3(1., 1., 0.)
                        } else {
                            vec3(0.5, 0.5, 1.)
                        },
                        radius: if p.kind == heavy::Kind::Spiral {
                            200.
                        } else {
                            500.
                        },
                        only_models: false,
                        flare: false,
                        additive: p.kind == heavy::Kind::Spiral,
                    })
            .chain(
                self.heavy
                    .impacts
                    .iter()
                    .filter(|p| p.kind == heavy::Kind::Cannon && p.age < 0.75)
                    .map(|p| crate::lighting::Light {
                        position: p.origin,
                        color: vec3(1., 1., 0.),
                        radius: 300.,
                        only_models: false,
                        flare: false, additive: false,
                    }),
            )
        );
        out
    }
    pub fn clear(&mut self) {
        self.heavy = Default::default();
        self.ice = Default::default();
        self.jacks = Default::default();
        self.ice_refund = 0.;
        self.ice_drain = false;
        self.bombs = bomb::State::default();
        self.blasts.clear();
        self.spatial_sounds.clear();
        self.dice = crate::dice::State::default();
        self.hits.clear();
        self.marks.clear();
        self.selected_target = None;
        self.projectiles.clear();
        self.sparks.clear();
        self.trail.clear();
        self.flight_trails.clear();
    }
    pub fn set_combat_anchors(&mut self, anchors: [Transform; 3], aim: Vec3) {
        self.combat_anchors = anchors;
        self.combat_aim = aim;
    }
    pub fn set_view(&mut self, first_person: bool, scale: f32) {
        if self.first_person != first_person {
            self.trail.clear();
        }
        self.first_person = first_person;
        self.view_scale = scale;
    }
    pub fn update(
        &mut self,
        dt: f32,
        actions: &Actions,
        events: Events,
        anchors: &[Transform; 3],
        eye: Vec3,
        context: &CombatContext<'_>,
    ) -> Vec<&'static str> {
        self.update_funded(dt, actions, events, anchors, eye, context, None, None)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn update_funded(
        &mut self,
        dt: f32,
        actions: &Actions,
        events: Events,
        anchors: &[Transform; 3],
        eye: Vec3,
        context: &CombatContext<'_>,
        mut stats: Option<&mut crate::inventory::Stats>,
        ice_occupants: Option<&IceOccupants<'_>>,
    ) -> Vec<&'static str> {
        if !dt.is_finite() || dt <= 0. {
            return Vec::new();
        }
        if let Some(stats) = stats.as_deref_mut() {
            let (held, size) = actions.equipment();
            stats.hold_weapon(if size > 0. { held } else { UNARMED });
            self.dice.rage = stats.powers.rage > 0.;
        }
        self.eye = eye;
        if self.autoaim.get(actions.selected).copied().unwrap_or(false) {
            let candidates = projectile::aim_candidates(
                context, eye - Vec3::Z * crate::movement::EYE_HEIGHT, self.combat_aim,
                projectile::AimOrder::Nearest,
            );
            self.selected_target = projectile::retain_selection(self.selected_target, &candidates);
        }
        // Draw the Staff from the visible first-person muzzle while retaining
        // the body-space collision ray and its resolved hit point.
        self.view_muzzle = self.first_person.then(|| {
            self.prop_geometry[7].point(anchors[0], "tag_barrel", self.view_scale)
        });
        let mut sounds = Vec::new();
        sounds.extend(events.pain_sound);
        if events.blade_return {
            sounds.push(WEAPON_REAPPEAR);
        }
        let world_dt = dt * self.world_ratio.unwrap_or(if self.time_stopped { 0. } else { 1. });
        let clocks = crate::powerups::WatchFrame::new(dt, world_dt);
        let dice_events = self.dice.advance_clocks(
            dt,
            world_dt,
            context,
            eye,
            &self.dice_data,
        );
        if dice_events.refund > 0. {
            if let Some(s) = stats.as_deref_mut() {
                s.apply(crate::inventory::PickupKind::Will, dice_events.refund);
            }
        }
        self.hits.extend(dice_events.hits.into_iter().map(|h| combat::Contact::from_alice(h, combat::Inflictor::Unknown)));
        sounds.extend(dice_events.sounds);
        self.spatial_sounds.extend(dice_events.spatial_sounds);
        self.queue_tiki_marks(dice_events.marks);
        let mut cursor = 0.;
        let mut timeline: Vec<_> = events
            .emissions
            .into_iter()
            .map(|e| (e.at, Some(e)))
            .chain(events.stop_times.into_iter().map(|at| (at, None)))
            .collect();
        timeline.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (at, emission) in timeline {
            self.step((at - cursor).max(0.), clocks.world_between(cursor, at), context, stats.as_deref_mut());
            if let Some(emission) = emission {
                self.emit(&emission, anchors, eye, context, &mut sounds, stats.as_deref_mut(), ice_occupants);
            } else {
                self.spatial_sounds.extend(self.heavy.release());
            }
            cursor = at;
        }
        // Death/unarming/script interruption cancels a held effect without a shot.
        if actions.selected != 7
            || actions
                .playing
                .as_ref()
                .is_none_or(|p| !matches!(p.action, Action::Attack { .. }))
        {
            self.heavy.charge = None;
        }
        self.step((dt - cursor).max(0.), clocks.world_between(cursor, dt), context, stats);
        if let Some(p) = &actions.playing {
            let (weapon, size) = actions.equipment();
            let swipe = match (weapon, p.alternate()) {
                (0, false) => (3.0..12.01).contains(&p.frame()),
                (2, false) => (3.0..8.0).contains(&p.frame()),
                (2, true) => (10.0..18.0).contains(&p.frame()),
                _ => false,
            };
            if swipe {
                let prop = &self.prop_geometry[weapon];
                self.trail.push(Trail {
                    a: prop.point(
                        anchors[0],
                        if weapon == 0 {
                            "tag_trail"
                        } else {
                            "tag_swipe"
                        },
                        size * self.view_scale,
                    ),
                    b: prop.point(anchors[0], "tag_barrel", size * self.view_scale),
                    life: 0.2,
                    electric: weapon == 2,
                    color: if weapon == 0 {
                        Color::new(0.8, 0.9, 1., 0.7)
                    } else {
                        Color::new(0.3, 0.55, 1., 0.85)
                    },
                });
                if self.trail.len() > 32 {
                    self.trail.remove(0);
                }
            }
        }
        sounds
    }
    fn emit(
        &mut self,
        emission: &Emission,
        anchors: &[Transform; 3],
        eye: Vec3,
        context: &CombatContext<'_>,
        sounds: &mut Vec<&'static str>,
        stats: Option<&mut crate::inventory::Stats>,
        ice_occupants: Option<&IceOccupants<'_>>,
    ) {
        if matches!(emission.play.action, Action::Equip(_)) {
            if emission.sound {
                if emission.play.time == 0. {
                    sounds.push("sound/character/alice/weapon_away.wav");
                } else {
                    self.selected_target = None;
                    sounds.push("sound/character/alice/weapon_switch.wav");
                }
            }
            return;
        }
        let combat_anchors = emission.anchors.unwrap_or(self.combat_anchors);
        let weapon = emission.weapon;
        let p = &emission.play;
        let fire = emission.fire;
        let sound = emission.sound;
        let world = context.world;
        if sound && weapon == 4 && p.alternate() {
            self.ice.pulse(
                Transform {
                    translation: self.prop_geometry[4].point(combat_anchors[0], "tag_barrel", 1.),
                    rotation: Quat::from_rotation_arc(Vec3::X, p.aim.normalize_or_zero()),
                },
                true,
            );
        }
        if sound && weapon != 4 && weapon != 7 {
            sounds.push(
                if weapon == 5 && matches!(p.action, Action::Attack { .. }) {
                    jacks::TOSS
                } else if weapon == 3 {
                    bomb::TOSS
                } else {
                    match p.clip {
                        1 => "sound/weapon/knife/knife_swing1.wav",
                        2 => "sound/weapon/knife/knife_swing2.wav",
                        3 => "sound/weapon/knife/knife_swing3.wav",
                        4 => "sound/weapon/knife/knife_throw.wav",
                        5 | 6 => "sound/weapon/cards/cards_toss1.wav",
                        7 => "sound/weapon/mallet/mallet_swing1.wav",
                        8 => "sound/weapon/mallet/mallet_swing2.wav",
                        10 => "sound/weapon/dice/dice_toss.wav",
                        11 => "sound/item/watch/use_watch.wav",
                        19 => heavy::BUSS,
                        _ => "sound/weapon/mallet/mallet_ball_swing.wav",
                    }
                },
            );
        }
        if !matches!(p.action, Action::Attack { .. }) {
            return;
        }
        if sound && weapon == 8 {
            self.heavy.ignition = Some((0., combat_anchors[0]));
        }
        if weapon == 9 {
            return;
        }
        if fire {
            self.shots += 1;
            let direction = self.autoaim.get(weapon).copied().unwrap_or(false)
                .then(|| context.targets.iter().find(|t| Some(t.id) == self.selected_target))
                .flatten().and_then(|t| {
                    trace_candidate(context, eye, *t)
                        .then(|| (t.center - combat_anchors[0].translation).try_normalize()).flatten()
                }).unwrap_or_else(|| p.aim.normalize_or_zero());
            if weapon == 7 || weapon == 8 {
                let raw = self.prop_geometry[weapon].point(combat_anchors[0], "tag_barrel", 1.);
                let (origin, aimed) = launch_from_eye(
                    world,
                    eye,
                    raw,
                    direction,
                    self.first_person,
                    if weapon == 8 { 8. } else { 0. },
                );
                if weapon == 7 {
                    self.heavy.start(
                        p.alternate(),
                        Transform {
                            translation: origin,
                            rotation: Quat::from_rotation_arc(Vec3::X, aimed),
                        },
                    );
                } else {
                    self.heavy.launch(heavy::Kind::Cannon, origin, aimed);
                }
                return;
            }
            if weapon == 4 {
                let raw = self.prop_geometry[4].point(combat_anchors[0], "tag_barrel", 1.);
                let (origin, aimed) =
                    launch_from_eye(world, eye, raw, direction, self.first_person, 1.);
                if self.owner_immersed {
                    if self.ice.underwater(eye - Vec3::Z * 48., direction) {
                        self.ice_drain = true;
                    }
                    return;
                }
                if p.alternate() {
                    self.ice.place_funded(
                        context, eye, raw, direction, stats.filter(|_| emission.charge_wall),
                        ice_occupants.map(|visit| (visit, self.dice.target())),
                    );
                } else {
                    self.ice.pulse(
                        Transform {
                            translation: origin,
                            rotation: Quat::from_rotation_arc(Vec3::X, aimed),
                        },
                        false,
                    );
                    let (hit, sound) = self.ice.primary(context, origin, aimed);
                    if let Some(hit) = hit {
                        self.hits.push(combat::Contact::from_alice(hit, combat::Inflictor::Projectile));
                        self.impacts += 1;
                    }
                    if let Some(sound) = sound {
                        self.spatial_sounds.push(sound);
                    }
                }
                return;
            }
            if weapon == 5 {
                let (origin, aimed) = launch_from_eye(
                    world,
                    eye,
                    combat_anchors[0].translation,
                    direction,
                    self.first_person,
                    8.,
                );
                let target = acquire_target(context, eye, direction);
                self.jacks.launch(origin, aimed, target, p.alternate());
                return;
            }
            if weapon == 3 {
                let (origin, aimed) = launch_from_eye(
                    world,
                    eye,
                    combat_anchors[0].translation,
                    direction,
                    self.first_person,
                    if p.alternate() { 1. } else { 4. },
                );
                self.bombs
                    .launch(origin, aimed, self.owner_velocity, p.alternate());
                self.spatial_sounds.push((bomb::MUSIC, origin));
                return;
            }
            if weapon == 6 {
                let (origin, aimed) = launch_from_eye(
                    world,
                    eye,
                    anchors[0].translation,
                    direction,
                    self.first_person,
                    16.,
                );
                let target = acquire_target(context, eye, direction)
                    .and_then(|id| context.targets.iter().find(|target| target.id == id))
                    .map(|target| target.center);
                self.dice.throw_at(self.dice_count, origin, aimed, target);
                return;
            }
            if weapon == 1 || p.alternate() {
                let raw = { self.prop_geometry[weapon].point(combat_anchors[0], "tag_barrel", 1.) };
                // Attachments can reach through a wall; trace from Alice before spawning a visual.
                let (origin, aimed) =
                    launch_from_eye(world, eye, raw, direction, self.first_person, 8.);
                let kind = match weapon {
                    0 => projectile::Kind::Blade,
                    1 if p.alternate() => projectile::Kind::Carrier,
                    1 => projectile::Kind::Card,
                    _ => projectile::Kind::Ball,
                };
                let target = (weapon == 1)
                    .then(|| acquire_target(context, eye, direction))
                    .flatten();
                let mut projectile =
                    Projectile::new(kind, origin, aimed, target, self.shots as u32);
                if weapon == 2 {
                    projectile.velocity += aimed * self.owner_velocity.dot(aimed).max(0.);
                }
                projectile.audio_id = (0..1000)
                    .find(|id| self.projectiles.iter().all(|p| p.audio_id != *id))
                    .unwrap_or(0);
                self.projectiles.push(projectile);
            } else if weapon == 0 || weapon == 2 {
                let origin = combat_anchors[0].translation;
                let reach = world.sweep(eye, origin, Vec3::ZERO);
                if reach.start_solid || reach.fraction < 1. {
                    return;
                }
                let hits = projectile::melee_toy(context, origin, direction, weapon == 2);
                let reach = if weapon == 2 { 50. } else { 40. };
                if !hits.is_empty() {
                    self.impacts += hits.len() as u64;
                    if weapon == 2 {
                        for (i, hit) in hits.iter().enumerate() {
                            if let Some(target) = context.targets.iter().find(|t| t.id == hit.id) {
                                self.blasts.push(blast::Blast::new(
                                    blast::Kind::ElectricHit,
                                    origin.clamp(
                                        target.center - target.half,
                                        target.center + target.half,
                                    ),
                                    self.impacts as u32 + i as u32,
                                ));
                            }
                        }
                    }
                    self.hits.extend(hits.into_iter().map(|h| {
                        combat::Contact::from_alice(h, combat::Inflictor::Body).at(origin, -direction)
                    }));
                    self.burst(
                        origin + direction * 32.,
                        -direction,
                        Color::new(1., 0.7, 0.3, 1.),
                    );
                    sounds.push(if weapon == 2 {
                        "sound/weapon/mallet/mallet_hit_flesh1.wav"
                    } else {
                        "sound/weapon/knife/knife_hit_flesh1.wav"
                    });
                } else {
                    let wall = world.sweep(origin, origin + direction * reach, Vec3::splat(8.));
                    if !wall.start_solid && wall.fraction < 1. {
                        self.impacts += 1;
                        self.burst(
                            origin + direction * (reach * wall.fraction),
                            wall.normal,
                            WHITE,
                        );
                        sounds.push(if weapon == 2 {
                            "sound/weapon/mallet/mallet_hit_world1.wav"
                        } else {
                            "sound/weapon/knife/knife_hit_world1.wav"
                        });
                    }
                }
            }
        }
    }
    fn burst(&mut self, point: Vec3, normal: Vec3, color: Color) {
        for i in 0..12 {
            let angle = i as f32 * 2.399963;
            let velocity = (vec3(angle.cos(), angle.sin(), (i as f32 * 1.7).sin()) + normal * 0.9)
                * (35. + i as f32 * 4.);
            self.sparks.push(Spark {
                position: point + normal,
                velocity,
                life: 0.28 + i as f32 * 0.018,
                color,
            });
        }
        if self.sparks.len() > 256 {
            self.sparks.drain(..self.sparks.len() - 256);
        }
    }
    fn step(
        &mut self,
        dt: f32,
        world_dt: f32,
        context: &CombatContext<'_>,
        stats: Option<&mut crate::inventory::Stats>,
    ) {
        if dt <= 0. {
            return;
        }
        for b in &mut self.blasts {
            b.age += dt;
        }
        self.blasts.retain(|b| b.age < 5.);
        let owner = combat::Target {
            id: crate::dice::ALICE,
            center: self.eye - Vec3::Z * 20.,
            half: vec3(15., 15., 28.),
        };
        let raw = self.prop_geometry[7].point(self.combat_anchors[0], "tag_barrel", 1.);
        let (origin, aim) = launch_from_eye(
            context.world,
            self.eye,
            raw,
            self.combat_aim,
            self.first_person,
            0.,
        );
        let pose = Transform {
            translation: origin,
            rotation: Quat::from_rotation_arc(Vec3::X, aim),
        };
        let e = self
            .heavy
            .advance(dt, context, owner, pose, self.time_stopped, stats);
        self.hits.extend(e.hits.into_iter().map(|h| combat::Contact::from_alice(h, combat::Inflictor::Unknown)));
        self.spatial_sounds.extend(e.sounds);
        self.impacts += e.impacts;
        self.queue_tiki_marks(e.marks);
        self.spatial_sounds.extend(
            self.ice.advance_clocks(
                dt,
                world_dt,
                &self.ice_data,
            ),
        );
        let je = self.jacks.advance(dt, context, owner, self.combat_aim);
        self.hits.extend(je.hits.into_iter().map(|h| combat::Contact::from_alice(h, combat::Inflictor::Projectile)));
        self.spatial_sounds.extend(je.sounds);
        for (position, normal) in je.impacts {
            self.burst(position, normal, SKYBLUE);
            self.impacts += 1;
        }
        let bomb_events = self.bombs.advance(dt, context, owner, &self.bomb_data);
        self.hits.extend(bomb_events.hits.into_iter().map(|h| combat::Contact::from_alice(h, combat::Inflictor::Projectile)));
        self.spatial_sounds.extend(bomb_events.sounds);
        self.queue_tiki_marks(bomb_events.marks);
        for blast in bomb_events.blasts {
            let at = blast.origin;
            self.hits.extend(blast.damage(context, owner, None).into_iter().map(|h| {
                combat::Contact::from_alice(h, combat::Inflictor::Blast).at(at, Vec3::ZERO)
            }));
            self.blasts.push(blast);
            self.impacts += 1;
        }
        for s in &mut self.sparks {
            s.life -= dt;
            s.position += s.velocity * dt;
            s.velocity.z -= 120. * dt;
        }
        self.sparks.retain(|s| s.life > 0.);
        for t in &mut self.trail {
            t.life -= dt;
        }
        self.trail.retain(|t| t.life > 0.);
        for t in &mut self.flight_trails {
            t.life -= dt;
        }
        self.flight_trails.retain(|t| t.life > 0.);
        for p in &self.projectiles {
            if p.model != 11 {
                self.flight_trails.push(Trail {
                    a: p.position,
                    b: p.position - p.velocity.normalize_or_zero() * 18.,
                    life: 0.18,
                    electric: false,
                    color: if p.model == 11 {
                        SKYBLUE
                    } else {
                        Color::new(0.8, 0.85, 1., 1.)
                    },
                });
            }
        }
        let target = if self
            .projectiles
            .iter()
            .any(|p| p.kind == projectile::Kind::Carrier && p.age < 0.1)
        {
            acquire_target(context, self.eye, self.combat_aim)
        } else {
            None
        };
        let impacts = projectile::advance(
            &mut self.projectiles,
            dt,
            world_dt,
            context,
            target,
        );
        if self.flight_trails.len() > 256 {
            self.flight_trails.drain(..self.flight_trails.len() - 256);
        }
        for impact in impacts {
            if impact.blast {
                let blast =
                    blast::Blast::new(blast::Kind::Croquet, impact.position, self.impacts as u32);
                self.hits.extend(blast.damage(context, owner, impact.hit.map(|h| h.id)).into_iter().map(|h| {
                    combat::Contact::from_alice(h, combat::Inflictor::Blast).at(impact.position, impact.normal)
                }));
                self.blasts.push(blast);
            }
            if let Some(hit) = impact.hit {
                if impact.model == 11 {
                    self.blasts.push(blast::Blast::new(
                        blast::Kind::ElectricHit,
                        impact.position - impact.normal * 36.,
                        self.impacts as u32,
                    ));
                }
                self.hits.push(
                    combat::Contact::from_alice(hit, combat::Inflictor::Projectile)
                        .at(impact.position, impact.normal),
                );
            }
            if !impact.blast || impact.hit.is_some() {
                self.spatial_sounds.push((
                    projectile_impact_sound(impact.model, impact.hit.is_some()),
                    impact.position,
                ));
            }
            // A world hit (no actor) leaves the projectile's retail impact mark.
            if impact.hit.is_none() && !impact.blast {
                if let Some((image, radius)) = projectile_mark(impact.model) {
                    crate::world_marks::queue(&mut self.marks, crate::world_marks::Mark {
                        point: impact.position, normal: impact.normal, radius, image,
                        orientation: random_mark_roll(self.impacts as u32),
                    });
                }
            }
            self.burst(
                impact.position,
                impact.normal,
                if impact.model == 11 {
                    SKYBLUE
                } else {
                    Color::new(1., 0.8, 0.45, 1.)
                },
            );
            self.impacts += 1;
        }
        if self.blasts.len() > 64 {
            self.blasts.drain(..self.blasts.len() - 64);
        }
    }
    pub(crate) fn extract_held(&self, actions: &Actions, anchors: &[Transform; 3], out: &mut HeldInput) {
        self.extract_held_at(actions, anchors, self.view_scale, out);
    }
    pub(crate) fn in_first_person(&self) -> bool { self.first_person }
    pub(crate) fn extract_mirror_held(&self, actions: &Actions, anchors: &[Transform; 3], out: &mut HeldInput) {
        let anchors = if self.first_person { &self.combat_anchors } else { anchors };
        self.extract_held_at(actions, anchors, 1., out);
    }
    fn extract_held_at(&self, actions: &Actions, anchors: &[Transform; 3], view_scale: f32, out: &mut HeldInput) {
        out.commands.clear(); out.cannon=None; out.wand=None; out.mist=None; out.returning=None;
        out.eye=self.eye; out.view_scale=view_scale;
        let (index, scale) = actions.equipment();
        if index == UNARMED { return; }
        let size=scale*view_scale;
        if index == 8 && actions.playing.as_ref().is_some_and(|p| p.clip==19 && p.time>=0.05 && p.time<1.10) {
            out.cannon=Some((anchors[0],size,actions.playing.as_ref().unwrap().time-0.05));
        } else if index==4 && actions.playing.as_ref().is_some_and(|p|p.clip==12) {
            out.wand=Some((anchors[0],size,self.ice.clock as f32));
        } else {
            let time=if index==9 { actions.playing.as_ref().filter(|p|p.clip==11).map_or(0.,|p|p.time) } else { 0. };
            out.commands.push((index,anchors[0],size,time,false));
        }
        if let Some(p)=&actions.playing {
            if p.clip==9 && (3.0..13.0).contains(&p.frame()) { out.commands.push((11,anchors[if p.frame()<7. {1}else{2}],1.,0.,false)); }
            if p.clip==6 && (3.0..7.0).contains(&p.frame()) { out.commands.push((10,anchors[1],1.,0.,false)); }
        }
        if [0,3,5].contains(&index) { out.returning=actions.return_age().map(|age|(anchors[0],age)); }
        if index==4 { out.mist=Some((anchors[0],size,self.ice.clock as f32)); }
    }
    pub(crate) fn render_effects_overflow(&self)->bool {
        self.heavy.render_records()+self.ice.render_records()+self.jacks.render_records()+self.bombs.render_records()+self.dice.render_records()
            +self.projectiles.len()+self.blasts.len()+self.sparks.len()+self.trail.len()+self.flight_trails.len()>16384
    }
    pub(crate) fn valid_body_inputs(
        &self,
        held: &HeldInput,
        effects: &EffectsInput,
        summon_art: Option<&crate::dice::Art>,
    ) -> bool {
        let props = self.prop_geometry.len();
        held.valid_slots(props) && effects.valid_slots(props)
            && summon_art.map_or_else(
                || effects.dice.demon.is_none() && effects.dice.puppet.is_none(),
                |art| art.valid_render_input(&effects.dice),
            )
    }
    pub(crate) fn extract_effects(&self, out: &mut EffectsInput, summon_art: Option<&crate::dice::Art>) {
        self.heavy.extract_render(&mut out.heavy); self.ice.extract_render(&mut out.ice);
        self.jacks.extract_render(&mut out.jacks); self.bombs.extract_render(&mut out.bombs);
        self.dice.extract_render(&mut out.dice);
        // overlap: summon extraction still reads art (step 2 provides a CPU PuppetInput producer)
        if let Some(art) = summon_art {
            art.extract_render_pose(&mut out.dice);
        } else {
            out.dice.puppet = None;
        }
        out.projectiles.clone_from(&self.projectiles); out.blasts.clone_from(&self.blasts);
        out.sparks.clone_from(&self.sparks); out.trail.clone_from(&self.trail); out.flight_trails.clone_from(&self.flight_trails);
        out.first_person=self.first_person; out.view_muzzle=self.view_muzzle;
    }
}
impl VisualArt {
    pub(crate) fn frozen_body_input(&self, meshes: &[Option<Mesh>], frozen: bool) {
        if frozen { self.ice_art.frozen_body(meshes); }
    }
    pub fn atmosphere(&self, atmosphere: &crate::environment::Atmosphere, camera: Vec3) {
        *self.bomb_art.atmosphere.borrow_mut() = atmosphere.clone();
        *self.ice_art.atmosphere.borrow_mut() = atmosphere.clone();
        *self.heavy_art.atmosphere.borrow_mut() = atmosphere.clone();
        *self.dice_art.atmosphere.borrow_mut() = atmosphere.clone();
        atmosphere.apply(&self.effect_material, camera);
    }
    pub(crate) fn clear(&mut self) {
        self.heavy_art.clear();
        self.ice_art.clear();
        self.bomb_art.clear();
    }
    pub(crate) fn reset_for_restore(&mut self) {
        let Self {
            heavy_art, ice_art, bomb_art, dice_art, props, _swipe_surface,
            effect_material: _, spark_texture: _, swipe_texture: _, return_texture: _,
            ice_data: _, bomb_data: _,
        } = self;
        heavy_art.reset_for_restore();
        ice_art.reset_for_restore();
        bomb_art.reset_for_restore();
        dice_art.reset_for_restore();
        _swipe_surface.reset_actor_cache();
        for prop in props {
            prop.reset_render_cache();
        }
    }
    pub(crate) fn held_may_reflect(&self, input: &HeldInput, cull: &crate::render::MirrorCull) -> bool {
        input.cannon.is_some_and(|(at,size,_)| self.heavy_art.cannon_may_reflect(at,size,cull))
            || input.wand.is_some_and(|(at,size,_)| self.ice_art.wand_may_reflect(at,size,cull))
            || input.commands.iter().any(|&(slot,at,size,_,_)| self.props[slot].may_reflect(at,size,cull))
    }

    pub(crate) fn draw_held_models(&mut self, input: &HeldInput, fullbright: bool) {
        if let Some((at,size,time))=input.cannon { self.heavy_art.cannon(at,size,time,fullbright); }
        if let Some((at,size,time))=input.wand { self.ice_art.wand(at,size,time,fullbright); }
        for &(slot,at,size,time,looping) in &input.commands { self.props[slot].draw_frame(at,size,fullbright,time,looping); }
    }
    pub(crate) fn draw_held_input(&mut self, input: &HeldInput, fullbright: bool) {
        self.draw_held_models(input, fullbright);
        if let Some((at,age))=input.returning { crate::render::depth_read_only(||self.draw_return_input(at,age,input.eye,input.view_scale)); }
        if let Some((at,size,time))=input.mist { self.ice_art.held_mist(at,size,time,input.eye); }
    }
    pub fn draw_held(&mut self, sim: &Visuals, actions: &Actions, anchors: &[Transform; 3], fullbright: bool) {
        let (index, scale) = actions.equipment();
        if index == UNARMED {
            return;
        }
        if index == 8
            && actions
                .playing
                .as_ref()
                .is_some_and(|p| p.clip == 19 && p.time >= 0.05 && p.time < 1.10)
        {
            self.heavy_art.cannon(
                anchors[0],
                scale * sim.view_scale,
                actions.playing.as_ref().unwrap().time - 0.05,
                fullbright,
            );
        } else if index == 4 && actions.playing.as_ref().is_some_and(|p| p.clip == 12) {
            self.ice_art.wand(
                anchors[0],
                scale * sim.view_scale,
                sim.ice.clock as f32,
                fullbright,
            );
        } else if index == 9 {
            let time = actions
                .playing
                .as_ref()
                .filter(|p| p.clip == 11)
                .map_or(0., |p| p.time);
            self.props[index].draw_frame(
                anchors[0],
                scale * sim.view_scale,
                fullbright,
                time,
                false,
            );
        } else {
            self.props[index].draw(anchors[0], scale * sim.view_scale, fullbright);
        }
        if let Some(p) = &actions.playing {
            if p.clip == 9 && (3.0..13.0).contains(&p.frame()) {
                self.props[11].draw(anchors[if p.frame() < 7. { 1 } else { 2 }], 1., fullbright);
            }
            if p.clip == 6 && (3.0..7.0).contains(&p.frame()) {
                self.props[10].draw(anchors[1], 1., fullbright);
            }
        }
        if [0, 3, 5].contains(&index) {
            if let Some(age) = actions.return_age() {
                crate::render::depth_read_only(|| self.draw_return_input(anchors[0], age, sim.eye, sim.view_scale));
            }
        }
        if index == 4 {
            self.ice_art.held_mist(
                anchors[0],
                scale * sim.view_scale,
                sim.ice.clock as f32,
                sim.eye,
            );
        }
    }
    fn draw_return_input(&self, anchor: Transform, age: f32, eye: Vec3, view_scale: f32) {
        let forward = (eye - anchor.translation)
            .try_normalize()
            .unwrap_or(Vec3::X);
        let right = forward.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::Y);
        let up = right.cross(forward);
        let mut vertices = Vec::new();
        let mut seed = 104729_u32;
        for (burst, (radius, speed)) in [(10., 30.), (13., 40.), (15., 40.), (18., 45.), (20., 50.)]
            .into_iter()
            .enumerate()
        {
            let t = age - burst as f32 * 0.25;
            for _ in 0..40 {
                let mut rand = || {
                    seed = seed.wrapping_mul(214013).wrapping_add(2531011);
                    ((seed >> 16) & 32767) as f32 / 16384. - 1.
                };
                let direction = vec3(rand(), rand(), rand()).normalize_or_zero();
                let offset = vec3(rand(), rand(), rand()) * 7.;
                if !(0. ..0.6).contains(&t) {
                    continue;
                }
                let center =
                    anchor.point((direction * (radius - speed * t) + offset) * view_scale);
                let alpha = (t / 0.2).min(1.) * (1. - t / 0.6);
                let color = Color::new(1., 1., 1., alpha).into();
                let corners = [-right - up, right - up, right + up, -right + up];
                let uv = [vec2(0., 1.), vec2(1., 1.), vec2(1., 0.), vec2(0., 0.)];
                for i in [0, 1, 2, 0, 2, 3] {
                    vertices.push(Vertex {
                        position: center + corners[i] * 2. * view_scale,
                        uv: uv[i],
                        color,
                        normal: Vec4::ZERO,
                    });
                }
            }
        }
        if !vertices.is_empty() {
            gl_use_material(&self.effect_material);
            crate::sim_maps::count("imm_weapon_mesh", 1);
            draw_mesh(&Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                indices: (0..vertices.len() as u16).collect(),
                vertices,
                texture: Some(self.return_texture.clone()),
            }));
            gl_use_default_material();
        }
    }
    /// Only the local swing ribbon belongs in the weapon pass. World effects stay depth-tested.
    fn draw_electric_trail(&self, sim: &Visuals) { self.draw_electric_trail_input(&sim.trail); }
    fn draw_electric_trail_input(&self, trail: &[Trail]) {
        let mut vertices = Vec::new();
        append_swing(&mut vertices, trail, true);
        if !vertices.is_empty() {
            let age = trail.first().map_or(0., |t| 0.2 - t.life);
            crate::render_fx::skin_effect(
                &Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: Some(self._swipe_surface.clone()),
                    indices: (0..vertices.len() as u16).collect(),
                    vertices,
                    texture: Some(self.swipe_texture.clone()),
                }),
                age,
                1.,
            );
        }
    }
    pub fn draw_view_trail(&self, sim: &Visuals) {
        self.draw_electric_trail(sim);
        gl_use_material(&self.effect_material);
        let mut vertices = Vec::new();
        append_swing(&mut vertices, &sim.trail, false);
        if !vertices.is_empty() {
            crate::sim_maps::count("imm_weapon_mesh", 1);
            draw_mesh(&Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                indices: (0..vertices.len() as u16).collect(),
                vertices,
                texture: Some(self.spark_texture.clone()),
            }));
        }
        gl_use_default_material();
    }
    pub(crate) fn draw_view_trail_input(&self,input:&EffectsInput) {
        self.draw_electric_trail_input(&input.trail);
        gl_use_material(&self.effect_material);
        let mut vertices = Vec::new();
        append_swing(&mut vertices, &input.trail, false);
        if !vertices.is_empty() {
            crate::sim_maps::count("imm_weapon_mesh", 1);
            draw_mesh(&Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                indices: (0..vertices.len() as u16).collect(),
                vertices,
                texture: Some(self.spark_texture.clone()),
            }));
        }
        gl_use_default_material();
    }
    pub(crate) fn valid_held_input(&self, input: &HeldInput) -> bool {
        input.valid_slots(self.props.len())
    }
    pub(crate) fn valid_effects_input(&self, input: &EffectsInput) -> bool {
        input.valid_slots(self.props.len()) && self.dice_art.valid_render_input(&input.dice)
    }
    pub(crate) fn summon_art(&self) -> &crate::dice::Art {
        &self.dice_art
    }
    pub fn draw_effects(
        &mut self,
        sim: &Visuals,
        body_material: &crate::character::SkinMaterial,
        camera: Vec3,
        fullbright: bool,
        show_trail: bool,
    ) {
        body_material.bind();
        self.dice_art.draw(&sim.dice, fullbright);
        self.dice_art.effects(&sim.dice, camera);
        body_material.bind();
        for d in &sim.dice.dice {
            self.props[12].draw(
                Transform {
                    translation: d.position,
                    rotation: Quat::from_rotation_x(d.age * 7.)
                        * Quat::from_rotation_y(d.age * 11.),
                },
                1.,
                fullbright,
            );
        }
        for p in &sim.projectiles {
            self.props[p.prop()].draw_frame(p.pose(), 1., fullbright, p.age as f32, true);
        }
        gl_use_material(&self.effect_material);
        let mut vertices = Vec::new();
        let mut triangle = |points: [Vec3; 3], color: Color| {
            for position in points {
                vertices.push(Vertex {
                    position,
                    uv: Vec2::splat(0.5),
                    color: color.into(),
                    normal: Vec4::ZERO,
                });
            }
        };
        for beam in &sim.dice.beams {
            let side = (camera - beam.b).cross(beam.b - beam.a).normalize_or_zero()
                * if beam.kind == 1 { 4. } else { 1.8 };
            let color = if beam.kind == 1 {
                Color::new(1., 0.3, 0.06, 0.8)
            } else {
                Color::new(0.55, 0.75, 1., 0.9)
            };
            triangle([beam.a - side, beam.b - side, beam.b + side], color);
            triangle([beam.a - side, beam.b + side, beam.a + side], color);
        }
        for t in &sim.flight_trails {
            let right = (camera - t.b).cross(t.b - t.a).normalize_or_zero() * 0.8;
            let c = Color::new(t.color.r, t.color.g, t.color.b, t.life / 0.18 * 0.6);
            triangle([t.a - right, t.b - right, t.b + right], c);
            triangle([t.a - right, t.b + right, t.a + right], c);
        }
        if show_trail {
            self.draw_electric_trail(sim);
            append_swing(&mut vertices, &sim.trail, false);
        }
        for s in &sim.sparks {
            let right = (camera - s.position).cross(Vec3::Z).normalize_or_zero() * 2.5;
            let up = Vec3::Z * 2.5;
            let proximity = ((camera.distance(s.position) - 8.) / 32.).clamp(0., 1.);
            let c = Color::new(
                s.color.r,
                s.color.g,
                s.color.b,
                (s.life * 3.).min(1.) * proximity,
            );
            let corners = [
                s.position - right - up,
                s.position + right - up,
                s.position + right + up,
                s.position - right + up,
            ];
            let uv = [vec2(0., 0.), vec2(1., 0.), vec2(1., 1.), vec2(0., 1.)];
            for i in [0, 1, 2, 0, 2, 3] {
                vertices.push(Vertex {
                    position: corners[i],
                    uv: uv[i],
                    color: c.into(),
                    normal: Vec4::ZERO,
                });
            }
        }
        if !vertices.is_empty() {
            crate::sim_maps::count("imm_weapon_mesh", 1);
            draw_mesh(&Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                indices: (0..vertices.len() as u16).collect(),
                vertices,
                texture: Some(self.spark_texture.clone()),
            }));
        }
        self.heavy_art.draw_input(
            sim.heavy.render_view(),
            sim.view_muzzle,
            camera,
            fullbright,
            sim.first_person,
            body_material,
        );
        self.ice_art.draw(
            &sim.ice,
            &self.ice_data,
            &sim.jacks,
            camera,
            fullbright,
            body_material,
        );
        self.bomb_art.draw(
            (&sim.bombs, &self.bomb_data),
            &sim.projectiles,
            &sim.blasts,
            camera,
            fullbright,
            body_material,
        );
        gl_use_default_material();
    }
    pub(crate) fn draw_effects_input(
        &mut self,
        input: &EffectsInput,
        body_material: &crate::character::SkinMaterial,
        camera: Vec3,
        fullbright: bool,
        show_trail: bool,
    ) {
        body_material.bind();
        self.dice_art.draw_owned(&input.dice, fullbright);
        self.dice_art.effects_input(input.dice.view(), camera);
        body_material.bind();
        for d in &input.dice.dice {
            self.props[12].draw(
                Transform {
                    translation: d.position,
                    rotation: Quat::from_rotation_x(d.age * 7.)
                        * Quat::from_rotation_y(d.age * 11.),
                },
                1.,
                fullbright,
            );
        }
        for p in &input.projectiles {
            self.props[p.prop()].draw_frame(p.pose(), 1., fullbright, p.age as f32, true);
        }
        gl_use_material(&self.effect_material);
        let mut vertices = Vec::new();
        let mut triangle = |points: [Vec3; 3], color: Color| {
            for position in points {
                vertices.push(Vertex {
                    position,
                    uv: Vec2::splat(0.5),
                    color: color.into(),
                    normal: Vec4::ZERO,
                });
            }
        };
        for beam in &input.dice.beams {
            let side = (camera - beam.b).cross(beam.b - beam.a).normalize_or_zero()
                * if beam.kind == 1 { 4. } else { 1.8 };
            let color = if beam.kind == 1 {
                Color::new(1., 0.3, 0.06, 0.8)
            } else {
                Color::new(0.55, 0.75, 1., 0.9)
            };
            triangle([beam.a - side, beam.b - side, beam.b + side], color);
            triangle([beam.a - side, beam.b + side, beam.a + side], color);
        }
        for t in &input.flight_trails {
            let right = (camera - t.b).cross(t.b - t.a).normalize_or_zero() * 0.8;
            let c = Color::new(t.color.r, t.color.g, t.color.b, t.life / 0.18 * 0.6);
            triangle([t.a - right, t.b - right, t.b + right], c);
            triangle([t.a - right, t.b + right, t.a + right], c);
        }
        if show_trail {
            self.draw_electric_trail_input(&input.trail);
            append_swing(&mut vertices, &input.trail, false);
        }
        for s in &input.sparks {
            let right = (camera - s.position).cross(Vec3::Z).normalize_or_zero() * 2.5;
            let up = Vec3::Z * 2.5;
            let proximity = ((camera.distance(s.position) - 8.) / 32.).clamp(0., 1.);
            let c = Color::new(
                s.color.r,
                s.color.g,
                s.color.b,
                (s.life * 3.).min(1.) * proximity,
            );
            let corners = [
                s.position - right - up,
                s.position + right - up,
                s.position + right + up,
                s.position - right + up,
            ];
            let uv = [vec2(0., 0.), vec2(1., 0.), vec2(1., 1.), vec2(0., 1.)];
            for i in [0, 1, 2, 0, 2, 3] {
                vertices.push(Vertex {
                    position: corners[i],
                    uv: uv[i],
                    color: c.into(),
                    normal: Vec4::ZERO,
                });
            }
        }
        if !vertices.is_empty() {
            crate::sim_maps::count("imm_weapon_mesh", 1);
            draw_mesh(&Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
                indices: (0..vertices.len() as u16).collect(),
                vertices,
                texture: Some(self.spark_texture.clone()),
            }));
        }
        self.heavy_art.draw_input(
            input.heavy.view(), input.view_muzzle,
            camera,
            fullbright,
            input.first_person,
            body_material,
        );
        self.ice_art.draw_input(
            input.ice.view(),
            &self.ice_data,
            input.jacks.view(),
            camera,
            fullbright,
            body_material,
        );
        self.bomb_art.draw_input(
            (input.bombs.view(), &self.bomb_data),
            &input.projectiles,
            &input.blasts,
            camera,
            fullbright,
            body_material,
        );
        gl_use_default_material();
    }
}
const EFFECT_FRAGMENT: &str = r#"#version 100
precision mediump float;
uniform sampler2D Texture;
varying highp vec2 uv;
varying lowp vec4 color;
// FOG
void main() { vec4 c=color*texture2D(Texture,uv); gl_FragColor=vec4(fogged(c.rgb,1.0),c.a); }
"#;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    playing: Option<Playing>,
    selected: usize,
    pose: Vec<Transform>,
    start: Vec<Transform>,
    variation: usize,
    #[serde(default)]
    cooldowns: [f32; 10],
    #[serde(default)]
    blade_clock: Option<f32>,
    #[serde(default)]
    jack_clock: Option<[f32; 2]>,
    #[serde(default)]
    jacks_clock: Option<[f32; 2]>,
}
impl Snapshot {
    /// Saves from before the Blade recovery clock only stored the cooldown.
    fn migrated_blade_clock(&self) -> Option<f32> {
        self.blade_clock
            .or_else(|| (self.cooldowns[0] > 0.).then_some(3.5 - self.cooldowns[0]))
    }
    /// The block a restored `Actions` saves again. Legacy blocks are upgraded on load
    /// (never changed by the validation), so a fixture comparison must expect the same.
    pub fn migrated(&self) -> Self {
        Self {
            blade_clock: self.migrated_blade_clock(),
            ..self.clone()
        }
    }
    /// What `Actions::unarm` leaves in a saved block.
    pub fn unarmed(&self, pose: &[Transform]) -> Self {
        Self {
            playing: None,
            selected: UNARMED,
            pose: pose.to_vec(),
            start: pose.to_vec(),
            ..self.clone()
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ProjectileSave {
    #[serde(default)]
    heavy: heavy::State,
    #[serde(default)]
    ice: ice::State,
    #[serde(default)]
    jacks: jacks::State,
    #[serde(default)]
    bombs: bomb::State,
    #[serde(default)]
    blasts: Vec<blast::Blast>,
    #[serde(default)]
    dice: crate::dice::State,
    #[serde(default = "one")]
    dice_count: u8,
    projectiles: Vec<Projectile>,
    #[serde(default)]
    selected_target: Option<usize>,
    shots: u64,
    impacts: u64,
}
impl ProjectileSave {
    pub(crate) fn saved_ice_targets(&self) -> Result<Vec<combat::Target>> {
        self.ice.validate()?;
        Ok(self.ice.targets())
    }

    pub(crate) fn saved_summon_target(&self) -> Option<combat::Target> {
        self.dice.target()
    }

    pub(crate) fn remove_saved_ice_overlaps(&mut self, bodies: Vec<crate::collision::BodyObstacle>) {
        self.ice.remove_saved_overlaps(&bodies);
    }

    /// The bounds `Visuals::restore` enforces before it accepts a saved block.
    pub fn validate(&self) -> Result<()> {
        self.heavy.validate()?;
        self.ice.validate()?;
        self.jacks.validate()?;
        self.dice.validate()?;
        self.bombs.validate()?;
        ensure!(
            self.blasts.len() <= 64 && self.blasts.iter().all(blast::Blast::valid),
            "Invalid saved explosions"
        );
        ensure!(self.dice_count <= 3, "Invalid saved Dice count");
        ensure!(
            self.projectiles.len() <= 256 && self.projectiles.iter().all(Projectile::valid),
            "Invalid saved player projectiles"
        );
        Ok(())
    }
    /// The block a restored `Visuals` saves again: legacy projectiles become their current
    /// kinds (without spawning carriers or replaying a firing debit) and duplicated audio
    /// ids are reassigned. Everything else is kept exactly as saved.
    pub fn migrated(&self) -> Self {
        let mut s = self.clone();
        s.projectiles.iter_mut().for_each(Projectile::migrate);
        let mut ids = std::collections::BTreeSet::new();
        for p in s
            .projectiles
            .iter_mut()
            .filter(|p| p.kind != projectile::Kind::Fragment)
        {
            if ids.contains(&p.audio_id) {
                p.audio_id = (0..1000).find(|id| !ids.contains(id)).unwrap_or(0);
            }
            ids.insert(p.audio_id);
        }
        s
    }
    /// What a dead player's restore leaves of a live summon.
    pub fn dismissed(mut self) -> Self {
        self.dice.dismiss();
        self
    }
}
pub fn check(assets: &mut Assets) -> Result<()> {
    let specs = texture::read_materials(assets)?;
    let mut total = 0;
    for name in WEAPONS
        .iter()
        .map(|(id, _)| format!("w_{id}"))
        .chain(EXTRA_MODELS.iter().map(|s| s.to_string()))
    {
        let (def, model) = read_model(assets, &name)?;
        for s in &model.surfaces {
            let skin = def
                .skins
                .get(&s.name)
                .or_else(|| def.skins.get("all"))
                .context("Missing surface skin")?;
            let path = texture::resolve(assets, &format!("{}/{skin}", def.path), &specs)
                .or_else(|| texture::resolve(assets, skin, &specs))
                .context("Missing prop skin")?;
            texture::decode(assets, &path)?;
            total += s.frames.iter().map(Vec::len).sum::<usize>();
        }
        ensure!(model.frame_time > 0., "Invalid prop timing");
        println!(
            "{name}: {} surfaces, {} tags, scale {}",
            model.surfaces.len(),
            model.tags.len(),
            def.scale
        );
    }
    let alice = Definition::alice(assets)?;
    let skeleton = crate::skeletal::Skeleton::parse(
        &assets.read(&format!("{}/{}", alice.path, alice.model))?,
    )?;
    for tag in ["tag_weapon", "tag_ball_linked", "tag_ball_free"] {
        ensure!(
            skeleton.bones.iter().any(|b| b.name == tag),
            "Missing attachment {tag}"
        );
    }
    for name in ACTION_CLIPS {
        Animation::parse(
            &assets.read(&format!("models/alice/{name}.ska"))?,
            skeleton.bones.len(),
        )?;
    }
    println!(
        "PASS: 17 prop models, {total} decoded vertices, {} action clips and 3 Alice attachments",
        ACTION_CLIPS.len()
    );
    Ok(())
}

/// Uses the supplied original clips and the same funded scheduler as gameplay.
pub fn check_actions(assets: &mut Assets) -> Result<()> {
    let def = Definition::alice(assets)?;
    let skeleton =
        crate::skeletal::Skeleton::parse(&assets.read(&format!("{}/{}", def.path, def.model))?)?;
    let base = vec![
        Transform {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY
        };
        skeleton.bones.len()
    ];
    let upper = vec![true; base.len()];
    for hz in [30, 60, 144] {
        for (weapon, alt, expected, will) in [
            (1, false, 16, 52.),
            (1, true, 5, 0.),
            (2, true, 3, 76.),
            (9, false, 1, 99.),
        ] {
            let mut a = Actions::load(assets, base.len(), &base)?;
            a.selected = weapon;
            let mut stats = crate::inventory::Stats::weapon_preview();
            stats.select(weapon);
            let mut count = 0;
            for _ in 0..hz * 4 {
                let e = a.update_funded(
                    1. / hz as f32,
                    WeaponInput {
                        selected: weapon,
                        click: Some(alt),
                        aim: Vec3::X,
                        ..Default::default()
                    },
                    &base,
                    &upper,
                    true,
                    Some(&mut stats),
                );
                count += e
                    .emissions
                    .iter()
                    .filter(|e| {
                        e.fire
                            && matches!(e.play.action, Action::Attack { .. })
                            && e.weapon == weapon
                    })
                    .count();
                a.finish_frame();
            }
            ensure!(
                count == expected && (stats.will() - will).abs() < 0.001,
                "Weapon input mismatch toy={weapon} alt={alt} Hz={hz}: {count} / {}",
                stats.will()
            );
        }
        println!("PASS real weapon clips at {hz} Hz: held Cards/Mallet, alternate costs, Watch release and no duplicate commits");
    }
    Ok(())
}

/// Window-free `Actions` with the real clip lengths (frame counts of the shipped action clips)
/// and a synthetic rig of any bone count, for restore and fixture tests.
#[cfg(test)]
pub(crate) fn test_actions_with_bones(bones: usize) -> Actions {
    let base = vec![
        Transform {
            rotation: Quat::IDENTITY,
            translation: Vec3::ZERO
        };
        bones
    ];
    let clips: Vec<_> = (0..ACTION_CLIPS.len())
        .map(|i| Animation {
            frames: (0..[
                9, 21, 21, 21, 21, 5, 17, 16, 16, 27, 18, 43, 1, 32, 5, 18, 12, 5, 16, 73,
            ][i])
                .map(|_| crate::skeletal::Frame {
                    delta: Vec3::ZERO,
                    pose: vec![
                        Transform {
                            translation: Vec3::X * 10.,
                            ..base[0]
                        };
                        bones
                    ],
                    min: Vec3::ZERO,
                    max: Vec3::ONE * 10.,
                })
                .collect(),
            frame_time: 0.05,
            distance: 0.,
        })
        .collect();
    Actions {
        pain_clips: Vec::new().into(),
        clips: clips.into(),
        playing: None,
        selected: 0,
        pose: base.clone(),
        start: base.clone(),
        variation: 0,
        cooldowns: [0.; 10],
        blade_clock: None,
        jack_clock: None,
        jacks_clock: None,
        return_pending: false,
        time_stopped: false,
        available: std::array::from_fn(supported),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projectile_marks_match_the_stock_tikis() -> Result<()> {
        // The roll covers [0, 360] and never repeats on consecutive impacts.
        let rolls: Vec<f32> = (0..64).map(random_mark_roll).collect();
        assert!(rolls.iter().all(|r| (0. ..=360.).contains(r)));
        assert!(rolls.windows(2).all(|w| w[0] != w[1]));
        assert_eq!(projectile_mark(10), Some(("card_impact_decal", 12.)));
        assert_eq!(projectile_mark(5), None);
        assert_eq!(projectile_mark(0), Some(("markShadow", 8.)), "knife");
        assert_eq!(projectile_mark(11), Some(("markShadow", 48.)), "croquet ball");
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let field = |text: &str, key: &str| -> Option<String> {
            text.lines().find_map(|l| {
                let mut w = l.split_whitespace();
                (w.next()? == key).then(|| w.next().map(str::to_owned)).flatten()
            })
        };
        let owned = TIKI_MARKS.iter().map(|&(tiki, shader, radius, _)| (0, tiki, shader, radius));
        for (_, tiki, shader, radius) in PROJECTILE_MARKS.into_iter().chain(owned) {
            let text = String::from_utf8_lossy(&assets.read(&format!("models/{tiki}.tik"))?).into_owned();
            assert_eq!(field(&text, "impactmarkshader").as_deref(), Some(shader), "{tiki}");
            assert_eq!(field(&text, "impactmarkradius").and_then(|r| r.parse::<f32>().ok()), Some(radius), "{tiki}");
            assert_eq!(field(&text, "impactmarkorientation").as_deref(), Some("random"), "{tiki}");
            assert!(crate::world_marks::IMAGES.contains(&shader), "{shader} has no mark art slot");
        }
        for tiki in ["prj_cardmirv", "prj_carddrunk", "croquetball-toss"] {
            let text = String::from_utf8_lossy(&assets.read(&format!("models/{tiki}.tik"))?).into_owned();
            let shader = field(&text, "impactmarkshader").unwrap();
            assert!(crate::world_marks::IMAGES.contains(&shader.as_str()), "{tiki}");
        }
        Ok(())
    }
    fn funded(
        a: &mut Actions,
        s: &mut crate::inventory::Stats,
        dt: f32,
        selected: usize,
        held: Option<bool>,
    ) -> Events {
        let base = a.pose.clone();
        a.update_funded(
            dt,
            WeaponInput {
                dice: 1,
                selected,
                click: held,
                aim: Vec3::X,
                first_person: false,
            },
            &base,
            &[true; 2],
            true,
            Some(s),
        )
    }
    fn shots(e: &Events) -> usize {
        e.emissions
            .iter()
            .filter(|e| e.fire && matches!(e.play.action, Action::Attack { .. }))
            .count()
    }
    #[test]
    fn switching_all_toys_preserves_watch_and_never_reactivates_or_recharges_it() {
        let mut a = test_actions();
        let mut s = crate::inventory::Stats::weapon_preview();
        s.difficulty = crate::powerups::Difficulty::Hard;
        s.watch().unwrap();
        for weapon in 0..10 {
            s.select(weapon);
            for _ in 0..20 {
                s.update(0.05);
                let e = funded(&mut a, &mut s, 0.05, weapon, None);
                assert_eq!(shots(&e), 0);
                a.finish_frame();
            }
            let saved = a.snapshot();
            a.restore(&saved).unwrap();
            s = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
            assert_eq!(s.will(), 99.);
            assert!((s.powers.stopped - (19. - weapon as f32)).abs() < 0.002);
            assert!((s.powers.recharge - (359. - weapon as f32)).abs() < 0.01);
        }
        assert!(s.watch().is_err());
    }
    #[test]
    fn blade_reappearance_is_delayed_saved_once_and_continues_during_watch() {
        for hz in [30, 60, 144] {
            let mut a = test_actions();
            let mut s = crate::inventory::Stats::weapon_preview();
            let mut cue = 0;
            let mut fire = 0;
            for frame in 0..hz * 4 {
                let e = funded(
                    &mut a,
                    &mut s,
                    1. / hz as f32,
                    0,
                    (frame == 0).then_some(true),
                );
                fire += shots(&e);
                if e.blade_return {
                    assert!(((frame + 1) as f32 / hz as f32 - 3.4).abs() < 0.04);
                    cue += 1;
                }
                if frame == hz * 2 || frame == hz * 7 / 2 {
                    let saved = a.snapshot();
                    a.restore(&saved).unwrap();
                }
                a.time_stopped = frame >= hz * 2;
                a.finish_frame();
            }
            assert_eq!((fire, cue), (1, 1));
            assert_eq!(a.equipment(), (0, 1.));
            assert!(a.ready_to_attack(0));
            assert_eq!(s.will(), 100.);
        }
    }
    #[test]
    fn swing_uses_aim_at_contact_and_reports_subframe_release_offset() {
        let mut a = test_actions();
        let mut s = crate::inventory::Stats::weapon_preview();
        funded(&mut a, &mut s, 0.3, 0, Some(false));
        let base = a.pose.clone();
        let e = a.update_funded(
            0.1,
            WeaponInput {
                selected: 0,
                aim: Vec3::Y,
                ..Default::default()
            },
            &base,
            &[true; 2],
            true,
            Some(&mut s),
        );
        let shot = e.emissions.iter().find(|e| e.fire).unwrap();
        assert_eq!(shot.play.aim, Vec3::Y);
        assert!((shot.at - 0.05).abs() < 0.00001);
        assert!((shot.play.time - 0.35).abs() < 0.00001);
        assert_eq!(shot.pose.len(), 2);
    }
    #[test]
    fn held_cards_repeat_without_render_frame_gaps_or_duplicate_debits() {
        for hz in [30, 60, 144] {
            let mut a = test_actions();
            a.selected = 1;
            let mut s = crate::inventory::Stats::weapon_preview();
            s.select(1);
            let mut count = 0;
            for _ in 0..hz * 4 {
                count += shots(&funded(&mut a, &mut s, 1. / hz as f32, 1, Some(false)));
                a.finish_frame();
            }
            assert_eq!(count, 16, "{hz} Hz");
            assert_eq!(s.will(), 52., "{hz} Hz");
        }
    }
    #[test]
    fn held_cards_do_not_interrupt_easy_will_recovery() {
        for hz in [30, 60, 144] {
            let mut a = test_actions();
            a.selected = 1;
            let mut s = crate::inventory::Stats::weapon_preview();
            s.difficulty = crate::powerups::Difficulty::Easy;
            s.select(1);
            s.spend_will(10.);
            let mut count = 0;
            for _ in 0..hz * 4 {
                s.update(1. / hz as f32);
                count += shots(&funded(&mut a, &mut s, 1. / hz as f32, 1, Some(false)));
                a.finish_frame();
            }
            assert_eq!(count, 16, "{hz} Hz");
            // 90 starting Will - 16 cards * 3 + four seconds of recovery.
            assert!((s.will() - 43.2).abs() < 0.004, "{hz} Hz: {}", s.will());
        }
    }
    #[test]
    fn tap_completes_attack_release_does_not_queue_extra_shots() {
        let mut a = test_actions();
        a.selected = 2;
        let mut s = crate::inventory::Stats::weapon_preview();
        assert_eq!(shots(&funded(&mut a, &mut s, 0.01, 2, Some(true))), 0);
        assert_eq!(s.will(), 100.);
        let mut count = 0;
        for _ in 0..240 {
            count += shots(&funded(&mut a, &mut s, 1. / 120., 2, None));
            a.finish_frame();
        }
        assert_eq!(count, 1);
        assert_eq!(s.will(), 92.);
    }
    /// Drive one full-body front pain from a 23-point hit and return the tick
    /// on which it releases movement, with the root motion it applied.
    fn pain_release(pain_clips: Vec<Animation>) -> (usize, Vec3) {
        let mut a = test_actions_with_bones(2);
        a.pain_clips = pain_clips.into();
        let mut stats = crate::inventory::Stats::weapon_preview();
        stats.damage(23.);
        let mut root = Vec3::ZERO;
        for tick in 0..600 {
            let e = funded(&mut a, &mut stats, 1. / 120., 0, None);
            root += e.root_motion_local;
            a.finish_frame();
            if tick > 0 && stats.pain.current.is_none() {
                return (tick, root);
            }
        }
        panic!("pain never ended");
    }

    #[test]
    fn bad_pain_clips_keep_the_authored_pain_length() -> Result<()> {
        let (mut assets, root) = crate::particles::model_lights::fixture_assets("pain", &[
            ("models/alice/pain_front.ska", b"SKAN\x03\0\0\0truncated"),
        ])?;
        let fallback: Vec<_> = PainClip::ALL.iter().map(|&p| load_pain_clip(&mut assets, p, 2)).collect();
        std::fs::remove_dir_all(root)?;
        for (clip, p) in fallback.iter().zip(PainClip::ALL) {
            assert_eq!(clip.duration().to_bits(), p.duration().to_bits());
            assert!(clip.sample(p.duration() * 0.5, false).is_empty());
            assert_eq!(attack_root_delta(clip, 0., p.duration()), Vec3::ZERO);
        }
        // Against authored clips of the same lengths, pain releases on the same tick.
        let authored = PainClip::ALL.iter().map(|p| {
            let frames = (p.duration() / 0.05).round() as usize;
            Animation {
                frames: (0..frames).map(|_| crate::skeletal::Frame {
                    pose: vec![Transform { translation: Vec3::Y, rotation: Quat::IDENTITY }; 2],
                    delta: Vec3::ZERO, min: Vec3::ZERO, max: Vec3::ONE,
                }).collect(),
                frame_time: 0.05,
                distance: 0.,
            }
        }).collect();
        let (authored_tick, _) = pain_release(authored);
        let (fallback_tick, fallback_root) = pain_release(fallback);
        assert_eq!(fallback_tick, authored_tick);
        assert_eq!(fallback_root, Vec3::ZERO);
        Ok(())
    }

    #[test]
    fn retail_pain_clips_load_without_fallback() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        for p in PainClip::ALL {
            // Version-3 SKAN stores its bone count at byte 80.
            let bytes = assets.read(&format!("models/alice/{}.ska", p.model()))?;
            let bones = u32::from_le_bytes(bytes[80..84].try_into()?) as usize;
            let clip = load_pain_clip(&mut assets, p, bones);
            assert!(clip.frames.len() > 1 && !clip.frames[0].pose.is_empty(), "{p:?}");
            assert!((clip.duration() - p.duration()).abs() < 1e-5);
        }
        Ok(())
    }

    #[test]
    fn pain_interrupts_at_attack_exit_before_a_held_repeat_and_resumes_after_pose() {
        let mut a = test_actions();
        let mut stats = crate::inventory::Stats::weapon_preview();
        funded(&mut a, &mut stats, 0.10, 0, Some(false));
        stats.damage(23.);
        let first = funded(&mut a, &mut stats, 0.30, 0, Some(false));
        assert_eq!(shots(&first), 1);
        assert!(first.pain_sound.is_none());
        let next = funded(&mut a, &mut stats, 0.70, 0, Some(false));
        assert_eq!(shots(&next), 0);
        assert!(next.pain_sound.is_some());
        assert!(stats.pain_locks_movement());
        let restored: crate::inventory::Stats = serde_json::from_str(&serde_json::to_string(&stats).unwrap()).unwrap();
        restored.validate_save().unwrap();
        assert!(restored.pain_locks_movement());
        assert_eq!(shots(&funded(&mut a, &mut stats, 0.85, 0, Some(false))), 1);
    }

    /// REVIEW-W2 P2-4: a hostile hit on grip or cinematic entry, then a save
    /// and reload during the hold, must never leave Alice in a movement lock.
    #[test]
    fn grip_or_script_hold_cannot_leave_a_saved_pain_movement_lock() {
        fn reload(s: &crate::inventory::Stats) -> crate::inventory::Stats {
            let restored: crate::inventory::Stats =
                serde_json::from_str(&serde_json::to_string(s).unwrap()).unwrap();
            restored.validate_save().unwrap();
            restored
        }
        // What `Character::update_funded` does on every held frame.
        fn hold(a: &mut Actions, s: &mut crate::inventory::Stats) {
            let base = a.pose.clone();
            a.reset(&base);
            s.pain.release_for_hold();
        }
        let mut a = test_actions();
        let mut stats = crate::inventory::Stats::weapon_preview();
        stats.damage(30.);
        funded(&mut a, &mut stats, 0.10, 0, None);
        assert!(stats.pain_locks_movement(), "full-body pain is playing at grip entry");
        hold(&mut a, &mut stats);
        let mut stats = reload(&stats);
        assert!(!stats.pain_locks_movement());
        assert!(stats.pain.current.is_none());
        // The reaction cooldown survives the hold: no second pain at once.
        stats.damage(30.);
        assert!(stats.pain.current.is_none());
        // A hit during the hold after the cooldown waits for the action layer.
        stats.pain.tick(2.5);
        stats.damage(30.);
        hold(&mut a, &mut stats);
        let mut stats = reload(&stats);
        let pending = stats.pain.current.expect("pain requested during the hold");
        assert_eq!(pending.elapsed, 0.);
        assert!(!stats.pain_locks_movement());
        // The hold ends: the pain plays once and releases within its clip.
        let mut frames = 0;
        while stats.pain.current.is_some() {
            funded(&mut a, &mut stats, 0.10, 0, None);
            frames += 1;
            assert!(frames <= 30, "pain must end within its clip");
        }
        assert!(!stats.pain_locks_movement());
    }

    #[test]
    fn switch_uses_exact_tiki_frames_and_restores_the_empty_hand_frame() {
        let mut a = test_actions();
        let mut stats = crate::inventory::Stats::weapon_preview();
        let mut age = 0.;
        let mut scheduled = Vec::new();
        for (frame, (slot, scale)) in [
            (0, 0.75), (0, 0.5), (0, 0.25), (0, 0.1), (UNARMED, 0.),
            (7, 0.1), (7, 0.25), (7, 0.7), (7, 1.),
        ].into_iter().enumerate() {
            let dt = if frame == 0 { 0.001 } else { 0.05 };
            let e = funded(&mut a, &mut stats, dt, 7, None);
            scheduled.extend(e.emissions.into_iter().filter(|e| e.sound).map(|e| age + e.at));
            age += dt;
            assert_eq!(a.equipment(), (slot, scale));
            if frame == 4 {
                let snap = a.snapshot();
                a = test_actions();
                a.restore(&snap).unwrap();
                assert_eq!(a.equipment(), (UNARMED, 0.));
            }
        }
        assert_eq!(scheduled.len(), 2);
        assert!(scheduled[0].abs() < 1e-6 && (scheduled[1] - 0.2).abs() < 1e-6);
        assert!(!a.ready_to_attack(7));
        funded(&mut a, &mut stats, 0.05, 7, None);
        a.finish_frame();
        assert!(a.ready_to_attack(7));
    }

    #[test]
    fn all_toys_share_the_authored_activation_and_input_gate() {
        for selected in 0..10 {
            let mut a = test_actions();
            a.selected = (selected + 1) % 10;
            let mut stats = crate::inventory::Stats::weapon_preview();
            // The held input cannot make the unholstered toy actionable early.
            funded(&mut a, &mut stats, 0.201, selected, Some(false));
            assert_eq!(a.equipment(), (UNARMED, 0.));
            funded(&mut a, &mut stats, 0.05, selected, Some(false));
            assert_eq!(a.equipment(), (selected, 0.1));
            let Action::Equip(_) = a.playing.as_ref().unwrap().action else { panic!("premature attack") };
            funded(&mut a, &mut stats, 0.19, selected, Some(false));
            assert!(!a.ready_to_attack(selected));
            funded(&mut a, &mut stats, 0.04, selected, Some(false));
            assert!(matches!(a.playing.as_ref().unwrap().action, Action::Attack { .. }));
        }
    }

    #[test]
    fn switching_queues_behind_committed_animation_and_does_not_rebill() {
        let mut a = test_actions();
        let base = a.pose.clone();
        let mut s = crate::inventory::Stats::weapon_preview();
        funded(&mut a, &mut s, 0.10, 0, Some(false));
        funded(&mut a, &mut s, 0.10, 1, None);
        assert_eq!(a.selected, 0);
        let e = funded(&mut a, &mut s, 0.20, 1, None);
        assert_eq!(shots(&e), 1);
        assert_eq!(e.emissions.last().unwrap().weapon, 0);
        assert_eq!(s.will(), 100.);
        for _ in 0..140 {
            funded(&mut a, &mut s, 1. / 120., 1, None);
            a.finish_frame();
        }
        assert_eq!(a.selected, 1);
        assert!(a.playing.is_none());
        let e = a.update_funded(
            0.01,
            WeaponInput {
                selected: 1,
                click: Some(false),
                aim: Vec3::X,
                ..Default::default()
            },
            &base,
            &[false, true],
            false,
            Some(&mut s),
        );
        assert_eq!(shots(&e), 1);
        assert_eq!(s.will(), 97.);
        assert_eq!(a.pose[0].translation, base[0].translation);
    }
    #[test]
    fn cancelling_before_release_costs_nothing_after_release_keeps_one_cost() {
        for (time, expected) in [(0.2, 100.), (0.7, 92.)] {
            let mut a = test_actions();
            a.selected = 2;
            let base = a.pose.clone();
            let mut s = crate::inventory::Stats::weapon_preview();
            funded(&mut a, &mut s, time, 2, Some(true));
            a.reset(&base);
            assert_eq!(shots(&funded(&mut a, &mut s, 1., 2, None)), 0);
            assert_eq!(s.will(), expected);
        }
    }
    #[test]
    fn pause_and_pre_post_release_save_restore_never_duplicate_charge_or_shot() {
        for before in [0.20, 0.70] {
            let mut a = test_actions();
            a.selected = 2;
            let mut s = crate::inventory::Stats::weapon_preview();
            let mut count = shots(&funded(&mut a, &mut s, before, 2, Some(true)));
            let state = serde_json::to_vec(&a.snapshot()).unwrap();
            let saved_will = s.will();
            assert_eq!(shots(&funded(&mut a, &mut s, 0., 2, Some(true))), 0);
            assert_eq!(serde_json::to_vec(&a.snapshot()).unwrap(), state);
            a.restore(&serde_json::from_slice(&state).unwrap()).unwrap();
            assert_eq!(s.will(), saved_will);
            count += shots(&funded(&mut a, &mut s, 0.8, 2, None));
            assert_eq!(count, 1);
            assert_eq!(s.will(), 92.);
            assert_eq!(shots(&funded(&mut a, &mut s, 0.3, 2, None)), 0);
        }
    }
    #[test]
    fn legacy_prepaid_save_releases_once_without_second_debit() {
        let mut a = test_actions();
        a.selected = 2;
        let mut s = crate::inventory::Stats::weapon_preview();
        funded(&mut a, &mut s, 0.2, 2, Some(true));
        s.spend_will(6.); // v11 prototype charged six at click.
        let mut legacy = serde_json::to_value(a.snapshot()).unwrap();
        legacy["playing"].as_object_mut().unwrap().remove("paid");
        legacy["playing"].as_object_mut().unwrap().remove("stage");
        legacy.as_object_mut().unwrap().remove("cooldowns");
        a.restore(&serde_json::from_value(legacy).unwrap()).unwrap();
        assert_eq!(shots(&funded(&mut a, &mut s, 0.6, 2, None)), 1);
        assert_eq!(s.will(), 94.);
    }
    #[test]
    fn watch_waits_for_frame_22_and_cannot_restart_on_hold() {
        for alt in [false, true] {
            let mut a = test_actions();
            a.selected = 9;
            let mut s = crate::inventory::Stats::weapon_preview();
            funded(&mut a, &mut s, 1., 9, Some(alt));
            assert_eq!(s.will(), 100.);
            assert_eq!(s.powers.stopped, 0.);
            assert_eq!(shots(&funded(&mut a, &mut s, 0.1, 9, Some(alt))), 1);
            assert_eq!(s.will(), 99.);
            assert_eq!(s.powers.stopped, 20.);
            for _ in 0..20 {
                assert_eq!(shots(&funded(&mut a, &mut s, 0.5, 9, Some(alt))), 0);
            }
            assert_eq!(s.will(), 99.);
        }
    }
    #[test]
    fn unsupported_toys_do_not_spend_and_insufficient_will_selects_owned_knife() {
        for toy in [7, 8] {
            let mut a = test_actions();
            a.selected = toy;
            a.available[toy] = false;
            let mut s = crate::inventory::Stats::weapon_preview();
            assert_eq!(shots(&funded(&mut a, &mut s, 1., toy, Some(false))), 0);
            assert_eq!(s.will(), 100.);
            assert!(a.playing.is_none());
        }
        let mut a = test_actions();
        a.selected = 1;
        let mut s = crate::inventory::Stats::weapon_preview();
        s.select(1);
        s.spend_will(99.);
        let e = funded(&mut a, &mut s, 0.1, 1, Some(true));
        assert_eq!(shots(&e), 0);
        assert_eq!(s.will(), 1.);
        assert_eq!(s.selected(), 0);
        assert!(matches!(
            a.playing.as_ref().unwrap().action,
            Action::Equip(1)
        ));
    }
    #[test]
    fn thrown_weapon_recovery_survives_switching_and_serialization() {
        let mut a = test_actions();
        let mut s = crate::inventory::Stats::weapon_preview();
        assert_eq!(shots(&funded(&mut a, &mut s, 0.5, 0, Some(true))), 1);
        for _ in 0..60 {
            funded(&mut a, &mut s, 1. / 60., 1, None);
            a.finish_frame();
        }
        let saved = a.snapshot();
        a.restore(&saved).unwrap();
        let mut n = 0;
        for _ in 0..60 {
            n += shots(&funded(&mut a, &mut s, 1. / 60., 0, Some(true)));
            a.finish_frame();
        }
        assert_eq!(n, 0);
        assert!(a.cooldowns[0] > 0.);
    }
    #[test]
    fn blunderbuss_and_staff_report_root_motion_over_the_authored_frames() {
        for alternate in [false, true] {
            let mut a = test_actions();
            a.selected = 8;
            a.available[8] = true;
            let clip = &mut Arc::get_mut(&mut a.clips).unwrap()[19];
            clip.frames[0].delta = Vec3::X;
            clip.frames[16].delta = vec3(-32.172_935, -11.666_984, 0.);
            clip.frames.last_mut().unwrap().delta = Vec3::ONE * 1000.;
            let mut s = crate::inventory::Stats::weapon_preview();
            let mut delta_total = Vec3::ZERO;
            for frame in 0..450 {
                let events = funded(&mut a, &mut s, 1. / 120., 8, (frame == 0).then_some(alternate));
                let delta = events.blunderbuss_recoil_local();
                if frame == 0 {
                    assert!(delta.x > 0.);
                }
                assert!(delta.length() < 6.);
                delta_total += delta;
                a.finish_frame();
            }
            assert!(delta_total.distance(vec3(-31.172_935, -11.666_984, 0.)) < 0.0001);
            assert_eq!(s.will(), 1.);
        }
        let mut a = test_actions();
        a.selected = 7;
        let clip = &mut Arc::get_mut(&mut a.clips).unwrap()[16];
        clip.frames[2].delta = vec3(14.117_442, 2.795_919, 0.);
        let mut s = crate::inventory::Stats::weapon_preview();
        let early = funded(&mut a, &mut s, 0.05, 7, Some(true));
        assert_eq!(early.blunderbuss_recoil_local(), Vec3::ZERO);
        let moving = funded(&mut a, &mut s, 0.25, 7, Some(true));
        assert!(moving.blunderbuss_recoil_local().distance(vec3(14.117_442, 2.795_919, 0.)) < 1e-5);
    }

    #[test]
    fn all_toy_rules_have_single_commits_including_delayed_buss_and_channels() {
        for toy in 0..10 {
            for alt in [false, true] {
                let mut a = test_actions();
                a.selected = toy;
                a.available = [true; 10];
                let mut s = crate::inventory::Stats::weapon_preview();
                let r = crate::weapon_rules::rule(toy, alt, 0);
                let mut count = 0;
                for frame in 0..240 {
                    count += shots(&funded(
                        &mut a,
                        &mut s,
                        1. / 120.,
                        toy,
                        (frame == 0 || toy == 7).then_some(alt),
                    ));
                    a.finish_frame();
                }
                assert_eq!(count, 1, "toy={toy} alt={alt}");
                let paid = if toy == 4 && alt { 0. } else { r.cost };
                assert!((s.will() - (100. - paid)).abs() < 0.001, "toy={toy}");
                if toy == 7 {
                    assert_eq!(funded(&mut a, &mut s, 0.01, toy, None).stops, 1);
                    assert_eq!(funded(&mut a, &mut s, 0.01, toy, None).stops, 0);
                }
            }
        }
        let mut a = test_actions();
        a.selected = 8;
        a.available[8] = true;
        let mut s = crate::inventory::Stats::weapon_preview();
        assert_eq!(shots(&funded(&mut a, &mut s, 0.05, 8, Some(false))), 0);
        assert_eq!(s.will(), 1.);
        assert_eq!(shots(&funded(&mut a, &mut s, 0.70, 8, None)), 1);
        assert_eq!(s.will(), 1.);
    }
    #[test]
    fn staff_charge_sustain_stop_and_queued_switch_have_one_lifecycle() {
        use crate::weapon_rules::Stage;
        let mut a = test_actions();
        a.selected = 7;
        a.available[7] = true;
        let mut s = crate::inventory::Stats::weapon_preview();
        assert_eq!(shots(&funded(&mut a, &mut s, 0.1, 7, Some(false))), 1);
        for _ in 0..2 {
            assert_eq!(shots(&funded(&mut a, &mut s, 1., 7, Some(false))), 0);
        }
        assert_eq!(a.playing.as_ref().unwrap().stage, Stage::Charge);
        assert_eq!(shots(&funded(&mut a, &mut s, 0.4, 7, Some(false))), 0);
        assert_eq!(a.playing.as_ref().unwrap().stage, Stage::Sustain);
        assert_eq!(shots(&funded(&mut a, &mut s, 0.4, 1, Some(false))), 0);
        assert_eq!(a.selected, 7);
        let save = a.snapshot();
        a.restore(&save).unwrap();
        assert_eq!(funded(&mut a, &mut s, 0.1, 1, None).stops, 1);
        assert_eq!(a.playing.as_ref().unwrap().stage, Stage::End);
        assert_eq!(funded(&mut a, &mut s, 0.9, 1, None).stops, 0);
        assert_eq!(a.selected, 1);
        assert!(matches!(
            a.playing.as_ref().unwrap().action,
            Action::Equip(7)
        ));

        a.reset(&a.pose.clone());
        a.selected = 7;
        funded(&mut a, &mut s, 0.1, 7, Some(false));
        s.spend_will(100.);
        assert_eq!(funded(&mut a, &mut s, 0.1, 7, Some(false)).stops, 1);
        assert_eq!(a.playing.as_ref().unwrap().stage, Stage::End);
    }
    #[test]
    fn unarmed_input_never_attacks_and_first_pickup_equips_from_empty_hands() {
        let mut actions = test_actions();
        let base = actions.pose.clone();
        for dt in [0., 0.1, 0.1] {
            let events = actions.update(
                dt,
                WeaponInput {
                    dice: 0,
                    selected: UNARMED,
                    click: Some(false),
                    aim: Vec3::X,
                    first_person: false,
                },
                &base,
                &[true; 2],
                true,
            );
            assert!(!events.fire && !events.sound);
            assert!(!actions.ready_to_attack(0));
            assert_eq!(actions.equipment().0, UNARMED);
        }
        let saved = actions.snapshot();
        actions.restore(&saved).unwrap();
        actions.update(
            0.05,
            WeaponInput {
                dice: 0,
                selected: 0,
                click: None,
                aim: Vec3::X,
                first_person: true,
            },
            &base,
            &[true; 2],
            true,
        );
        assert_eq!(actions.equipment().0, UNARMED);
        assert!(matches!(
            actions.playing.as_ref().unwrap().action,
            Action::Equip(UNARMED)
        ));
        let saved = actions.snapshot();
        actions.restore(&saved).unwrap();
        for _ in 0..10 {
            actions.update(
                0.05,
                WeaponInput {
                    dice: 0,
                    selected: 0,
                    click: None,
                    aim: Vec3::X,
                    first_person: true,
                },
                &base,
                &[true; 2],
                true,
            );
            actions.finish_frame();
        }
        assert_eq!(actions.equipment().0, 0);
        assert!(actions.ready_to_attack(0));
    }
    fn test_actions() -> Actions {
        super::test_actions_with_bones(2)
    }
    #[test]
    fn dice_buttons_share_original_throw_frame_and_cost_with_no_repeat_or_pause_debit() {
        for alternate in [false, true] {
            for hz in [30, 60, 144] {
                let mut a = test_actions();
                a.selected = 6;
                let base = a.pose.clone();
                let mut stats = crate::inventory::Stats::weapon_preview();
                stats.select(6);
                assert!(a.ready_to_attack(6));
                assert!(stats.spend_will(combat::will_cost(6, alternate)));
                let mut fires = 0;
                for tick in 0..hz * 2 {
                    let before = a.playing.as_ref().map(|p| p.time);
                    let paused = a.update(
                        0.,
                        WeaponInput {
                            dice: 1,
                            selected: 6,
                            click: Some(alternate),
                            aim: Vec3::X,
                            first_person: true,
                        },
                        &base,
                        &[true; 2],
                        true,
                    );
                    assert!(!paused.fire);
                    assert_eq!(before, a.playing.as_ref().map(|p| p.time));
                    let e = a.update(
                        1. / hz as f32,
                        WeaponInput {
                            dice: 1,
                            selected: 6,
                            click: (tick == 0).then_some(alternate),
                            aim: Vec3::X,
                            first_person: true,
                        },
                        &base,
                        &[true; 2],
                        true,
                    );
                    fires += usize::from(e.fire);
                    if e.fire {
                        assert_eq!(a.playing.as_ref().unwrap().clip, 10);
                        assert_eq!(a.equipment().1, 0.);
                    }
                    a.finish_frame();
                }
                assert_eq!(fires, 1);
                assert_eq!(stats.will(), 60.);
                stats.spend_will(21.);
                assert!(!stats.spend_will(combat::will_cost(6, alternate)));
                assert_eq!(stats.will(), 39.);
            }
        }
    }

    #[test]
    fn first_person_pose_pauses_and_throw_visibility_follows_release() {
        let mut actions = test_actions();
        let base = actions.pose.clone();
        let mut view = crate::viewmodel::ViewModel::default();
        let camera = crate::viewmodel::camera_frame(Vec3::ZERO, Vec3::X);
        let idle = view.pose(0., 0., &actions, camera);
        let input = || WeaponInput {
            dice: 1,
            first_person: true,
            selected: 0,
            click: Some(true),
            aim: Vec3::X,
        };
        actions.update(0.2, input(), &base, &[true; 2], true);
        let moved = view.pose(0.2, 150., &actions, camera);
        assert!(
            moved.anchors[0]
                .translation
                .distance(idle.anchors[0].translation)
                > 1.
        );
        let paused = view.pose(0., 0., &actions, camera);
        assert_eq!(paused.anchors[0].translation, moved.anchors[0].translation);
        assert_eq!(paused.anchors[0].rotation, moved.anchors[0].rotation);
        assert!(actions.equipment().1 > 0.);
        let events = actions.update(0.25, input(), &base, &[true; 2], true);
        assert!(events.fire);
        assert_eq!(actions.equipment().1, 0.);
        actions.reset(&base);
        view.reset();
        let reset = view.pose(0., 0., &actions, camera);
        assert_eq!(reset.anchors[0].translation, idle.anchors[0].translation);
        assert_eq!(actions.equipment().1, 0.); // Cancelling a pose cannot recall a thrown knife.
        for _ in 0..4 {
            actions.update(
                1.,
                WeaponInput {
                    selected: 0,
                    aim: Vec3::X,
                    ..Default::default()
                },
                &base,
                &[true; 2],
                true,
            );
        }
        assert_eq!(actions.equipment().1, 1.);
    }
    #[test]
    fn first_person_projectiles_aim_at_eye_ray_without_spawning_beyond_a_wall() {
        for distance in [10., 100.] {
            let world = World::fixture(&[(
                vec3(distance, -100., -100.),
                vec3(distance + 2., 100., 100.),
            )]);
            let (origin, direction) =
                launch_from_eye(&world, Vec3::ZERO, vec3(25., -10., -8.), Vec3::X, true, 1.);
            assert!(origin.x < distance);
            assert!(direction.is_finite() && (direction.length() - 1.).abs() < 0.0001);
            let hit = world.sweep(origin, origin + direction * 200., Vec3::splat(1.));
            assert!(
                !hit.start_solid && hit.fraction < 1.,
                "distance={distance}, origin={origin:?}, direction={direction:?}, hit={hit:?}"
            );
            let target =
                origin + direction * ((distance - crate::collision::SKIN - origin.x) / direction.x);
            assert!(target.y.abs() < 0.001 && target.z.abs() < 0.001);
        }
    }

    #[test]
    fn fast_visual_projectiles_hit_thin_walls_and_balls_survive_repeated_bounces() {
        let world = World::fixture(&[(vec3(10., -100., -100.), vec3(12., 100., 100.))]);
        let mut p = Projectile::new(projectile::Kind::Card, Vec3::ZERO, Vec3::X, None, 1);
        assert!(p.advance(0., &world).is_none());
        assert_eq!(p.age, 0.);
        assert!(p.advance(0.05, &world).is_some());
        assert!(p.position.x < 10. && p.age >= 2.5);
        p = Projectile::new(projectile::Kind::Ball, Vec3::ZERO, Vec3::X, None, 1);
        for bounce in 1..=4 {
            p.position = Vec3::ZERO;
            p.velocity = Vec3::X * 1100.;
            assert!(p.advance(0.05, &world).is_some());
            assert!((p.velocity.x + 935.).abs() < 0.01);
            assert_eq!(p.bounces, bounce);
            assert!(p.alive());
        }
        assert!((p.age - 0.2).abs() < 0.00001);
    }
    #[test]
    fn events_cross_frames_once_and_pause_stops_them() {
        for rate in [30, 60, 144] {
            let mut p = Playing {
                action: Action::Attack { alternate: true },
                clip: 9,
                time: 0.,
                duration: 1.35,
                frame_time: 0.05,
                aim: Vec3::X,
                fired: false,
                sounded: false,
                paid: false,
                stage: Default::default(),
            };
            let (mut fires, mut sounds) = (0, 0);
            for _ in 0..rate * 2 {
                let e = p.advance(1. / rate as f32);
                fires += usize::from(e.fire);
                sounds += usize::from(e.sound);
                assert!(!p.advance(0.).fire);
            }
            assert_eq!((fires, sounds), (1, 1));
        }
        let mut p = Playing {
            action: Action::Attack { alternate: false },
            clip: 5,
            time: 0.,
            duration: 0.25,
            frame_time: 0.05,
            aim: Vec3::X,
            fired: false,
            sounded: false,
            paid: false,
            stage: Default::default(),
        };
        assert!(!p.advance(0.).fire);
        assert!(p.advance(0.001).fire);
        assert!(!p.advance(1.).fire);
    }

    fn saved_json(v: &impl serde::Serialize) -> serde_json::Value {
        serde_json::to_value(v).unwrap()
    }
    #[test]
    fn legacy_blade_cooldown_restores_into_the_recovery_clock_the_migrated_block_predicts() {
        let mut a = test_actions_with_bones(4);
        let mut old = saved_json(&a.snapshot());
        old["cooldowns"][0] = 2.0.into();
        old.as_object_mut().unwrap().remove("blade_clock");
        let old: Snapshot = serde_json::from_value(old).unwrap();
        assert!(old.blade_clock.is_none());
        a.restore(&old).unwrap();
        assert_eq!(a.blade_clock, Some(1.5));
        assert_eq!(saved_json(&a.snapshot()), saved_json(&old.migrated()));
        // A block that already carries the clock, or has no cooldown, is not rewritten.
        for mut modern in [a.snapshot(), test_actions_with_bones(4).snapshot()] {
            modern = modern.migrated();
            let mut b = test_actions_with_bones(4);
            b.restore(&modern).unwrap();
            assert_eq!(saved_json(&b.snapshot()), saved_json(&modern));
        }
    }
    #[test]
    fn every_action_the_first_action_system_could_save_still_restores_unchanged() {
        // The first action system (before the Stage and paid fields, cooldown array and
        // recovery clocks) chose these clips and saved the clip's own duration.
        let old_clips = |weapon: usize, alternate: bool| -> Vec<usize> {
            match (weapon, alternate) {
                (0, false) => vec![1, 2, 3],
                (0, true) => vec![4],
                (1, false) => vec![5],
                (1, true) => vec![6],
                (2, false) => vec![7, 8],
                (2, true) => vec![9],
                (6, _) => vec![10],
                (9, _) => vec![11],
                _ => vec![],
            }
        };
        let bones = 4;
        let source = test_actions_with_bones(bones);
        let pose = saved_json(&source.pose);
        let mut restored = 0;
        for weapon in 0..10 {
            for alternate in [false, true] {
                for clip in old_clips(weapon, alternate) {
                    let duration = source.clips[clip].duration();
                    for time in [0., duration * 0.4, duration] {
                        let old: Snapshot = serde_json::from_value(serde_json::json!({
                            "playing": {
                                "action": {"Attack": {"alternate": alternate}},
                                "clip": clip, "time": time, "duration": duration,
                                "frame_time": 0.05, "aim": [1., 0., 0.],
                                "fired": time > duration * 0.5, "sounded": false
                            },
                            "selected": weapon, "pose": pose, "start": pose, "variation": 1
                        }))
                        .unwrap();
                        let mut a = test_actions_with_bones(bones);
                        a.restore(&old)
                            .unwrap_or_else(|e| panic!("toy {weapon} clip {clip}: {e}"));
                        assert_eq!(saved_json(&a.snapshot()), saved_json(&old.migrated()));
                        restored += 1;
                    }
                }
            }
        }
        for weapon in 0..10 {
            let old: Snapshot = serde_json::from_value(serde_json::json!({
                "playing": {
                    "action": {"Equip": (weapon + 3) % 10}, "clip": 0, "time": 0.1,
                    "duration": source.clips[0].duration(), "frame_time": 0.05,
                    "aim": [1., 0., 0.], "fired": false, "sounded": false
                },
                "selected": weapon, "pose": pose, "start": pose, "variation": 0
            }))
            .unwrap();
            let mut a = test_actions_with_bones(bones);
            a.restore(&old).unwrap();
            assert_eq!(saved_json(&a.snapshot()), saved_json(&old.migrated()));
            restored += 1;
        }
        assert_eq!(restored, 3 * (3 + 1 + 1 + 1 + 2 + 1 + 2 + 2) + 10);
    }
    #[test]
    fn unarmed_prediction_matches_what_unarm_leaves_in_a_saved_block() {
        let pose = vec![
            Transform {
                rotation: Quat::IDENTITY,
                translation: Vec3::Y,
            };
            4
        ];
        let mut a = test_actions_with_bones(4);
        a.selected = 2;
        let armed = a.snapshot();
        a.unarm(&pose);
        assert_eq!(saved_json(&a.snapshot()), saved_json(&armed.unarmed(&pose)));
    }
    #[test]
    fn legacy_projectiles_migrate_once_and_the_migrated_block_is_a_fixed_point() {
        let legacy = |model: usize, audio: usize| {
            serde_json::json!({
                "model": model, "position": [1., 2., 3.], "velocity": [500., 0., 0.],
                "age": 0.5, "bounces": 0, "audio_id": audio
            })
        };
        let save: ProjectileSave = serde_json::from_value(serde_json::json!({
            "projectiles": [legacy(0, 3), legacy(10, 3), legacy(11, 3)],
            "shots": 3, "impacts": 1
        }))
        .unwrap();
        save.validate().unwrap();
        let migrated = save.migrated();
        let kinds: Vec<_> = migrated.projectiles.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                projectile::Kind::Blade,
                projectile::Kind::Card,
                projectile::Kind::Ball
            ]
        );
        let ids: std::collections::BTreeSet<_> =
            migrated.projectiles.iter().map(|p| p.audio_id).collect();
        assert_eq!(ids.len(), 3, "duplicated audio ids are reassigned");
        migrated.validate().unwrap();
        assert_eq!(saved_json(&migrated.migrated()), saved_json(&migrated));
        assert_eq!((migrated.shots, migrated.impacts), (3, 1));
        // The defaults an old block deserializes to are already current-format state.
        let empty: ProjectileSave = serde_json::from_value(
            serde_json::json!({"projectiles": [], "shots": 0, "impacts": 0}),
        )
        .unwrap();
        empty.validate().unwrap();
        assert_eq!(saved_json(&empty.migrated()), saved_json(&empty));
    }
}

#[cfg(all(test, feature = "vita_renderer"))]
mod prop_occurrence_tests {
    use super::*;
    use crate::character::skinning::overlap;
    use crate::render_fx::test_support as ts;
    #[derive(Clone, Copy, Debug)]
    struct Call { pose: Transform, scale: f32, bright: bool, time: f32, looping: bool, opacity: f32 }
    fn surface(frames: usize) -> tan::Surface {
        let shape = |f: usize, n: usize| vec3(n as f32 + f as f32 * 0.5, (n * n) as f32 * 0.25, 1. + f as f32);
        tan::Surface {
            detail: Vec::new(), name: "s".into(),
            uv: (0..4).map(|i| vec2(i as f32 * 0.25, 1. - i as f32 * 0.25)).collect(),
            indices: vec![0, 1, 2, 0, 2, 3],
            frames: (0..frames).map(|f| (0..4).map(|n| shape(f, n)).collect()).collect(),
        }
    }
    fn prop(frames: usize, texture: u32) -> (Prop, Vec<std::rc::Rc<crate::render_fx::Surface>>) {
        let base = ts::texture(texture);
        let stage = crate::materials::Stage::default();
        let keep = ts::register(&base, vec![(stage.clone(), vec![ts::texture(texture + 100)])], false);
        // A second registered texture for a caller to swap in.
        let swapped = ts::register(&ts::texture(texture + 300), vec![(stage, vec![ts::texture(texture + 400)])], false);
        let model = tan::Model { surfaces: vec![surface(frames)], tags: Default::default(), tag_rotations: Default::default(), frame_time: 0.1 };
        let meshes = model.surfaces.iter().map(|s| Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
            vertices: s.uv.iter().map(|&uv| Vertex { position: Vec3::ZERO, uv, color: [255; 4], normal: Vec4::ZERO }).collect(),
            indices: s.indices.clone(), texture: Some(base.clone()) })).collect();
        (Prop { _material_layers: Vec::new(), bounds: model_bounds(&model), culled: false, geometry: Arc::new(PropGeometry { model: crate::assets::Parsed::Owned(model), scale: 1.25, rigid: Vec::new() }), meshes, occurrences: PropOccurrences::default(), mirror_frame: None }, vec![keep, swapped])
    }
    fn at(x: f32) -> Transform { Transform { translation: vec3(x, 2., 3.), rotation: Quat::from_rotation_z(x * 0.1) } }
    #[test]
    fn actor_cpu_rigid_prop_keeps_vertex_bits_and_animated_fallback() {
        for frames in [1, 5] {
            let (mut original, _) = prop(frames, 7100);
            let (mut prepared, _) = prop(frames, 7100);
            let g = Arc::get_mut(&mut prepared.geometry).unwrap();
            g.rigid = rigid_prop_frames(&g.model, g.scale);
            assert_eq!(g.rigid[0].is_some(), frames == 1);
            for t in [-0., 0., 0.31, 99., f32::INFINITY] {
                for looping in [false, true] {
                    let a = original.animate(at(7.), 0.73, false, t, looping);
                    let b = prepared.animate(at(7.), 0.73, false, t, looping);
                    assert_eq!(a[0].vertices.len(), b[0].vertices.len());
                    for (a, b) in a[0].vertices.iter().zip(&b[0].vertices) {
                        assert_eq!(a.position.to_array().map(f32::to_bits), b.position.to_array().map(f32::to_bits));
                        assert_eq!(a.normal.to_array().map(f32::to_bits), b.normal.to_array().map(f32::to_bits));
                        assert_eq!(a.uv.to_array().map(f32::to_bits), b.uv.to_array().map(f32::to_bits));
                        assert_eq!(a.color, b.color);
                    }
                }
            }
        }
    }

    #[test]
    fn prop_frustum_box_holds_every_animated_vertex() {
        let (mut p, _keep) = prop(5, 7100);
        let model_box = p.bounds;
        assert!(model_box.0.cmple(model_box.1).all());
        for (i, time) in [0., 0.03, 0.17, 0.26, 0.41, 0.49, 0.77].into_iter().enumerate() {
            let attachment = Transform { translation: vec3(i as f32 * 37. - 50., 9., -4.),
                rotation: Quat::from_euler(EulerRot::XYZ, 0.3 * i as f32, -0.7, 1.1 * i as f32) };
            for (scale, looping) in [(1., true), (0.4, false), (2.5, true)] {
                let (lo, hi) = placed_box(p.bounds, p.geometry.scale * scale, attachment);
                let meshes = p.meshes_at(attachment, scale, true, time, looping);
                for v in meshes.iter().flat_map(|m| &m.vertices) {
                    let slack = 1e-4 * (1. + v.position.abs().max_element());
                    assert!(v.position.cmpge(lo - slack).all() && v.position.cmple(hi + slack).all(), "{:?} outside {lo:?}..{hi:?}", v.position);
                }
            }
        }
        // A cut draw leaves no stale vertices for an overlay such as draw_electric.
        p.culled = true;
        assert!(p.last_meshes().is_empty());
        let _ = p.meshes_at(at(1.), 1., true, 0., true);
        assert!(!p.culled && !p.last_meshes().is_empty(), "the next written draw clears the cut");
    }
    fn call(x: f32, time: f32, looping: bool) -> Call { Call { pose: at(x), scale: 1., bright: false, time, looping, opacity: 1. } }
    fn with_arm<T>(on: bool, run: impl FnOnce() -> T) -> T {
        struct Reset(Option<bool>);
        impl Drop for Reset { fn drop(&mut self) { PROP_REUSE_TEST.with(|s| s.set(self.0)); } }
        let _reset = Reset(PROP_REUSE_TEST.with(|s| s.replace(Some(on))));
        run()
    }
    /// What each frame published, plus the vertices last written, for one arm on a fresh Prop.
    fn run(on: bool, frames: &[Vec<Call>], between: impl Fn(usize, &mut Prop)) -> (Vec<ts::FrameSnapshot>, Vec<Vec<[u32; 3]>>, Prop) {
        overlap::startup(2, false);
        overlap::reset_publications();
        ts::clear();
        let (mut p, _keep) = prop(4, 7000);
        let mut out = Vec::new();
        let mut last = Vec::new();
        with_arm(on, || {
            for (index, calls) in frames.iter().enumerate() {
                ts::begin_direct(vec3(0., -60., 15.), Vec3::Y, 4.5, crate::render_fx::Appearance::default());
                crate::render_fx::retained::host_reset();
                let mut frame = overlap::Frame::begin();
                assert!(overlap::single_preparing());
                for c in calls { crate::render_fx::with_skin_opacity(c.opacity, || p.draw_frame(c.pose, c.scale, c.bright, c.time, c.looping)); }
                frame.dispatch();
                frame.collect();
                out.push(ts::snapshot());
                last.push(p.last_meshes().iter().flat_map(|m| &m.vertices).map(|v| v.position.to_array().map(f32::to_bits)).collect());
                drop(frame);
                between(index, &mut p);
            }
        });
        (out, last, p)
    }
    fn same_output(frames: &[Vec<Call>], between: impl Fn(usize, &mut Prop) + Copy) -> Prop {
        let (off, off_last, _) = run(false, frames, between);
        let (on, on_last, p) = run(true, frames, between);
        for (i, (a, b)) in off.iter().zip(&on).enumerate() { assert_eq!(a, b, "published frame {i}"); }
        assert_eq!(off_last, on_last, "last written vertices");
        p
    }
    #[test]
    fn static_placements_publish_the_same_packets_and_skip_animation() {
        let frames: Vec<_> = (0..8).map(|_| vec![call(1., 0., false), call(2., 0., false), call(3., 0., false)]).collect();
        let p = same_output(&frames, |_, _| {});
        assert_eq!(p.occurrences.entries.len(), 3);
        assert!(p.occurrences.entries.iter().all(|e| !e.meshes.is_empty()), "every repeated placement got its copy");
        assert_eq!(p.occurrences.last, Some(2));
    }
    #[test]
    fn every_input_change_recomputes_exactly() {
        let mut frames: Vec<Vec<Call>> = Vec::new();
        for i in 0..4 { frames.push(vec![call(1., 0.25, true), call(2., 0.25, false)]); let _ = i; }
        frames.push(vec![call(1.5, 0.25, true), call(2., 0.25, false)]); // pose
        frames.push(vec![call(1.5, 0.25, true), call(2., 0.25, false)]);
        frames.push(vec![call(1.5, 0.35, true), call(2., 0.25, false)]); // time, lerp factor
        frames.push(vec![call(1.5, 0.35, true), Call { scale: 2., ..call(2., 0.25, false) }]); // scale
        frames.push(vec![call(1.5, 0.35, true), Call { bright: true, ..call(2., 0.25, false) }]); // fullbright
        frames.push(vec![call(1.5, 0.35, false), call(2., 0.25, false)]); // looping
        frames.push(vec![call(2., 0.25, false), call(1.5, 0.35, false)]); // order
        frames.push(vec![call(2., 0.25, false)]); // fewer draws
        frames.push(vec![call(2., 0.25, false), call(1.5, 0.35, false), call(9., 0.1, true)]); // more draws
        same_output(&frames, |_, _| {});
    }
    #[test]
    fn a_finished_clamped_clip_stays_reused_while_its_clock_runs() {
        let frames: Vec<_> = (0..6).map(|i| vec![call(1., 9. + i as f32, false)]).collect();
        let p = same_output(&frames, |_, _| {});
        assert!(!p.occurrences.entries[0].meshes.is_empty(), "the clamped frame repeated");
        // A single-frame model ignores the clock even while it loops: q - p is zero.
        let (single, _keep) = prop(1, 7500);
        let [a, b] = [0.13_f32, 0.77].map(|time| surface_frame(&single.geometry.model.surfaces[0], 0.1, time, true));
        assert_eq!((a.1, a.2), (b.1, b.2));
        assert_ne!(a.0.fract().to_bits(), b.0.fract().to_bits());
        let lerp = |f: f32| single.geometry.model.surfaces[0].frames[0][3].lerp(single.geometry.model.surfaces[0].frames[0][3], f).to_array().map(f32::to_bits);
        assert_eq!(lerp(a.0.fract()), lerp(b.0.fract()));
    }
    #[test]
    fn invisible_non_finite_and_over_bound_draws_stay_on_the_plain_path() {
        let many: Vec<Call> = (0..PROP_OCCURRENCES + 3).map(|i| call(i as f32, 0.25, true)).collect();
        let frames = vec![many.clone(), many.clone(), many.clone(), many,
            vec![Call { scale: 0., ..call(1., 0.25, true) }], vec![call(0., 0.25, true)],
            vec![call(0., f32::NAN, true)], vec![call(0., 0.25, true)], vec![call(0., f32::INFINITY, true)], vec![call(0., 0.25, true)]];
        let p = same_output(&frames, |_, _| {});
        assert_eq!(p.occurrences.entries.len(), PROP_OCCURRENCES);
    }
    #[test]
    fn opaque_draw_after_a_faded_draw_at_the_same_key() {
        // The faded draw reaches layer_passes, not the layer cache. If it updated the memo,
        // the next opaque draw at its key would vouch for geometry the cache never saw.
        let faded = |x: f32| Call { opacity: 0.75, ..call(x, 0.25, true) };
        let frames = vec![vec![call(1., 0.25, true)], vec![call(1., 0.25, true)], vec![call(1., 0.25, true)],
            vec![faded(2.)], vec![call(2., 0.25, true)], vec![call(2., 0.25, true)],
            vec![faded(2.)], vec![call(2., 0.25, true)], vec![faded(3.)], vec![call(1., 0.25, true)]];
        same_output(&frames, |_, _| {});
    }
    #[test]
    fn a_faded_draw_leaves_the_memo_untouched_and_writes_the_plain_meshes() {
        let opaque: Vec<_> = (0..3).map(|_| vec![call(1., 0.25, true)]).collect();
        let (_, _, before) = run(true, &opaque, |_, _| {});
        let mut frames = opaque.clone();
        frames.push(vec![Call { opacity: 0.75, ..call(2., 0.25, true) }]);
        let (_, _, after) = run(true, &frames, |_, _| {});
        let (a, b) = (&before.occurrences.entries[0], &after.occurrences.entries[0]);
        assert_eq!(a.pose, b.pose);
        assert_eq!(a.frames, b.frames);
        let positions = |e: &PropOccurrence| e.meshes[0].vertices.iter().map(|v| v.position.to_array().map(f32::to_bits)).collect::<Vec<_>>();
        assert_eq!(positions(a), positions(b));
        assert_eq!(before.occurrences.last, Some(0));
        assert_eq!(after.occurrences.last, None, "draw_electric must read the faded draw's plain meshes");
    }
    #[test]
    fn caller_edits_through_meshes_at_reach_later_draws_in_both_arms() {
        let frames: Vec<_> = (0..10).map(|_| vec![call(1., 0.25, true)]).collect();
        let replacement = ts::texture(7300);
        let p = same_output(&frames, |index, p| {
            if index == 4 {
                let meshes = p.meshes_at(at(5.), 1., true, 0.25, true);
                meshes[0].vertices[0].uv = Vec2::new(-9., 9.);
                meshes[0].texture = Some(replacement.clone());
            }
        });
        assert_eq!(p.occurrences.entries.len(), 1, "the memo restarted after the caller's edit");
        assert_eq!(p.last_meshes()[0].texture, Some(replacement));
    }
    #[test]
    fn negative_control_a_changed_copy_stays_published_only_through_the_vouched_path() {
        // The vouched path must really skip the compare: edit the copy behind it and see it stale.
        let frames: Vec<_> = (0..6).map(|_| vec![call(1., 0.25, true)]).collect();
        let (clean, _, _) = run(true, &frames, |_, _| {});
        let (edited, _, _) = run(true, &frames, |index, p| {
            if index == 3 { p.occurrences.entries[0].meshes[0].vertices[0].uv = Vec2::new(-7., 7.); }
        });
        assert_eq!(clean, edited, "skin_unchanged compared the mesh after all");
        // The plain path publishes the same edit, so a stale copy is visible to the comparison.
        let (plain, _, _) = run(false, &frames, |index, p| {
            if index == 3 { p.meshes[0].indices.swap(0, 1); }
        });
        assert_ne!(plain, clean, "the comparison cannot see a change in the mesh");
    }
    #[test]
    fn the_occurrence_memo_is_not_touched_with_the_lever_off() {
        let frames: Vec<_> = (0..4).map(|_| vec![call(1., 0.25, true), call(2., 0.25, true)]).collect();
        let (_, _, p) = run(false, &frames, |_, _| {});
        assert!(p.occurrences.entries.is_empty() && p.occurrences.last.is_none());
    }
}
