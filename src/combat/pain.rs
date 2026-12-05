//! Full-pain flag for an accepted hit, independent of previous hit damage.
use macroquad::prelude::Vec3;

/// Uses a saved actor RNG. Heavy, zero and invalid hits do not draw.
pub(crate) fn roll(seed: &mut u32, damage: f32, threshold: f32) -> bool {
    if !damage.is_finite() || damage <= 0. {
        return false;
    }
    damage >= threshold || {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        sample((*seed >> 16) & 0x7fff) < damage / threshold
    }
}

fn sample(bits: u32) -> f32 {
    bits as f32 / 32768.
}

pub(crate) fn placement_seed(home: Vec3) -> u32 {
    home.x.to_bits().rotate_left(7)
        ^ home.y.to_bits().rotate_left(16)
        ^ home.z.to_bits().rotate_left(25)
        ^ 0x5041_494e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_is_certain_without_advancing_rng_and_half_threshold_is_probabilistic() {
        let mut seed = 0;
        assert!(roll(&mut seed, 25., 25.));
        assert!(!roll(&mut seed, 0., 25.));
        assert_eq!(seed, 0);
        let count = (0..4096).filter(|_| roll(&mut seed, 12.5, 25.)).count();
        assert!((1900..2200).contains(&count), "{count}");
        assert_eq!(sample(16384), 0.5);
    }
}
