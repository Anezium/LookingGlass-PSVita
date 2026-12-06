//! Retail TIKI emitter orientation language (`DR-21`): the shader `spritegen`
//! modes plus the TIKI `align`/`angles`/`avelocity` keywords that orient a
//! sprite away from the plain camera-facing billboard.

use crate::assets::Assets;
use macroquad::prelude::*;
use std::collections::BTreeMap;
use std::rc::Rc;

/// How a sprite's plane is oriented in the world. The retail shader keyword is
/// `spritegen <mode>`; sprites without one keep the camera-facing default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SpriteOrientation {
    /// Camera-facing on all axes: the retail default and `spritegen parallel`.
    /// `spritegen parallel_upright` also reads as camera-facing here because
    /// the retail data never uses it.
    #[default]
    Billboard,
    /// `spritegen oriented`: the sprite keeps its spawn frame's axes instead of
    /// following the camera (grass sprigs stand on the authored plane).
    AxisAligned,
    /// `spritegen parallel_oriented`, or the TIKI `align` keyword: the sprite
    /// faces the camera around its own up axis, so falling blood drips stay
    /// aligned with their travel.
    VelocityAligned,
    /// An axis-aligned sprite whose spawn angles pitch it onto the horizontal
    /// plane (retail `angles 90 0 <yaw>`), like the mushroom steam disc.
    FlatOnPlane,
}

impl SpriteOrientation {
    /// Parse one retail `spritegen` word. Unknown words keep the billboard
    /// default, exactly as an unparsed keyword never changes a retail parse.
    fn parse(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            // `parallel_oriented` is camera-facing with entity roll in Q3/FAKK;
            // velocity alignment comes from the explicit TIKI `align` keyword.
            "parallel" | "parallel_upright" | "parallel_oriented" => Some(Self::Billboard),
            "oriented" => Some(Self::AxisAligned),
            _ => None,
        }
    }
    /// Resolve the shader mode against the emitter's parsed TIKI keywords:
    /// `align` velocity-aligns a billboard, and a fixed 90-degree pitch angle
    /// flattens an axis-aligned sprite onto the horizontal plane.
    pub(super) fn resolve(self, align: bool, pitch: Option<f32>) -> Self {
        match self {
            Self::Billboard if align => Self::VelocityAligned,
            Self::AxisAligned
                if pitch.is_some_and(|p| (p.rem_euclid(180.).abs() - 90.).abs() < 1e-3) =>
            {
                Self::FlatOnPlane
            }
            base => base,
        }
    }
}

thread_local! {
    static SPRITEGEN: std::cell::RefCell<Option<Rc<BTreeMap<String, SpriteOrientation>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Read every shader script's `spritegen` declarations once. Shader names are
/// single-token lines outside braces; the keyword is stage-independent.
fn read_spritegen(assets: &mut Assets) -> BTreeMap<String, SpriteOrientation> {
    let mut out = BTreeMap::new();
    let files = assets
        .names()
        .filter(|n| n.ends_with(".shader"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for name in files {
        let Ok(bytes) = assets.read(&name) else { continue };
        let mut shader = String::new();
        let mut depth = 0;
        for t in crate::materials::lines(&String::from_utf8_lossy(&bytes)) {
            match t[0].as_str() {
                "{" => depth += 1,
                "}" => depth -= 1,
                "spritegen" if depth >= 1 => {
                    if let Some(mode) = t.get(1).and_then(|w| SpriteOrientation::parse(w)) {
                        out.insert(shader.to_ascii_lowercase(), mode);
                    }
                }
                _ if depth == 0 && t.len() == 1 => shader.clone_from(&t[0]),
                _ => {}
            }
        }
    }
    out
}

/// The orientation of one sprite image, cached across loads like the shared
/// particle materials. A missing or unreadable shader keeps the default.
pub(crate) fn sprite_orientation(assets: &mut Assets, image: &str) -> SpriteOrientation {
    SPRITEGEN.with(|cache| {
        if let Some(map) = cache.borrow().as_ref() {
            return map.get(&image.to_ascii_lowercase()).copied().unwrap_or_default();
        }
        let map = Rc::new(read_spritegen(assets));
        let found = map.get(&image.to_ascii_lowercase()).copied().unwrap_or_default();
        *cache.borrow_mut() = Some(map);
        found
    })
}

/// The TIKI `angles`/`avelocity` keywords are authored in degrees per axis.
/// Composed in XYZ order around the emitter's spawn frame.
pub(crate) fn degrees_quat(angles: Vec3) -> Quat {
    Quat::from_euler(
        EulerRot::XYZ,
        angles.x.to_radians(),
        angles.y.to_radians(),
        angles.z.to_radians(),
    )
}

/// The sprite plane axes for one particle. Billboard keeps the port's existing
/// camera basis bit-for-bit; the other modes orient the sprite by its spawn
/// frame, its travel axis, or the horizontal plane.
pub(crate) fn sprite_axes(
    orientation: SpriteOrientation,
    camera: Vec3,
    position: Vec3,
    frame: Quat,
    travel: Vec3,
) -> (Vec3, Vec3) {
    let direction = (position - camera).normalize_or_zero();
    match orientation {
        SpriteOrientation::Billboard => {
            let right = direction.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
            (right, right.cross(direction).normalize_or_zero())
        }
        SpriteOrientation::AxisAligned => (frame * Vec3::X, frame * Vec3::Y),
        SpriteOrientation::VelocityAligned => {
            let axis = if travel.length_squared() > 1e-8 {
                travel.normalize()
            } else {
                frame * Vec3::Z
            };
            let to_camera = -direction;
            let right = axis.cross(to_camera).try_normalize().unwrap_or(Vec3::X);
            (right, to_camera.cross(right).normalize_or_zero())
        }
        SpriteOrientation::FlatOnPlane => {
            let right = (frame * Vec3::X)
                .with_z(0.)
                .try_normalize()
                .unwrap_or(Vec3::X);
            (right, Vec3::Z.cross(right))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spritegen_words_map_to_retail_modes() {
        assert_eq!(SpriteOrientation::parse("parallel"), Some(SpriteOrientation::Billboard));
        assert_eq!(
            SpriteOrientation::parse("parallel_upright"),
            Some(SpriteOrientation::Billboard)
        );
        assert_eq!(SpriteOrientation::parse("oriented"), Some(SpriteOrientation::AxisAligned));
        assert_eq!(
            SpriteOrientation::parse("parallel_oriented"),
            Some(SpriteOrientation::Billboard)
        );
        assert_eq!(SpriteOrientation::parse("unknown"), None);
    }

    #[test]
    fn resolve_applies_align_and_flat_pitch() {
        assert_eq!(
            SpriteOrientation::Billboard.resolve(true, None),
            SpriteOrientation::VelocityAligned
        );
        assert_eq!(
            SpriteOrientation::Billboard.resolve(false, None),
            SpriteOrientation::Billboard
        );
        assert_eq!(
            SpriteOrientation::AxisAligned.resolve(false, Some(90.)),
            SpriteOrientation::FlatOnPlane
        );
        assert_eq!(
            SpriteOrientation::AxisAligned.resolve(false, Some(-90.)),
            SpriteOrientation::FlatOnPlane
        );
        // A random or non-flat pitch stays axis aligned, and so does a range.
        assert_eq!(
            SpriteOrientation::AxisAligned.resolve(false, Some(0.)),
            SpriteOrientation::AxisAligned
        );
        assert_eq!(
            SpriteOrientation::AxisAligned.resolve(false, None),
            SpriteOrientation::AxisAligned
        );
        assert_eq!(
            SpriteOrientation::VelocityAligned.resolve(false, None),
            SpriteOrientation::VelocityAligned
        );
    }

    #[test]
    fn billboard_axes_match_the_legacy_camera_basis_exactly() {
        for (camera, position) in [
            (vec3(0., 0., 0.), vec3(10., 5., 2.)),
            (vec3(17., -23., 8.), vec3(0., 0., 0.)),
            (vec3(1., 2., 3.), vec3(1., 2., 3.)), // zero view direction
        ] {
            let direction = (position - camera).normalize_or_zero();
            let legacy_right = direction.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
            let legacy_up = legacy_right.cross(direction).normalize_or_zero();
            let (right, up) =
                sprite_axes(SpriteOrientation::Billboard, camera, position, Quat::IDENTITY, Vec3::ZERO);
            assert_eq!(right.to_array().map(f32::to_bits), legacy_right.to_array().map(f32::to_bits));
            assert_eq!(up.to_array().map(f32::to_bits), legacy_up.to_array().map(f32::to_bits));
        }
    }

    #[test]
    fn non_billboard_axes_orient_off_the_camera() {
        let (camera, position) = (vec3(20., 0., 0.), vec3(0., 0., 0.));
        let frame = Quat::from_euler(EulerRot::XYZ, 0., 0., 0.);
        // Axis aligned: the spawn frame fixes the plane.
        let (right, up) =
            sprite_axes(SpriteOrientation::AxisAligned, camera, position, frame, Vec3::ZERO);
        assert_eq!((right, up), (Vec3::X, Vec3::Y));
        let pitched = Quat::from_euler(EulerRot::XYZ, std::f32::consts::FRAC_PI_2, 0., 0.);
        let (_, up) = sprite_axes(
            SpriteOrientation::AxisAligned,
            camera,
            position,
            pitched,
            Vec3::ZERO,
        );
        assert!(up.z.abs() > 0.99, "a 90-degree pitch frame tips the sprite up");
        // Velocity aligned: the travel axis is the sprite's up axis.
        let (right, up) = sprite_axes(
            SpriteOrientation::VelocityAligned,
            camera,
            position,
            Quat::IDENTITY,
            -Vec3::Z,
        );
        assert!(up.dot(-Vec3::Z) > 0.99, "the sprite stays aligned with its travel");
        assert!(right.length() > 0.99 && (right.dot(up)).abs() < 1e-4);
        // Flat on plane: both axes lie in the horizontal plane.
        let (right, up) = sprite_axes(
            SpriteOrientation::FlatOnPlane,
            camera,
            position,
            degrees_quat(vec3(90., 0., 30.)),
            Vec3::ZERO,
        );
        assert!(right.z.abs() < 1e-5 && up.z.abs() < 1e-5, "flat axes must be horizontal");
        assert!(right.length() > 0.99 && (right.dot(up)).abs() < 1e-5);
        // Degenerate travel falls back to the frame's up axis.
        let (_, up) = sprite_axes(
            SpriteOrientation::VelocityAligned,
            camera,
            position,
            pitched,
            Vec3::ZERO,
        );
        assert!(up.dot(pitched * Vec3::Z) > 0.99);
    }
}
