//! Authored 3-D attenuation inputs and the port's provider-independent mix approximation.
use super::{finite, words};
use anyhow::Result;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Range {
    pub min: f32,
    pub max: f32,
}
impl Range {
    pub(super) fn from_min(min: f32) -> Self { Self { min, max: 64. * min } }
    // Nominal max clamps the distance supplied to the gain model. It is not a
    // proven hard mute or a reconstruction of any particular Miles provider.
    pub(super) fn gain(self, distance: f32) -> f32 {
        self.min / distance.clamp(self.min, self.max)
    }
}

#[derive(Clone, Copy)]
struct Sound {
    minimum: f32,
    volume: f32,
}
pub(super) struct Defaults {
    default: Sound,
    entries: BTreeMap<String, Sound>,
}
impl Default for Defaults {
    fn default() -> Self {
        Self { default: Sound { minimum: 160., volume: 1. }, entries: BTreeMap::new() }
    }
}
impl Defaults {
    pub(super) fn parse(text: &str) -> Result<Self> {
        let mut out = Self::default();
        let mut sound = None;
        for line in text.lines() {
            let tokens = words(line)?;
            let [key, value] = tokens.as_slice() else { continue; };
            match key.to_ascii_lowercase().as_str() {
                "defaultmindist" => out.default.minimum = finite(value)?.clamp(1., 16384.),
                "defaultvolume" => out.default.volume = finite(value)?.clamp(0., 1.),
                "sound" => sound = Some(value.replace('\\', "/").to_ascii_lowercase()),
                "mindist" | "volume" => if let Some(path) = &sound {
                    let spec = out.entries.entry(path.clone()).or_insert(out.default);
                    if key.eq_ignore_ascii_case("mindist") { spec.minimum = finite(value)?.clamp(1., 16384.); }
                    else { spec.volume = finite(value)?.clamp(0., 1.); }
                },
                _ => (),
            }
        }
        Ok(out)
    }
    pub(super) fn cue(&self, path: &str) -> (Range, f32) {
        let sound = self.entries.get(path).unwrap_or(&self.default);
        (Range::from_min(sound.minimum), sound.volume)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nominal_distances_use_per_sound_defaults_and_preserve_far_tail() {
        let spec = Defaults::parse("defaultmindist 160\ndefaultvolume 1\nsound sound/world/mover/spike.wav\nmindist 100").unwrap();
        let ordinary = spec.cue("other").0;
        assert_eq!(ordinary, Range { min: 160., max: 10240. });
        let spike = spec.cue("sound/world/mover/spike.wav").0;
        assert_eq!(spike, Range { min: 100., max: 6400. });
        assert_eq!(spike.gain(0.), 1.);
        assert_eq!(spike.gain(400.), 0.25);
        assert_eq!(spike.gain(8000.), 1. / 64.);
    }
}
