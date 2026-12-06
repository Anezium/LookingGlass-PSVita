//! Retail TIKI emitter orientation language (`DR-21`): the shader `spritegen`
//! modes plus the TIKI `align`/`angles`/`avelocity` keywords that orient a
//! sprite away from the plain camera-facing billboard.

use crate::assets::Assets;
use macroquad::prelude::*;
use std::collections::BTreeMap;
use std::rc::Rc;

/// How a sprite's plane is oriented in the world: the retail shader keyword
/// `spritegen <mode>` (alice `0x484a90`), drawn by the sprite surface build
/// (alice `0x4a9770`). Sprites without one are `parallel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SpriteOrientation {
    /// `spritegen parallel` (type 0), the default: the view's own right and up
    /// axes, so the sprite stays parallel to the screen. The TIKI `align`
    /// keyword changes nothing here.
    #[default]
    Billboard,
    /// `spritegen parallel_oriented` (type 1): the view axes with the left axis
    /// not negated, turned by the entity roll `atan2(axis1.z, axis1.y)`. The
    /// flag is the TIKI `align`, which rebuilds the entity angles from the
    /// velocity with roll 0.
    ParallelOriented(bool),
    /// `spritegen oriented` (type 2): entity axes 1 and 2, the plane facing
    /// along the entity forward. The flag is the TIKI `align`.
    AxisAligned(bool),
    /// `spritegen parallel_upright` (type 3): world up, turned only about Z,
    /// and skipped when the view looks almost straight up or down.
    Upright,
}

/// `|forward.z|` above which a `parallel_upright` sprite is not drawn.
pub(crate) const UPRIGHT_LIMIT: f32 = 0.999_848;

impl SpriteOrientation {
    /// Parse one retail `spritegen` word. Unknown words keep the default, exactly
    /// as an unparsed keyword never changes a retail parse.
    fn parse(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "parallel" => Some(Self::Billboard),
            "parallel_oriented" => Some(Self::ParallelOriented(false)),
            "oriented" => Some(Self::AxisAligned(false)),
            "parallel_upright" => Some(Self::Upright),
            _ => None,
        }
    }
    /// Apply the emitter's TIKI `align`. Retail `align` only rewrites the
    /// tempmodel angles (`toAngles(velocity)`, roll 0), so it reaches the two
    /// modes that read those angles and never turns a parallel sprite into a
    /// velocity streak.
    pub(super) fn resolve(self, align: bool) -> Self {
        match self {
            Self::ParallelOriented(_) => Self::ParallelOriented(align),
            Self::AxisAligned(_) => Self::AxisAligned(align),
            base => base,
        }
    }
}

/// One shader's sprite declarations: the `spritegen` mode and `spritescale`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Spritegen {
    pub orientation: SpriteOrientation,
    pub scale: f32,
}
impl Default for Spritegen {
    fn default() -> Self {
        Self { orientation: SpriteOrientation::default(), scale: 1. }
    }
}

thread_local! {
    static SPRITEGEN: std::cell::RefCell<Option<Rc<BTreeMap<String, Spritegen>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Read every shader script's `spritegen` and `spritescale` declarations once.
/// Shader names are single-token lines outside braces; the keywords are
/// stage-independent. Each `spritegen` resets `spritescale` to 1 (alice
/// `0x484a90`). No stock shader sets `spritescale`.
fn read_spritegen(assets: &mut Assets) -> BTreeMap<String, Spritegen> {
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
                        out.insert(shader.to_ascii_lowercase(), Spritegen { orientation: mode, scale: 1. });
                    }
                }
                "spritescale" if depth >= 1 => {
                    if let Some(scale) = t.get(1).and_then(|w| w.parse::<f32>().ok()) {
                        out.entry(shader.to_ascii_lowercase()).or_insert_with(Spritegen::default).scale = scale;
                    }
                }
                _ if depth == 0 && t.len() == 1 => shader.clone_from(&t[0]),
                _ => {}
            }
        }
    }
    out
}

/// The sprite declarations of one image, cached across loads like the shared
/// particle materials. A missing or unreadable shader keeps the defaults.
pub(crate) fn spritegen(assets: &mut Assets, image: &str) -> Spritegen {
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
/// The orientation of one sprite image.
#[cfg(test)]
pub(crate) fn sprite_orientation(assets: &mut Assets, image: &str) -> SpriteOrientation {
    spritegen(assets, image).orientation
}

/// `R_ModelRadius` of a sprite (alice `0x481d80`): `0.5 * max(w, h) * spritescale`,
/// with `w` and `h` the image size in pixels and no tempmodel or parent scale.
/// The spawn thinning divides the view distance by it.
pub(crate) fn sprite_model_radius(width: f32, height: f32, spritescale: f32) -> f32 {
    0.5 * width.max(height) * spritescale
}

/// The TIKI `angles`/`avelocity` keywords, `(pitch, yaw, roll)` in degrees, as
/// the cgame AnglesToAxis (`0x3002a090`, Q3 AngleVectors) builds them: yaw about
/// Z, then pitch about Y (positive pitches the forward axis down), then roll
/// about X. The frame maps local X, Y, Z to retail axis 0 (forward), axis 1
/// (left) and axis 2 (up).
pub(crate) fn degrees_quat(angles: Vec3) -> Quat {
    Quat::from_euler(
        EulerRot::ZYX,
        angles.y.to_radians(),
        angles.x.to_radians(),
        angles.z.to_radians(),
    )
}

/// The cgame `toAngles` (`0x30008aa0`) that `align` writes, as a frame: forward
/// along `v`, roll 0. `None` for a zero vector.
fn travel_frame(v: Vec3) -> Option<Quat> {
    if v.length_squared() <= 1e-8 {
        return None;
    }
    let yaw = v.y.atan2(v.x);
    let pitch = -v.z.atan2(v.x.hypot(v.y));
    Some(Quat::from_euler(EulerRot::ZYX, yaw, pitch, 0.))
}

/// The two drawn axes of one sprite, the particle roll already applied, or
/// `None` when retail skips the sprite. `view` is the view basis `(right, up)`
/// the caller derives from its view direction; the quad spans
/// `position -/+ x * radius -/+ y * radius` with texture (0, 0) at `-x + y`.
///
/// - Parallel: the view axes, turned by the particle roll. The roll is the
///   port's `randomroll`; retail 3.4 shows no roll on type 0 (see the G0.3 report).
/// - Parallel oriented: left `viewaxis[1]` (the negated right) and up, turned
///   by the entity roll `atan2(axis1.z, axis1.y)` of the frame with the particle
///   roll, or of the travel frame under `align`.
/// - Oriented: entity axes 1 and 2 of the frame with the particle roll, or of the
///   travel frame under `align`.
/// - Upright: world up and the horizontal right `normalize(fwd.y, -fwd.x, 0)`;
///   skipped when `|fwd.z| > 0.999848`.
pub(crate) fn sprite_axes(
    orientation: SpriteOrientation,
    (right, up): (Vec3, Vec3),
    frame: Quat,
    travel: Vec3,
    roll: f32,
) -> Option<(Vec3, Vec3)> {
    let entity = |align: bool| match align.then(|| travel_frame(travel)).flatten() {
        Some(aligned) => aligned,
        None if align => frame,
        None => frame * Quat::from_rotation_x(roll),
    };
    match orientation {
        SpriteOrientation::Billboard => Some((
            right * roll.cos() + up * roll.sin(),
            -right * roll.sin() + up * roll.cos(),
        )),
        SpriteOrientation::ParallelOriented(align) => {
            let axis1 = entity(align) * Vec3::Y;
            let th = axis1.z.atan2(axis1.y);
            let left = -right;
            Some((left * th.cos() + up * th.sin(), up * th.cos() - left * th.sin()))
        }
        SpriteOrientation::AxisAligned(align) => {
            let e = entity(align);
            Some((e * Vec3::Y, e * Vec3::Z))
        }
        SpriteOrientation::Upright => {
            let forward = up.cross(right);
            if forward.z.abs() > UPRIGHT_LIMIT {
                return None;
            }
            let side = vec3(forward.y, -forward.x, 0.).try_normalize()?;
            Some((side, Vec3::Z))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    #[test]
    fn spritegen_words_map_to_retail_modes() {
        assert_eq!(SpriteOrientation::parse("parallel"), Some(SpriteOrientation::Billboard));
        assert_eq!(SpriteOrientation::parse("parallel_upright"), Some(SpriteOrientation::Upright));
        assert_eq!(SpriteOrientation::parse("oriented"), Some(SpriteOrientation::AxisAligned(false)));
        assert_eq!(
            SpriteOrientation::parse("parallel_oriented"),
            Some(SpriteOrientation::ParallelOriented(false))
        );
        assert_eq!(SpriteOrientation::parse("unknown"), None);
        assert_eq!(sprite_model_radius(64., 32., 1.), 32.);
        assert_eq!(sprite_model_radius(16., 32., 2.), 32.);
    }

    #[test]
    fn align_reaches_only_the_modes_that_read_the_entity_angles() {
        assert_eq!(SpriteOrientation::Billboard.resolve(true), SpriteOrientation::Billboard);
        assert_eq!(SpriteOrientation::Upright.resolve(true), SpriteOrientation::Upright);
        assert_eq!(
            SpriteOrientation::ParallelOriented(false).resolve(true),
            SpriteOrientation::ParallelOriented(true)
        );
        assert_eq!(
            SpriteOrientation::AxisAligned(true).resolve(false),
            SpriteOrientation::AxisAligned(false)
        );
    }

    #[test]
    fn degrees_quat_is_the_cgame_angles_to_axis() {
        // Pitch 90 points the forward axis down; yaw 90 turns it to +Y; roll 90
        // lifts the left axis to +Z.
        assert!(close(degrees_quat(vec3(90., 0., 0.)) * Vec3::X, Vec3::NEG_Z));
        assert!(close(degrees_quat(vec3(0., 90., 0.)) * Vec3::X, Vec3::Y));
        assert!(close(degrees_quat(vec3(0., 0., 90.)) * Vec3::Y, Vec3::Z));
        // Q3 AngleVectors for (30, 60, 0): forward (cp cy, cp sy, -sp).
        let (sp, cp) = 30_f32.to_radians().sin_cos();
        let (sy, cy) = 60_f32.to_radians().sin_cos();
        assert!(close(degrees_quat(vec3(30., 60., 0.)) * Vec3::X, vec3(cp * cy, cp * sy, -sp)));
        // `toAngles` of a velocity gives a frame whose forward is that velocity.
        let v = vec3(3., -4., 5.);
        assert!(close(travel_frame(v).unwrap() * Vec3::X, v.normalize()));
        assert!(travel_frame(Vec3::ZERO).is_none());
    }

    #[test]
    fn billboard_axes_match_the_legacy_camera_basis_exactly() {
        for (direction, roll) in [
            (vec3(10., 5., 2.).normalize(), 0.),
            (vec3(-17., 23., -8.).normalize(), 1.3),
            (Vec3::ZERO, 0.4), // zero view direction
        ] {
            let right = direction.cross(Vec3::Z).try_normalize().unwrap_or(Vec3::X);
            let up = right.cross(direction).normalize_or_zero();
            let legacy_x = right * f32::cos(roll) + up * f32::sin(roll);
            let legacy_y = -right * f32::sin(roll) + up * f32::cos(roll);
            let (x, y) = sprite_axes(SpriteOrientation::Billboard, (right, up), Quat::IDENTITY, Vec3::X, roll)
                .unwrap();
            assert_eq!(x.to_array().map(f32::to_bits), legacy_x.to_array().map(f32::to_bits));
            assert_eq!(y.to_array().map(f32::to_bits), legacy_y.to_array().map(f32::to_bits));
        }
    }

    #[test]
    fn retail_sprite_modes_build_the_retail_axes() {
        // A view looking along +X: right -Y, up +Z.
        let view = (Vec3::NEG_Y, Vec3::Z);
        // Parallel oriented without roll is the view basis with left not negated.
        let (x, y) = sprite_axes(SpriteOrientation::ParallelOriented(false), view, Quat::IDENTITY, Vec3::ZERO, 0.)
            .unwrap();
        assert!(close(x, Vec3::Y) && close(y, Vec3::Z));
        // An entity roll of 90 degrees turns it a quarter: th = atan2(1, 0).
        let (x, y) = sprite_axes(SpriteOrientation::ParallelOriented(false), view, Quat::IDENTITY, Vec3::ZERO,
            std::f32::consts::FRAC_PI_2).unwrap();
        assert!(close(x, Vec3::Z) && close(y, Vec3::NEG_Y), "{x} {y}");
        // Under `align` the roll is reset and the yaw of the travel decides:
        // a travel towards -X gives axis 1 = (0, -1, 0), th = pi.
        let (x, _) = sprite_axes(SpriteOrientation::ParallelOriented(true), view, Quat::IDENTITY, Vec3::NEG_X,
            std::f32::consts::FRAC_PI_2).unwrap();
        assert!(close(x, Vec3::NEG_Y), "{x}");
        // Oriented spans entity axes 1 and 2 of the frame and its roll.
        let frame = degrees_quat(vec3(0., 90., 0.));
        let (x, y) = sprite_axes(SpriteOrientation::AxisAligned(false), view, frame, Vec3::ZERO, 0.).unwrap();
        assert!(close(x, Vec3::NEG_X) && close(y, Vec3::Z), "{x} {y}");
        let (x, y) = sprite_axes(SpriteOrientation::AxisAligned(false), view, Quat::IDENTITY, Vec3::ZERO,
            std::f32::consts::FRAC_PI_2).unwrap();
        assert!(close(x, Vec3::Z) && close(y, Vec3::NEG_Y), "{x} {y}");
        // Oriented with `align`: the plane faces along the travel.
        let (x, y) = sprite_axes(SpriteOrientation::AxisAligned(true), view, Quat::IDENTITY, Vec3::NEG_Z, 1.)
            .unwrap();
        assert!(x.dot(Vec3::Z).abs() < 1e-5 && y.dot(Vec3::Z).abs() < 1e-5, "{x} {y}");
        // Upright keeps world up and the horizontal right of the view.
        let pitched = (Vec3::NEG_Y, vec3(0.5, 0., 3_f32.sqrt() / 2.));
        let (x, y) = sprite_axes(SpriteOrientation::Upright, pitched, Quat::IDENTITY, Vec3::ZERO, 2.).unwrap();
        assert!(close(x, Vec3::NEG_Y) && y == Vec3::Z, "{x} {y}");
        // ... and is skipped looking almost straight down.
        let (right, forward) = (Vec3::NEG_Y, vec3(0.01, 0., -1.).normalize());
        let down = (right, right.cross(forward));
        assert!(forward.z.abs() > UPRIGHT_LIMIT);
        assert_eq!(sprite_axes(SpriteOrientation::Upright, down, Quat::IDENTITY, Vec3::ZERO, 0.), None);
    }
}
