//! Thunder on the Settings mirror. The `UIAlice3D` widget behind the Settings pages drives a
//! light whose radius is `4000 × noise(3t)`. On any frame the radius is above 2000 and the
//! cooldown is spent, it plays a thunder crack, sets a 5000 ms cooldown that frame time counts
//! down, and cycles `sound/ui/thunder_1..3.wav` (`alice.exe` 0x4c66e0, 0x4c65c0).
//!
//! Here the light is the flicker the mirror art already draws: the `alphaGen wave noise 0 1 0 3`
//! stage of `ui/control/reflect_lightning` (fx.rs), so the crack lands on a visible flash. A
//! radius above 2000 is a flicker above 0.5. The noise is not retail's sequence, so crack times
//! match retail in rate, not frame for frame.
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
    /// Seconds left before the next crack may fire; 0 at start, as in retail.
    cooldown: f64,
    /// The last Settings frame, `None` off the Settings pages.
    clock: Option<f64>,
    next: usize,
}

impl Thunder {
    /// One Settings frame at `now` (seconds) with the mirror flicker `level` in `[0, 1]`.
    /// Returns the crack to play, if any.
    pub(super) fn tick(&mut self, now: f64, level: f32) -> Option<&'static str> {
        let dt = self.clock.map_or(0., |last| (now - last).max(0.));
        self.clock = Some(now);
        self.cooldown -= dt;
        if level <= CRACK || self.cooldown > 0. {
            return None;
        }
        self.cooldown = COOLDOWN;
        let sound = SOUNDS[self.next];
        self.next = (self.next + 1) % SOUNDS.len();
        Some(sound)
    }
    /// Leaving the Settings pages stops the cooldown clock; it and the rotation resume on the
    /// next Settings frame. Assumed: retail counts the cooldown down in the widget's own frame
    /// routine, so time off the page does not count.
    pub(super) fn leave(&mut self) {
        self.clock = None;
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
    fn cracks_above_half_whenever_the_cooldown_is_spent_in_rotation() {
        let mut t = Thunder::default();
        // Opening Settings inside a flash cracks at once: the cooldown starts spent.
        assert_eq!(t.tick(0., 0.9), Some(SOUNDS[0]));
        // Staying above the level, or a new flash, inside the cooldown does nothing.
        assert_eq!(t.tick(0.1, 0.9), None);
        assert_eq!(t.tick(1., 0.1), None);
        assert_eq!(t.tick(4.9, 0.8), None);
        // The cooldown ends inside a flash: crack on that frame, no rise needed.
        assert_eq!(t.tick(5.01, 0.7), Some(SOUNDS[1]));
        assert_eq!(t.tick(9.9, 0.), None);
        assert_eq!(t.tick(10.1, 0.51), Some(SOUNDS[2]));
        assert_eq!(t.tick(15.2, 1.), Some(SOUNDS[0]), "the rotation wraps");
        // Exactly 0.5 is not above it.
        assert_eq!(t.tick(30., CRACK), None);
        // Time off the Settings pages does not count down: 2 s on, 60 s away, 2.9 s on.
        assert_eq!(t.tick(31., 0.9), Some(SOUNDS[1]));
        assert_eq!(t.tick(33., 0.9), None);
        t.leave();
        assert_eq!(t.tick(93., 0.9), None);
        assert_eq!(t.tick(95.9, 0.9), None);
        assert_eq!(t.tick(96.1, 0.9), Some(SOUNDS[2]));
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
        let stages = super::super::fx::stages(specs.get(MIRROR), |_| true, || None);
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
        // `noise 0 1 0 3` is above 0.5 several times a second, so the cooldown sets the pace.
        assert!(cracks.len() >= 18 && cracks.len() <= 24, "{}", cracks.len());
        for pair in cracks.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= COOLDOWN - 1e-9);
            assert_ne!(pair[0].1, pair[1].1);
        }
    }
}
