use super::*;
mod flight;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Group {
    pub started: bool,
    pub count: usize,
    pub wait: f32,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Flight {
    pub velocity: Vec3,
    pub time: f32,
    // Preserve the original integrator for flights saved before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    segment: Option<flight::Segment>,
}
impl Flight {
    pub(super) fn valid_for(&self, feet: Vec3) -> bool {
        self.segment.as_ref().is_none_or(|frame| frame.valid(feet))
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Actor {
    pub spawned: bool,
    pub body: crate::cards::Guard,
    pub flight: Option<Flight>,
    pub electric: f32,
}
impl Actor {
    pub fn new(p: Transform, seed: usize) -> Self {
        let d = p.rotation * Vec3::X;
        Self {
            spawned: false,
            body: crate::cards::Guard::new(
                crate::cards::Kind::Spade,
                p.translation,
                d.y.atan2(d.x),
                1.,
                seed,
            ),
            flight: None,
            electric: 0.,
        }
    }
    pub(super) fn bolt_lights(&self, out: &mut Vec<crate::lighting::Light>) {
        if self.spawned {
            out.extend(self.body.shots.iter().map(|bolt| {
                crate::lighting::Light::server_projectile(bolt.position, vec3(1., 0.2, 0.2), 150.)
            }));
        }
    }
    fn launch(&mut self, velocity: Vec3, w: &World) {
        self.spawned = true;
        let feet = self.body.feet;
        self.body.place(w);
        self.body.feet = feet;
        self.body.set(crate::cards::Phase::Run);
        let segment = Some(flight::Segment::start(w, &mut self.body));
        self.flight = Some(Flight { velocity, time: 0., segment });
    }
    fn hazards(&mut self, w: &World) {
        if self.body.health > 0.
            && (self.body.feet.z < -1080. || w.liquid_at(self.body.feet + Vec3::Z * 8.) & 0x08 != 0)
        {
            self.body.hit(Hit {
                id: 0,
                damage: 10000.,
                kind: crate::combat::DamageKind::Other,
                knockback: Vec3::ZERO,
            });
            self.flight = None;
        }
    }
    fn fly(&mut self, w: &World) {
        let Some(f) = &mut self.flight else {
            return;
        };
        let dt = crate::cards::STEP;
        if self.body.health > 0. {
            self.body.time += dt;
        }
        f.time = (f.time + dt).min(12.);
        if let Some(frame) = &mut f.segment {
            if frame.advance(w, &mut self.body, &mut f.velocity) {
                self.flight = None;
                return;
            }
        } else {
            f.velocity.z -= crate::movement::GRAVITY * dt;
            // Slide along solid sides while retaining the remaining fraction of the step.
            let mut remaining = dt;
            for _ in 0..4 {
                let b = self.body.target(0);
                let tr = w.sweep(b.center, b.center + f.velocity * remaining, b.half);
                if tr.start_solid {
                    break;
                }
                self.body.feet += f.velocity * remaining * tr.fraction;
                if tr.fraction >= 1. {
                    break;
                }
                if tr.normal.z > 0.65 && f.velocity.z <= 0. {
                    self.flight = None;
                    return;
                }
                remaining *= 1. - tr.fraction;
                f.velocity -= tr.normal * f.velocity.dot(tr.normal).min(0.);
            }
        }
        if self.body.feet.z < -1080. || f.time >= 12. {
            self.body.hit(Hit {
                id: 0,
                damage: 10000.,
                kind: crate::combat::DamageKind::Other,
                knockback: Vec3::ZERO,
            });
            self.flight = None;
        }
    }
}
/// The most frame time one call simulates, the 50 ms retail frame clamp. A frame slower
/// than 20 FPS slows the guards down instead of buying more 120 Hz substeps.
pub(super) const CATCH_UP: f32 = 0.05;
/// Adds one frame to the fixed-step remainder and returns how many substeps are due.
/// From any remainder below one step this is at most 6 at `cards::STEP`.
pub(super) fn catch_up(accumulator: &mut f64, dt: f32) -> u32 {
    *accumulator += dt.min(CATCH_UP) as f64;
    let mut steps = 0;
    while *accumulator >= crate::cards::STEP as f64 {
        *accumulator -= crate::cards::STEP as f64;
        steps += 1;
    }
    steps
}
impl Royale {
    pub(super) fn step_waves(
        &mut self,
        c: &mut crate::level::Combat<'_>,
    ) -> crate::combat::Feedback {
        let mut out = crate::combat::Feedback::default();
        if self.scripted() || c.dt <= 0. {
            return out;
        }
        self.data.arena.copy_dynamic_from(c.world);
        // One broad-phase window per guard for this call's substeps. The arena's static
        // geometry cannot change inside the call; emptying the windows first keeps them from
        // outliving a static rebuild between frames.
        if crate::combat::navigation::sweep_cache_enabled() {
            self.nav.resize_with(self.saved.actors.len(), Default::default);
            self.nav.iter_mut().for_each(crate::collision::NavSweepCache::clear);
        }
        let eye = c.player.eye();
        for _ in 0..catch_up(&mut self.saved.accumulator, c.dt) {
            let dt = crate::cards::STEP;
            let mut offset = 0;
            for (k, total) in TOTAL.into_iter().enumerate() {
                let g = &mut self.saved.groups[k];
                if g.started && g.count < total {
                    g.wait = (g.wait - dt).max(0.);
                    if g.wait <= 0. {
                        let live = self.saved.actors[offset..offset + total]
                            .iter()
                            .filter(|a| a.spawned && a.body.health > 0.)
                            .count();
                        if live < 2 {
                            self.saved.actors[offset + g.count]
                                .launch(self.data.launches[k], &self.data.arena);
                            g.count += 1;
                            g.wait = 1.1;
                            // Retail `SpawnerNN` sends `$spawnbadNN.attackplayer()` once per
                            // launch and never again. The name is shared by the company, so
                            // every live member takes the order; one that then loses Alice
                            // for the 6 s memory stops pursuing.
                            if !c.notarget {
                                for a in &mut self.saved.actors[offset..offset + g.count] {
                                    a.body.notarget = false;
                                    a.body.attack_player(eye);
                                }
                            }
                        } else {
                            g.wait = 1.;
                        }
                    }
                }
                offset += total;
            }
            for (i, a) in self.saved.actors.iter_mut().enumerate() {
                if !a.spawned {
                    continue;
                }
                a.electric = (a.electric - dt).max(0.);
                a.body.notarget = c.notarget;
                a.body.opponents.summon = c.summon;
                if a.flight.is_some() {
                    a.fly(&self.data.arena);
                    a.hazards(&self.data.arena);
                    continue;
                }
                // A settled corpse's step and hazards change nothing.
                if self.rig.settled(&a.body) {
                    continue;
                }
                self.rig.step_with_navigation(
                    &mut a.body,
                    &self.data.arena,
                    eye,
                    &mut out,
                    self.nav.get_mut(i),
                );
                a.hazards(&self.data.arena);
            }
        }
        out
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const STEP: f64 = crate::cards::STEP as f64;
    fn old_catch_up(accumulator: &mut f64, dt: f32) -> u32 {
        *accumulator += dt.min(0.1) as f64;
        let mut steps = 0;
        while *accumulator >= STEP {
            *accumulator -= STEP;
            steps += 1;
        }
        steps
    }
    #[test]
    fn catch_up_is_bounded_at_fifty_milliseconds() {
        for k in 0..=64 {
            let remainder = STEP * k as f64 / 64.;
            let remainder = if remainder >= STEP { STEP.next_down() } else { remainder };
            for dt in [0.0501f32, 0.06, 0.0667, 0.1, 0.25, 1., 30., f32::MAX, f32::INFINITY] {
                let mut a = remainder;
                let steps = catch_up(&mut a, dt);
                assert!(steps <= 6, "dt={dt} remainder={remainder} steps={steps}");
                assert!((0. ..STEP).contains(&a) && a <= 0.009, "remainder {a}");
            }
            // At 20 FPS and faster nothing changes.
            for dt in [1. / 144., 1. / 60., 1. / 30., 0.04, 0.05] {
                let (mut a, mut b) = (remainder, remainder);
                assert_eq!(catch_up(&mut a, dt), old_catch_up(&mut b, dt), "dt={dt}");
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }
    }
    #[test]
    fn slow_frames_do_not_spiral() {
        // Ten seconds at 10 FPS: the old clamp simulated all of it, twelve substeps a frame.
        let (mut a, mut b) = (0., 0.);
        let (mut new, mut old) = (0, 0);
        for _ in 0..100 {
            let steps = catch_up(&mut a, 0.1);
            assert!((5..=6).contains(&steps));
            new += steps;
            old += old_catch_up(&mut b, 0.1);
        }
        assert!((595..=600).contains(&new), "{new}");
        assert!((1195..=1200).contains(&old), "{old}");
        // At 30 FPS both run four substeps a frame.
        let (mut a, mut b) = (0., 0.);
        for _ in 0..300 {
            assert_eq!(catch_up(&mut a, 1. / 30.), old_catch_up(&mut b, 1. / 30.));
        }
    }
}

#[cfg(test)]
mod shore_tests {
    use super::*;

    #[test]
    fn old_launches_do_not_gain_a_segment_on_load() -> Result<()> {
        let wire = serde_json::json!({"velocity":[2., -4., 3.], "time":0.5});
        let f: Flight = serde_json::from_value(wire.clone())?;
        assert!(f.segment.is_none());
        assert_eq!(serde_json::to_value(f)?, wire);
        Ok(())
    }

    // Unobstructed 20 Hz PC landings, including the part of the server tick
    // left over after the floor hit. Use the live BSP and a save in mid-air.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA for the eight river launchers"]
    fn all_eight_landings_and_mid_flight_saves_match() -> Result<()> {
        let base = std::env::var("LOOKING_GLASS_TEST_DATA")?;
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&assets.read("maps/grounds2.bsp")?)?;
        let data = data::Data::load(&mut assets, &map)?;
        let w = World::actor_world(&map)?;
        let expected = [
            (50, vec3(-2917.04004, 1551.61890, -639.63953)),
            (46, vec3(-3005.48535, 1155.18164, -639.61762)),
            (54, vec3(243.08719, 3154.77051, -722.14789)),
            (55, vec3(689.43091, 3198.47852, -767.42291)),
            (55, vec3(2474.54517, 3198.47852, -758.00195)),
            (54, vec3(2736.74805, 3183.37891, -725.70429)),
            (54, vec3(4461.89844, 2349.89014, -703.58087)),
            (54, vec3(4739.72852, 2243.72388, -703.58087)),
        ];
        let mut errors = Vec::new();
        for (k, (ticks, landing)) in expected.into_iter().enumerate() {
            let mut a = Actor::new(data.spawns[k], k * 8);
            a.launch(data.launches[k], &w);
            let mut restored: Option<Actor> = None;
            let mut first = None;
            for i in 1..=ticks * 6 {
                a.fly(&w);
                if let Some(b) = restored.as_mut() {
                    b.fly(&w);
                    assert_eq!(a.body.feet, b.body.feet, "restored group {k} step {i}");
                    assert_eq!(a.flight.is_some(), b.flight.is_some());
                }
                if let Some(f) = &a.flight {
                    assert!(f.valid_for(a.body.feet), "group {k} save at {i}");
                }
                if i == 83 || i == ticks * 6 - 1 {
                    let copy: Actor = serde_json::from_slice(&serde_json::to_vec(&a)?)?;
                    assert!(copy.flight.as_ref().unwrap().valid_for(copy.body.feet));
                    restored = Some(copy);
                }
                if a.flight.is_none() {
                    first = Some(i);
                    break;
                }
            }
            if first != Some(ticks * 6) || a.body.feet.distance(landing) > 0.02 {
                errors.push((k + 1, first, a.body.feet, a.body.feet - landing));
            }
        }
        assert!(errors.is_empty(), "group, step, feet, error {errors:?}");
        Ok(())
    }
}
