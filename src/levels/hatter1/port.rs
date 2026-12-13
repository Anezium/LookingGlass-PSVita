//! PC1_End replaces Port_Cine when the machine shot is interrupted.
//! The shot selection stops, but queued mover commands and the current
//! camera path keep running until the scripted handoff.
use super::{Kind, Saved, Scene};

pub(super) const TAIL: f32 = 2.4;
pub(super) const TURN: f32 = 11.25;
const DESCENT: f32 = 12.65;
const TRAVEL: f32 = 0.5;
const DROP: f32 = 130.;

impl Scene {
    pub(super) fn path_clock(&self) -> f32 {
        if self.kind == Kind::Port {
            self.time + self.skip.unwrap_or(0.)
        } else {
            self.time
        }
    }
}

impl Saved {
    /// Angle relative to the authored 180 degrees, then downward offset.
    pub(super) fn machine_key(&self) -> (f32, f32) {
        if self.port.is_some() {
            if let Some(at) = self.port_restart {
                return key(at, Some(TAIL));
            }
            return (540., DROP);
        }
        match self.scene.as_ref().filter(|s| s.kind == Kind::Port) {
            Some(s) => key(s.time, s.skip),
            None => (0., 0.),
        }
    }
}

fn key(t: f32, skip: Option<f32>) -> (f32, f32) {
    let mut spin = (t - TURN).clamp(0., TRAVEL) * 1080.;
    let descent = |elapsed: f32| DROP * (elapsed / TRAVEL).clamp(0., 1.);
    let Some(tail) = skip else {
        return (spin, descent(t - DESCENT));
    };
    // A move already started by Port_Cine finishes during PC1_End.
    // Its stop also arrests the new rotation. The second moveDown is
    // relative to the pose at 1.4 seconds into the skip.
    let falling = (DESCENT..DESCENT + TRAVEL).contains(&t);
    let turning = if falling { DESCENT + TRAVEL - t } else { TRAVEL };
    spin += tail.min(turning) * 1080.;
    let first = if t >= DESCENT { descent(t - DESCENT + tail) } else { 0. };
    (spin, first + descent(tail - 1.4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_relative_moves_keep_a_previous_descent() {
        for (t, elapsed, z, yaw) in [
            (3.4, 0.25, 458., 90.), (3.4, 1.45, 445., 0.),
            (3.4, 1.65, 393., 0.), (3.4, 1.90, 328., 0.),
            (11.45, 0.5, 458., 216.), (11.60, 0.5, 458., 18.),
            (12.50, 2.4, 328., 180.), (12.70, 0.25, 380., 270.),
            (12.70, 0.5, 328., 126.), (12.70, 1.7, 250., 126.),
            (12.90, 2.4, 198., 270.), (13.00, 2.4, 198., 162.),
            (13.70, 2.4, 198., 180.),
        ] {
            let (spin, down) = key(t, Some(elapsed));
            let err = (180. + spin - yaw).rem_euclid(360.);
            assert!(err.min(360. - err) < 0.002, "rotation at {t}+{elapsed}");
            assert!((458. - down - z).abs() < 0.002, "height at {t}+{elapsed}");
        }
    }
}
