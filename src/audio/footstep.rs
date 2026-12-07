//! Footstep ownership and the retail cgame surface selector.
//!
//! Retail Alice footsteps come from literal `sound footstepN.wav` frame
//! commands in `models/alice.tik`, and only her run and climb clips carry them.
//! The cgame client command `footstep` (`cgamex86 0x300220f0-0x300225bb`)
//! picks a surface alias instead. No stock TIKI issues that command and no
//! stock TIKI registers a `footstep_*` alias, so on stock data the selector
//! never produces sound. The port's walk fallback asks the selector for the
//! floor alias at each step and keeps the generic Alice files when the alias
//! is not registered, which is every stock floor.
use std::collections::BTreeMap;

/// Point trace from the entity origin straight down (`0x300690a0`, 32.0).
pub(crate) const TRACE_DEPTH: f32 = 32.;
/// Second liquid probe above the trace end (`0x30069728`, 16.0).
pub(crate) const WADE_PROBE: f32 = 16.;
// Retail traces with the player mask `0x2010001` (`0x30022148`); the port's
// player world already holds exactly the player-solid hulls.
/// Water, slime and lava contents tested at `0x300221a7`.
pub(crate) const LIQUID: i32 = 0x38;
/// The seven material bits tested at `0x30022270`.
pub(crate) const SURFACE_MASK: i32 = 0x7f_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Surface {
    Wood,
    Metal,
    Rock,
    Dirt,
    Grill,
    Organic,
    Squishy,
    Splash,
    Wade,
}
impl Surface {
    /// The cgame alias string pushed for this branch.
    pub(crate) fn alias(self) -> &'static str {
        match self {
            Self::Wood => "footstep_wood",
            Self::Metal => "footstep_metal",
            Self::Rock => "footstep_rock",
            Self::Dirt => "footstep_dirt",
            Self::Grill => "footstep_grill",
            Self::Organic => "footstep_organic",
            Self::Squishy => "footstep_squishy",
            Self::Splash => "footstep_splash",
            Self::Wade => "footstep_wade",
        }
    }
}

/// What the downward trace found under the feet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Floor {
    pub hit: bool,
    /// Point contents at the trace end.
    pub contents: i32,
    /// Point contents `WADE_PROBE` above the trace end. Only read for liquid.
    pub contents_above: i32,
    /// Shader surface flags of the hit face.
    pub surface_flags: i32,
}

/// Branch order of `0x300220f0`: no hit is silent; liquid wins over any
/// material; then exactly one material bit must be set. Zero or several bits
/// fall through to the common exit without a sound.
pub(crate) fn select(floor: Floor) -> Option<Surface> {
    if !floor.hit {
        return None;
    }
    if floor.contents & LIQUID != 0 {
        return Some(if floor.contents_above & LIQUID != 0 { Surface::Wade } else { Surface::Splash });
    }
    Some(match floor.surface_flags & SURFACE_MASK {
        0x1_0000 => Surface::Wood,
        0x2_0000 => Surface::Metal,
        0x4_0000 => Surface::Rock,
        0x8_0000 => Surface::Dirt,
        0x10_0000 => Surface::Grill,
        0x20_0000 => Surface::Organic,
        0x40_0000 => Surface::Squishy,
        _ => return None,
    })
}

/// `footstep_*` registrations from a TIKI `init` block. Numbered variants
/// (`footstep_wood1`, `footstep_wood2`) belong to their base alias.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Aliases(BTreeMap<String, Vec<String>>);
impl Aliases {
    pub(crate) fn parse(text: &str) -> Self {
        let mut out = BTreeMap::<String, Vec<String>>::new();
        for line in text.lines() {
            let line = line.split("//").next().unwrap_or("");
            let mut words = line.split_whitespace();
            if !matches!(words.next(), Some("alias" | "aliascache")) {
                continue;
            }
            let (Some(name), Some(path)) = (words.next(), words.next()) else { continue };
            let name = name.to_ascii_lowercase();
            if !name.starts_with("footstep_") {
                continue;
            }
            let base = name.trim_end_matches(|c: char| c.is_ascii_digit()).to_owned();
            out.entry(base).or_default().push(path.replace('\\', "/").to_ascii_lowercase());
        }
        Self(out)
    }
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Deterministic variant choice; `step` alternates between registrations.
    pub(crate) fn resolve(&self, surface: Surface, step: u32) -> Option<&str> {
        let paths = self.0.get(surface.alias())?;
        paths.get(step as usize % paths.len()).map(String::as_str)
    }
}

/// Leg clips whose stock TIKI entries carry footstep frame sounds. These are
/// `run_nowep`, `run_smallwep`, `run_bigwep` and the three `run_back_*`
/// clips (controller indices 2, 8, 10, 34, 35, 36). Walk clips carry none.
pub(crate) fn run_clip(index: usize) -> bool {
    matches!(index, 2 | 8 | 10 | 34..=36)
}

/// The animation owns the feet whenever a run clip drives the legs, whether
/// the controller selected it from its gait or the run input chose it. The
/// distance fallback may only sound when it does not, so one stride never
/// produces both a clip footstep and a fallback footstep.
pub(crate) fn clip_owns_feet(gait_clip: Option<usize>, running: bool) -> bool {
    match gait_clip {
        Some(index) => run_clip(index),
        None => running,
    }
}

/// Port walk fallback: one footstep per 72 units of accepted grounded travel.
/// Retail walk clips are silent; this cadence predates the surface selector.
pub(crate) const STRIDE: f32 = 72.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Stride {
    travelled: f32,
    foot: u32,
}
/// One fallback footstep, numbered so the generic files alternate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Step {
    pub foot: u32,
    pub surface: Option<Surface>,
}
impl Stride {
    /// `allowed` is false while airborne, wading, or while a run clip owns
    /// the feet. Teleports (32 units or more in one tick) reset the stride.
    pub(crate) fn advance(&mut self, distance: f32, allowed: bool, reset: bool) -> Option<u32> {
        if reset || !allowed || !(0. ..32.).contains(&distance) {
            self.travelled = 0.;
            return None;
        }
        self.travelled += distance;
        if self.travelled < STRIDE {
            return None;
        }
        self.travelled %= STRIDE;
        let foot = self.foot;
        self.foot ^= 1;
        Some(foot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floor(flags: i32) -> Floor {
        Floor { hit: true, contents: 1, contents_above: 0, surface_flags: flags }
    }

    #[test]
    fn surface_bits_and_liquid_select_distinct_retail_aliases() {
        let wood = select(floor(0x1_0000)).unwrap();
        let metal = select(floor(0x2_0000)).unwrap();
        let rock = select(floor(0x4_0000)).unwrap();
        let wade = select(Floor { hit: true, contents: 0x20, contents_above: 0x20, surface_flags: 0x1_0000 }).unwrap();
        let splash = select(Floor { hit: true, contents: 0x08, contents_above: 0, surface_flags: 0 }).unwrap();
        let aliases = [wood, metal, rock, wade, splash].map(Surface::alias);
        assert_eq!(aliases, ["footstep_wood", "footstep_metal", "footstep_rock", "footstep_wade", "footstep_splash"]);
        let unique = aliases.iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(unique.len(), aliases.len());
        for (bit, surface) in [(0x8_0000, Surface::Dirt), (0x10_0000, Surface::Grill),
            (0x20_0000, Surface::Organic), (0x40_0000, Surface::Squishy)] {
            assert_eq!(select(floor(bit | 0x4)), Some(surface), "{bit:#x}");
        }
    }

    #[test]
    fn selector_is_silent_without_a_hit_or_with_ambiguous_material() {
        assert_eq!(select(Floor { hit: false, ..floor(0x1_0000) }), None);
        assert_eq!(select(floor(0)), None);
        assert_eq!(select(floor(0x3_0000)), None, "two material bits fall through");
        assert_eq!(select(floor(0x80_0000)), None, "bits outside 0x7f0000 are not materials");
    }

    #[test]
    fn registered_aliases_resolve_to_distinct_cues_and_stock_falls_back() {
        let aliases = Aliases::parse(
            "init\n{\nclient\n{\naliascache footstep_wood1 sound/a/wood1.wav\n\
             aliascache footstep_wood2 sound/a/wood2.wav\nalias footstep_metal sound\\a\\metal.wav\n\
             alias footstep_rock sound/a/rock.wav // trailing\nalias footstep_wade sound/a/wade.wav\n\
             aliascache impact_playersplash sound/a/splash1.wav\n}\n}",
        );
        let resolved = [Surface::Wood, Surface::Metal, Surface::Rock, Surface::Wade]
            .map(|s| aliases.resolve(s, 0).unwrap().to_owned());
        assert_eq!(resolved, ["sound/a/wood1.wav", "sound/a/metal.wav", "sound/a/rock.wav", "sound/a/wade.wav"]);
        assert_eq!(aliases.resolve(Surface::Wood, 1), Some("sound/a/wood2.wav"));
        assert_eq!(aliases.resolve(Surface::Splash, 0), None, "unregistered branch stays silent");
        assert!(Aliases::parse("aliascache impact_playersplash sound/x.wav").is_empty());
    }

    #[test]
    fn fallback_never_sounds_while_a_run_clip_owns_the_feet() {
        // The controller can select a run clip without the run input.
        assert!(clip_owns_feet(Some(2), false));
        assert!(clip_owns_feet(Some(36), false));
        assert!(!clip_owns_feet(Some(1), true), "an authored walk clip is silent even if run is held");
        assert!(clip_owns_feet(None, true));
        assert!(!clip_owns_feet(None, false));
        let mut stride = Stride::default();
        let mut fallback = 0;
        for tick in 0..400 {
            let owned = clip_owns_feet(Some(if tick < 200 { 2 } else { 1 }), false);
            fallback += usize::from(stride.advance(8., !owned, false).is_some());
            if tick == 199 {
                assert_eq!(fallback, 0, "run clip ticks produced a fallback footstep");
            }
        }
        assert_eq!(fallback, 200 * 8 / 72, "walk fallback cadence");
    }

    #[test]
    fn stride_alternates_feet_and_resets_on_jumps_teleports_and_loss_of_ground() {
        let mut stride = Stride::default();
        let feet = (0..30).filter_map(|_| stride.advance(24., true, false)).collect::<Vec<_>>();
        assert_eq!(feet, [0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
        stride.advance(70., true, false);
        assert_eq!(stride.advance(70., true, false), None, "a teleport tick restarts the stride");
        stride.advance(60., true, true);
        assert_eq!(stride.advance(20., true, false), None, "a jump restarts the stride");
        stride.advance(60., true, false);
        assert_eq!(stride.advance(20., false, false), None);
        assert_eq!(stride.advance(20., true, false), None);
    }

    #[test]
    fn stock_alice_tiki_run_clips_own_footsteps_and_registers_no_surface_alias() {
        let Ok(base) = std::env::var("ALICE_BASE_DIR") else { return };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).unwrap();
        let text = String::from_utf8_lossy(&assets.read("models/alice.tik").unwrap()).into_owned();
        assert!(Aliases::parse(&text).is_empty(), "stock Alice registers a footstep_* alias");
        let model = crate::audio::events::Model::load(&mut assets, "models/alice.tik").unwrap();
        let span = crate::audio::events::Span {
            start: 0., end: 100., duration: 100., frame_time: 0.05, looping: false, entered: true,
        };
        for (index, clip) in crate::character::CLIPS.iter().enumerate() {
            let alias = crate::character::sound_alias(clip);
            let steps = model.between(alias, span).iter().filter(|c| c.path.contains("/footstep")).count();
            if run_clip(index) {
                assert!(steps >= 2, "{clip} should carry its own footsteps");
            } else if clip.starts_with("walk") {
                assert_eq!(steps, 0, "{clip} has TIKI footsteps; the fallback would double them");
            }
        }
    }
}
