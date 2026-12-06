//! Retail particle population rules (`DR-20`): the cgame's per-spawn model-size
//! distance test (cgame `0x30015eb2`-`0x30015f8f`) and `cg_effectdetail` burst
//! scaling (cgame `0x30015534`-`0x30015565`).

/// `cg_particledistanceratio` default: a spawn is released once the view
/// distance exceeds this multiple of the particle's model size.
pub(crate) const DISTANCE_RATIO: f32 = 150.;
/// `cg_effectdetail` default: full authored burst counts.
pub(crate) const EFFECT_DETAIL: f32 = 1.;

/// The retail per-spawn test: release (skip) the spawn invocation when the view
/// distance over the particle's model size exceeds the ratio. A zero ratio
/// disables the test, and a zero model size never thins.
pub(crate) fn distance_thinned(view_distance: f32, model_size: f32, distance_ratio: f32) -> bool {
    distance_ratio > 0. && model_size > 0. && view_distance / model_size > distance_ratio
}

/// The retail burst conversion: multi-particle spawn counts are scaled by
/// `cg_effectdetail` with a floor of one after the conversion. A singleton
/// spawn is never thinned.
pub(crate) fn spawn_count(count: u32, effect_detail: f32) -> u32 {
    if count <= 1 {
        count
    } else {
        let scaled = (count as f32) * effect_detail.max(0.);
        (scaled as u32).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_model_sizes_at_equal_distance_thin_only_the_small_model() {
        let (view_distance, ratio) = (1500., DISTANCE_RATIO);
        let small = 5.; // 1500 / 5 = 300 > 150
        let large = 15.; // 1500 / 15 = 100 <= 150
        assert!(distance_thinned(view_distance, small, ratio));
        assert!(!distance_thinned(view_distance, large, ratio));
    }

    #[test]
    fn exact_threshold_passes_and_just_over_thins() {
        let (model_size, ratio) = (10., DISTANCE_RATIO);
        let exact = model_size * ratio;
        assert!(!distance_thinned(exact, model_size, ratio), "equality must not thin");
        let just_over = f32::from_bits(exact.to_bits() + 1);
        assert!(just_over > exact);
        assert!(distance_thinned(just_over, model_size, ratio));
    }

    #[test]
    fn zero_ratio_or_zero_model_size_is_exempt() {
        assert!(!distance_thinned(1e9, 10., 0.));
        assert!(!distance_thinned(1e9, 0., DISTANCE_RATIO));
        assert!(!distance_thinned(0., 10., DISTANCE_RATIO));
    }

    #[test]
    fn singleton_counts_are_never_thinned_by_effect_detail() {
        for detail in [0., 0.25, 1., 4.] {
            assert_eq!(spawn_count(1, detail), 1);
            assert_eq!(spawn_count(0, detail), 0);
        }
    }

    #[test]
    fn effect_detail_scales_multi_particle_counts_with_a_floor_of_one() {
        assert_eq!(spawn_count(10, 1.), 10);
        assert_eq!(spawn_count(10, 0.5), 5);
        assert_eq!(spawn_count(10, 0.), 1);
        assert_eq!(spawn_count(3, 0.1), 1);
        // The conversion truncates, like the retail integer store.
        assert_eq!(spawn_count(7, 0.5), 3);
        assert_eq!(spawn_count(u32::MAX, 1.), u32::MAX);
    }

    #[test]
    fn retail_defaults_keep_authored_population() {
        assert_eq!(spawn_count(30, EFFECT_DETAIL), 30);
        assert!(!distance_thinned(1499., 10., DISTANCE_RATIO));
        assert!(distance_thinned(1501., 10., DISTANCE_RATIO));
    }
}
