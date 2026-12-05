use super::*;
use crate::npc::Puppet;
pub(super) struct Art {
    alice: Puppet,
    guards: Puppet,
    duel: Vec<(Puppet, String, f32)>,
    pawn: Puppet,
    bolt: crate::weapons::Prop,
    trail: Option<crate::particles::Attached>,
    // Visit-owned, indexed by actor slot. Every live projectile still owns its own
    // births and emitter clock, keyed by serial within that slot.
    trails: Vec<Vec<(u32, crate::particles::Attached)>>,
    guard_pose: Vec<Transform>,
}
fn action(model: &str) -> &'static str {
    match model {
        "c_chess_knight" => "attack1",
        "c_chess_rook" => "attack1",
        "c_chess_pawn" => "attack1",
        "cardguard_diamond" => "stand_attack",
        _ => "attack1",
    }
}
impl Art {
    pub fn load(a: &mut Assets, o: &Royale) -> Result<Self> {
        let specs = crate::texture::read_materials(a)?;
        let mut duel = Vec::new();
        for (model, _, _) in &o.data.duel {
            let def = crate::skeletal::Definition::load(a, &format!("models/{model}.tik"))?;
            let preferred = action(model);
            let clip = if def.animations.contains_key(preferred) {
                preferred.to_owned()
            } else {
                def.animations
                    .keys()
                    .find(|n| n.contains("attack"))
                    .context("Duel attack missing")?
                    .clone()
            };
            let skeleton =
                crate::skeletal::Skeleton::parse(&a.read(&format!("{}/{}", def.path, def.model))?)?;
            let anim = crate::skeletal::Animation::parse_tags(
                &a.read(&format!("{}/{}", def.path, def.animations[&clip]))?,
                &skeleton.unskinned_tags(),
            )?
            .0;
            duel.push((
                Puppet::load(a, model, &[&clip], &specs)?,
                clip,
                anim.duration(),
            ));
        }
        Ok(Self {
            alice: Puppet::load(a, "alice", &["run", "idle_stand"], &specs)?,
            guards: Puppet::load(a, "cardguard_spade", &[], &specs)?,
            duel,
            pawn: Puppet::load(a, "c_chess_pawn", &["idle"], &specs)?,
            bolt: crate::weapons::Prop::load_animation(a, "prj_spade", "idle", &specs)?,
            trail: crate::particles::Attached::load(a, "prj_spade", &specs)?,
            trails: (0..o.saved.actors.len()).map(|_| Vec::new()).collect(),
            guard_pose: Vec::new(),
        })
    }
}
impl LevelArt for Art {
    fn effect_lights(&self, level: &dyn LevelController, out: &mut Vec<crate::lighting::Light>) {
        for actor in &level.downcast_ref::<Royale>().unwrap().saved.actors {
            actor.bolt_lights(out);
        }
    }

    fn draw(
        &mut self,
        l: &dyn LevelController,
        atmo: &crate::environment::Atmosphere,
        camera: Vec3,
        bright: bool,
    ) {
        let o = l.downcast_ref::<Royale>().unwrap();
        if !o.saved.done {
            let t = o.saved.time;
            let moving = t * 320. < o.data.length;
            self.alice.atmosphere(atmo, camera);
            self.alice.draw(
                if moving { "run" } else { "idle_stand" },
                if moving { t } else { t - o.data.length / 320. },
                true,
                o.alice_pose(),
                1.,
                bright,
            );
            for (i, ((puppet, clip, duration), (_, at, _))) in
                self.duel.iter_mut().zip(&o.data.duel).enumerate()
            {
                puppet.atmosphere(atmo, camera);
                puppet.draw(
                    if t < 14. { "idle" } else { clip },
                    if t < 14. {
                        t
                    } else {
                        (t - 14. + i as f32 * 0.19) % *duration
                    },
                    t < 14.,
                    *at,
                    1.,
                    bright,
                );
            }
            if (10. ..18.).contains(&t) {
                let age = t - 10.;
                let mut at = o.data.pawn;
                at.translation += o.data.pawn_velocity * age
                    - Vec3::Z * 0.5 * crate::movement::GRAVITY * age * age;
                self.pawn.atmosphere(atmo, camera);
                self.pawn.draw("idle", age, true, at, 1., bright);
            }
        }
        self.trails.resize_with(o.saved.actors.len(), Vec::new);
        for (a, trails) in o.saved.actors.iter().zip(&mut self.trails) {
            trails.retain(|(serial, _)| a.body.shots.iter().any(|shot| shot.serial == *serial));
            if !a.spawned {
                continue;
            }
            let electric_consumer = self.guards.electric_consumer(a.electric);
            self.guards.draw_royale_card(&a.body, bright, camera, atmo, &mut self.guard_pose);
            drop(electric_consumer);
            self.guards.draw_electric(a.electric);
            for s in &a.body.shots {
                let shot_pose = Transform {
                    translation: s.position,
                    rotation: Quat::from_rotation_arc(Vec3::X, s.direction),
                };
                self.bolt.draw_frame(shot_pose, 1., bright, s.age, true);
                if let Some(template) = &self.trail {
                    let slot = trails.iter().position(|(id, _)| *id == s.serial).unwrap_or_else(|| {
                        trails.push((s.serial, template.fork_cached()));
                        trails.len() - 1
                    });
                    trails[slot].1.draw(
                        s.age,
                        1.,
                        |time, tag| {
                            let mut pose = Transform {
                                translation: s.position - s.direction * 850. * (s.age - time),
                                rotation: shot_pose.rotation,
                            };
                            if let Some(tag) = tag {
                                pose.translation = self.bolt.point(pose, tag, 1.);
                            }
                            pose
                        },
                        |_, _, default| default,
                        camera,
                        atmo,
                    );
                }
            }
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod light_tests {
    use super::*;
    #[test]
    fn royale_bolts_are_packed_and_survive_the_shooter() {
        let mut actor = super::super::waves::Actor::new(Transform {
            translation: Vec3::ZERO, rotation: Quat::IDENTITY,
        }, 0);
        actor.body.shots.push(crate::cards::Shot {
            serial: 1, position: Vec3::X, direction: Vec3::Y, age: 0.2, victim: 0,
        });
        let mut out = Vec::new();
        actor.bolt_lights(&mut out);
        assert!(out.is_empty());
        actor.spawned = true;
        actor.body.health = 0.;
        actor.bolt_lights(&mut out);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].position, out[0].radius, out[0].color), (Vec3::X, 144., vec3(1., 0.2, 0.2)));
        out.clear();
        actor.body.shots.clear();
        actor.bolt_lights(&mut out);
        assert!(out.is_empty());
    }
}
