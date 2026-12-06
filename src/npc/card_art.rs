//! Per-actor particle state; shared props never retain another guard's trail.
use super::*;
use crate::cards::{Guard, Kind, Phase};
use crate::clockwork::Rig;
pub(super) struct Projectiles {
    prop: Prop,
    trail: Option<crate::particles::Attached>,
}
impl Projectiles {
    pub fn load(
        assets: &mut Assets,
        actors: &[Actor],
        specs: &BTreeMap<String, texture::MaterialSpec>,
    ) -> Result<BTreeMap<Kind, Self>> {
        let mut result = BTreeMap::new();
        for kind in [Kind::Heart, Kind::Spade] {
            if actors.iter().any(|a| a.spawn.model == kind.model()) {
                result.insert(
                    kind,
                    Self {
                        prop: Prop::load_animation(assets, kind.projectile(), "idle", specs)?,
                        trail: crate::particles::Attached::load(assets, kind.projectile(), specs)?,
                    },
                );
            }
        }
        Ok(result)
    }
}
pub(super) struct Art {
    charge: Option<crate::particles::Attached>,
    trails: Vec<(u32, crate::particles::Attached)>,
    charge_timelines: Vec<(&'static str, crate::animation_events::EmitterTimeline)>,
    phase: Option<Phase>,
    time: f32,
}
impl Art {
    pub fn new(charge: Option<&crate::particles::Attached>) -> Self {
        Self {
            charge: charge.map(crate::particles::Attached::fork_cached),
            trails: Vec::new(),
            charge_timelines: Vec::new(),
            phase: None,
            time: 0.,
        }
    }
    pub fn shots(
        &mut self,
        g: &Guard,
        props: &mut Projectiles,
        camera: Vec3,
        atmosphere: &Atmosphere,
        fullbright: bool,
        material: &crate::character::SkinMaterial,
    ) {
        self.trails
            .retain(|(id, _)| g.shots.iter().any(|s| s.serial == *id));
        for s in &g.shots {
            let transform = Transform {
                translation: s.position,
                rotation: Quat::from_rotation_arc(Vec3::X, s.direction),
            };
            material.bind();
            props
                .prop
                .draw_frame(transform, 1., fullbright, s.age, true);
            if let Some(template) = &props.trail {
                let slot = self.trails.iter().position(|(id, _)| *id == s.serial).unwrap_or_else(|| {
                    self.trails.push((s.serial, template.fork_cached()));
                    self.trails.len() - 1
                });
                self.trails[slot].1.draw(
                    s.age,
                    1.,
                    |at, tag| {
                        let mut pose = transform;
                        pose.translation -= s.direction * 850. * (s.age - at);
                        if let Some(tag) = tag {
                            pose.translation = props.prop.point(pose, tag, 1.);
                        }
                        pose
                    },
                    |_, _, default| default,
                    camera,
                    atmosphere,
                );
            }
        }
        // Bounded impact flare while nested source explosion meshes remain unsupported.
        gl_use_default_material();
        for i in &g.impacts {
            if i.age < 0.3 {
                crate::render_fx::legacy_sphere(
                    i.position,
                    12. * (1. - i.age / 0.3),
                    None,
                    Color::new(1., 0.2, 0.1, 1.),
                );
            }
        }
        material.bind();
    }
    pub fn charge(&mut self, g: &Guard, data: &ModelData, camera: Vec3, atmosphere: &Atmosphere) {
        let Some(effect) = &mut self.charge else {
            return;
        };
        if self.phase != Some(g.phase) || g.time < self.time {
            *effect = effect.fork_cached();
        }
        self.phase = Some(g.phase);
        self.time = g.time;
        if g.kind != Kind::Heart || !matches!(g.phase, Phase::Charge | Phase::Slam) {
            return;
        }
        let transform = Transform {
            translation: g.feet,
            rotation: Quat::from_rotation_z(g.yaw),
        };
        // This Art belongs to one resident/model for the life of the visit.
        let name = g.clip();
        let slot = self.charge_timelines.iter().position(|(clip, _)| *clip == name)
            .unwrap_or_else(|| {
                let clip = &data.clips[name];
                let timeline = data.events.emitter_timeline(name, clip.duration(), clip.frame_time, false);
                self.charge_timelines.push((name, timeline));
                self.charge_timelines.len() - 1
            });
        let (_, emitters) = &self.charge_timelines[slot];
        effect.draw(
            g.time,
            g.scale,
            |at, tag| {
                if let Some(tag) = tag {
                    let local = data.tag(g.clip(), at, tag);
                    Transform {
                        translation: transform.point(local.translation * g.scale),
                        rotation: transform.rotation * local.rotation,
                    }
                } else {
                    transform
                }
            },
            |name, at, default| emitters.enabled(name, at, default),
            camera,
            atmosphere,
        );
    }
}
impl Puppet {
    pub(crate) fn draw_royale_card(&mut self, guard: &Guard, bright: bool, camera: Vec3,
        atmosphere: &Atmosphere, pose: &mut Vec<Transform>) {
        self.material.atmosphere(atmosphere, camera);
        self.model.draw_card_inner(guard, bright, &self.material, &self.overrides, Some(pose));
    }
}
impl ModelArt {
    pub(super) fn draw_card(
        &mut self,
        g: &Guard,
        fullbright: bool,
        material: &crate::character::SkinMaterial,
        overrides: &PoseOverrides,
    ) {
        self.draw_card_inner(g, fullbright, material, overrides, None);
    }

    fn draw_card_inner(&mut self, g: &Guard, fullbright: bool,
        material: &crate::character::SkinMaterial, overrides: &PoseOverrides,
        mut pose: Option<&mut Vec<Transform>>) {
        // Skip the pose and event samples of a draw that would emit nothing.
        if g.draws_nothing(self.data.as_ref()) {
            return;
        }
        let _frozen_consumer = crate::character::skinning::CullGuard::publication_reason(
            g.frozen, crate::phase_census::FROZEN);
        let time = g.sample_time(self.data.as_ref());
        let fade = g.fade(self.data.as_ref());
        let clip = &self.data.clips[g.clip()];
        let owned;
        let local = if let Some(pose) = pose.as_deref_mut() {
            sample_card_pose(clip, time, g.loops(), pose);
            pose.as_slice()
        } else {
            owned = clip.sample(time, g.loops());
            &owned
        };
        let visual =
            self.data
                .events
                .visual(g.clip(), time, clip.duration(), clip.frame_time, g.loops());
        if fade > 0. {
            let mut feet = g.feet;
            let scale = if g.kind == Kind::Heart || g.frozen {
                g.scale * fade
            } else {
                feet.z -= (1. - fade) * 100. * g.scale;
                g.scale
            };
            material.bind();
            self.draw_pose_with_overrides(
                local,
                0.,
                time,
                g.health > 0.,
                Transform {
                    translation: feet,
                    rotation: Quat::from_rotation_z(g.yaw),
                },
                scale,
                fullbright,
                !g.dismember.severed,
                &visual,
                g.dismember.severed.then_some(("top*", "cap_body", false)),
                overrides,
            );
            if g.frozen {
                self.draw_frozen();
            }
        }
        if let Some(fragment) = &g.dismember.fragment {
            let clip = &self.data.clips["death_top"];
            let owned;
            let local = if let Some(pose) = pose {
                sample_card_pose(clip, g.dismember.age, false, pose);
                pose.as_slice()
            } else {
                owned = clip.sample(g.dismember.age, false);
                &owned
            };
            let visual = self.data.events.visual(
                "death_top",
                g.dismember.age,
                clip.duration(),
                clip.frame_time,
                false,
            );
            material.draw_dissolving(g.dismember.fade(), || {
                self.draw_pose_with_overrides(
                    local,
                    0.,
                    g.dismember.age,
                    false,
                    fragment.transform(),
                    g.scale,
                    fullbright,
                    false,
                    &visual,
                    Some(("top*", "cap_body", true)),
                    overrides,
                )
            });
        }
    }
}

/// Same interpolation as Animation::sample, with a caller-owned output vector.
/// Keep the frame calculation and per-bone blend order identical to the shared sampler.
fn sample_card_pose(clip: &crate::skeletal::Animation, time: f32, looping: bool, out: &mut Vec<Transform>) {
    #[cfg(any(target_os = "vita", feature = "sim_maps_probe"))]
    crate::viewer::sim_audit::sample_stack("skeletal_sample");
    let _work = crate::npc::profile::work(crate::npc::profile::Phase::Animation);
    crate::character::skinning::prepared::sample_into(clip as *const _ as usize, time, looping, out, |out| {
        let n = clip.frames.len();
        let frame = if looping {
            time.max(0.).rem_euclid(clip.duration()) / clip.frame_time
        } else {
            (time.max(0.) / clip.frame_time).min((n - 1) as f32)
        };
        let a = frame.floor() as usize % n;
        let b = if looping { (a + 1) % n } else { (a + 1).min(n - 1) };
        let t = frame.fract();
        out.clear();
        out.extend(clip.frames[a].pose.iter().zip(&clip.frames[b].pose).map(|(&x, &y)| x.blend(y, t)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn card_pose_scratch_matches_shared_sampler_at_clip_boundaries() {
        use crate::skeletal::{Animation, Frame};
        let clip = Animation {
            frames: (0..18).map(|i| Frame {
                pose: (0..7).map(|bone| Transform {
                    translation: Vec3::new(i as f32, -(bone as f32), (i * bone) as f32 / 31.),
                    rotation: Quat::from_rotation_z((i + bone) as f32 * 0.19),
                }).collect(), delta: Vec3::ZERO, min: Vec3::ZERO, max: Vec3::ONE,
            }).collect(),
            frame_time: 0.05, distance: 0.,
        };
        let mut scratch = Vec::with_capacity(7);
        let ptr = scratch.as_ptr();
        for looping in [false, true] {
            for time in [-1., -0., 0.035, 0.05, 0.8999999, 0.9, 1.8, 24.7] {
                sample_card_pose(&clip, time, looping, &mut scratch);
                let reference = clip.sample(time, looping);
                assert_eq!(scratch.len(), reference.len());
                for (a, b) in scratch.iter().zip(reference) {
                    assert_eq!(a.translation.to_array().map(f32::to_bits), b.translation.to_array().map(f32::to_bits));
                    assert_eq!(a.rotation.to_array().map(f32::to_bits), b.rotation.to_array().map(f32::to_bits));
                }
                assert_eq!(scratch.as_ptr(), ptr);
            }
        }
    }
}
