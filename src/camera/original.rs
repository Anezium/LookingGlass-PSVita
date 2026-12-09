//! 2011 standing third-person geometry, with the port's shared collision world.

use super::{Follow, CAMERA_HEIGHT, FOLLOW_HALF, VERTICAL_DISPLACEMENT};
use crate::{collision::World, movement::STANDING_EYE_HEIGHT};
use macroquad::prelude::*;

// cgame 0x300262d8–0x300262ea: cg_camerascale (0.2) × 30 × elapsed seconds.
const FOLLOW_RATE: f32 = 0.2 * 30.;
const GRAZING_LIMIT: f32 = 0.9;

fn orbit(base: Vec3, direction: Vec3, distance: f32, wet: bool) -> (Vec3, Vec3) {
    // cgame 0x30026a9c, 0x30025c6a–0x30025cf2: feet + viewheight +
    // cameraheight − forward × cameradist + verticaldisplacement. The
    // displacement is world-up, not a local offset which rolls with pitch.
    let anchor = base + Vec3::Z * CAMERA_HEIGHT;
    let mut desired = anchor - direction * distance + Vec3::Z * VERTICAL_DISPLACEMENT;
    if !wet && desired.z < anchor.z {
        // 0x30025e32–0x30025f2e: looking up can otherwise send the arm
        // steeply down through the floor. Ease the trial point toward Alice.
        let pull = direction.z.min(GRAZING_LIMIT);
        desired.x += (anchor.x - desired.x) * pull;
        desired.y += (anchor.y - desired.y) * pull;
        desired.z = anchor.z - (anchor.z - desired.z) * (GRAZING_LIMIT - pull);
    }
    (anchor, desired)
}

impl Follow {
    pub(crate) fn update_original(
        &mut self,
        world: &World,
        feet: Vec3,
        direction: Vec3,
        distance: f32,
        dt: f32,
    ) -> (Vec3, Vec3, bool) {
        let fresh = self
            .previous_feet
            .is_none_or(|last| last.distance(feet) > 128.);
        self.previous_feet = Some(feet);
        let base = feet + Vec3::Z * STANDING_EYE_HEIGHT;
        let liquid = world.liquid_at(base);
        let distance = distance.clamp(0., 1024.);
        let (anchor, desired) = orbit(base, direction, distance, liquid != 0);
        let sweep = |start, end| world.follow_camera_sweep(start, end, FOLLOW_HALF, liquid);
        // Retail backs a blocked trace origin off the player eye, and tries a
        // +128 Z escape if the first trace starts inside solid. Use these
        // references with our conservative hull sweep (no point-only gap).
        let (start, hit) = [anchor, base, anchor + Vec3::Z * 128.]
            .into_iter()
            .map(|start| (start, sweep(start, desired)))
            .find(|(_, hit)| !hit.start_solid)
            .unwrap_or_else(|| {
                (
                    anchor,
                    crate::collision::Trace {
                        start_solid: true,
                        fraction: 0.,
                        ..Default::default()
                    },
                )
            });
        let safe_eye = start.lerp(desired, hit.fraction);
        let eye = if hit.start_solid {
            // No camera volume fits. Use a hidden point view, not a stale eye
            // on the wrong side of a moving wall or new spawn.
            self.previous_eye = None;
            base
        } else {
            let eye = match self.previous_eye.filter(|_| !fresh && hit.fraction == 1.) {
                Some(previous) => {
                    let blended = previous.lerp(safe_eye, (dt * FOLLOW_RATE).clamp(0., 1.));
                    let clip = sweep(start, blended);
                    // Do not blend through the inside of a corner on a turn.
                    if clip.start_solid {
                        safe_eye
                    } else {
                        start.lerp(blended, clip.fraction)
                    }
                }
                None => safe_eye,
            };
            self.previous_eye = Some(eye);
            eye
        };
        self.arm = if hit.start_solid {
            0.
        } else {
            start.distance(eye)
        };
        #[cfg(not(target_os = "vita"))]
        {
            let length = start.distance(desired);
            self.last = super::Solve {
                length,
                limit: length * hit.fraction,
                normal: hit.normal,
                start_solid: hit.start_solid,
            };
        }
        // Keep LG's close-camera body admission, but look along the shared
        // input yaw/pitch, not back at the collision anchor.
        let (_, _, visible) = self.finish_solve(eye, anchor, desired - anchor);
        (eye, eye + direction * distance.max(1.), visible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_standing_view_and_dry_grazing_arm() {
        let base = Vec3::Z * STANDING_EYE_HEIGHT;
        let (anchor, eye) = orbit(base, Vec3::X, 128., false);
        assert_eq!(anchor.z, 74.);
        assert_eq!(eye, vec3(-128., 0., 90.));
        let up = vec3(3f32.sqrt() * 0.5, 0., 0.5);
        let (_, wet_eye) = orbit(base, up, 128., true);
        let (_, dry_eye) = orbit(base, up, 128., false);
        assert_eq!(wet_eye.z, 26.);
        assert!((dry_eye.z - 54.8).abs() < 0.001);
        assert!((dry_eye.x - wet_eye.x * 0.5).abs() < 0.001);
        let (_, low_eye) = orbit(base, -Vec3::Z, 128., false);
        assert_eq!(low_eye.z, 218.);
    }

    #[test]
    fn original_blends_position_but_keeps_live_aim() {
        let world = World::fixture(&[]);
        let mut follow = Follow::default();
        let (a, _, _) = follow.update_original(&world, Vec3::ZERO, Vec3::X, 128., 0.);
        let (b, aim, _) = follow.update_original(&world, Vec3::ZERO, Vec3::Y, 128., 1. / 30.);
        assert!(b.distance(a.lerp(vec3(0., -128., 90.), 0.2)) < 0.001);
        assert_eq!((aim - b).normalize(), Vec3::Y);
        let (warp, _, _) = follow.update_original(&world, Vec3::X * 1000., Vec3::Y, 128., 0.);
        assert_eq!(warp, vec3(1000., -128., 90.));
    }

    #[test]
    fn original_pulls_in_at_a_new_wall_and_eases_back_out() {
        let open = World::fixture(&[]);
        let wall = World::fixture(&[(vec3(-42., -150., 0.), vec3(-40., 150., 160.))]);
        let mut follow = Follow::default();
        follow.update_original(&open, Vec3::ZERO, Vec3::X, 128., 0.);
        let (near, aim, visible) =
            follow.update_original(&wall, Vec3::ZERO, Vec3::X, 128., 1. / 30.);
        assert!((-35. ..-34.).contains(&near.x), "{near:?}");
        assert_eq!(aim - near, Vec3::X * 128.);
        assert!(visible);
        let (release, _, _) = follow.update_original(&open, Vec3::ZERO, Vec3::X, 128., 1. / 30.);
        assert!((release.distance(near.lerp(vec3(-128., 0., 90.), 0.2))) < 0.001);
    }
}
