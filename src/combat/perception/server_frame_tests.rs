use super::*;
use crate::{
    combat::{contact, Context},
    server_clock::ServerClock,
};
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
struct Think {
    ms: u64,
    target: usize,
    due_bits: u64,
    rng_draw: Option<u32>,
    los: bool,
    visible: bool,
    last_seen: Option<[u32; 3]>,
    can_shoot: bool,
}

fn replay(hz: Option<u64>, reload: bool) -> Vec<Think> {
    let clear = World::fixture(&[]);
    let blocked = World::fixture(&[(vec3(-12., -20., -20.), vec3(-10., 20., 20.))]);
    let target = |id, x| Target {
        id,
        center: Vec3::X * x,
        half: Vec3::splat(2.),
    };
    let mut observer = Perception::seeded(7);
    // Acquire at the epoch. Equal-distance candidates deliberately arrive in
    // reverse ID order. Pin just the first deadline to the retail boundary case.
    let initial = [target(9, 100.), target(7, 100.)];
    let obs = observer.update(
        0.,
        &clear,
        Vec3::ZERO,
        0.,
        Vision::default(),
        &initial,
        None,
    );
    assert_eq!(obs.target.unwrap().id, 7);
    observer.track.as_mut().unwrap().sample_at = 0.241;
    let mut clock = ServerClock::default();
    let mut trace = Vec::new();
    let mut elapsed = Duration::ZERO;
    for end_ms in [187, 237, 260, 723, 1000] {
        let start = elapsed;
        let end = Duration::from_millis(end_ms);
        let mut frame = 0;
        while elapsed < end {
            frame += 1;
            // Rational endpoints avoid losing a nanosecond on each 30/60 Hz frame.
            let delivery = if end_ms == 723 {
                end // One 463 ms hitch, exceeding the clock's catch-up budget.
            } else if let Some(hz) = hz {
                start + Duration::from_nanos(frame * 1_000_000_000 / hz)
            } else {
                elapsed + Duration::from_millis(if frame % 2 == 1 { 19 } else { 55 })
            };
            let next = delivery.min(end);
            clock.advance(next - elapsed, false, |ms| {
                // Both changes occur between thinks. At 200 ms cached sight is
                // still positive while a fresh shot hits the intervening wall.
                let world = if (189..230).contains(&ms) {
                    &blocked
                } else {
                    &clear
                };
                let x = if (179..620).contains(&ms) {
                    -100.
                } else {
                    100.
                };
                let bodies = [target(9, x), target(7, x)];
                let due = observer.track.as_ref().unwrap().sample_at;
                let before = observer.rng;
                let result = observer.update(
                    0.05,
                    world,
                    Vec3::ZERO,
                    0.,
                    Vision::default(),
                    &bodies,
                    None,
                );
                let body = result.target.unwrap();
                let ray = Context {
                    world,
                    targets: std::slice::from_ref(&body),
                };
                let sampled = before != observer.rng;
                assert_eq!(sampled, observer.now >= due);
                if sampled {
                    assert_eq!(
                        observer.rng,
                        before.wrapping_mul(1664525).wrapping_add(1013904223)
                    );
                }
                trace.push(Think {
                    ms,
                    target: body.id,
                    due_bits: due.to_bits(),
                    rng_draw: sampled.then_some(observer.rng),
                    los: result.visible_ignoring_fov,
                    visible: result.visible,
                    last_seen: result.last_seen.map(|p| p.to_array().map(f32::to_bits)),
                    can_shoot: result.visible
                        && contact(&ray, Vec3::ZERO, body.center, 0.).is_some(),
                });
            });
            elapsed = next;
        }
        if end_ms == 187 {
            clock.advance(Duration::from_secs(3), true, |_| {
                panic!("think during pause")
            });
        }
        if end_ms == 237 && reload {
            // Four complete frames plus a 37 ms remainder, just before the first sample.
            let save = serde_json::to_vec(&(&clock, &observer)).unwrap();
            (clock, observer) = serde_json::from_slice(&save).unwrap();
        }
    }
    trace
}

#[test]
fn act01_due_at_241_first_thinks_at_250_across_frame_schedules() {
    let expected = replay(Some(30), false);
    assert_eq!(expected.len(), 20);
    assert!(expected
        .iter()
        .enumerate()
        .all(|(i, t)| t.ms == 50 * (i as u64 + 1) && t.target == 7));
    assert!(expected[2].can_shoot);
    assert!(expected[3].visible && !expected[3].can_shoot);
    let sample = expected.iter().find(|t| t.rng_draw.is_some()).unwrap();
    assert_eq!((f64::from_bits(sample.due_bits), sample.ms), (0.241, 250));
    assert!(sample.los && !sample.visible && !sample.can_shoot);
    assert_eq!(sample.last_seen, expected[0].last_seen);
    assert!(expected.last().unwrap().can_shoot);
    for hz in [Some(30), Some(60), None] {
        for reload in [false, true] {
            assert_eq!(replay(hz, reload), expected);
        }
    }
    println!(
        "ACT-01 target={} due_ms=241 think_ms={} rng_draw={} los={} visible={} shot={} ticks={}",
        sample.target,
        sample.ms,
        sample.rng_draw.unwrap(),
        sample.los,
        sample.visible,
        sample.can_shoot,
        expected.len()
    );
}
