//! Card Guard think pilot (`vita_sim.ai_server_clock`). The key-off digests below were
//! captured on the unmodified S22 (`e8870228`) guard code and pin key-off behavior.
use crate::{
    cards,
    collision::{Collider, World},
    combat::{self, DamageKind, Feedback, Hit, Target},
};
use macroquad::prelude::*;
use sha2::{Digest, Sha256};

struct Clips;
impl crate::ant::Timing for Clips {
    fn duration(&self, _: &str, _: &str) -> f32 {
        1.25
    }
    fn frame(&self, _: &str, _: &str) -> f32 {
        0.05
    }
    fn speed(&self, _: &str, _: &str) -> f32 {
        150.
    }
}
impl crate::clockwork::Rig for Clips {
    fn tag(&self, _: &str, _: f32, _: &str) -> crate::skeletal::Transform {
        crate::skeletal::Transform { translation: vec3(30., 0., 70.), rotation: Quat::IDENTITY }
    }
}
impl cards::Rig for Clips {
    fn sever(&self) -> Option<&crate::dismember::Recipe> {
        None
    }
}

fn floor() -> World {
    World::fixture(&[(vec3(-3000., -3000., -30.), vec3(3000., 3000., 0.))])
}

fn wall(on: bool) -> Vec<Collider> {
    if on {
        vec![Collider::fixture(vec3(140., -300., 0.), vec3(150., 300., 300.))]
    } else {
        vec![]
    }
}

/// Scripted Alice eye at simulation time `t` seconds: near, far, hidden, circling.
fn eye_at(t: f32) -> Vec3 {
    match (t * 10.) as u32 % 120 {
        0..=19 => vec3(90., 10., 48.),
        20..=44 => vec3(380. + 40. * (t * 1.7).sin(), 60., 48.),
        45..=59 => vec3(4000., 0., 48.),
        60..=89 => vec3(260. * (t * 0.9).cos(), 260. * (t * 0.9).sin(), 48.),
        _ => vec3(-180., -40., 48.),
    }
}

fn hit(damage: f32) -> Hit {
    Hit { id: 0, damage, kind: DamageKind::Other, knockback: vec3(30., 0., 0.) }
}

fn summon(t: f32) -> Option<Target> {
    ((t * 4.) as u32 % 9 < 3).then_some(Target {
        id: crate::dice::SUMMON,
        center: vec3(150., -60., 50.),
        half: Vec3::splat(12.),
    })
}

/// One Heart/Spade fixed-step scenario. `step` advances one 120 Hz step.
pub(super) fn heart_spade_trace(
    kind: cards::Kind,
    steps: usize,
    mut step: impl FnMut(&mut cards::Guard, &World, Vec3, &mut Feedback),
    mut observe: impl FnMut(usize, &cards::Guard, &Feedback),
) {
    let mut g = cards::Guard::new(kind, Vec3::Z * 0.1, 0.4, 1., 11);
    g.vision = 1200.;
    let mut world = floor();
    for i in 0..steps {
        let t = i as f32 / 120.;
        if i % 150 == 0 {
            world.set_dynamic(wall(i % 300 == 0));
        }
        if matches!(i, 200 | 515 | 901 | 1200) {
            g.hit(hit([20., 40., 5., 36.][[200, 515, 901, 1200].iter().position(|s| *s == i).unwrap()]));
        }
        g.notarget = (i / 333) % 4 == 3;
        g.opponents.summon = summon(t);
        let mut out = Feedback::default();
        step(&mut g, &world, eye_at(t), &mut out);
        observe(i, &g, &out);
    }
}

fn timing() -> combat::Timing {
    combat::Timing { sever: None, alert: 0.3, attack: 0.8, hit: 0.4, pain: 0.3, death: 1. }
}

/// Club/Diamond scenario driven by variable render frames, as their owners do.
pub(super) fn club_diamond_trace(
    ranged: bool,
    frames: &[f32],
    mut advance: impl FnMut(&mut combat::Guard, f32, &World, Vec3) -> Feedback,
    mut observe: impl FnMut(usize, &combat::Guard, &Feedback),
) {
    let mut g = if ranged {
        combat::Guard::diamond(Vec3::Z * 0.1, 0.2, 1.)
    } else {
        combat::Guard::new(Vec3::Z * 0.1, 0.2, 1.)
    };
    let mut world = floor();
    let mut t = 0f64;
    for (i, &dt) in frames.iter().enumerate() {
        let tf = t as f32;
        if i % 37 == 0 {
            world.set_dynamic(wall((i / 37) % 2 == 0));
        }
        if matches!(i, 90 | 211 | 377) {
            g.hit(hit(if i == 211 { 30. } else { 9. }));
        }
        g.notarget = (i / 140) % 5 == 4;
        g.opponents.summon = summon(tf);
        // Clubs patrol near home; keep the scripted eye inside their 420 u awareness.
        let eye = eye_at(tf) * if ranged { 1. } else { 0.6 };
        let out = advance(&mut g, dt, &world, eye);
        observe(i, &g, &out);
        t += f64::from(dt);
    }
}

pub(super) fn mixed_frames(n: usize) -> Vec<f32> {
    let pattern = [1. / 30., 1. / 60., 1. / 120., 0.045, 1. / 30., 1. / 60., 0.021, 0.0001];
    (0..n).map(|i| pattern[i % pattern.len()]).collect()
}

pub(super) fn digest_cards(kind: cards::Kind, steps: usize) -> String {
    let mut h = Sha256::new();
    heart_spade_trace(kind, steps, |g, w, eye, out| g.step(w, eye, &Clips, out), |_, g, out| {
        h.update(serde_json::to_vec(g).unwrap());
        h.update(serde_json::to_vec(out).unwrap());
    });
    format!("{:x}", h.finalize())
}

pub(super) fn digest_club(ranged: bool, frames: &[f32]) -> String {
    let mut h = Sha256::new();
    club_diamond_trace(ranged, frames, |g, dt, w, eye| g.advance(dt, w, eye, timing()), |_, g, out| {
        h.update(serde_json::to_vec(g).unwrap());
        h.update(serde_json::to_vec(out).unwrap());
    });
    format!("{:x}", h.finalize())
}

#[test]
fn key_off_heart_spade_club_diamond_match_s22_digests() {
    let got = [
        digest_cards(cards::Kind::Heart, 1800),
        digest_cards(cards::Kind::Spade, 1800),
        digest_club(false, &mixed_frames(720)),
        digest_club(true, &mixed_frames(720)),
    ];
    let s22 = [
        "edb3fb6978400346b9b056cc43775da3db77e16cddb4965344c165e9f0e899fc",
        "d8afed346fa35de9daab9001c1c5548fffeda39fc81e18a1544fa13004e7571f",
        "587684b263823a106012f382f8e28880ee886991903042db4996c3601fdaf81d",
        "f51d02fdb239eb7e675dbb7cddc2f9ac8b3d637cd1d42d30a5928c19f8b583e4",
    ];
    assert_eq!(got, s22.map(String::from), "key-off guard traces moved away from S22");
}

#[test]
fn pilot_scenarios_cover_alert_chase_attack_pain_and_shots() {
    for kind in [cards::Kind::Heart, cards::Kind::Spade] {
        let mut phases = std::collections::BTreeSet::new();
        let (mut damage, mut shots) = (0., 0);
        heart_spade_trace(kind, 1800, |g, w, eye, out| g.step(w, eye, &Clips, out), |_, g, out| {
            phases.insert(format!("{:?}", g.phase));
            damage += out.damage;
            shots = shots.max(g.shots.len());
        });
        eprintln!("{kind:?} phases={phases:?} damage={damage} shots={shots}");
        for p in ["Idle", "Alert", "Pain"] {
            assert!(phases.contains(p), "{kind:?} never reached {p}");
        }
        assert!(phases.contains("Chase") || phases.contains("Run"));
        assert!(damage > 0. && shots > 0, "{kind:?} damage={damage} shots={shots}");
    }
    for ranged in [false, true] {
        let mut states = std::collections::BTreeSet::new();
        let mut damage = 0.;
        club_diamond_trace(ranged, &mixed_frames(720), |g, dt, w, eye| g.advance(dt, w, eye, timing()), |_, g, out| {
            states.insert(format!("{:?}", g.state));
            damage += out.damage;
        });
        eprintln!("ranged={ranged} states={states:?} damage={damage}");
        for s in ["Idle", "Alert", "Chase", "Attack", "Pain"] {
            assert!(states.contains(s), "ranged={ranged} never reached {s}");
        }
        assert!(damage > 0.);
    }
}

use super::Cadence;

/// Inputs that only change on 100 ms boundaries, so every render rate feeds the same
/// 120 Hz steps the same values.
struct Script {
    world: World,
}
impl Script {
    fn new() -> Self {
        Self { world: floor() }
    }
    /// Apply decisecond `k` once, on its first frame. Returns the eye for that decisecond.
    fn enter(&mut self, k: u32, hits: &mut dyn FnMut(f32)) -> Vec3 {
        if k % 15 == 0 {
            self.world.set_dynamic(wall(k % 30 == 0));
        }
        if matches!(k, 17 | 41 | 63) {
            hits(if k == 41 { 36. } else { 12. });
        }
        eye_at(k as f32 / 10.)
    }
}

/// Owner-style catch-up for Heart/Spade (`grounds2::waves`): 120 Hz steps from render dt.
fn cards_at_rate(kind: cards::Kind, hz: u32, seconds: u32, cadence: Cadence) -> Vec<(u32, String)> {
    let mut g = cards::Guard::new(kind, Vec3::Z * 0.1, 0.4, 1., 11);
    g.vision = 1200.;
    let mut script = Script::new();
    let mut accumulator = 0f64;
    let (mut eye, mut entered) = (Vec3::ZERO, u32::MAX);
    let mut snapshots = Vec::new();
    for frame in 0..hz * seconds {
        let k = frame * 10 / hz;
        if k != entered {
            if entered != u32::MAX {
                snapshots.push((entered, serde_json::to_string(&g).unwrap()));
            }
            entered = k;
            eye = script.enter(k, &mut |d| { g.hit(hit(d)); });
        }
        accumulator += f64::from(1. / hz as f32);
        while accumulator + 1e-9 >= f64::from(cards::STEP) {
            accumulator -= f64::from(cards::STEP);
            g.step_cadence(&script.world, eye, &Clips, &mut Feedback::default(), cadence);
        }
    }
    snapshots
}

fn club_at_rate(ranged: bool, hz: u32, seconds: u32, cadence: Cadence) -> Vec<(u32, String)> {
    let mut g = if ranged {
        combat::Guard::diamond(Vec3::Z * 0.1, 0.2, 1.)
    } else {
        combat::Guard::new(Vec3::Z * 0.1, 0.2, 1.)
    };
    let mut script = Script::new();
    let (mut eye, mut entered) = (Vec3::ZERO, u32::MAX);
    let mut snapshots = Vec::new();
    for frame in 0..hz * seconds {
        let k = frame * 10 / hz;
        if k != entered {
            if entered != u32::MAX {
                // The owner's sub-step remainder is render-rate dependent by design.
                let mut state = serde_json::to_value(&g).unwrap();
                let rest = state.as_object_mut().unwrap().remove("accumulator").unwrap();
                assert!((0. ..1. / 120.).contains(&rest.as_f64().unwrap()));
                snapshots.push((entered, state.to_string()));
            }
            entered = k;
            eye = script.enter(k, &mut |d| { g.hit(hit(d)); }) * if ranged { 1. } else { 0.6 };
        }
        g.advance_cadence(1. / hz as f32, &script.world, eye, eye - Vec3::Z * 52., timing(), cadence);
    }
    snapshots
}

#[test]
fn key_on_thinks_on_exact_50ms_frames_at_30_60_and_120_hz_render() {
    for kind in [cards::Kind::Heart, cards::Kind::Spade] {
        let runs: Vec<_> = [30, 60, 120].map(|hz| cards_at_rate(kind, hz, 8, Cadence::Server)).into();
        assert_eq!(runs[0].len(), 79);
        assert!(runs.iter().all(|r| r == &runs[0]), "{kind:?} depends on render rate");
        // Every 100 ms snapshot holds exactly two more server frames.
        for (k, state) in &runs[0] {
            let saved: serde_json::Value = serde_json::from_str(state).unwrap();
            assert_eq!(saved["think_clock"]["now_ms"], u64::from(*k + 1) * 100, "{kind:?} k={k}");
        }
    }
    for ranged in [false, true] {
        let runs: Vec<_> = [30, 60, 120].map(|hz| club_at_rate(ranged, hz, 8, Cadence::Server)).into();
        assert!(runs.iter().all(|r| r == &runs[0]), "ranged={ranged} depends on render rate");
        for (k, state) in &runs[0] {
            let saved: serde_json::Value = serde_json::from_str(state).unwrap();
            assert_eq!(saved["server_think"]["clock"]["now_ms"], u64::from(*k + 1) * 100);
        }
    }
}

#[test]
fn key_on_think_ticks_every_sixth_fixed_step() {
    let mut ticks = Vec::new();
    heart_spade_trace(cards::Kind::Heart, 1800,
        |g, w, eye, out| g.step_cadence(w, eye, &Clips, out, Cadence::Server),
        |i, g, _| if g.think_ms() != ticks.last().map_or(0, |(_, ms)| *ms) { ticks.push((i, g.think_ms())); });
    assert_eq!(ticks.len(), 300);
    for (n, (step, ms)) in ticks.iter().enumerate() {
        assert_eq!((*step, *ms), (6 * n + 5, 50 * (n as u64 + 1)));
    }
    let mut frames = Vec::new();
    club_diamond_trace(false, &[1. / 120.; 600],
        |g, dt, w, eye| g.advance_cadence(dt, w, eye, eye - Vec3::Z * 52., timing(), Cadence::Server),
        |i, g, _| if g.think_ms() != frames.last().map_or(0, |(_, ms)| *ms) { frames.push((i, g.think_ms())); });
    assert_eq!(frames.len(), 100);
    assert!(frames.iter().enumerate().all(|(n, &(i, ms))| i == 6 * n + 5 && ms == 50 * (n as u64 + 1)));
}

#[test]
fn key_on_pause_and_zero_frames_do_not_advance_server_time() {
    // Owners skip guard work while paused; a zero or invalid frame is the paused delivery.
    let base = club_at_rate(true, 60, 3, Cadence::Server);
    let mut g = combat::Guard::diamond(Vec3::Z * 0.1, 0.2, 1.);
    let w = floor();
    for _ in 0..30 {
        g.advance_cadence(1. / 60., &w, vec3(300., 0., 48.), vec3(300., 0., 0.), timing(), Cadence::Server);
    }
    let before = serde_json::to_vec(&g).unwrap();
    for dt in [0., -1., f32::NAN, 0., 0.] {
        g.advance_cadence(dt, &w, vec3(300., 0., 48.), vec3(300., 0., 0.), timing(), Cadence::Server);
    }
    assert_eq!(serde_json::to_vec(&g).unwrap(), before);
    assert_eq!(g.think_ms(), 500);
    assert_eq!(base, club_at_rate(true, 60, 3, Cadence::Server));
}

#[test]
fn key_on_save_reload_resumes_exactly_on_and_between_frame_boundaries() {
    for kind in [cards::Kind::Heart, cards::Kind::Spade] {
        let mut h = Sha256::new();
        heart_spade_trace(kind, 900, |g, w, eye, out| {
            g.step_cadence(w, eye, &Clips, out, Cadence::Server);
        }, |_, g, out| {
            h.update(serde_json::to_vec(g).unwrap());
            h.update(serde_json::to_vec(out).unwrap());
        });
        let reference = format!("{:x}", h.finalize());
        // Reload at each phase of one server frame: before, on and after the boundary step.
        for at in [293, 294, 295, 296, 297, 298, 299, 300] {
            let mut h = Sha256::new();
            let stash: std::cell::RefCell<Option<Vec<u8>>> = Default::default();
            heart_spade_trace(kind, 900, |g, w, eye, out| {
                if let Some(bytes) = stash.take() {
                    *g = serde_json::from_slice(&bytes).unwrap();
                }
                g.step_cadence(w, eye, &Clips, out, Cadence::Server);
            }, |i, g, out| {
                h.update(serde_json::to_vec(g).unwrap());
                h.update(serde_json::to_vec(out).unwrap());
                if i == at {
                    let bytes = serde_json::to_vec(g).unwrap();
                    let restored: cards::Guard = serde_json::from_slice(&bytes).unwrap();
                    restored.validate().unwrap();
                    assert_eq!(serde_json::to_vec(&restored).unwrap(), bytes);
                    stash.replace(Some(bytes));
                }
            });
            assert_eq!(format!("{:x}", h.finalize()), reference, "{kind:?} reload after step {at}");
        }
    }
    for ranged in [false, true] {
        let frames = mixed_frames(500);
        let digest = |reload_at: Option<usize>| {
            let mut h = Sha256::new();
            let stash: std::cell::RefCell<Option<Vec<u8>>> = Default::default();
            club_diamond_trace(ranged, &frames, |g, dt, w, eye| {
                if let Some(bytes) = stash.take() {
                    *g = serde_json::from_slice(&bytes).unwrap();
                    g.validate_save().unwrap();
                }
                g.advance_cadence(dt, w, eye, eye - Vec3::Z * 52., timing(), Cadence::Server)
            }, |i, g, out| {
                h.update(serde_json::to_vec(g).unwrap());
                h.update(serde_json::to_vec(out).unwrap());
                if Some(i) == reload_at {
                    stash.replace(Some(serde_json::to_vec(g).unwrap()));
                }
            });
            format!("{:x}", h.finalize())
        };
        let reference = digest(None);
        for at in [100, 101, 102, 103, 250] {
            assert_eq!(digest(Some(at)), reference, "ranged={ranged} reload after frame {at}");
        }
    }
}

#[test]
fn key_on_combat_is_deterministic_and_still_fights() {
    for kind in [cards::Kind::Heart, cards::Kind::Spade] {
        let run = || {
            let mut phases = std::collections::BTreeSet::new();
            let (mut damage, mut shots) = (0., 0);
            let mut h = Sha256::new();
            heart_spade_trace(kind, 1800,
                |g, w, eye, out| g.step_cadence(w, eye, &Clips, out, Cadence::Server),
                |_, g, out| {
                    phases.insert(format!("{:?}", g.phase));
                    damage += out.damage;
                    shots = shots.max(g.shots.len());
                    h.update(serde_json::to_vec(g).unwrap());
                    h.update(serde_json::to_vec(out).unwrap());
                });
            (format!("{:x}", h.finalize()), phases, damage, shots)
        };
        let (a, phases, damage, shots) = run();
        assert_eq!(a, run().0, "{kind:?} key-on run is not deterministic");
        assert_ne!(a, digest_cards(kind, 1800), "{kind:?} key on must change the think cadence");
        for p in ["Idle", "Alert", "Pain"] {
            assert!(phases.contains(p), "{kind:?} key on never reached {p}");
        }
        assert!(phases.contains("Chase") || phases.contains("Run"));
        assert!(damage > 0., "{kind:?} key on damage={damage} shots={shots}");
    }
    // Ranged release frames stay on the 120 Hz step: the first shot leaves on the same
    // step under both cadences, and only the end-of-clip decision waits for a frame.
    for kind in [cards::Kind::Heart, cards::Kind::Spade] {
        let first_shot = |cadence| {
            let mut g = cards::Guard::new(kind, Vec3::Z * 0.1, 0., 1., 7);
            g.vision = 4000.;
            g.set(cards::Phase::Fire);
            let w = floor();
            (0..400).find(|_| {
                g.step_cadence(&w, vec3(300., 0., 48.), &Clips, &mut Feedback::default(), cadence);
                !g.shots.is_empty()
            })
        };
        let step = first_shot(Cadence::Step);
        assert!(step.is_some(), "{kind:?} never fired");
        assert_eq!(first_shot(Cadence::Server), step, "{kind:?} release moved off the 120 Hz step");
    }
    for ranged in [false, true] {
        let run = || {
            let mut states = std::collections::BTreeSet::new();
            let mut damage = 0.;
            let mut h = Sha256::new();
            club_diamond_trace(ranged, &mixed_frames(720),
                |g, dt, w, eye| g.advance_cadence(dt, w, eye, eye - Vec3::Z * 52., timing(), Cadence::Server),
                |_, g, out| {
                    states.insert(format!("{:?}", g.state));
                    damage += out.damage;
                    h.update(serde_json::to_vec(g).unwrap());
                    h.update(serde_json::to_vec(out).unwrap());
                });
            (format!("{:x}", h.finalize()), states, damage)
        };
        let (a, states, damage) = run();
        assert_eq!(a, run().0);
        for s in ["Idle", "Alert", "Chase", "Attack", "Pain"] {
            assert!(states.contains(s), "ranged={ranged} key on never reached {s}");
        }
        assert!(damage > 0.);
    }
}

#[test]
fn key_off_saves_carry_no_server_think_fields() {
    heart_spade_trace(cards::Kind::Spade, 600, |g, w, eye, out| g.step(w, eye, &Clips, out), |_, g, _| {
        let v = serde_json::to_value(g).unwrap();
        assert!(v.get("think_clock").is_none());
    });
    club_diamond_trace(true, &mixed_frames(200), |g, dt, w, eye| g.advance(dt, w, eye, timing()), |_, g, _| {
        let v = serde_json::to_value(g).unwrap();
        assert!(v.get("server_think").is_none());
    });
    // Explicit step cadence is the same path the default (key-off) configuration takes.
    let mut h = Sha256::new();
    heart_spade_trace(cards::Kind::Heart, 1800,
        |g, w, eye, out| g.step_cadence(w, eye, &Clips, out, Cadence::Step),
        |_, g, out| {
            h.update(serde_json::to_vec(g).unwrap());
            h.update(serde_json::to_vec(out).unwrap());
        });
    assert_eq!(format!("{:x}", h.finalize()), digest_cards(cards::Kind::Heart, 1800));
    assert_eq!(Cadence::configured(), Cadence::Step);
}
