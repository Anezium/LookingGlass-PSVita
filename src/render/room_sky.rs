//! Projection shared by the desktop and retained portal sky passes.
use glam::{Mat4, Vec2, Vec3};

/// DR-17: retail draws the sky room shaders, so the desktop build does too
/// unless `private/vita_renderer.json` sets `sky_room_sky` false. The Vita
/// renderer keeps its configured tier.
pub(super) fn enabled() -> bool {
    #[cfg(feature = "vita_renderer")]
    {
        super::vita_renderer::config().sky_room_sky
    }
    #[cfg(not(feature = "vita_renderer"))]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| host_enabled(std::fs::read("private/vita_renderer.json").ok().as_deref()))
    }
}

#[cfg_attr(feature = "vita_renderer", allow(dead_code))]
fn host_enabled(config: Option<&[u8]>) -> bool {
    config
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .and_then(|config| config.get("sky_room_sky")?.as_bool())
        .unwrap_or(true)
}

/// Use the sky camera's ray to sample the cloud shell. The camera sits on
/// a sphere of radius 4096, and the cloud layer is height units above it.
/// Without skyparms the shader stages keep the surface UVs.
pub(super) fn uv(direction: Vec3, surface_uv: Vec2, height: f32) -> Vec2 {
    const RADIUS: f32 = 4096.;
    if height <= 0. {
        return surface_uv;
    }
    let Some(ray) = direction.try_normalize() else {
        return surface_uv;
    };
    let vertical = ray.z * RADIUS;
    let distance = (vertical * vertical + height * (2. * RADIUS + height)).sqrt() - vertical;
    let hit = (ray * distance + Vec3::Z * RADIUS) / (RADIUS + height);
    Vec2::new(hit.x.clamp(-1., 1.).acos(), hit.y.clamp(-1., 1.).acos())
}

/// Preserve screen coordinates and place the sky behind all room geometry by
/// setting clip z to clip w. Stages using equal depth meet the same far plane.
pub(super) fn far_projection(mut view: Mat4) -> Mat4 {
    view.x_axis.z = view.x_axis.w;
    view.y_axis.z = view.y_axis.w;
    view.z_axis.z = view.z_axis.w;
    view.w_axis.z = view.w_axis.w;
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec4;

    #[test]
    fn host_room_sky_is_on_unless_the_private_config_turns_it_off() {
        assert!(host_enabled(None));
        assert!(host_enabled(Some(b"{}")));
        assert!(host_enabled(Some(b"not json")));
        assert!(host_enabled(Some(br#"{"sky_room_sky": true}"#)));
        assert!(!host_enabled(Some(br#"{"sky_room_sky": false}"#)));
    }

    #[test]
    fn uv_keeps_the_surface_uv_without_a_cloud_height() {
        let surface = Vec2::new(0.25, 0.75);
        for height in [0., -512.] {
            assert_eq!(uv(Vec3::new(0.3, -0.4, 1.), surface, height), surface);
        }
    }

    #[test]
    fn uv_keeps_the_surface_uv_for_a_zero_direction() {
        let surface = Vec2::new(0.25, 0.75);
        assert_eq!(uv(Vec3::ZERO, surface, 512.), surface);
    }

    #[test]
    fn uv_of_a_straight_up_ray_hits_the_shell_top() {
        let top = uv(Vec3::Z, Vec2::ZERO, 512.);
        let half_pi = std::f32::consts::FRAC_PI_2;
        assert!((top.x - half_pi).abs() < 1e-6, "{top:?}");
        assert!((top.y - half_pi).abs() < 1e-6, "{top:?}");
    }

    #[test]
    fn far_projection_pins_every_point_to_the_far_plane() {
        let view = Mat4::from_cols(
            Vec4::new(0.5, 0.1, 0.2, 1.),
            Vec4::new(-0.2, 0.9, 0.3, 2.),
            Vec4::new(0., 0.4, -0.8, 3.),
            Vec4::new(1., -2., 0.5, 4.),
        );
        let projected = far_projection(view);
        assert_eq!(projected.x_axis.z, view.x_axis.w);
        assert_eq!(projected.y_axis.z, view.y_axis.w);
        assert_eq!(projected.z_axis.z, view.z_axis.w);
        assert_eq!(projected.w_axis.z, view.w_axis.w);
        for point in [
            Vec4::new(1., 0., 0., 1.),
            Vec4::new(-3., 2., 5., 1.),
            Vec4::new(0.25, -0.5, 8., 1.),
            Vec4::new(0., 0., -1., 0.5),
        ] {
            let clip = projected * point;
            let plain = view * point;
            assert_eq!(clip.z, clip.w, "{point:?}");
            assert_eq!(clip.x, plain.x, "{point:?}");
            assert_eq!(clip.y, plain.y, "{point:?}");
            assert_eq!(clip.w, plain.w, "{point:?}");
        }
    }
}
