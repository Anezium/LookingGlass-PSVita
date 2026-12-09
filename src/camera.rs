//! Responsive orbit with collision-safe retraction and a damped return from obstacles.
use crate::collision::World;
use macroquad::prelude::*;

mod handoff;
mod original;
pub(crate) mod quake;
pub(crate) mod scene;
pub use handoff::Handoff;

const HALF: Vec3 = Vec3::splat(4.);
const FOLLOW_HALF: Vec3 = Vec3::splat(5.);
const CAMERA_HEIGHT: f32 = 16.;
const VERTICAL_DISPLACEMENT: f32 = 16.;
pub(crate) const DEFAULT_DISTANCE: f32 = 128.;

pub(crate) fn gameplay_up(eye: Vec3, target: Vec3, yaw: f32) -> Vec3 {
    let dir = (target - eye).normalize_or_zero();
    if dir.z.abs() < 0.9999 { Vec3::Z }
    else { vec3(-yaw.cos(), -yaw.sin(), 0.) * dir.z.signum() }
}

/// Use the same projection aspect to derive and reconstruct the lens axes.
pub(crate) fn viewport_aspect(aspect: f32) -> f32 {
    if aspect.is_finite() && aspect > 0. { aspect.clamp(0.1, 10.) } else { 4. / 3. }
}

/// cgame `0x30026710`: vertical FOV from horizontal FOV and the aspect.
pub(crate) fn horizontal_to_fovy(horizontal_degrees: f32, aspect: f32) -> f32 {
    2. * ((horizontal_degrees.to_radians() * 0.5).tan() / viewport_aspect(aspect)).atan()
}

/// The unwarped gameplay lens: 90 degrees horizontal, vertical from the aspect.
pub(crate) fn gameplay_fovy(aspect: f32) -> f32 {
    horizontal_to_fovy(90., aspect)
}

/// The one view wave cgame `0x30026710–0x3002683C` applies after it has
/// derived the vertical FOV from the unwarped horizontal FOV and the aspect.
/// Drugview (player state bit `0x8000`) takes precedence over liquid at the
/// camera point (contents mask `0x38`); never both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LensWave {
    None,
    /// `+sin(2π·0.4·t)` degrees horizontal, `−sin(2π·0.4·t)` vertical.
    Water,
    /// `+18·sin(2π·0.23·t)` degrees horizontal, `−21·sin(π·0.23·t)` vertical.
    Drug,
}

impl LensWave {
    pub(crate) fn select(drugview: bool, camera_in_liquid: bool) -> Self {
        if drugview {
            Self::Drug
        } else if camera_in_liquid {
            Self::Water
        } else {
            Self::None
        }
    }

    /// Horizontal and vertical offsets in degrees at game time `t` seconds.
    fn offsets(self, t: f32) -> (f32, f32) {
        use std::f32::consts::TAU;
        match self {
            Self::None => (0., 0.),
            Self::Water => {
                let s = (TAU * 0.4 * t).sin();
                (s, -s)
            }
            Self::Drug => {
                let a = TAU * 0.23 * t;
                (18. * a.sin(), -21. * (a * 0.5).sin())
            }
        }
    }

    /// Both lens axes in radians. `fovy` is the unwarped vertical FOV and
    /// `aspect` the viewport's; the horizontal base comes from the two of them.
    pub(crate) fn axes(self, fovy: f32, aspect: f32, t: f32) -> (f32, f32) {
        let (dh, dv) = self.offsets(t);
        let horizontal = 2. * ((fovy * 0.5).tan() * viewport_aspect(aspect)).atan();
        (
            (horizontal + dh.to_radians()).clamp(0.01, 3.13),
            (fovy + dv.to_radians()).clamp(0.01, 3.13),
        )
    }

    /// Apply the wave to a camera holding the unwarped lens. A projection
    /// aspect carries the two independent axes.
    pub(crate) fn warp(self, camera: &mut Camera3D, t: f32) {
        let aspect = viewport_aspect(camera.aspect.unwrap_or_else(|| screen_width() / screen_height()));
        if self == Self::None {
            camera.aspect = Some(aspect);
            return;
        }
        let (x, y) = self.axes(camera.fovy, aspect, t);
        camera.fovy = y;
        camera.aspect = Some((x * 0.5).tan() / (y * 0.5).tan());
    }
}

const RELEASE_DELAY: f32 = 0.12;

#[derive(Default)]
pub struct Follow {
    original: bool,
    previous_feet: Option<Vec3>,
    previous_eye: Option<Vec3>,
    arm: f32,
    release: f32,
    visible: bool,
    solved: bool,
    #[cfg(not(target_os = "vita"))]
    last: Solve,
}

/// `camera_start_visible`: the first solve after `reset()` uses the lower visibility threshold.
fn start_visible() -> bool {
    #[cfg(feature = "vita_renderer")]
    {
        crate::render::vita_renderer::config().camera_start_visible
    }
    #[cfg(not(feature = "vita_renderer"))]
    {
        false
    }
}

/// The last arm solve, kept for host diagnostics.
#[cfg(not(target_os = "vita"))]
#[derive(Clone, Copy, Default, Debug)]
pub struct Solve {
    pub length: f32,
    pub limit: f32,
    pub normal: Vec3,
    pub start_solid: bool,
}

impl Follow {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn select_original(&mut self, original: bool) {
        if self.original != original {
            self.reset();
            self.original = original;
        }
    }

    pub fn update(
        &mut self,
        world: &World,
        feet: Vec3,
        direction: Vec3,
        distance: f32,
        dt: f32,
    ) -> (Vec3, Vec3, bool) {
        let dt = dt.clamp(0., 0.05);
        let fresh = self
            .previous_feet
            .is_none_or(|last| last.distance(feet) > 128.);
        self.previous_feet = Some(feet);
        let base = feet + Vec3::Z * crate::movement::STANDING_EYE_HEIGHT;
        let pivot = base + Vec3::Z * CAMERA_HEIGHT;
        let offset = -direction * distance.clamp(0., 1024.) + Vec3::Z * VERTICAL_DISPLACEMENT;
        let lower = feet + Vec3::Z * CAMERA_HEIGHT;
        let view_contents = world.liquid_at(base);
        let sweep = |from, to, half| world.follow_camera_sweep(from, to, half, view_contents);
        // Keep the eye-based pivot if clear. A low ceiling can obstruct it
        // without obstructing the body; a buried lower reference can still
        // have clear air above. A retry or warp reseeds the arm length.
        let reference = [pivot, lower, lower + Vec3::Z * 128.].into_iter()
            .find(|&at| !sweep(at, at, FOLLOW_HALF).start_solid);
        let Some(target) = reference else {
            let last = (!fresh).then_some(self.previous_eye).flatten()
                .filter(|&eye| !sweep(eye, eye, FOLLOW_HALF).start_solid);
            // Last resort: a collapsed, hidden point view. Do not retain an
            // unchecked old eye across a warp or newly occupied position.
            let eye = last.unwrap_or(lower);
            self.arm = 0.;
            self.visible = false;
            self.previous_eye = last;
            return (eye, eye + direction, false);
        };
        let desired = target + offset;
        let hull = sweep(target, desired, FOLLOW_HALF);
        let hit = if !hull.start_solid && hull.fraction >= 1. {
            hull
        } else {
            let point = sweep(target, desired, Vec3::ZERO);
            if point.fraction < hull.fraction { point } else { hull }
        };
        let length = offset.length();
        let limit = length * if hit.start_solid { 0. } else { hit.fraction };
        #[cfg(not(target_os = "vita"))]
        {
            self.last = Solve { length, limit, normal: hit.normal, start_solid: hit.start_solid };
        }
        // Inward motion always honors the hard clip. Outward motion uses the
        // ordinary cgame candidate weight, with no rail-specific release delay.
        if fresh || self.previous_eye.is_none() || limit <= self.arm {
            self.arm = limit;
        } else {
            self.arm += (limit - self.arm) * (6. * dt).clamp(0., 1.);
        }
        let eye = target + offset * (self.arm / length.max(0.001));
        self.previous_eye = Some(eye);
        self.finish_solve(eye, target, offset)
    }

    /// Preserve the rail camera's framing, but keep its arm out of tunnel walls.
    pub fn rail(
        &mut self,
        world: &World,
        camera: crate::cinematic::Camera,
        ahead: &[crate::cinematic::Camera],
        dt: f32,
    ) -> crate::cinematic::Camera {
        let fresh = self
            .previous_feet
            .is_none_or(|p| p.distance(camera.target) > 128.);
        self.previous_feet = Some(camera.target);
        let length = camera.eye.distance(camera.target);
        let anticipated = ahead.iter().fold(length, |limit, next| {
            let hit = world.camera_sweep(next.target, next.eye, HALF);
            // An embedded future anchor cannot supply a useful arm constraint.
            if hit.start_solid {
                limit
            } else {
                limit.min(length * hit.fraction)
            }
        });
        let (eye, target, _) = self.resolve(
            world,
            camera.target,
            camera.eye - camera.target,
            dt.clamp(0., 0.05),
            fresh,
            anticipated,
            HALF,
        );
        crate::cinematic::Camera::look(eye, target)
    }

    fn resolve(
        &mut self,
        world: &World,
        target: Vec3,
        offset: Vec3,
        dt: f32,
        fresh: bool,
        anticipated: f32,
        half: Vec3,
    ) -> (Vec3, Vec3, bool) {
        let length = offset.length();
        let hit = world.camera_sweep(target, target + offset, half);
        let limit = length * if hit.start_solid { 0. } else { hit.fraction };
        #[cfg(not(target_os = "vita"))]
        {
            self.last = Solve {
                length,
                limit,
                normal: hit.normal,
                start_solid: hit.start_solid,
            };
        }
        let preferred = limit.min(anticipated);
        if fresh {
            self.arm = preferred;
            self.release = if limit < length { RELEASE_DELAY } else { 0. };
        } else if limit < self.arm || (limit < length && limit <= self.arm + 0.01) {
            // Safety wins over smoothing when a wall or moving object closes in.
            self.arm = limit;
            self.release = RELEASE_DELAY;
        } else if preferred < self.arm {
            // The known rail route gives time to ease inward before the hard stop.
            self.arm += (preferred - self.arm) * (1. - (-12. * dt).exp());
            self.release = RELEASE_DELAY;
        } else {
            let ease_dt = (dt - self.release).max(0.);
            self.release = (self.release - dt).max(0.);
            self.arm += (preferred - self.arm) * (1. - (-8. * ease_dt).exp());
        }
        let eye = target + offset * (self.arm / length.max(0.001));
        self.finish_solve(eye, target, offset)
    }

    fn finish_solve(&mut self, eye: Vec3, target: Vec3, offset: Vec3) -> (Vec3, Vec3, bool) {
        let first = !std::mem::replace(&mut self.solved, true);
        // Hysteresis avoids flickering Alice on/off as the camera grazes an edge.
        self.visible = self.arm
            > if self.visible || (first && start_visible()) {
                30.
            } else {
                42.
            };
        let look_at = if self.arm < 0.1 {
            eye - offset.normalize_or_zero()
        } else {
            target
        };
        (eye, look_at, self.visible)
    }
}

#[cfg(not(target_os = "vita"))]
impl Follow {
    pub fn arm(&self) -> f32 {
        self.arm
    }
    pub fn last_solve(&self) -> Solve {
        self.last
    }
}

/// Diagnostic camera log, silent unless `LOOKING_GLASS_CAMERA_LOG` is set.
/// One `[lg/camera]` line per gameplay step; it never changes the camera.
#[cfg(not(target_os = "vita"))]
pub fn log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LOOKING_GLASS_CAMERA_LOG").is_some())
}

#[cfg(not(target_os = "vita"))]
#[allow(clippy::too_many_arguments)]
pub fn log_step(
    map: &str,
    follow: &Follow,
    feet: Vec3,
    direction: Vec3,
    eye: Vec3,
    target: Vec3,
    gameplay_alice: bool,
    show_alice: bool,
    c4: &scene::Scene,
) {
    static STEP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let step = STEP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let s = follow.last;
    let v = |v: Vec3| format!("{:.3},{:.3},{:.3}", v.x, v.y, v.z);
    let [r, g, b, a] = c4.fade;
    println!(
        "[lg/camera] step={step} map={map} feet={} dir={} eye={} target={} arm={:.3} length={:.3} limit={:.3} normal={} start_solid={} gameplay_alice={gameplay_alice} show_alice={show_alice} scripted={} letterbox={:.4} lens={:?} fade={r:.3},{g:.3},{b:.3},{a:.3} shake={} cut_epoch={}",
        v(feet), v(direction), v(eye), v(target), follow.arm, s.length, s.limit, v(s.normal), s.start_solid,
        c4.scripted(), c4.letterbox.fraction(), c4.lens, v(Vec3::from_array(c4.shake)), c4.cut_epoch
    );
}

/// Host diagnostic (`--camera-entry-probe MAP [--entry NAME]`): solve the follow camera at the
/// map entrance for 60 steps at the spawn yaw and every 15 degrees, and name the world brush
/// that stops the arm. Reads game data only; it changes no game state.
#[cfg(not(target_os = "vita"))]
pub fn entry_probe(
    assets: &mut crate::assets::Assets,
    name: &str,
    entry: Option<&str>,
) -> anyhow::Result<()> {
    use crate::{bsp::Bsp, interaction, movement::Player};
    let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
    let mut world = World::from_bsp(&map)?;
    let mut interactions = interaction::Interactions::load(&map)?;
    interactions.set_entry(assets, &map, name, entry)?;
    interactions.sync(&mut world);
    let (eye, yaw) = interaction::spawn(&map, entry);
    let player = Player::spawn(&world, eye).ok_or_else(|| anyhow::anyhow!("no clear spawn"))?;
    let distance = crate::preferences::Preferences::default().camera_distance;
    println!(
        "[lg/camera-probe] map={name} entry={entry:?} spawn_eye={:.3},{:.3},{:.3} feet={:.3},{:.3},{:.3} spawn_yaw_deg={:.3} distance={distance}",
        eye.x, eye.y, eye.z, player.feet.x, player.feet.y, player.feet.z, yaw.to_degrees()
    );
    let mut yaws = vec![yaw.to_degrees()];
    yaws.extend((0..24).map(|i| i as f32 * 15.));
    for (row, deg) in yaws.into_iter().enumerate() {
        let r = deg.to_radians();
        let direction = vec3(r.cos(), r.sin(), 0.);
        let mut camera = Follow::default();
        let mut first = None;
        let mut out = (Vec3::ZERO, Vec3::ZERO, false);
        for step in 0..60 {
            out = camera.update(&world, player.feet, direction, distance, 1. / 30.);
            if step == 0 {
                first = Some((camera.arm, out.2));
            }
        }
        let (eye, target, visible) = out;
        let s = camera.last;
        let show = visible && eye.distance(player.feet + Vec3::Z * 32.) > 30.;
        // The world brush whose follow-hull expansion contains the stop point.
        let stop = target + (eye - target).normalize_or_zero() * (s.limit + 0.05);
        let mut brushes = Vec::new();
        for b in map.world_brushes.clone() {
            let brush = &map.brushes[b];
            if map.shaders.get(brush.shader).is_none_or(|sh| sh.contents & 1 == 0) {
                continue;
            }
            let mut worst = (f32::NEG_INFINITY, 0usize);
            for side in brush.sides.clone() {
                let plane = map.planes[map.side_planes[side]];
                let reach = FOLLOW_HALF.dot(plane.normal.abs());
                let d = plane.normal.dot(stop) - plane.distance - reach;
                if d > worst.0 {
                    worst = (d, map.side_planes[side]);
                }
            }
            if worst.0 <= 0.5 {
                let plane = map.planes[worst.1];
                brushes.push(format!(
                    "brush{b}/plane{}({:.3},{:.3},{:.3} d={:.1})/{}",
                    worst.1,
                    plane.normal.x,
                    plane.normal.y,
                    plane.normal.z,
                    plane.distance,
                    map.shaders[brush.shader].name
                ));
            }
        }
        println!(
            "[lg/camera-probe] row={row} yaw_deg={deg:.3} first_arm={:.3} first_visible={} arm={:.3} length={:.3} limit={:.3} fraction={:.6} normal={:.3},{:.3},{:.3} start_solid={} visible={visible} show_alice={show} eye={:.3},{:.3},{:.3} stop_brushes=[{}]",
            first.unwrap().0, first.unwrap().1, camera.arm, s.length, s.limit, s.limit / s.length.max(0.001),
            s.normal.x, s.normal.y, s.normal.z, s.start_solid, eye.x, eye.y, eye.z, brushes.join(" ")
        );
    }
    Ok(())
}

/// Exercise real map corners, doorways and moving-model collision from supported feet.
pub fn check(assets: &mut crate::assets::Assets) -> anyhow::Result<()> {
    use crate::{bsp::Bsp, interaction, movement::Player};
    use anyhow::ensure;
    for name in ["gvillage", "skool1", "skool2"] {
        let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        let mut world = World::from_bsp(&map)?;
        let mut interactions = interaction::Interactions::load(&map)?;
        interactions.set_entry(assets, &map, name, None)?;
        interactions.sync(&mut world);
        let mut points = vec![interaction::spawn(&map, None).0];
        points.extend(
            map.entities
                .iter()
                .filter_map(|e| e.get("origin").and_then(|s| interaction::vector(s))),
        );
        let mut checked = 0;
        let mut blocked = 0;
        for point in points {
            let Some(player) = Player::spawn(&world, point) else {
                continue;
            };
            if !world.body_clear(player.feet) {
                continue;
            }
            let mut camera = Follow::default();
            for frame in 0..360 {
                let yaw = frame as f32 * std::f32::consts::TAU / 360.;
                let pitch = (yaw * 2.).sin() * 0.7;
                let direction = vec3(
                    yaw.cos() * pitch.cos(),
                    yaw.sin() * pitch.cos(),
                    pitch.sin(),
                );
                let (eye, target, _) = camera.update(&world, player.feet, direction, 220., 1. / 60.);
                let contents = world.liquid_at(player.eye());
                let sight = world.follow_camera_sweep(target, eye, FOLLOW_HALF * 0.99, contents);
                ensure!(
                    !world.follow_camera_sweep(eye, eye, FOLLOW_HALF * 0.99, contents).start_solid
                        && !sight.start_solid
                        && sight.fraction > 0.999,
                    "Camera crossed collision in {name}, feet={:?}, yaw={yaw}",
                    player.feet
                );
                blocked += usize::from(camera.arm < 200.);
            }
            checked += 1;
            if checked == 48 {
                break;
            }
        }
        ensure!(
            checked >= 8 && blocked > 0,
            "Insufficient camera collision coverage in {name}"
        );
        println!("PASS camera {name}: {checked} supported positions, {} orbit samples, {blocked} shortened arms, clear camera volumes and sightlines", checked * 360);
    }
    crate::pandemonium::cinema::camera_check(assets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall(x: f32) -> World {
        World::fixture(&[(vec3(x - 10., -200., -100.), vec3(x, 200., 200.))])
    }
    fn safe(world: &World, eye: Vec3, target: Vec3) {
        assert!(!world.camera_sweep(eye, eye, HALF * 0.99).start_solid);
        let sight = world.camera_sweep(target, eye, HALF * 0.99);
        assert!(!sight.start_solid && sight.fraction > 0.999);
    }

    #[test]
    fn stock_camera_clearance_uses_the_solved_pivot() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        check(&mut assets)
    }

    #[test]
    fn wall_retraction_is_safe_without_the_old_overhead_lift() {
        let world = wall(-22.);
        let mut camera = Follow::default();
        let (eye, target, visible) = camera.update(&world, Vec3::ZERO, Vec3::X, 132., 1. / 60.);
        safe(&world, eye, target);
        assert!(!visible);
        assert!(
            eye.z - target.z < 3.,
            "A close wall must not swing the camera overhead"
        );
        assert!(eye.x > -18.);
    }

    #[cfg(feature = "vita_renderer")]
    fn start(on: bool, run: impl FnOnce()) {
        crate::render::vita_renderer::with_config(|c| c.camera_start_visible = on, run)
    }

    #[cfg(feature = "vita_renderer")]
    #[test]
    fn a_fresh_start_between_the_thresholds_shows_alice_only_with_the_key() {
        // Arm about 39.8, between the 30 and 42 thresholds (the fortress2 start is 40.786).
        let near = wall(-43.);
        for on in [false, true] {
            start(on, || {
                let mut camera = Follow::default();
                let (eye, target, visible) = camera.update(&near, Vec3::ZERO, Vec3::X, 132., 1. / 60.);
                safe(&near, eye, target);
                assert!(camera.arm > 30. && camera.arm < 42., "arm {}", camera.arm);
                assert_eq!(visible, on);
                for _ in 0..30 {
                    assert_eq!(camera.update(&near, Vec3::ZERO, Vec3::X, 132., 1. / 60.).2, on);
                }
            });
        }
    }

    #[cfg(feature = "vita_renderer")]
    #[test]
    fn only_the_first_solve_after_a_reset_uses_the_lower_threshold() {
        start(true, || {
            let (tight, near) = (wall(-26.), wall(-43.));
            let mut camera = Follow::default();
            // Under the 30 floor: hidden even on the first solve.
            assert!(!camera.update(&tight, Vec3::ZERO, Vec3::X, 132., 1. / 60.).2);
            assert!(camera.arm < 30.);
            // Later solves easing out to arm 39.8 keep the 42 rule.
            for _ in 0..120 {
                assert!(!camera.update(&near, Vec3::ZERO, Vec3::X, 132., 1. / 60.).2);
            }
            assert!(camera.arm > 30. && camera.arm < 42., "arm {}", camera.arm);
            // A teleport is fresh for the arm but is not a reset.
            let far = vec3(400., 0., 0.);
            let moved = World::fixture(&[(vec3(far.x - 53., -200., -100.), vec3(far.x - 43., 200., 200.))]);
            camera.update(&tight, Vec3::ZERO, Vec3::X, 132., 1. / 60.);
            assert!(!camera.update(&moved, far, Vec3::X, 132., 1. / 60.).2);
            assert!(camera.arm > 30. && camera.arm < 42., "arm {}", camera.arm);
            camera.reset();
            assert!(camera.update(&near, Vec3::ZERO, Vec3::X, 132., 1. / 60.).2);
        });
    }

    #[test]
    fn gameplay_rig_uses_cardinal_arm_and_horizontal_lens() {
        let world = World::fixture(&[]);
        for forward in [Vec3::X, Vec3::Y, -Vec3::X, -Vec3::Y, Vec3::Z] {
            let (eye, pivot, _) = Follow::default().update(&world, Vec3::ZERO, forward, DEFAULT_DISTANCE, 0.);
            assert_eq!(pivot, Vec3::Z * 74.);
            assert_eq!(eye, pivot - forward * 128. + Vec3::Z * 16.);
        }
        assert_eq!(gameplay_up(Vec3::ZERO, Vec3::X, 0.), Vec3::Z);
        assert!(gameplay_up(Vec3::ZERO, Vec3::Z, 0.).cross(Vec3::Z).length() > 0.99);
        let aspect = 16. / 9.;
        let dry = gameplay_fovy(aspect);
        assert!((dry.to_degrees() - 58.7155).abs() < 0.001);
        assert_eq!(LensWave::Water.axes(dry, aspect, 0.).1, dry);
        assert!(LensWave::Water.axes(dry, aspect, 0.625).1 < dry);
        assert!(LensWave::Water.axes(dry, aspect, 1.875).1 > dry);
    }

    fn lens_degrees(camera: &Camera3D) -> (f32, f32) {
        let x = 2. * ((camera.fovy * 0.5).tan() * camera.aspect.unwrap()).atan();
        (x.to_degrees(), camera.fovy.to_degrees())
    }

    /// cgame 0x30026710: vertical from the unwarped 90-degree horizontal and
    /// the aspect, then +1 degree horizontal and -1 degree vertical at the
    /// 0.4 Hz crest (t = 0.625 s) and the reverse at the trough (t = 1.875 s).
    #[test]
    fn water_lens_derives_vertical_before_the_opposite_sign_wave() {
        for (aspect, base_v) in [(4. / 3., 73.739_8), (960. / 544., 59.077_6)] {
            let fovy = gameplay_fovy(aspect);
            assert!((fovy.to_degrees() - base_v).abs() < 1e-3, "{aspect}: {}", fovy.to_degrees());
            for (t, sign) in [(0.625, 1.), (1.875, -1.)] {
                let mut camera = Camera3D { aspect: Some(aspect), fovy, ..Default::default() };
                LensWave::Water.warp(&mut camera, t);
                let (h, v) = lens_degrees(&camera);
                assert!((h - (90. + sign)).abs() < 1e-3, "{aspect} t={t}: h {h}");
                assert!((v - (base_v - sign)).abs() < 1e-3, "{aspect} t={t}: v {v}");
                // The former order derived the vertical from the warped horizontal.
                let warped_first = horizontal_to_fovy(90. + sign, aspect).to_degrees() - sign;
                assert!((v - warped_first).abs() > 0.1, "{aspect} t={t}: order not distinguished");
            }
            let mut dry = Camera3D { aspect: Some(aspect), fovy, ..Default::default() };
            LensWave::None.warp(&mut dry, 0.625);
            assert_eq!((dry.fovy, dry.aspect), (fovy, Some(aspect)));
        }
    }

    #[test]
    fn invalid_and_extremely_narrow_viewports_use_one_finite_aspect() {
        let zero = Vec2::ZERO;
        for (raw, expected) in [(zero.x / zero.y, 4. / 3.), (0.05, 0.1)] {
            let aspect = viewport_aspect(raw);
            assert_eq!(aspect, expected);
            let fovy = gameplay_fovy(raw);
            let (h, v) = LensWave::None.axes(fovy, raw, 0.);
            assert!((h.to_degrees() - 90.).abs() < 0.001);
            assert_eq!(v, fovy);

            let mut camera = Camera3D { aspect: Some(raw), fovy, ..Default::default() };
            LensWave::None.warp(&mut camera, 0.);
            assert_eq!(camera.aspect, Some(aspect));
            assert!((lens_degrees(&camera).0 - 90.).abs() < 0.001);
            camera.aspect = Some(raw);
            LensWave::Water.warp(&mut camera, 0.625);
            let (h, v) = lens_degrees(&camera);
            assert!((h - 91.).abs() < 0.001);
            assert!((v - (fovy.to_degrees() - 1.)).abs() < 0.001);
        }
    }

    #[test]
    fn drugview_wave_takes_precedence_over_the_water_wave() {
        assert_eq!(LensWave::select(true, true), LensWave::Drug);
        assert_eq!(LensWave::select(false, true), LensWave::Water);
        assert_eq!(LensWave::select(false, false), LensWave::None);
        let aspect = 960. / 544.;
        let fovy = gameplay_fovy(aspect);
        let t = 1. / (4. * 0.23);
        let mut camera = Camera3D { aspect: Some(aspect), fovy, ..Default::default() };
        LensWave::select(true, true).warp(&mut camera, t);
        let (h, v) = lens_degrees(&camera);
        assert!((h - 108.).abs() < 1e-3, "{h}");
        assert!((v - (fovy.to_degrees() - 21. * 0.5_f32.sqrt())).abs() < 1e-3, "{v}");
    }

    #[test]
    fn intermittent_obstacles_cannot_pump_camera_back_and_forth() {
        let empty = World::fixture(&[]);
        let wall = wall(-50.);
        let mut camera = Follow::default();
        camera.update(&empty, Vec3::ZERO, Vec3::X, 132., 1. / 60.);
        let (near, target, _) = camera.update(&wall, Vec3::ZERO, Vec3::X, 132., 1. / 60.);
        safe(&wall, near, target);
        for i in 0..30 {
            let w = if i % 2 == 0 { &empty } else { &wall };
            let (eye, target, _) = camera.update(w, Vec3::ZERO, Vec3::X, 132., 1. / 60.);
            safe(w, eye, target);
            assert!(eye.distance(near) < 9.);
        }
        let mut previous = near;
        for _ in 0..90 {
            let (eye, target, _) = camera.update(&empty, Vec3::ZERO, Vec3::X, 132., 1. / 60.);
            safe(&empty, eye, target);
            assert!(eye.distance(previous) < 12.);
            previous = eye;
        }
        assert!(camera.arm > 132.);
    }

    #[test]
    fn follow_camera_reextends_on_the_first_clear_frame() {
        let blocked = wall(-50.);
        let clear = World::fixture(&[]);
        let mut camera = Follow::default();
        camera.update(&blocked, Vec3::ZERO, Vec3::X, 128., 0.);
        let short = camera.arm;
        camera.update(&clear, Vec3::ZERO, Vec3::X, 128., 0.025);
        assert!((camera.arm - (short + (camera.last.limit - short) * 0.15)).abs() < 1e-5);
        let (eye, target, _) = camera.update(&blocked, Vec3::ZERO, Vec3::X, 128., 0.);
        assert_eq!(camera.arm, short);
        safe(&blocked, eye, target);
    }

    #[test]
    fn follow_camera_retries_above_and_can_keep_a_clear_previous_eye() {
        let mut camera = Follow::default();
        let open = World::fixture(&[]);
        let pocket = World::fixture(&[(vec3(-7., -7., 8.), vec3(7., 7., 85.))]);
        let (eye, target, _) = camera.update(&pocket, Vec3::ZERO, Vec3::X, 128., 0.);
        assert_eq!(target.z, 144.);
        safe(&pocket, eye, target);
        let (eye, _, _) = camera.update(&open, Vec3::ZERO, Vec3::X, 128., 0.);
        let trapped = World::fixture(&[(vec3(-7., -7., 8.), vec3(7., 7., 160.))]);
        let (fallback, _, visible) = camera.update(&trapped, Vec3::ZERO, Vec3::X, 128., 0.);
        assert_eq!(fallback, eye);
        assert!(!visible);
        assert!(!trapped.camera_sweep(fallback, fallback, FOLLOW_HALF).start_solid);
    }

    #[test]
    fn orbit_around_a_corner_always_keeps_a_clear_sightline() {
        let world = World::fixture(&[
            (vec3(-80., -300., -40.), vec3(-70., 70., 200.)),
            (vec3(-300., 70., -40.), vec3(70., 80., 200.)),
        ]);
        let mut camera = Follow::default();
        for i in 0..1440 {
            let angle = i as f32 * 0.013;
            let direction = vec3(angle.cos(), angle.sin(), 0.);
            let (eye, target, _) = camera.update(&world, Vec3::ZERO, direction, 220., 1. / 120.);
            safe(&world, eye, target);
        }
    }

    #[test]
    fn steps_pause_teleports_and_frame_rates_remain_stable() {
        let empty = World::fixture(&[]);
        let wall = wall(-50.);
        let mut ends = Vec::new();
        for hz in [30, 60, 144] {
            let mut camera = Follow::default();
            camera.update(&wall, Vec3::ZERO, Vec3::X, 132., 0.);
            for _ in 0..hz {
                camera.update(&empty, Vec3::ZERO, Vec3::X, 132., 1. / hz as f32);
            }
            ends.push(camera.arm);
        }
        assert!(ends.windows(2).all(|p| (p[0] - p[1]).abs() < 0.25));
        let mut camera = Follow::default();
        camera.update(&empty, Vec3::ZERO, Vec3::X, 132., 0.);
        let (eye, target, _) = camera.update(&empty, Vec3::Z * 18., Vec3::X, 132., 1. / 60.);
        assert_eq!(target.z, 92.);
        assert_eq!(
            camera.update(&empty, Vec3::Z * 18., Vec3::X, 132., 0.).0,
            eye
        );
        let (_, target, _) = camera.update(&empty, Vec3::Z * 1000., Vec3::X, 132., 1. / 60.);
        assert_eq!(target.z, 1074.);
        camera.reset();
        let (_, target, _) = camera.update(&empty, Vec3::Z * 18., Vec3::X, 132., 0.);
        assert_eq!(target.z, 92.);
    }
}
