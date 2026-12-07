//! Logical music state. No decoder or output clock belongs in a save.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mood {
    None, #[default] Normal, Action, Suspense, Mystery, Success, Failure, Surprise,
    Special, Aux1, Aux2, Aux3, Aux4, Aux5, Aux6, Aux7,
}

impl Mood {
    const NAMES: [&str; 16] = ["none", "normal", "action", "suspense", "mystery", "success",
        "failure", "surprise", "special", "aux1", "aux2", "aux3", "aux4", "aux5", "aux6", "aux7"];
    pub(super) fn name(self) -> &'static str { Self::NAMES[self as usize] }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pair {
    pub current: Mood,
    pub fallback: Mood,
}

impl Pair {
    pub(super) const ACTION: Self = Self { current: Mood::Action, fallback: Mood::Normal };
    pub(super) const SUSPENSE: Self = Self { current: Mood::Suspense, fallback: Mood::Suspense };
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Gain {
    from: f32,
    to: f32,
    elapsed: f32,
    duration: f32,
    previous: f32,
    scene: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    get_smart: bool,
}
impl Default for Gain {
    fn default() -> Self {
        Self { from: 1., to: 1., previous: 1., elapsed: 0., duration: 0., scene: false, get_smart: false }
    }
}
impl Gain {
    fn current(self) -> f32 {
        if self.duration == 0. { self.to }
        else { self.from + (self.to - self.from) * (self.elapsed / self.duration) }
    }
    fn ramp(&mut self, to: f32) {
        self.from = self.current();
        self.to = to;
        self.elapsed = 0.;
        self.duration = 2.;
    }
    fn scene(&mut self, active: bool) {
        if self.scene == active { return; }
        self.scene = active;
        if active {
            self.previous = self.current();
            self.ramp(0.5);
        } else {
            self.ramp(self.previous);
        }
    }
    fn get_smart(&mut self) {
        if self.get_smart { return; }
        self.get_smart = true;
        // Start_GetSmart at fortress2.scr:836. The restore lines in the
        // demonstration, reset, solve and skip paths are commented out.
        self.ramp(0.3);
    }
    fn valid(self) -> bool {
        [self.from, self.to, self.previous].into_iter().all(|v| (0. ..=1.).contains(&v))
            && (0. ..=30.).contains(&self.duration) && (0. ..=self.duration).contains(&self.elapsed)
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(crate) struct SavedMusic {
    configured: Pair,
    published: Pair,
    action: f32,
    #[serde(skip)]
    pending_action: f32,
    gain: Gain,
}

impl SavedMusic {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!((-0.5..=80.).contains(&self.action) && self.gain.valid(), "Invalid saved music state");
        Ok(())
    }
    pub(super) fn restore(mut self) -> Self {
        // Retail reapplies the stored configured pair through the mood setter.
        self.action = 0.;
        self.pending_action = 0.;
        self.published = self.configured;
        self
    }
    pub(super) fn pair(self) -> Pair { self.published }
    pub(super) fn gain(self) -> f32 { self.gain.current() }
    pub(super) fn configure(&mut self, pair: Pair) {
        if self.configured != pair {
            self.configured = pair;
            self.published = pair;
            self.action = 0.;
            self.pending_action = 0.;
        }
    }
    pub(super) fn scene(&mut self, active: bool) { self.gain.scene(active); }
    pub(super) fn get_smart(&mut self) { self.gain.get_smart(); }
    pub(super) fn score(&mut self, value: f32) {
        if value.is_finite() && value > 0. {
            self.pending_action = (self.pending_action + value).min(f32::MAX);
        }
    }
    pub(super) fn advance(&mut self, dt: f32, mood_override: bool) -> Pair {
        if dt > 0. {
            self.action = (self.action + std::mem::take(&mut self.pending_action)).min(f32::MAX);
            if mood_override || self.action < 15. {
                self.published = self.configured;
            } else if self.action > 30. {
                self.published = Pair::ACTION;
            }
            self.action = if self.action > 0. { (self.action - 2. * dt).min(80.) } else { 0. };
            self.gain.elapsed = (self.gain.elapsed + dt).min(self.gain.duration);
        }
        self.published
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn music_thresholds_are_strict_and_publication_precedes_decay() {
        let mut d = SavedMusic::default();
        d.configure(Pair::SUSPENSE);
        d.score(30.);
        assert_eq!(d.advance(0.25, false), Pair::SUSPENSE);
        d.score(0.75);
        assert_eq!(d.advance(0.25, false), Pair::ACTION);
        assert_eq!(d.advance(0.25, false), Pair::ACTION);
        d.action = 15.;
        assert_eq!(d.advance(0.25, false), Pair::ACTION);
        assert_eq!(d.advance(0.25, false), Pair::SUSPENSE);
        d.score(100.);
        assert_eq!(d.advance(0., false), Pair::SUSPENSE);
        assert_eq!(d.advance(0.25, true), Pair::SUSPENSE);
        assert_eq!(d.action, 80., "The retail upper clamp follows decay, not score admission");
    }

    #[test]
    fn archived_music_restores_pair_and_ramp_but_resets_action() {
        let mut d = SavedMusic::default();
        d.configure(Pair::SUSPENSE);
        d.scene(true);
        d.score(80.);
        assert_eq!(d.advance(0.25, false), Pair::ACTION);
        let wire = serde_json::to_string(&d).unwrap();
        let mut restored: SavedMusic = serde_json::from_str(&wire).unwrap();
        restored.validate().unwrap();
        restored = restored.restore();
        assert_eq!(restored.pair(), Pair::SUSPENSE);
        assert_eq!(restored.action, 0.);
        assert_eq!(restored.gain(), d.gain());
        restored.advance(0.75, true);
        assert_eq!(restored.gain(), 0.75);
        restored.scene(false);
        restored.advance(1., false);
        assert_eq!(restored.gain(), 0.875);
    }

    #[test]
    fn get_smart_gain_is_latched_and_resumes_without_restarting() {
        let mut d = SavedMusic::default();
        d.get_smart();
        d.advance(1., false);
        assert_eq!(d.gain(), 0.65);
        let mut loaded: SavedMusic = serde_json::from_slice(&serde_json::to_vec(&d).unwrap()).unwrap();
        loaded.validate().unwrap();
        loaded = loaded.restore();
        loaded.get_smart(); // still in the puzzle when the visit resumes
        loaded.advance(1., false);
        assert!((loaded.gain() - 0.3).abs() < 1e-6);
        // Scene exit, skip, and later puzzle phases issue no restore command.
        loaded.scene(false);
        loaded.advance(5., false);
        assert!((loaded.gain() - 0.3).abs() < 1e-6);
        assert_eq!(SavedMusic::default().gain(), 1.);
        let mut legacy = serde_json::to_value(d).unwrap();
        legacy["gain"].as_object_mut().unwrap().remove("get_smart");
        assert!(!serde_json::from_value::<SavedMusic>(legacy).unwrap().gain.get_smart);
    }
}
