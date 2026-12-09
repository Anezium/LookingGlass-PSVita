//! Card Guard think pilot (`vita_sim.ai_server_clock`). The key-off digests below were
//! captured on the unmodified S22 (`e8870228`) guard code and pin key-off behavior.
use crate::{
    cards,
    collision::{Collider, World},
    combat::{self, DamageKind, Feedback, Hit, Target},
};
use macroquad::prelude::*;
use sha2::{Digest, Sha256};

pub(crate) struct Clips;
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
    cadence: Cadence,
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
            let damage = [20., 40., 5., 36.][[200, 515, 901, 1200].iter().position(|s| *s == i).unwrap()];
            g.hit_cadence(hit(damage), cadence);
        }
        g.notarget = (i / 333) % 4 == 3;
        g.opponents.summon = summon(t);
        let mut out = Feedback::default();
        step(&mut g, &world, eye_at(t), &mut out);
        observe(i, &g, &out);
    }
}

pub(crate) fn timing() -> combat::Timing {
    combat::Timing { sever: None, alert: 0.3.into(), attack: 0.8.into(), hit: 0.4.into(), pain: 0.3.into(), death: 1. }
}

/// Club/Diamond scenario driven by variable render frames, as their owners do.
pub(super) fn club_diamond_trace(
    ranged: bool,
    frames: &[f32],
    cadence: Cadence,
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
            g.hit_cadence(hit(if i == 211 { 30. } else { 9. }), cadence);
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
    heart_spade_trace(kind, steps, Cadence::Step, |g, w, eye, out| g.step(w, eye, &Clips, out), |_, g, out| {
        h.update(serde_json::to_vec(g).unwrap());
        h.update(serde_json::to_vec(out).unwrap());
    });
    format!("{:x}", h.finalize())
}

pub(super) fn digest_club(ranged: bool, frames: &[f32]) -> String {
    let mut h = Sha256::new();
    club_diamond_trace(ranged, frames, Cadence::Step, |g, dt, w, eye| g.advance(dt, w, eye, timing()), |_, g, out| {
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
    // The trace includes platform math and raw float bytes. Keep the original pins
    // and separately pin the byte stream of the unchanged key-off path on Linux x86_64.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    let s22 = [
        "7f7cf8bd1fc02acaff7af3d5f11eaf868423a45d47e48d925abc043502422435",
        "037354fb682b732ea8c677f23a171b5de188b3a3c557f16c0665812788cf9f6a",
        "51ddcf7670650113eaa28e607a8c63f434d4141a2e894e508984bf13348adc57",
        "f51d02fdb239eb7e675dbb7cddc2f9ac8b3d637cd1d42d30a5928c19f8b583e4",
    ];
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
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
        heart_spade_trace(kind, 1800, Cadence::Step, |g, w, eye, out| g.step(w, eye, &Clips, out), |_, g, out| {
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
        club_diamond_trace(ranged, &mixed_frames(720), Cadence::Step, |g, dt, w, eye| g.advance(dt, w, eye, timing()), |_, g, out| {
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
            eye = script.enter(k, &mut |d| { g.hit_cadence(hit(d), cadence); });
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
            eye = script.enter(k, &mut |d| { g.hit_cadence(hit(d), cadence); }) * if ranged { 1. } else { 0.6 };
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
    heart_spade_trace(cards::Kind::Heart, 1800, Cadence::Server,
        |g, w, eye, out| g.step_cadence(w, eye, &Clips, out, Cadence::Server),
        |i, g, _| if g.think_ms() != ticks.last().map_or(0, |(_, ms)| *ms) { ticks.push((i, g.think_ms())); });
    assert_eq!(ticks.len(), 300);
    for (n, (step, ms)) in ticks.iter().enumerate() {
        assert_eq!((*step, *ms), (6 * n + 5, 50 * (n as u64 + 1)));
    }
    let mut frames = Vec::new();
    club_diamond_trace(false, &[1. / 120.; 600], Cadence::Server,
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
        heart_spade_trace(kind, 900, Cadence::Server, |g, w, eye, out| {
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
            heart_spade_trace(kind, 900, Cadence::Server, |g, w, eye, out| {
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
            club_diamond_trace(ranged, &frames, Cadence::Server, |g, dt, w, eye| {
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
            heart_spade_trace(kind, 1800, Cadence::Server,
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
            club_diamond_trace(ranged, &mixed_frames(720), Cadence::Server,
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
    heart_spade_trace(cards::Kind::Spade, 600, Cadence::Step, |g, w, eye, out| g.step(w, eye, &Clips, out), |_, g, _| {
        let v = serde_json::to_value(g).unwrap();
        assert!(v.get("think_clock").is_none());
    });
    club_diamond_trace(true, &mixed_frames(200), Cadence::Step, |g, dt, w, eye| g.advance(dt, w, eye, timing()), |_, g, _| {
        let v = serde_json::to_value(g).unwrap();
        assert!(v.get("server_think").is_none());
    });
    // Explicit step cadence is the same path the default (key-off) configuration takes.
    let mut h = Sha256::new();
    heart_spade_trace(cards::Kind::Heart, 1800, Cadence::Step,
        |g, w, eye, out| g.step_cadence(w, eye, &Clips, out, Cadence::Step),
        |_, g, out| {
            h.update(serde_json::to_vec(g).unwrap());
            h.update(serde_json::to_vec(out).unwrap());
        });
    assert_eq!(format!("{:x}", h.finalize()), digest_cards(cards::Kind::Heart, 1800));
    assert_eq!(Cadence::configured(), Cadence::Step);
}


#[test]
fn server_clock_legacy_reserved_pain_fires_without_a_new_roll() {
    let world = floor();
    let eye = vec3(500., 0., 48.);
    for kind in [cards::Kind::Heart, cards::Kind::Spade] {
        let mut guard = cards::Guard::new(kind, Vec3::Z, 0., 1., 7);
        guard.notarget = true;
        guard.set(cards::Phase::Melee);
        let step = |g: &mut cards::Guard| {
            let mut out = Feedback::default();
            g.step_cadence(&world, eye, &Clips, &mut out, Cadence::Server);
            out
        };
        step(&mut guard);
        let mut old = serde_json::to_value(&guard).unwrap();
        old["pending_pain"] = true.into();
        let mut restored: cards::Guard = serde_json::from_value(old.clone()).unwrap();
        restored.validate().unwrap();
        restored.restore_cadence(Cadence::Server);
        for n in 2..=6 {
            let out = step(&mut restored);
            assert_eq!(restored.phase == cards::Phase::Pain, n == 6);
            assert_eq!(out.sounds.len(), usize::from(n == 6));
            let saved = serde_json::to_value(&restored).unwrap();
            assert_eq!(saved["random"], old["random"]);
            assert_eq!(saved["perception"]["hearing"]["rng"], old["perception"]["hearing"]["rng"]);
            assert_eq!(saved.get("pending_pain").is_some(), n < 6);
        }
    }

    for ranged in [false, true] {
        let guard = if ranged { combat::Guard::diamond(Vec3::Z, 0., 1.) } else { combat::Guard::new(Vec3::Z, 0., 1.) };
        let mut old = serde_json::to_value(guard).unwrap();
        old["pain_rng"] = 7.into();
        old["server_think"] = serde_json::json!({
            "clock": {"now_ms": 0, "pending": {"secs": 0, "nanos": 8_333_334}},
            "aware": false, "visible": false, "pending_pain": true
        });
        let mut restored: combat::Guard = serde_json::from_value(old.clone()).unwrap();
        restored.validate_save().unwrap();
        restored.restore_cadence(Cadence::Server);
        for n in 2..=6 {
            let out = restored.advance_cadence(1. / 120., &world, eye, eye, timing(), Cadence::Server);
            assert_eq!(restored.state == combat::State::Pain, n == 6);
            assert_eq!(out.sounds.len(), usize::from(n == 6));
            let saved = serde_json::to_value(&restored).unwrap();
            assert_eq!(saved["pain_rng"], old["pain_rng"]);
            assert_eq!(saved["server_think"].get("pending_pain").is_some(), n < 6);
        }
    }
}

#[test]
fn server_clock_subthreshold_hits_round_trip_in_order_without_contact_rng() {
    fn lcg(seed: u32) -> u32 {
        seed.wrapping_mul(1664525).wrapping_add(1013904223)
    }

    let world = floor();
    let eye = vec3(500., 0., 48.);
    for (kind, first) in [(cards::Kind::Heart, 34.), (cards::Kind::Spade, 19.)] {
        let mut g = cards::Guard::new(kind, Vec3::Z * 0.1, 0., 1., 7);
        g.set(cards::Phase::Melee);
        let step = |g: &mut cards::Guard| {
            let mut out = Feedback::default();
            g.step_cadence(&world, eye, &Clips, &mut out, Cadence::Server);
            out
        };
        step(&mut g);
        let (health, feet) = (g.health, g.feet);
        let before = serde_json::to_value(&g).unwrap();
        let mut lethal_control = g.clone();
        assert_eq!(g.hit_cadence(hit(first), Cadence::Server), None);
        step(&mut g);
        assert!(g.feet.x > feet.x, "recoil must not wait for Pain");
        assert_eq!(g.hit_cadence(Hit { kind: DamageKind::Knife, ..hit(1.) }, Cadence::Server), None);
        assert_eq!(g.health, health - first - 1.);
        assert_eq!(g.phase, cards::Phase::Melee);
        let saved = serde_json::to_value(&g).unwrap();
        assert_eq!(saved["random"], before["random"]);
        assert_eq!(saved["perception"]["hearing"]["rng"], before["perception"]["hearing"]["rng"]);
        assert_eq!(saved["pending_hits"][0]["damage"], first);
        assert_eq!(saved["pending_hits"][1]["kind"], "Knife");
        let mut reloaded: cards::Guard = serde_json::from_value(saved.clone()).unwrap();
        reloaded.validate().unwrap();
        reloaded.restore_cadence(Cadence::Server);
        assert_eq!(serde_json::to_value(&reloaded).unwrap(), saved);

        let mut lethal = reloaded.clone();
        assert_eq!(lethal.hit_cadence(hit(1000.), Cadence::Server),
            lethal_control.hit_cadence(hit(1000.), Cadence::Server));
        assert_eq!(lethal.phase, cards::Phase::Dead);
        assert!(serde_json::to_value(&lethal).unwrap().get("pending_hits").is_none());
        for _ in 3..=6 { assert!(step(&mut lethal).sounds.is_empty()); }
        let dead = serde_json::to_value(&lethal).unwrap();
        let control = serde_json::to_value(&lethal_control).unwrap();
        assert_eq!(dead["random"], control["random"]);
        assert_eq!(dead["perception"]["hearing"]["rng"], control["perception"]["hearing"]["rng"]);

        for n in 3..=6 {
            let out = step(&mut g);
            let restored = step(&mut reloaded);
            assert_eq!(out.sounds, restored.sounds);
            let state = serde_json::to_value(&g).unwrap();
            assert_eq!(state, serde_json::to_value(&reloaded).unwrap());
            assert_eq!(g.phase, if n == 6 { cards::Phase::Pain } else { cards::Phase::Melee });
            assert_eq!(out.sounds.len(), usize::from(n == 6));
            let expected = if n == 6 { lcg(lcg(lcg(7))) } else { 7 };
            assert_eq!(state["random"], expected, "both rolls precede variant selection");
        }
        let state = serde_json::to_value(&g).unwrap();
        assert!(state.get("pending_hits").is_none());
        assert_eq!(state["cooldown"].as_f64().unwrap() as f32, 0.35);
        assert_eq!(g.time, 0.);
    }

    for (ranged, first) in [(false, 24.), (true, 34.)] {
        let home = Vec3::Z * 0.1;
        let mut g = combat::Guard::new(home, 0., 1.);
        g.ranged = ranged;
        g.state = combat::State::Attack;
        let step = |g: &mut combat::Guard| {
            g.advance_cadence(cards::STEP, &world, eye, eye - Vec3::Z * 48., timing(), Cadence::Server)
        };
        step(&mut g);
        let (health, feet) = (g.health, g.feet);
        assert_eq!(g.hit_cadence(hit(first), Cadence::Server), None);
        step(&mut g);
        assert!(g.feet.x > feet.x);
        assert_eq!(g.hit_cadence(Hit { kind: DamageKind::Knife, ..hit(1.) }, Cadence::Server), None);
        assert_eq!(g.health, health - first - 1.);
        assert_eq!(g.state, combat::State::Attack);
        let saved = serde_json::to_value(&g).unwrap();
        let placed_home = serde_json::from_value(saved["home"].clone()).unwrap();
        assert!(saved.get("pain_rng").is_none());
        assert_eq!(saved["server_think"]["pending_hits"][0]["damage"], first);
        assert_eq!(saved["server_think"]["pending_hits"][1]["kind"], "Knife");
        let mut reloaded: combat::Guard = serde_json::from_value(saved.clone()).unwrap();
        reloaded.validate_save().unwrap();
        reloaded.restore_cadence(Cadence::Server);
        assert_eq!(serde_json::to_value(&reloaded).unwrap(), saved);

        let mut lethal = reloaded.clone();
        assert!(lethal.hit_cadence(hit(1000.), Cadence::Server).unwrap().contains("/death"));
        assert_eq!(lethal.state, combat::State::Dead);
        assert!(serde_json::to_value(&lethal).unwrap()["server_think"].get("pending_hits").is_none());
        for _ in 3..=6 { assert!(step(&mut lethal).sounds.is_empty()); }
        assert!(serde_json::to_value(&lethal).unwrap().get("pain_rng").is_none());
        for n in 3..=6 {
            let out = step(&mut g);
            let restored = step(&mut reloaded);
            assert_eq!(out.sounds, restored.sounds);
            let state = serde_json::to_value(&g).unwrap();
            assert_eq!(state, serde_json::to_value(&reloaded).unwrap());
            assert_eq!(g.state, if n == 6 { combat::State::Pain } else { combat::State::Attack });
            assert_eq!(out.sounds.len(), usize::from(n == 6));
            if n == 6 {
                assert_eq!(state["pain_rng"], lcg(lcg(combat::pain::placement_seed(placed_home))));
                assert!(state["server_think"].get("pending_hits").is_none());
            } else {
                assert!(state.get("pain_rng").is_none());
            }
        }
    }
}

#[test]
fn server_clock_clip_deadlines_land_on_exact_intended_steps() {
    use crate::server_clock::ClipDeadline;
    struct Authored(f32);
    impl crate::ant::Timing for Authored {
        fn duration(&self, _: &str, _: &str) -> f32 { 9. * self.0 }
        fn clip_deadline(&self, _: &str, _: &str) -> ClipDeadline { ClipDeadline::frames(9, self.0) }
        fn frame(&self, _: &str, _: &str) -> f32 { self.0 }
        fn speed(&self, _: &str, _: &str) -> f32 { 150. }
    }
    impl crate::clockwork::Rig for Authored {
        fn tag(&self, _: &str, _: f32, _: &str) -> crate::skeletal::Transform {
            crate::skeletal::Transform { translation: Vec3::ZERO, rotation: Quat::IDENTITY }
        }
    }
    impl cards::Rig for Authored {
        fn sever(&self) -> Option<&crate::dismember::Recipe> { None }
    }

    let world = floor();
    let eye = vec3(500., 0., 48.);
    assert!(9. * 0.05_f32 > 54. / 120.);
    for (frame, finish) in [(0.05, 54), (0.050001, 60)] {
        for kind in [cards::Kind::Heart, cards::Kind::Spade] {
            let mut g = cards::Guard::new(kind, Vec3::Z * 0.1, 0., 1., 7);
            g.set(cards::Phase::Alert);
            for n in 1..=finish {
                g.step_cadence(&world, eye, &Authored(frame), &mut Feedback::default(), Cadence::Server);
                assert_eq!(g.phase, if n < finish { cards::Phase::Alert } else { cards::Phase::Chase }, "step {n}");
            }
        }
        for ranged in [false, true] {
            for (start, steps) in [(combat::State::Attack, 96), (combat::State::Alert, finish)] {
                let mut g = combat::Guard::new(Vec3::Z * 0.1, 0., 1.);
                g.ranged = ranged;
                g.state = start;
                let timings = combat::Timing { alert: ClipDeadline::frames(9, frame), ..timing() };
                for n in 1..=steps {
                    g.advance_cadence(cards::STEP, &world, eye, eye - Vec3::Z * 48., timings, Cadence::Server);
                    assert_eq!(g.state, if n < steps { start } else { combat::State::Chase }, "step {n}");
                }
            }
        }
    }
}

#[test]
fn server_clock_aggro_orders_and_sight_are_boundary_owned() {
    let world = floor();
    let eye = vec3(250., 0., 48.);
    let demon = Target { id: crate::dice::SUMMON, center: vec3(65., 10., 50.), half: Vec3::splat(12.) };
    let mut g = combat::Guard::new(Vec3::Z * 0.1, 0., 1.);
    let step = |g: &mut combat::Guard| {
        g.advance_cadence(cards::STEP, &world, eye, eye - Vec3::Z * 48., timing(), Cadence::Server)
    };
    for _ in 0..6 { step(&mut g); }
    g.opponents.summon = Some(demon);
    for _ in 0..5 {
        step(&mut g);
        assert!(!g.opponents.demon, "no summon acquisition between thinks");
        assert_eq!(serde_json::to_value(&g).unwrap()["server_think"]["victim"], crate::dice::ALICE);
    }
    step(&mut g);
    assert!(g.opponents.demon);
    assert_eq!(serde_json::to_value(&g).unwrap()["server_think"]["victim"], crate::dice::SUMMON);
    g.opponents.summon = None;
    let yaw = g.yaw;
    step(&mut g);
    assert_eq!(g.yaw, yaw, "missing summon cannot redirect cached sight to Alice");

    let mut card = cards::Guard::new(cards::Kind::Spade, Vec3::Z * 0.1, 0., 1., 7);
    card.opponents.summon = Some(demon);
    let step = |g: &mut cards::Guard| {
        g.step_cadence(&world, eye, &Clips, &mut Feedback::default(), Cadence::Server);
    };
    card.attack_player_cadence(eye, Cadence::Server);
    for _ in 0..5 {
        step(&mut card);
        assert_eq!(card.phase, cards::Phase::Idle);
        assert!(serde_json::to_value(&card).unwrap()["perception"]["track"].is_null());
    }
    step(&mut card);
    assert_ne!(card.phase, cards::Phase::Idle);
    assert_eq!(serde_json::to_value(&card).unwrap()["perception"]["track"]["id"], crate::dice::ALICE);
}

#[test]
fn server_clock_current_wall_blocks_cached_legacy_and_diamond_contacts() {
    let eye = vec3(70., 0., 48.);
    let timings = combat::Timing { hit: (4. / 120.).into(), ..timing() };
    for ranged in [false, true] {
        let run = |blocked: bool| {
            let mut world = floor();
            let step = |g: &mut combat::Guard, world: &World| {
                g.advance_cadence(cards::STEP, world, eye, eye - Vec3::Z * 48., timings, Cadence::Server)
            };
            let mut g = combat::Guard::new(Vec3::Z * 0.1, 0., 1.);
            g.ranged = ranged;
            for _ in 0..7 { step(&mut g, &world); }
            let mut state = serde_json::to_value(&g).unwrap();
            state["state"] = serde_json::json!("Attack");
            state["diamond_melee"] = ranged.into();
            state["time"] = 0.0.into();
            let mut g: combat::Guard = serde_json::from_value(state).unwrap();
            let contact = if ranged { 84 } else { 4 };
            for _ in 1..contact { assert_eq!(step(&mut g, &world).damage, 0.); }
            let cached = serde_json::to_value(&g).unwrap();
            assert_eq!(cached["server_think"]["visible"], true);
            if blocked {
                world.set_dynamic(vec![Collider::fixture(vec3(35., -40., 0.), vec3(40., 40., 100.))]);
            }
            step(&mut g, &world).damage
        };
        assert!(run(false) > 0., "ranged={ranged} control did not reach contact");
        assert_eq!(run(true), 0.);
    }
}

#[test]
fn card_guard_migrates_prior_modulo_legacy_clock_offset_without_50ms_shift() {
    let world = floor();
    let eye = vec3(500., 0., 48.);
    for kind in [cards::Kind::Heart, cards::Kind::Spade] {
        // Fixture matching a save upgraded at 104,166,700 ms + 2 ns under the prior
        // modulo-50-ms `legacy_clock_offset` writer (`41_666_666` ns at phase 0).
        let base = cards::Guard::new(kind, Vec3::Z * 0.1, 0., 1., 7);
        let mut raw = serde_json::to_value(&base).unwrap();
        let pilot_clock = serde_json::json!({ "now_ms": 104_166_700u64, "pending": { "secs": 0, "nanos": 0 } });
        raw["think_clock"] = pilot_clock.clone();
        raw["perception"]["clock"] = pilot_clock;
        raw["legacy_clock_offset"] = serde_json::json!(41_666_666u64);

        // Immediate downgrade without any intervening delivery keeps 104,166,700 ms + 2 ns.
        let mut downgraded: cards::Guard = serde_json::from_value(raw.clone()).unwrap();
        downgraded.validate().unwrap();
        downgraded.restore_cadence(Cadence::Step);
        let downgraded_json = serde_json::to_value(&downgraded).unwrap();
        assert_eq!(downgraded_json["perception"]["clock"]["now_ms"], 104_166_700u64);
        assert_eq!(downgraded_json["perception"]["clock"]["pending"]["nanos"], 2u64);
        assert!(downgraded_json.get("think_clock").is_none());
        assert!(downgraded_json.get("legacy_clock_offset").is_none());
        assert!(downgraded_json.get("legacy_clock_delta").is_none());

        // Restoring in Server mode rewrites to signed `legacy_clock_delta` and preserves carry.
        let mut continued: cards::Guard = serde_json::from_value(raw.clone()).unwrap();
        continued.validate().unwrap();
        continued.restore_cadence(Cadence::Server);
        let migrated_json = serde_json::to_value(&continued).unwrap();
        assert!(migrated_json.get("legacy_clock_offset").is_none());
        assert_eq!(migrated_json["legacy_clock_delta"], -8_333_334i64);
        for _ in 0..6 {
            continued.step_cadence(&world, eye, &Clips, &mut Feedback::default(), Cadence::Server);
        }
        continued.restore_cadence(Cadence::Step);
        let after_frame = serde_json::to_value(&continued).unwrap();
        assert_eq!(after_frame["perception"]["clock"]["now_ms"], 104_166_750u64);
        assert_eq!(after_frame["perception"]["clock"]["pending"]["nanos"], 6u64);

        // Conflicting old + new offset fields or out-of-range prior offsets fail validation.
        let mut both = raw.clone();
        both["legacy_clock_delta"] = serde_json::json!(-8_333_334i64);
        assert!(serde_json::from_value::<cards::Guard>(both).unwrap().validate().is_err());
        let mut oob = raw;
        oob["legacy_clock_offset"] = serde_json::json!(50_000_000u64);
        assert!(serde_json::from_value::<cards::Guard>(oob).unwrap().validate().is_err());
    }
}
