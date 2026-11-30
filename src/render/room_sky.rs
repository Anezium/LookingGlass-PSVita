//! Projection shared by the desktop and retained portal sky passes.
use glam::{Mat4, Vec2, Vec3};

pub(super) fn enabled() -> bool {
    #[cfg(feature = "vita_renderer")]
    {
        super::vita_renderer::config().sky_room_sky
    }
    #[cfg(not(feature = "vita_renderer"))]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| {
            std::fs::read("private/vita_renderer.json")
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|config| config.get("sky_room_sky")?.as_bool())
                .unwrap_or(false)
        })
    }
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
