//! Thunder on the Settings mirror. The `UIAlice3D` widget behind the Settings pages drives a
//! light whose radius is `4000 × noise(3t)`; when the radius passes 2000 it plays a thunder
//! crack, at most one every 5 s, cycling `sound/ui/thunder_1..3.wav` (`alice.exe` 0x4c66e0,
//! 0x4c69bc; constants as recorded in the PR #22 triage, the 5 s gap still to be confirmed in
//! the planned PC capture).
//!
//! Here the light is the flicker the mirror art already draws: the `alphaGen wave noise 0 1 0 3`
//! stage of `ui/control/reflect_lightning` (fx.rs), so the crack lands on a visible flash. A
//! radius above 2000 is a flicker above 0.5. A crack fires on the frame the flicker rises past
//! that level, never while it only stays above it.
use super::fx::ArtStage;

/// The mirror label art on every Settings page.
pub(super) const MIRROR: &str = "ui/control/reflect_lightning";
/// The three cracks, played in this order.
pub(super) const SOUNDS: [&str; 3] = [
    "sound/ui/thunder_1.wav",
    "sound/ui/thunder_2.wav",
    "sound/ui/thunder_3.wav",
];
/// Minimum time between two cracks, seconds.
pub(super) const COOLDOWN: f64 = 5.;
/// 2000 of a 4000 radius.
pub(super) const CRACK: f32 = 0.5;

#[derive(Clone, Debug, Default)]
pub(super) struct Thunder {
    /// Whether the flicker was above [`CRACK`] on the last tick; `None` until a tick on a
    /// Settings page, so opening the page during a flash does not crack at once.
    above: Option<bool>,
    last: Option<f64>,
    next: usize,
}

impl Thunder {
    /// One Settings frame at `now` (seconds) with the mirror flicker `level` in `[0, 1]`.
    /// Returns the crack to play, if any.
    pub(super) fn tick(&mut self, now: f64, level: f32) -> Option<&'static str> {
        let above = level > CRACK;
        let rising = self.above == Some(false) && above;
        self.above = Some(above);
        if !rising || self.last.is_some_and(|last| now - last < COOLDOWN) {
            return None;
        }
        self.last = Some(now);
        let sound = SOUNDS[self.next];
        self.next = (self.next + 1) % SOUNDS.len();
        Some(sound)
    }
    /// Leaving the Settings pages disarms the edge; the cooldown and rotation carry on.
    pub(super) fn leave(&mut self) {
        self.above = None;
    }
}

/// The mirror's flicker at `time`: the brightest animated stage (`rgb × alpha`). `None` when
/// no stage of the art animates, so a non-stock shader stays silent.
pub(super) fn flicker(stages: &[ArtStage], time: f32) -> Option<f32> {
    stages
        .iter()
        .filter(|stage| stage.rgb.is_some() || stage.alpha.is_some())
        .map(|stage| {
            let frame = stage.frame(time);
            frame.rgb * frame.alpha
        })
        .reduce(f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cracks_on_a_rising_flash_at_most_every_five_seconds_in_rotation() {
        let mut t = Thunder::default();
        // The first tick only arms the edge, even inside a flash.
        assert_eq!(t.tick(0., 0.9), None);
        assert_eq!(t.tick(0.1, 0.2), None);
        assert_eq!(t.tick(0.2, 0.6), Some(SOUNDS[0]));
        // Staying above the level is not a new crack.
        assert_eq!(t.tick(0.3, 0.9), None);
        // A new flash inside the cooldown is ignored.
        assert_eq!(t.tick(1., 0.1), None);
        assert_eq!(t.tick(1.1, 0.8), None);
        assert_eq!(t.tick(5.1, 0.1), None);
        assert_eq!(t.tick(5.25, 0.7), Some(SOUNDS[1]));
        assert_eq!(t.tick(11., 0.), None);
        assert_eq!(t.tick(11.1, 0.51), Some(SOUNDS[2]));
        assert_eq!(t.tick(17., 0.), None);
        assert_eq!(t.tick(17.1, 1.), Some(SOUNDS[0]), "the rotation wraps");
        // Exactly 0.5 is not past it.
        assert_eq!(t.tick(30., 0.), None);
        assert_eq!(t.tick(30.1, CRACK), None);
        // Leaving and re-entering during a flash waits for the next rise.
        t.leave();
        assert_eq!(t.tick(40., 0.9), None);
        assert_eq!(t.tick(40.1, 0.), None);
        assert_eq!(t.tick(40.2, 0.9), Some(SOUNDS[1]));
    }

    #[test]
    fn a_still_mirror_never_thunders() {
        assert_eq!(flicker(&[ArtStage::still("ui/control/reflect_1".into())], 1.), None);
        assert_eq!(flicker(&[], 1.), None);
    }

    #[test]
    fn stock_mirror_flicker_paces_the_cracks() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).unwrap();
        for sound in SOUNDS {
            assert!(assets.contains(sound), "{sound}");
        }
        let text = assets.read("scripts/ui.shader").unwrap();
        let specs = crate::materials::parse(&String::from_utf8_lossy(&text)).unwrap();
        let stages = super::super::fx::stages(MIRROR, specs.get(MIRROR), |_| true, || None);
        // Two minutes of Settings at 60 Hz.
        let mut t = Thunder::default();
        let mut cracks = Vec::new();
        for frame in 0..60 * 120 {
            let now = frame as f64 / 60.;
            let level = flicker(&stages, now as f32).expect("the stock mirror flickers");
            assert!((0. ..=1.).contains(&level));
            if let Some(sound) = t.tick(now, level) {
                cracks.push((now, sound));
            }
        }
        // `noise 0 1 0 3` rises past 0.5 several times a second, so the cooldown sets the pace.
        assert!(cracks.len() >= 18 && cracks.len() <= 24, "{}", cracks.len());
        for pair in cracks.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= COOLDOWN);
            assert_ne!(pair[0].1, pair[1].1);
        }
    }
}
