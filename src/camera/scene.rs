//! C4: scripted camera and scene state, published by the simulation step.
//!
//! The renderer does not read this yet. Phase 2 draws the letterbox bars and
//! applies the authored lens and shake from here; until then the shipped
//! picture comes from the existing owners. Every field is `serde(default)` so
//! a save written before C4 restores to the neutral state.
use macroquad::prelude::Vec3;
use serde::{Deserialize, Serialize};

/// `letterbox <time> [fraction]` default (fgame `0x1016caa0`).
pub(crate) const LETTERBOX_FRACTION: f32 = 0.125;
/// The playerState stat at `+0xcc` is the fraction scaled by 32767.
const STAT_SCALE: f32 = 32767.;
/// `scripts/cinematics.scr`: every `Start_Cinematic*` and
/// `Cinematic_*Fadein` helper calls `letterbox( 1 )`.
pub(crate) const LETTERBOX_IN: f32 = 1.;
/// `End_Cinematic` and `End_Cinematic_Fast` call `clearletterbox( 2 )`.
pub(crate) const LETTERBOX_OUT: f32 = 2.;

/// Server letterbox timer (fgame `0x10082590`, `0x10082690`, per-frame
/// update near `0x100b2018`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Letterbox {
    #[serde(default)]
    time: f32,
    #[serde(default)]
    start_time: f32,
    #[serde(default)]
    fraction: f32,
    /// Direction 1: `clearletterbox`. Direction 0 closes the bars in.
    #[serde(default)]
    opening: bool,
    #[serde(default)]
    stat: i32,
}
impl Letterbox {
    pub(crate) fn letterbox(&mut self, time: f32, fraction: Option<f32>) {
        self.time = time;
        self.start_time = time;
        self.fraction = fraction.unwrap_or(LETTERBOX_FRACTION);
        self.opening = false;
    }
    /// Keeps the last fraction; the bars shrink from it to zero.
    pub(crate) fn clear(&mut self, time: f32) {
        self.time = time;
        self.start_time = time;
        self.opening = true;
    }
    /// One server frame. The stat is truncated toward zero, as retail does.
    pub(crate) fn advance(&mut self, frame_time: f32) {
        let r = if self.time <= 0. {
            if self.opening { 0. } else { 1. }
        } else {
            self.time -= frame_time;
            let r = if self.start_time > 0. { (self.time / self.start_time).clamp(0., 1.) } else { 0. };
            if self.opening { r } else { 1. - r }
        };
        self.stat = (self.fraction * r * STAT_SCALE) as i32;
    }
    /// Client fraction (`alice.exe 0x459ee0`): each bar is this share of the
    /// window height. Viewport, scissor and field of view stay unchanged.
    #[cfg_attr(target_os = "vita", allow(dead_code))]
    pub(crate) fn fraction(&self) -> f32 {
        self.stat as f32 / STAT_SCALE
    }
}

/// TIKI `earthquake magnitude time [max_distance_and_attenuate] [fade_with_time]`
/// (fgame event signature `ffFB`). Owners fire it through `quake::Shot`; the
/// camera response is `quake::Quakes`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Earthquake {
    pub magnitude: f32,
    pub time: f32,
    pub max_distance: Option<f32>,
    pub fade_with_time: bool,
}
impl Earthquake {
    /// The four arguments of a TIKI or script `earthquake` call.
    pub(crate) const fn new(magnitude: f32, time: f32, max_distance: Option<f32>, fade_with_time: bool) -> Self {
        Self { magnitude, time, max_distance, fade_with_time }
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn parse(args: &[&str]) -> Option<Self> {
        let number = |i: usize| args.get(i).and_then(|s| s.parse::<f32>().ok()).filter(|v| v.is_finite());
        let quake = Self {
            magnitude: number(0)?,
            time: number(1)?,
            max_distance: number(2),
            fade_with_time: number(3).is_some_and(|v| v != 0.),
        };
        (args.len() <= 4 && quake.time >= 0.).then_some(quake)
    }
}

/// The authoritative C4 record for one simulation step. The host camera log
/// reads it today; the Vita build has no reader until the Phase 2 renderer.
#[cfg_attr(target_os = "vita", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Scene {
    #[serde(default)]
    pub letterbox: Letterbox,
    /// Whether the port's cinematic gate was closed last step; its edges
    /// stand for the shared `Start_Cinematic*` and `End_Cinematic*` helpers.
    #[serde(default)]
    cinematic: bool,
    /// Authored horizontal FOV in degrees for the active shot, from `.cam`
    /// node data. `None` keeps the gameplay lens.
    #[serde(default)]
    pub lens: Option<f32>,
    /// Screen fade published this step, RGBA.
    #[serde(default)]
    pub fade: [f32; 4],
    /// Earthquake view-angle jitter this step: pitch, yaw, roll in degrees,
    /// subtracted from the view angles with the eye fixed (`camera::quake`).
    #[serde(default)]
    pub shake: [f32; 3],
    /// Increments on every scripted cut in or out, so interpolation can snap.
    #[serde(default)]
    pub cut_epoch: u32,
    #[serde(default)]
    scripted: bool,
}
pub(crate) struct Step {
    pub cinematic: bool,
    pub scripted_camera: bool,
    pub lens: Option<f32>,
    pub fade: [f32; 4],
    pub shake: Vec3,
    pub dt: f32,
}
impl Scene {
    /// Watched and skipped scenes both end through the cinematic gate, so
    /// both take the same `clearletterbox( 2 )` path and leave the same state.
    pub(crate) fn publish(&mut self, step: Step) {
        if step.cinematic != self.cinematic {
            if step.cinematic {
                self.letterbox.letterbox(LETTERBOX_IN, None);
            } else {
                self.letterbox.clear(LETTERBOX_OUT);
            }
            self.cinematic = step.cinematic;
        }
        if step.scripted_camera != self.scripted {
            self.cut_epoch = self.cut_epoch.wrapping_add(1);
            self.scripted = step.scripted_camera;
        }
        if step.dt > 0. {
            self.letterbox.advance(step.dt);
        }
        self.lens = step.lens.filter(|_| step.scripted_camera);
        self.fade = step.fade;
        self.shake = step.shake.to_array();
    }
    #[cfg_attr(target_os = "vita", allow(dead_code))]
    pub(crate) fn scripted(&self) -> bool {
        self.scripted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat_after(letterbox: &mut Letterbox, frames: usize, dt: f32) -> i32 {
        for _ in 0..frames {
            letterbox.advance(dt);
        }
        letterbox.stat
    }

    #[test]
    fn letterbox_closes_and_opens_on_the_server_timer() {
        let mut l = Letterbox::default();
        l.advance(0.05);
        assert_eq!(l.stat, 0, "never-letterboxed state draws no bars");
        l.letterbox(1., None);
        assert_eq!(stat_after(&mut l, 10, 0.05), (0.125 * 0.5 * STAT_SCALE) as i32);
        assert_eq!(stat_after(&mut l, 10, 0.05), 4095, "trunc(0.125 * 32767)");
        assert_eq!(stat_after(&mut l, 5, 0.05), 4095, "holds after the timer");
        assert!((l.fraction() * 544. - 68.).abs() < 0.05, "68 px per bar at 544 (67.98)");
        l.clear(2.);
        assert_eq!(stat_after(&mut l, 20, 0.05), (0.125 * 0.5 * STAT_SCALE) as i32);
        assert_eq!(stat_after(&mut l, 20, 0.05), 0);
        assert_eq!(stat_after(&mut l, 3, 0.05), 0);
    }

    #[test]
    fn zero_time_letterbox_and_custom_fraction_apply_at_once() {
        let mut l = Letterbox::default();
        l.letterbox(0., Some(0.25));
        l.advance(0.05);
        assert_eq!(l.stat, (0.25 * STAT_SCALE) as i32);
        l.clear(0.);
        l.advance(0.05);
        assert_eq!(l.stat, 0);
    }

    fn step(cinematic: bool, scripted_camera: bool) -> Step {
        Step { cinematic, scripted_camera, lens: Some(120.), fade: [0.; 4], shake: Vec3::ZERO, dt: 0.05 }
    }

    #[test]
    fn watched_and_skipped_scenes_leave_identical_c4_state() {
        let run = |scene_steps: usize| {
            let mut c4 = Scene::default();
            for _ in 0..scene_steps {
                c4.publish(step(true, true));
            }
            for _ in 0..60 {
                c4.publish(step(false, false));
            }
            c4
        };
        let watched = run(400);
        let skipped = run(3);
        assert_eq!(watched.letterbox.stat, 0);
        assert_eq!(watched, skipped);
        assert_eq!(watched.cut_epoch, 2);
        assert_eq!(watched.lens, None, "the authored lens ends with the shot");
    }

    #[test]
    fn lens_is_published_only_under_a_scripted_camera_and_state_survives_json() {
        let mut c4 = Scene::default();
        c4.publish(step(true, false));
        assert_eq!(c4.lens, None);
        c4.publish(step(true, true));
        assert_eq!(c4.lens, Some(120.));
        let text = serde_json::to_string(&c4).unwrap();
        assert_eq!(serde_json::from_str::<Scene>(&text).unwrap(), c4);
        assert_eq!(serde_json::from_str::<Scene>("{}").unwrap(), Scene::default());
    }

    #[test]
    fn earthquake_arguments_follow_the_fgame_signature() {
        let q = Earthquake::parse(&["2", "0.5", "3000", "1"]).unwrap();
        assert_eq!(q, Earthquake { magnitude: 2., time: 0.5, max_distance: Some(3000.), fade_with_time: true });
        let q = Earthquake::parse(&["0.5", "1"]).unwrap();
        assert_eq!((q.max_distance, q.fade_with_time), (None, false));
        assert!(Earthquake::parse(&["x", "1"]).is_none());
        assert!(Earthquake::parse(&["1", "1", "1", "1", "1"]).is_none());
    }

    #[test]
    fn stock_tiki_earthquakes_and_cam_fov_nodes_parse() {
        let Ok(base) = std::env::var("ALICE_BASE_DIR") else { return };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).unwrap();
        let mut quakes = 0;
        let mut fov_nodes = 0;
        let names = assets.names().map(str::to_owned).collect::<Vec<_>>();
        for name in names {
            if name.ends_with(".tik") {
                let text = String::from_utf8_lossy(&assets.read(&name).unwrap()).into_owned();
                for line in text.lines() {
                    let code = line.split("//").next().unwrap_or("");
                    let words = code.split_whitespace().collect::<Vec<_>>();
                    if let Some(at) = words.iter().position(|w| *w == "earthquake") {
                        let quake = Earthquake::parse(&words[at + 1..]);
                        assert!(quake.is_some(), "{name}: {line}");
                        quakes += 1;
                    }
                }
            } else if name.starts_with("cams/") && name.ends_with(".cam") {
                let stem = &name["cams/".len()..name.len() - 4];
                if let Ok(track) = crate::cinematic::Track::load(&mut assets, stem) {
                    fov_nodes += track.authored_fov_nodes();
                }
            }
        }
        assert_eq!(quakes, 20, "stock TIKI earthquake lines");
        assert_eq!(fov_nodes, 19, "stock .cam nodes with an explicit fov");
    }
}
