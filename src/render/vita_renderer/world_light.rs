//! Already-selected world lights per static opaque chunk. No scene queries, persistent
//! light IDs or additional draw pass. The lit program belongs exclusively to vitaGL.
//!
//! `world_dlight` alone keeps the first program: the strongest light, radial falloff, added as
//! unlit texture times light. `world_dlight_retail` (R4, DR-09/DR-10) draws the retail receiver in
//! the same draw: up to two lights per group, the projected lobe and plane distance, and the two
//! native blends over the lit colour. A light past the second is a recorded tier loss.
use super::*;

pub(super) fn base_receiver(r: &Recipe, immutable: bool) -> bool {
    immutable && submit::static_opaque(r) && r.rank == 0 && r.lit && r.stage.alpha_test == 0
}

/// Lights a group draws with in the retail receiver. A third overlapping light is dropped.
pub(super) const RETAIL_LIGHTS: usize = 2;

#[derive(Clone, Copy)]
struct Light {
    position: Vec3,
    color: Vec3,
    radius_squared: f32,
    inv_radius: f32,
    /// The published `additive` flag: `B + (1 - B) S` instead of `B + B S`.
    additive: bool,
}

impl Light {
    fn new(position: Vec3, color: Vec3, radius: f32, additive: bool) -> Option<Self> {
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
            additive,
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

/// The lights one group draws with: snapshot slots, the strongest first for the legacy
/// program, in publication order for the retail one (its passes accumulate in that order).
/// `dropped` counts overlapping lights past the program's limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pick {
    pub first: usize,
    pub second: Option<usize>,
    pub dropped: usize,
}

/// A selected light's slot is meaningful only in this snapshot. Submission never stores
/// a slot in a group, parameter, uniform class, visibility cache or GXM record.
pub(super) struct Snapshot {
    lights: [Option<Light>; 8],
    per_group: usize,
}
impl Snapshot {
    /// `retail`: two lights per group and the published blend flag.
    pub fn selected(retail: bool) -> Option<Self> {
        Self::from_packed(crate::lighting::packed(false, true), retail)
    }

    /// `lighting::packed` writes position and radius, then colour and an on word per light.
    /// An on word above 1.5 marks an additive light (`lighting::Light::additive`); 1 is regular.
    fn from_packed(packed: [[f32; 4]; 16], retail: bool) -> Option<Self> {
        let lights = std::array::from_fn(|i| {
            let p = Vec4::from_array(packed[i * 2]);
            let c = Vec4::from_array(packed[i * 2 + 1]);
            if c.w == 0. {
                return None;
            }
            Light::new(p.truncate(), c.truncate(), p.w, c.w > 1.5)
        });
        lights
            .iter()
            .any(Option::is_some)
            .then_some(Self { lights, per_group: if retail { RETAIL_LIGHTS } else { 1 } })
    }

    /// The published world list as the renderer would see it, the `additive` flag included.
    /// The device path reads `lighting::packed`, which carries the flag once its on word does.
    #[cfg(test)]
    pub fn from_lights(lights: &[crate::lighting::Light], retail: bool) -> Option<Self> {
        let mut packed = [[0.; 4]; 16];
        for (i, l) in lights.iter().filter(|l| !l.only_models).take(8).enumerate() {
            packed[i * 2] = l.position.extend(l.radius).to_array();
            packed[i * 2 + 1] = l.color.extend(if l.additive { 2. } else { 1. }).to_array();
        }
        Self::from_packed(packed, retail)
    }

    #[cfg(test)]
    fn strongest(&self, min: Vec3, max: Vec3) -> Option<usize> {
        self.pick(min, max).map(|p| p.first)
    }

    fn pick(&self, min: Vec3, max: Vec3) -> Option<Pick> {
        if !min.is_finite() || !max.is_finite() || !min.cmple(max).all() {
            return None;
        }
        let mut best: [Option<(usize, f32)>; RETAIL_LIGHTS] = [None; RETAIL_LIGHTS];
        let mut overlapping = 0;
        for (i, light) in self.lights.iter().enumerate() {
            let Some(strength) = light.and_then(|l| l.strength_at(min, max)) else { continue };
            overlapping += 1;
            // Leave exact ties in the selection's stable publication order.
            if best[0].is_none_or(|(_, s)| strength > s) {
                best[1] = best[0];
                best[0] = Some((i, strength));
            } else if best[1].is_none_or(|(_, s)| strength > s) {
                best[1] = Some((i, strength));
            }
        }
        let (first, _) = best[0]?;
        let second = best[1].filter(|_| self.per_group > 1).map(|(i, _)| i);
        let (first, second) = match second {
            Some(second) if second < first => (second, Some(first)),
            _ => (first, second),
        };
        Some(Pick { first, second, dropped: overlapping - 1 - usize::from(second.is_some()) })
    }

    pub fn for_group(&self, group: &Group) -> Option<Pick> {
        // Only identity-model static geometry is admitted, so these are already render-space bounds.
        group
            .dlight_receiver
            .then(|| self.pick(group.min, group.max))
            .flatten()
    }

    /// The legacy program's eight words: position, 1/r, colour, 0.
    fn legacy_payload(&self, id: usize) -> [f32; 8] {
        let Light { position, color, inv_radius, .. } = self.lights[id].expect("selected light");
        [position.x, position.y, position.z, inv_radius, color.x, color.y, color.z, 0.]
    }

    /// One retail slot: position and 1/r, then the colour as the light's vertex bytes carry it
    /// (0..1) and its blend, 1 for additive.
    fn retail_slot(&self, id: usize) -> ([f32; 4], [f32; 4]) {
        let Light { position, color, inv_radius, additive, .. } = self.lights[id].expect("selected light");
        let color = color.clamp(Vec3::ZERO, Vec3::ONE);
        (position.extend(inv_radius).to_array(), color.extend(f32::from(additive)).to_array())
    }

    /// The lit program's light words, in `shader::lit_meta` order: `WorldLightPos`,
    /// `WorldLightColor`, then for the retail program `WorldLight1Pos`, `WorldLight1Color`.
    pub fn payload(&self, pick: Pick) -> [f32; 16] {
        let mut words = [0.; 16];
        if self.per_group == 1 {
            words[..8].copy_from_slice(&self.legacy_payload(pick.first));
            return words;
        }
        let (pos, color) = self.retail_slot(pick.first);
        words[..4].copy_from_slice(&pos);
        words[4..8].copy_from_slice(&color);
        if let Some(second) = pick.second {
            let (pos, color) = self.retail_slot(second);
            words[8..12].copy_from_slice(&pos);
            words[12..16].copy_from_slice(&color);
        }
        words
    }
}

/// The retail projected lobe, `gfx/2d/proj_lobe.tga`: 64 x 64, grey, black edge. Filtered and
/// clamped, so coordinates past the edge read the black border. Uncompressed. None when the
/// game data lacks it; the retail receiver then stays off.
pub(crate) fn lobe(assets: &mut crate::assets::Assets) -> Option<Texture2D> {
    const PATH: &str = "gfx/2d/proj_lobe.tga";
    let image = crate::texture::decode(assets, PATH)
        .map_err(|e| eprintln!("[lg/vita-renderer] world_dlight_retail lobe {PATH}: {e:#}"))
        .ok()?;
    let texture = Texture2D::from_rgba8(image.width, image.height, &image.pixels);
    texture.set_filter(FilterMode::Linear);
    unsafe {
        get_internal_gl().quad_context.texture_set_wrap(texture.raw_miniquad_id(),
            macroquad::miniquad::TextureWrap::Clamp, macroquad::miniquad::TextureWrap::Clamp);
    }
    Some(texture)
}

pub(super) struct Program {
    shader: ShaderId,
    pub pipelines: [Pipeline; 3],
    fields: super::super::uniform_fields::Cache,
    /// Light words after the 143 world words: 8 legacy, 16 retail.
    words: usize,
    pub retail: bool,
}
impl Program {
    /// `vertex` and `fragment` are the world program the lit groups would otherwise draw with,
    /// with the folded detail already in it when `detail`.
    pub fn new(
        ctx: &mut dyn RenderingBackend,
        attributes: &[VertexAttribute],
        vertex: &str,
        fragment: &str,
        blend: (Option<BlendState>, Option<BlendState>),
        retail: bool,
        detail: bool,
    ) -> Result<Self> {
        let (vertex, fragment): (std::borrow::Cow<str>, String) = if retail {
            (shader::retail_dlight_vertex(vertex).into(), shader::retail_dlight_fragment(fragment))
        } else {
            (vertex.into(), shader::dlight_fragment(fragment))
        };
        let meta = shader::lit_meta(retail, detail);
        let _name = crate::shader_cache::Name::new(if retail { "retained-world-dlight-retail" } else { "retained-world-dlight-1" });
        crate::frame_profile::shader_creation();
        let shader = ctx.new_shader(
            ShaderSource::Glsl {
                vertex: &vertex,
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
            fields: super::super::uniform_fields::Cache::new(shader::lit_meta(retail, detail)),
            words: if retail { 16 } else { 8 },
            retail,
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
        light: [f32; 16],
        cache_fields: bool,
    ) -> super::super::uniform_fields::Traffic {
        let mut values = [0.; 159];
        values[..143].copy_from_slice(uniforms.values());
        values[143..143 + self.words].copy_from_slice(&light[..self.words]);
        self.fields.apply(ctx, &values[..143 + self.words], cache_fields)
    }

    pub fn delete(self, ctx: &mut dyn RenderingBackend) {
        for pipeline in self.pipelines {
            ctx.delete_pipeline(pipeline);
        }
        ctx.delete_shader(self.shader);
    }
}

/// CPU references for one retail receiver pixel, as the lit program computes it.
#[cfg(test)]
pub(super) mod reference {
    use super::*;
    /// Per vertex: lobe coordinates and the byte-quantized plane modulation (`retailLight`).
    pub fn vertex(light: Vec3, inv_radius: f32, p: Vec3, n: Vec3) -> (Vec2, f32) {
        let d = light - p;
        let a = n.abs();
        let plane = if a.z >= a.x.max(a.y) { d.truncate() } else if a.y >= a.x { vec2(d.x, d.z) } else { vec2(d.y, d.z) };
        let k = 0.75 * inv_radius;
        let m = ((1. / inv_radius - d.dot(n).abs()) * (1.333_333_4 * k)).clamp(0., 1.);
        (Vec2::splat(0.5) + k * plane, (255. * m).floor() / 255.)
    }
    /// One light pass over the lit colour `b`, saturating (`RETAIL_LIGHT_RGB`).
    pub fn blend(b: Vec3, s: Vec3, additive: bool) -> Vec3 {
        let scale = if additive { Vec3::ONE - b } else { b };
        (b + scale * s).min(Vec3::ONE)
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
    fn light(position: Vec3, radius: f32, additive: bool) -> crate::lighting::Light {
        crate::lighting::Light { position, color: Vec3::ONE, radius, only_models: false, flare: false, additive }
    }

    #[test]
    fn sphere_aabb_uses_squared_corner_distance_and_stable_strength() {
        let light = Light::new(Vec3::ZERO, Vec3::ONE, 5., false).unwrap();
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
        let snapshot = Snapshot::from_packed(packed, false).unwrap();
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
            Snapshot::selected(false)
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
        let moved = Snapshot::selected(true).unwrap();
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
        assert!(Snapshot::selected(true).is_none());
        fixture_lights(Vec::new());
    }

    /// G0.1 capture 3: a regular light adds `D = B S` (measured `D/B` 0.257 on the light tile,
    /// 0.258 on the dark one), an additive light adds `D = (1 - B) S` (`D/(255 - B)` 0.208 on
    /// both). The ratios do not depend on the tile. The legacy program added unlit texture times
    /// light, so its ratio follows the lightmap instead.
    #[test]
    fn regular_and_additive_blends_hold_the_g01_ratios_on_light_and_dark_tiles() {
        // Two tiles of one texture under different lightmap values.
        let texture = Vec3::splat(0.9);
        let tiles = [Vec3::splat(0.85), Vec3::splat(0.25)];
        for (s, additive, ratio) in [(0.2575, false, 0.2575), (0.208, true, 0.208)] {
            for lightmap in tiles {
                let b = texture * lightmap;
                let lit = reference::blend(b, Vec3::splat(s), additive);
                let d = lit - b;
                let measured = if additive { d / (Vec3::ONE - b) } else { d / b };
                assert!((measured - Vec3::splat(ratio)).abs().max_element() < 1e-5, "{additive} {lightmap} {measured}");
                // 8-bit framebuffer: the measured three decimals survive quantization on both tiles.
                let q = |v: Vec3| (v * 255.).round();
                let (bq, lq) = (q(b), q(lit));
                let denominator = if additive { 255. - bq.x } else { bq.x };
                let byte_ratio = (lq.x - bq.x) / denominator;
                // One step of rounding on `D` over the measured denominator.
                assert!((byte_ratio - ratio).abs() <= 1. / denominator, "{additive} {lightmap} {byte_ratio}");
            }
        }
        // Saturation: a pass clamps at white, as the framebuffer does. An additive light can
        // only close the gap to white.
        assert_eq!(reference::blend(Vec3::splat(0.95), Vec3::splat(0.5), false), Vec3::ONE);
        let additive = reference::blend(Vec3::splat(0.95), Vec3::splat(0.5), true);
        assert!((additive - Vec3::splat(0.975)).abs().max_element() < 1e-6, "{additive}");
        assert_eq!(reference::blend(Vec3::splat(0.95), Vec3::splat(2.), true), Vec3::ONE);
        // The legacy term `texture S` divided by `B = texture L` is `S / L`: tile-dependent.
        let legacy = |lightmap: Vec3| (texture * 0.2575) / (texture * lightmap);
        assert!((legacy(tiles[0]) - legacy(tiles[1])).abs().max_element() > 0.5);
        // The shader expression is the reference's: `mix(B, 1 - B, additive) S`, clamped.
        for slot in ["WorldLightColor", "WorldLight1Color"] {
            assert!(shader::RETAIL_LIGHT_RGB.contains(&format!("rgb=min(rgb+mix(rgb,vec3(1.0)-rgb,{slot}.w)*s,vec3(1.0));")), "{slot}");
        }
    }

    #[test]
    fn two_overlapping_lights_accumulate_per_group_and_a_third_is_a_recorded_tier_loss() {
        let lights = [light(vec3(0., 0., 40.), 100., false), light(vec3(10., 0., 30.), 100., true),
            light(vec3(0., 5., 60.), 100., false), light(vec3(900., 0., 0.), 50., true)];
        let (min, max) = (vec3(-32., -32., 0.), vec3(32., 32., 0.));
        // Retail: the two strongest, in publication order; the third overlapping one is dropped.
        let retail = Snapshot::from_lights(&lights, true).unwrap();
        let strengths = [0, 1, 2].map(|i| retail.lights[i].unwrap().strength_at(min, max).unwrap());
        assert!(strengths[1] > strengths[0] && strengths[0] > strengths[2], "{strengths:?}");
        let pick = retail.pick(min, max).unwrap();
        assert_eq!(pick, Pick { first: 0, second: Some(1), dropped: 1 });
        let words = retail.payload(pick);
        assert_eq!(words[..8], [0., 0., 40., 0.01, 1., 1., 1., 0.], "regular slot: position, 1/r, colour, blend 0");
        assert_eq!(words[8..], [10., 0., 30., 0.01, 1., 1., 1., 1.], "additive slot: blend 1");
        // The legacy program keeps one light, the strongest, and its eight words.
        let legacy = Snapshot::from_lights(&lights, false).unwrap();
        let one = legacy.pick(min, max).unwrap();
        assert_eq!(one, Pick { first: 1, second: None, dropped: 2 });
        assert_eq!(legacy.payload(one)[8..], [0.; 8]);
        // One light: the second slot is empty, so its pass adds nothing.
        let single = Snapshot::from_lights(&lights[..1], true).unwrap();
        let alone = single.pick(min, max).unwrap();
        assert_eq!(alone, Pick { first: 0, second: None, dropped: 0 });
        assert_eq!(single.payload(alone)[8..], [0.; 8]);
        // Accumulation as two saturating passes in slot order, on the receiver at the origin.
        let p = Vec3::ZERO;
        let n = Vec3::Z;
        let b = Vec3::new(0.5, 0.3, 0.1);
        let lobe = |uv: Vec2| (1. - ((uv - Vec2::splat(0.5)).abs() * 2.).max_element()).max(0.);
        let mut rgb = b;
        for slot in [&words[..8], &words[8..]] {
            let (uv, m) = reference::vertex(Vec3::from_slice(&slot[..3]), slot[3], p, n);
            let s = Vec3::from_slice(&slot[4..7]) * (m * lobe(uv));
            rgb = reference::blend(rgb, s, slot[7] > 0.5);
        }
        let first = reference::blend(b, Vec3::splat(reference::vertex(vec3(0., 0., 40.), 0.01, p, n).1), false);
        assert!(rgb.cmpgt(first).all(), "the second light adds over the first: {rgb} {first}");
        assert!(rgb.cmple(Vec3::ONE).all());
    }

    #[test]
    fn the_additive_flag_reaches_the_lit_payload() {
        // Published `Light::additive` through the snapshot into the colour slot's blend word.
        for additive in [false, true] {
            let snapshot = Snapshot::from_lights(&[light(Vec3::ZERO, 64., additive)], true).unwrap();
            let pick = snapshot.pick(Vec3::splat(-1.), Vec3::ONE).unwrap();
            assert_eq!(snapshot.payload(pick)[7], f32::from(additive));
        }
        // The packed on word: 1 regular, above 1.5 additive. Every other reader tests > 0.5.
        let mut packed = [[0.; 4]; 16];
        packed[0] = [0., 0., 0., 64.];
        packed[1] = [1., 1., 1., 2.];
        let pick = |p: [[f32; 4]; 16]| { let s = Snapshot::from_packed(p, true).unwrap(); s.payload(s.pick(Vec3::ZERO, Vec3::ONE).unwrap())[7] };
        assert_eq!(pick(packed), 1.);
        packed[1][3] = 1.;
        assert_eq!(pick(packed), 0.);
        // Colours past 1 are the vertex bytes' ceiling.
        let bright = Snapshot::from_lights(&[crate::lighting::Light { color: vec3(2., 0.5, -1.), ..light(Vec3::ZERO, 64., false) }], true).unwrap();
        assert_eq!(bright.payload(bright.pick(Vec3::ZERO, Vec3::ONE).unwrap())[4..7], [1., 0.5, 0.]);
    }

    #[test]
    fn retail_projection_uses_the_dominant_axis_and_the_quantized_plane_distance() {
        let near = |a: Vec2, b: Vec2| assert!((a - b).abs().max_element() < 1e-6, "{a} {b}");
        // Face-on floor, light half a radius above: lobe centre, modulation 127/255.
        let (uv, m) = reference::vertex(vec3(0., 0., 50.), 0.01, Vec3::ZERO, Vec3::Z);
        near(uv, Vec2::splat(0.5));
        assert_eq!(m, 127. / 255.);
        // In-plane offset moves the lobe coordinate by 0.75/r per unit; plane distance 0 is full.
        let (uv, m) = reference::vertex(vec3(20., -40., 0.), 0.01, Vec3::ZERO, Vec3::Z);
        near(uv, vec2(0.5 + 0.15, 0.5 - 0.3));
        assert_eq!(m, 1.);
        // A grazing wall (normal X) projects onto YZ; Y wins a tie with X, Z wins a three-way tie.
        let (uv, _) = reference::vertex(vec3(30., 20., 10.), 0.01, Vec3::ZERO, Vec3::X);
        near(uv, vec2(0.5 + 0.15, 0.5 + 0.075));
        let (uv, _) = reference::vertex(vec3(30., 20., 10.), 0.01, Vec3::ZERO, vec3(1., 1., 0.).normalize());
        near(uv, vec2(0.5 + 0.225, 0.5 + 0.075));
        let (uv, _) = reference::vertex(vec3(30., 20., 10.), 0.01, Vec3::ZERO, Vec3::ONE.normalize());
        near(uv, vec2(0.5 + 0.225, 0.5 + 0.15));
        // Past the radius along the normal: nothing.
        assert_eq!(reference::vertex(vec3(0., 0., 101.), 0.01, Vec3::ZERO, Vec3::Z).1, 0.);
        // The vertex program holds the same expressions.
        for line in ["highp vec2 plane=a.z>=max(a.x,a.y)?d.xy:(a.y>=a.x?d.xz:d.yz);",
                     "highp float m=clamp((1.0/light.w-abs(dot(d,n)))*(1.333333373*k),0.0,1.0);",
                     "return vec3(vec2(0.5)+k*plane,floor(255.0*m)/255.0);"] {
            assert!(shader::RETAIL_LIGHT_VERTEX.contains(line), "{line}");
        }
    }

    #[test]
    fn stock_projected_lobe_is_a_bordered_64_square() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let image = crate::texture::decode(&mut assets, "gfx/2d/proj_lobe.tga")?;
        assert_eq!((image.width, image.height), (64, 64));
        let red = |x: usize, y: usize| image.pixels[(y * 64 + x) * 4];
        assert_eq!([red(31, 31), red(32, 32), red(31, 32)], [251, 251, 251], "centre texels");
        // Clamped sampling past the edge reads the black border, so the lobe ends there.
        assert!((0..64).all(|i| red(i, 0) == 0 && red(0, i) == 0 && red(i, 63) == 0 && red(63, i) == 0));
        assert_eq!([red(8, 31), red(16, 31), red(24, 31)], [65, 130, 195]);
        Ok(())
    }
}
