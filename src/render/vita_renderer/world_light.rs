//! One already-selected world light per static opaque chunk. No scene queries, persistent
//! light IDs or additional draw pass. The lit program belongs exclusively to vitaGL.
use super::*;

pub(super) fn base_receiver(r: &Recipe, immutable: bool) -> bool {
    immutable && submit::static_opaque(r) && r.rank == 0 && r.lit && r.stage.alpha_test == 0
}

#[derive(Clone, Copy)]
struct Light {
    position: Vec3,
    color: Vec3,
    radius_squared: f32,
    inv_radius: f32,
}

impl Light {
    fn new(position: Vec3, color: Vec3, radius: f32) -> Option<Self> {
        let radius_squared = radius * radius;
        let inv_radius = radius.recip();
        (position.is_finite()
            && color.is_finite()
            && color != Vec3::ZERO
            && radius > 0.
            && radius_squared > 0.
            && radius_squared.is_finite()
            && inv_radius.is_finite())
        .then_some(Self {
            position,
            color,
            radius_squared,
            inv_radius,
        })
    }

    fn strength_at(self, min: Vec3, max: Vec3) -> Option<f32> {
        let delta = (min - self.position)
            .max(self.position - max)
            .max(Vec3::ZERO);
        let distance_squared = delta.length_squared();
        if distance_squared > self.radius_squared {
            return None;
        }
        let d = (1. - distance_squared / self.radius_squared).max(0.);
        Some((d * d) * self.color.abs().max_element())
    }
}

/// A selected light's slot is meaningful only in this snapshot. Submission never stores
/// a slot in a group, parameter, uniform class, visibility cache or GXM record.
pub(super) struct Snapshot {
    lights: [Option<Light>; 8],
}
impl Snapshot {
    pub fn selected() -> Option<Self> {
        Self::from_packed(crate::lighting::packed(false, true))
    }

    fn from_packed(packed: [[f32; 4]; 16]) -> Option<Self> {
        let lights = std::array::from_fn(|i| {
            let p = Vec4::from_array(packed[i * 2]);
            let c = Vec4::from_array(packed[i * 2 + 1]);
            if c.w == 0. {
                return None;
            }
            Light::new(p.truncate(), c.truncate(), p.w)
        });
        lights
            .iter()
            .any(Option::is_some)
            .then_some(Self { lights })
    }

    fn strongest(&self, min: Vec3, max: Vec3) -> Option<usize> {
        if !min.is_finite() || !max.is_finite() || !min.cmple(max).all() {
            return None;
        }
        let mut best = None;
        for (i, light) in self.lights.iter().enumerate() {
            if let Some(strength) = light.and_then(|l| l.strength_at(min, max)) {
                // Leave exact ties in the selection's stable publication order.
                if best.is_none_or(|(_, previous)| strength > previous) {
                    best = Some((i, strength));
                }
            }
        }
        best.map(|(i, _)| i)
    }

    pub fn for_group(&self, group: &Group) -> Option<usize> {
        // Only identity-model static geometry is admitted, so these are already render-space bounds.
        group
            .dlight_receiver
            .then(|| self.strongest(group.min, group.max))
            .flatten()
    }

    pub fn payload(&self, id: usize) -> [f32; 8] {
        let Light {
            position,
            color,
            inv_radius,
            ..
        } = self.lights[id].expect("selected light");
        [
            position.x, position.y, position.z, inv_radius, color.x, color.y, color.z, 0.,
        ]
    }
}

pub(super) struct Program {
    shader: ShaderId,
    pub pipelines: [Pipeline; 3],
    fields: super::super::uniform_fields::Cache,
}
impl Program {
    pub fn new(
        ctx: &mut dyn RenderingBackend,
        attributes: &[VertexAttribute],
        vertex: &str,
        fragment: &str,
        blend: (Option<BlendState>, Option<BlendState>),
    ) -> Result<Self> {
        let fragment = shader::dlight_fragment(fragment);
        let meta = shader::dlight_meta();
        let _name = crate::shader_cache::Name::new("retained-world-dlight-1");
        crate::frame_profile::shader_creation();
        let shader = ctx.new_shader(
            ShaderSource::Glsl {
                vertex,
                fragment: &fragment,
            },
            meta,
        )?;
        let pipelines = [CullFace::Nothing, CullFace::Back, CullFace::Front].map(|cull_face| {
            crate::frame_profile::pipeline_creation();
            ctx.new_pipeline(
                &[BufferLayout {
                    stride: 52,
                    ..Default::default()
                }],
                attributes,
                shader,
                PipelineParams {
                    depth_test: Comparison::LessOrEqual,
                    depth_write: true,
                    front_face_order: FrontFaceOrder::Clockwise,
                    cull_face,
                    color_blend: blend.0,
                    alpha_blend: blend.1,
                    ..Default::default()
                },
            )
        });
        Ok(Self {
            shader,
            pipelines,
            fields: super::super::uniform_fields::Cache::new(shader::dlight_meta()),
        })
    }

    pub fn track(&self, resources: &mut ConstructionResources) {
        resources.shaders.push(self.shader);
        resources.pipelines.extend(self.pipelines);
    }

    pub fn apply(
        &mut self,
        ctx: &mut dyn RenderingBackend,
        uniforms: &shader::Uniforms,
        light: [f32; 8],
        cache_fields: bool,
    ) -> super::super::uniform_fields::Traffic {
        let mut values = [0.; 151];
        values[..143].copy_from_slice(uniforms.values());
        values[143..].copy_from_slice(&light);
        self.fields.apply(ctx, &values, cache_fields)
    }

    pub fn delete(self, ctx: &mut dyn RenderingBackend) {
        for pipeline in self.pipelines {
            ctx.delete_pipeline(pipeline);
        }
        ctx.delete_shader(self.shader);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pack(position: Vec3, radius: f32, intensity: f32) -> [[f32; 4]; 2] {
        [
            position.extend(radius).to_array(),
            Vec3::splat(intensity).extend(1.).to_array(),
        ]
    }

    #[test]
    fn sphere_aabb_uses_squared_corner_distance_and_stable_strength() {
        let light = Light::new(Vec3::ZERO, Vec3::ONE, 5.).unwrap();
        assert_eq!(
            light.strength_at(vec3(3., 4., 0.), vec3(9., 9., 2.)),
            Some(0.)
        );
        assert_eq!(light.strength_at(vec3(4., 4., 0.), vec3(9., 9., 2.)), None);
        assert_eq!(light.strength_at(-Vec3::ONE, Vec3::ONE), Some(1.));
        let mut packed = [[0.; 4]; 16];
        packed[..2].copy_from_slice(&pack(vec3(3., 0., 0.), 4., 1.));
        packed[2..4].copy_from_slice(&pack(Vec3::ZERO, 4., 0.6));
        packed[4..6].copy_from_slice(&pack(Vec3::ZERO, 4., 0.6));
        let snapshot = Snapshot::from_packed(packed).unwrap();
        assert_eq!(snapshot.strongest(Vec3::ZERO, Vec3::ONE), Some(1));
        assert_eq!(snapshot.strongest(Vec3::splat(20.), Vec3::splat(25.)), None);
        assert_eq!(snapshot.strongest(Vec3::ONE, Vec3::ZERO), None);
    }

    #[test]
    fn a_fresh_snapshot_clears_stale_ids_and_ignores_models_only_or_invalid_lights() {
        use crate::lighting::{fixture_lights, Light};
        let light = Light {
            position: Vec3::ZERO,
            color: Vec3::ONE,
            radius: 32.,
            only_models: false,
            flare: false,
            additive: false,
        };
        fixture_lights(vec![light]);
        assert_eq!(
            Snapshot::selected()
                .unwrap()
                .strongest(Vec3::ZERO, Vec3::ONE),
            Some(0)
        );
        fixture_lights(vec![
            Light {
                only_models: true,
                ..light
            },
            Light {
                radius: f32::NAN,
                ..light
            },
            Light {
                position: Vec3::splat(1000.),
                ..light
            },
        ]);
        let moved = Snapshot::selected().unwrap();
        assert_eq!(moved.strongest(Vec3::ZERO, Vec3::ONE), None);
        assert_eq!(
            moved.strongest(Vec3::splat(1000.), Vec3::splat(1001.)),
            Some(2)
        );
        fixture_lights(vec![
            Light {
                only_models: true,
                ..light
            },
            Light {
                radius: f32::INFINITY,
                ..light
            },
        ]);
        assert!(Snapshot::selected().is_none());
        fixture_lights(Vec::new());
    }
}
