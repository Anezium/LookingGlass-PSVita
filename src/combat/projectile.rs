use macroquad::prelude::*;

pub(crate) const ACID_SPLIT_AT: f32 = 0.65;
pub(crate) const ACID_FRAGMENT_MODEL: &str = "prj_centipede_fragment.tik";
pub(crate) const ACID_CARRIER_MODEL: &str = "prj_centipede_spit";

/// The carrier stays alive. Each child's position and direction use the
/// transverse rotation separately, rather than normalizing the offset.
pub(crate) fn acid_fragments(at: Vec3, velocity: Vec3, extent: f32) -> [(Vec3, Vec3); 6] {
    let axis = velocity.try_normalize().unwrap_or(Vec3::X);
    let side = axis.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
    let up = axis.cross(side);
    std::array::from_fn(|i| {
        let angle = i as f32 * std::f32::consts::TAU / 6.;
        let ring = side * angle.cos() + up * angle.sin();
        (at + ring * (2. * extent), (axis + ring * 0.25).normalize() * 450.)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acid_children_have_sixty_degree_offsets_and_a_separate_forward_launch() {
        let origin = vec3(3., -15., 4.);
        let parts = acid_fragments(origin, Vec3::Z * 550., 16.);
        for i in 0..6 {
            let (at, v) = parts[i];
            let dir = (at - origin) / 32.;
            let next = (parts[(i + 1) % 6].0 - origin) / 32.;
            assert!((dir.dot(next) - 0.5).abs() < 0.00001);
            assert!(dir.z.abs() < 0.00001);
            assert!((v.length() - 450.).abs() < 0.0001);
            assert!(v.normalize().abs_diff_eq((Vec3::Z + 0.25 * dir).normalize(), 0.00001));
        }
    }
}
