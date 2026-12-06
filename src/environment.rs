//! Authored distance atmosphere and bounded fog volumes. The far-plane fog is linear in planar eye
//! depth from 0 to the far plane (`0x46da80`, DR-14), as the G0.1 Windows captures measured.
use crate::{assets::Assets, bsp::Bsp, texture::MaterialSpec};
use anyhow::Result;
use macroquad::prelude::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub struct Volume {
    pub min: Vec3,
    pub max: Vec3,
    pub color: Vec4,
}
#[derive(Clone, Default)]
pub struct Atmosphere {
    pub distance: Vec4,
    pub volumes: Vec<Volume>,
    pub liquid: Vec4,
    /// Worldspawn `farplane_cull`: retail culls geometry beyond an active far plane unless the
    /// key turns it off (the world setup sets the flag to 1, G0.2 3.1).
    #[cfg_attr(not(feature = "vita_renderer"), allow(dead_code))]
    pub far_cull: bool,
}
impl Atmosphere {
    pub fn load(
        assets: &mut Assets,
        name: &str,
        map: &Bsp,
        specs: &BTreeMap<String, MaterialSpec>,
    ) -> Result<Self> {
        let script = format!("maps/{name}.scr");
        let worldspawn = map.world_farplane()?;
        let distance = if assets.contains(&script) {
            literal_farplane(&String::from_utf8_lossy(&assets.read(&script)?))
        } else {
            None
        }
        .or_else(|| worldspawn_farplane(&worldspawn))
        .unwrap_or(Vec4::ZERO);
        let mut volumes = Vec::new();
        for fog in &map.fogs {
            let Some(color) = specs.get(&fog.shader).and_then(|s| s.fog) else {
                continue;
            };
            let mut min = Vec3::splat(f32::NEG_INFINITY);
            let mut max = Vec3::splat(f32::INFINITY);
            let mut axial = true;
            for &p in &map.side_planes[map.brushes[fog.brush].sides.clone()] {
                let p = map.planes[p];
                let mut found = false;
                for axis in 0..3 {
                    if p.normal[axis].abs() > 0.99999 {
                        if p.normal[axis] > 0. {
                            max[axis] = max[axis].min(p.distance);
                        } else {
                            min[axis] = min[axis].max(-p.distance);
                        }
                        found = true;
                    }
                }
                axial &= found;
            }
            if axial && min.is_finite() && max.is_finite() {
                volumes.push(Volume {
                    min,
                    max,
                    color: Vec4::from_array(color),
                });
            } else {
                eprintln!(
                    "Fog volume {} has non-axial planes; not yet rendered",
                    fog.shader
                );
            }
        }
        anyhow::ensure!(
            volumes.len() <= 2,
            "More than two fog volumes are not supported"
        );
        Ok(Self {
            distance,
            volumes,
            liquid: Vec4::ZERO,
            far_cull: worldspawn.cull.unwrap_or(true),
        })
    }
    pub fn apply(&self, material: &Material, camera: Vec3) {
        material.set_uniform("FogEye", camera);
        material.set_uniform("DistanceFog", self.distance);
        material.set_uniform("LiquidFog", self.liquid);
        for (i, prefix) in ["FogA", "FogB"].iter().enumerate() {
            let v = self.volumes.get(i).copied().unwrap_or(Volume {
                min: Vec3::ZERO,
                max: Vec3::ZERO,
                color: Vec4::ZERO,
            });
            material.set_uniform(&format!("{prefix}Min"), v.min);
            material.set_uniform(&format!("{prefix}Max"), v.max);
            material.set_uniform(prefix, v.color);
        }
    }
    pub fn background(&self) -> Color {
        if self.liquid.w > 0. {
            Color::new(self.liquid.x, self.liquid.y, self.liquid.z, 1.)
        } else if self.distance.w > 0. {
            Color::new(self.distance.x, self.distance.y, self.distance.z, 1.)
        } else {
            Color::from_hex(0x202633)
        }
    }
}
/// The worldspawn `farplane` and `farplane_color` keys (DR-15): centipede1 2500 and utemple 1500.
/// A colour without a distance (hedge2, hedge3) draws no fog, as retail does at distance 0. A
/// distance without a colour takes the `r_farplane_color` default, mid grey.
pub fn worldspawn_farplane(far: &crate::bsp::FarPlane) -> Option<Vec4> {
    let distance = far.distance.filter(|d| *d > 0.)?;
    Some(far.color.unwrap_or(Vec3::splat(0.5)).extend(distance))
}
/// Read only an unambiguous literal declaration. Conditional/changing settings need the future VM.
pub fn literal_farplane(text: &str) -> Option<Vec4> {
    let mut found = Vec::new();
    for line in crate::materials::lines(text) {
        let s = line.join(" ");
        let Some(rest) = s
            .strip_prefix("setfarplane(")
            .or_else(|| s.strip_prefix("setfarplane ("))
        else {
            continue;
        };
        let values = rest
            .split(|c: char| c.is_whitespace() || "'\",();".contains(c))
            .filter(|s| !s.is_empty())
            .map(str::parse::<f32>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?;
        if values.len() != 4 || values.iter().any(|v| !v.is_finite()) || values[3] <= 0. {
            return None;
        }
        found.push(Vec4::new(values[0], values[1], values[2], values[3]));
    }
    if found.len() == 1 {
        found.pop()
    } else {
        None
    }
}
pub fn uniforms() -> Vec<UniformDesc> {
    vec![
        UniformDesc::new("FogEye", UniformType::Float3),
        UniformDesc::new("DistanceFog", UniformType::Float4),
        UniformDesc::new("LiquidFog", UniformType::Float4),
        UniformDesc::new("FogAMin", UniformType::Float3),
        UniformDesc::new("FogAMax", UniformType::Float3),
        UniformDesc::new("FogA", UniformType::Float4),
        UniformDesc::new("FogBMin", UniformType::Float3),
        UniformDesc::new("FogBMax", UniformType::Float3),
        UniformDesc::new("FogB", UniformType::Float4),
    ]
}
pub fn fragment(source: &str) -> String {
    // Adapted from NextOs-Ports/Looking-Glass-NextOS 005adaa (felc18-blip).
    #[cfg(feature = "vita_renderer")]
    if crate::render::vita_renderer::config().simple_fog {
        // Legacy volume layers also refer directly to FogA/B and fogLength.
        let declarations = FOG.split_once("float slab(").unwrap().0;
        let simple = format!("{declarations}\nfloat fogLength(vec3 lo,vec3 hi){{return 0.0;}}\nvec3 fogged(vec3 rgb,float additive){{return rgb;}}\n");
        return source.replace("// FOG", &simple);
    }
    source.replace("// FOG", FOG)
}
/// Opaque stages have Alpha.z = 0. Specialize their fog targets and compile
/// out volume slots absent from this map. Keep the original arithmetic,
/// precision qualifiers and order for every live factor and mix.
#[cfg(feature = "vita_renderer")]
pub(crate) fn opaque_fog(source: &str, volume_slots: usize) -> String {
    let mut block = FOG.replace(" if(additive<-0.5)return rgb;\n", "")
        .replace(" vec3 neutral=additive>2.5?vec3(0.5):vec3(1.0);\n", "")
        .replace("vec3 fogged(vec3 rgb,float additive)", "vec3 fogged(vec3 rgb)")
        .replace("additive>1.5?neutral:", "")
        .replace(".rgb*(1.0-additive)", ".rgb");
    if volume_slots < 2 {
        block = block.lines().filter(|line| {
            (volume_slots > 0 || !line.contains("FogA")) && !line.contains("FogB")
        }).collect::<Vec<_>>().join("\n");
    }
    if volume_slots == 0 {
        let start = block.find("float slab(").unwrap();
        let end = block.find("vec3 fogged(").unwrap();
        block.replace_range(start..end, "");
    }
    if volume_slots > 0 {
        // The volume calculation used a highp length independently of the
        // mediump distance/liquid factor. Share the highp result and round
        // dist at the original assignment for those two factors.
        block = block.replace("vec3 lo,vec3 hi){\n highp vec3 d=worldPosition-FogEye;",
                "vec3 lo,vec3 hi,highp vec3 d,highp float rayLength){\n")
            .replace("*length(d)*valid", "*rayLength*valid")
            .replace("float dist=length(worldPosition-FogEye);",
                "highp vec3 d=worldPosition-FogEye;\n highp float rayLength=length(d);\n float dist=rayLength;")
            .replace("fogLength(FogAMin,FogAMax)", "fogLength(FogAMin,FogAMax,d,rayLength)")
            .replace("fogLength(FogBMin,FogBMax)", "fogLength(FogBMin,FogBMax,d,rayLength)");
    }
    source.replace("// FOG", &block).replace("fogged(rgb,Alpha.z)", "fogged(rgb)")
}

/// Same fog factors as the fragment path, evaluated at the submitted
/// (possibly deformed) vertices and interpolated through clipping/rasterization.
#[cfg(feature = "vita_renderer")]
pub(crate) fn vertex_fog(source: &str) -> String {
    let helpers = FOG.split_once("vec3 fogged(").unwrap().0
        .replace("varying highp vec3 worldPosition;\n", "");
    let block = format!(r#"precision mediump float;
varying mediump vec4 FogFactors;
{helpers}
vec4 fogFactors(float planar){{
 float dist=length(worldPosition-FogEye);
 vec4 factors=vec4(0.0);
 if(DistanceFog.w>0.0)factors.x=clamp(planar/DistanceFog.w,0.0,1.0);
 if(FogA.w>0.0)factors.y=clamp(fogLength(FogAMin,FogAMax)/FogA.w,0.0,1.0);
 if(FogB.w>0.0)factors.z=clamp(fogLength(FogBMin,FogBMax)/FogB.w,0.0,1.0);
 if(LiquidFog.w>0.0)factors.w=clamp(0.12+dist/LiquidFog.w,0.0,0.96);
 return factors;
}}
precision highp float;
void main(){{"#);
    // The clip-space w of the vertex is its planar eye depth. Recompute it rather than read
    // gl_Position back.
    const POSITION: &str = " gl_Position=Mvp*vec4(p,1.0);";
    assert_eq!(source.matches(POSITION).count(), 1, "vertex fog needs the world vertex position");
    source.replace("void main(){", &block)
        .replace(POSITION, &format!("{POSITION}\n FogFactors=fogFactors((Mvp*vec4(p,1.0)).w);"))
}

#[cfg(feature = "vita_renderer")]
pub(crate) fn interpolated_fog(source: &str, volume_slots: usize) -> String {
    let a = if volume_slots >= 1 { " rgb=mix(rgb,FogA.rgb,FogFactors.y);\n" } else { "" };
    let b = if volume_slots >= 2 { " rgb=mix(rgb,FogB.rgb,FogFactors.z);\n" } else { "" };
    let block = format!(r#"varying mediump vec4 FogFactors;
uniform vec4 DistanceFog, FogA, FogB, LiquidFog;
vec3 fogged(vec3 rgb){{
 rgb=mix(rgb,DistanceFog.rgb,FogFactors.x);
{a}{b} rgb=mix(rgb,LiquidFog.rgb,FogFactors.w);
 return rgb;
}}"#);
    source.replace("// FOG", &block).replace("fogged(rgb,Alpha.z)", "fogged(rgb)")
}

const FOG: &str = r#"
varying highp vec3 worldPosition;
uniform highp vec3 FogEye;
uniform vec4 DistanceFog;
uniform vec4 LiquidFog;
uniform highp vec3 FogAMin; uniform highp vec3 FogAMax; uniform vec4 FogA;
uniform highp vec3 FogBMin; uniform highp vec3 FogBMax; uniform vec4 FogB;
float slab(float p,float d,float lo,float hi,inout float enter,inout float leave){
 if(abs(d)<0.00001){if(p<lo||p>hi)return 0.0;return 1.0;}
 float a=(lo-p)/d;float b=(hi-p)/d;enter=max(enter,min(a,b));leave=min(leave,max(a,b));return 1.0;
}
float fogLength(vec3 lo,vec3 hi){
 highp vec3 d=worldPosition-FogEye;float a=0.0;float b=1.0;
 float valid=slab(FogEye.x,d.x,lo.x,hi.x,a,b)*slab(FogEye.y,d.y,lo.y,hi.y,a,b)*slab(FogEye.z,d.z,lo.z,hi.z,a,b);
 return max(0.0,b-a)*length(d)*valid;
}
vec3 fogged(vec3 rgb,float additive){
 // A negative mode is a stage retail leaves unfogged: the multiplicative
 // first stage of a blended shader.
 if(additive<-0.5)return rgb;
 // Multiplicative layers fade toward their blend's neutral value, never a
 // second layer of coloured fog. Additive light fades toward black.
 vec3 neutral=additive>2.5?vec3(0.5):vec3(1.0);
 float dist=length(worldPosition-FogEye);
 // Far-plane fog is linear in planar eye depth from 0 (DR-14). Under a
 // perspective projection gl_FragCoord.w is 1/w, and w is that depth.
 if(DistanceFog.w>0.0){float a=clamp(1.0/(gl_FragCoord.w*DistanceFog.w),0.0,1.0);rgb=mix(rgb,additive>1.5?neutral:DistanceFog.rgb*(1.0-additive),a);}
 if(FogA.w>0.0)rgb=mix(rgb,additive>1.5?neutral:FogA.rgb*(1.0-additive),clamp(fogLength(FogAMin,FogAMax)/FogA.w,0.0,1.0));
 if(FogB.w>0.0)rgb=mix(rgb,additive>1.5?neutral:FogB.rgb*(1.0-additive),clamp(fogLength(FogBMin,FogBMax)/FogB.w,0.0,1.0));
 if(LiquidFog.w>0.0)rgb=mix(rgb,additive>1.5?neutral:LiquidFog.rgb*(1.0-additive),clamp(0.12+dist/LiquidFog.w,0.0,0.96));
 return rgb;
}
"#;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_settings_ignore_comments_and_refuse_ambiguous_state() {
        assert_eq!(
            literal_farplane("//setfarplane('1 1 1',1);\nsetfarplane( '.33 .23 .1', 2500 );")
                .unwrap()
                .w,
            2500.
        );
        assert!(literal_farplane("setfarplane('0 0 0', 3);\nsetfarplane('0 0 0', 4);").is_none());
        assert!(literal_farplane("setfarplane( color, distance );").is_none());
    }
    #[test]
    fn worldspawn_far_plane_needs_a_distance_and_defaults_to_grey() {
        use crate::bsp::FarPlane;
        let colour = vec3(0., 0.082353, 0.168627);
        assert_eq!(worldspawn_farplane(&FarPlane { distance: Some(2500.), color: Some(colour), cull: None }),
            Some(colour.extend(2500.)));
        assert_eq!(worldspawn_farplane(&FarPlane { distance: None, color: Some(Vec3::splat(0.2)), cull: None }), None);
        assert_eq!(worldspawn_farplane(&FarPlane { distance: Some(0.), color: Some(colour), cull: None }), None);
        assert_eq!(worldspawn_farplane(&FarPlane { distance: Some(1500.), color: None, cull: Some(false) }),
            Some(vec4(0.5, 0.5, 0.5, 1500.)));
    }
    #[test]
    fn far_plane_fog_is_linear_in_planar_depth_from_zero() {
        // DR-14: retail never writes GL_FOG_START, and G0.1 measured planar eye depth.
        assert!(FOG.contains("clamp(1.0/(gl_FragCoord.w*DistanceFog.w),0.0,1.0)"));
        assert!(!FOG.contains("0.35") && !FOG.contains("0.65"));
        // The opaque specialization has no fog mode, so it drops the unfogged-stage exit.
        #[cfg(feature = "vita_renderer")]
        {
            let vertex = vertex_fog("varying highp vec3 worldPosition;\nvoid main(){\n vec3 p=position;\n worldPosition=world.xyz;\n gl_Position=Mvp*vec4(p,1.0);\n}");
            assert!(vertex.contains("factors.x=clamp(planar/DistanceFog.w,0.0,1.0);"));
            assert!(vertex.contains(" gl_Position=Mvp*vec4(p,1.0);\n FogFactors=fogFactors((Mvp*vec4(p,1.0)).w);"));
            for slots in 0..=2 {
                let opaque = opaque_fog("// FOG\nvoid main(){gl_FragColor=vec4(fogged(rgb,Alpha.z),1.0);}", slots);
                assert!(!opaque.contains("additive"), "{opaque}");
                assert!(opaque.contains("clamp(1.0/(gl_FragCoord.w*DistanceFog.w),0.0,1.0)"));
            }
        }
    }
}

/// The player screen blend is separate from view-space distance fog.
#[derive(Clone, Copy)]
pub(crate) struct LiquidScreenColors {
    water: Vec4,
    lava: Vec4,
}
impl Default for LiquidScreenColors {
    fn default() -> Self {
        // Player blend globals initialized at fgame 0x10101cfe–0x10101d45.
        Self { water: vec4(0., 0., 1., 0.1), lava: vec4(1., 0.3, 0.3, 0.6) }
    }
}
impl LiquidScreenColors {
    pub(crate) fn from_worldspawn(entities: &[BTreeMap<String, String>]) -> Self {
        let mut out = Self::default();
        let Some(world) = entities.first() else { return out; };
        for (color, alpha, blend) in [
            ("watercolor", "wateralpha", &mut out.water),
            ("lavacolor", "lavaalpha", &mut out.lava),
        ] {
            let rgb = world.get(color).and_then(|s| crate::interaction::vector(s))
                .filter(|rgb| rgb.is_finite()).map(|rgb| rgb.clamp(Vec3::ZERO, Vec3::ONE))
                .unwrap_or(blend.truncate());
            let alpha = world.get(alpha).and_then(|s| s.parse::<f32>().ok())
                .filter(|a| a.is_finite()).map_or(blend.w, |a| a.clamp(0., 1.));
            *blend = rgb.extend(alpha);
        }
        out
    }

    pub(crate) fn for_contents(self, contents: i32) -> Vec4 {
        // The player-eye point query rejects solid, then gives lava precedence
        // over water. Slime has no associated fullscreen blend here.
        if contents & 1 != 0 { Vec4::ZERO }
        else if contents & 8 != 0 { self.lava }
        else if contents & 32 != 0 { self.water }
        else { Vec4::ZERO }
    }
}

#[cfg(test)]
#[test]
fn liquid_screen_blend_has_independent_rgba_and_rejects_dry_or_slime() {
    let entities = [BTreeMap::from([
        ("watercolor".into(), "0.2 0.5 0.7".into()),
        ("wateralpha".into(), "0.25".into()),
        ("lavaalpha".into(), "NaN".into()),
    ])];
    let colors = LiquidScreenColors::from_worldspawn(&entities);
    assert_eq!(colors.for_contents(0x20), vec4(0.2, 0.5, 0.7, 0.25));
    assert_eq!(colors.for_contents(0x20 | 8), vec4(1., 0.3, 0.3, 0.6));
    for contents in [0, 0x20 | 1, 0x10] {
        assert_eq!(colors.for_contents(contents), Vec4::ZERO);
    }
}
