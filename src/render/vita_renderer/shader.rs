//! Fixed GLSL ES 100 world shader. Material animation changes uniforms, never vertices.
use macroquad::{miniquad::*, prelude::*};

pub const VERTEX: &str = r#"#version 100
attribute vec3 position;
attribute vec2 texcoord;
attribute vec4 color0;
attribute vec4 lightmap;
attribute vec3 normal;
uniform mat4 Mvp, Model, Uv, UvAfter;
uniform highp vec4 Eye, Surface, Gain, Alpha, DotAlpha, VectorS, VectorT, Turb, Deform, Wave, MoveDir, Atlas;
varying highp vec2 uv;
varying highp vec3 lm;
varying lowp vec4 color;
varying highp vec3 worldPosition;
float wave(float x,float kind){
 x=fract(x);
 if(kind<0.5)return sin(x*6.28318530718);
 if(kind<1.5)return 1.0-4.0*abs(fract(x+0.25)-0.5);
 if(kind<2.5)return x<0.5?1.0:-1.0;
 if(kind<3.5)return x;
 if(kind<4.5)return 1.0-x;
 return 0.0;
}
void main(){
 vec3 p=position;
 float phase=Wave.z+Deform.z*Wave.w;
 if(Deform.x>0.5&&Deform.x<1.5){
  phase+=(p.x+p.y+p.z)/max(Deform.y,0.001);
  p+=normal*(Wave.x+Wave.y*wave(phase,Deform.w));
 }else if(Deform.x>1.5&&Deform.x<2.5){
  p+=MoveDir.xyz*(Wave.x+Wave.y*wave(phase,Deform.w));
 }else if(Deform.x>2.5){
  p+=normal*sin(texcoord.x*Wave.x+Deform.z*Wave.z)*Wave.y;
 }
 vec4 world=Model*vec4(p,1.0);
 worldPosition=world.xyz;
 vec3 n=(Model*vec4(normal,0.0)).xyz;n/=max(length(n),0.000001);
 vec3 view=Eye.xyz-world.xyz;view/=max(length(view),0.000001);
 vec2 base=texcoord;
 if(VectorS.w>1.5){vec3 r=n*(2.0*dot(n,view))-view;base=vec2(0.5+r.y*0.5,0.5-r.z*0.5);}
 else if(VectorS.w>0.5){base=vec2(dot(world.xyz,VectorS.xyz),dot(world.xyz,VectorT.xyz));}
 uv=(Uv*vec4(base,0.0,1.0)).xy;
 vec2 ripple=sin(vec2((world.x+world.z)/1024.0,world.y/1024.0)*6.28318530718
  +vec2((Turb.y+Turb.z*Turb.w)*6.28318530718))*Turb.x;
 uv+=(UvAfter*vec4(ripple,0.0,0.0)).xy;
 color=color0/255.0;
 color.a=Alpha.y>0.5?color.a:1.0;
 if(DotAlpha.w>0.5){float d=clamp(abs(dot(n,view)),0.0,1.0);if(DotAlpha.z>0.5)d=1.0-d;color.a*=mix(DotAlpha.x,DotAlpha.y,d);}
 color.a=clamp(color.a,0.0,1.0);
 lm=lightmap.xyz;
 gl_Position=Mvp*vec4(p,1.0);
}"#;

pub const FRAGMENT: &str = r#"#version 100
precision mediump float;
varying highp vec2 uv;
varying highp vec3 lm;
varying lowp vec4 color;
uniform sampler2D Diffuse, LightAtlas;
uniform highp vec4 Surface, Gain, Alpha, Atlas;
// FOG
void main(){
 vec2 coord=mix(uv,clamp(uv,vec2(0.001),vec2(0.999)),Surface.x);
 vec4 diffuse=texture2D(Diffuse,coord);
 float a=diffuse.a*Gain.a*color.a;
 float cut=Surface.z;
 if((cut>0.5&&cut<1.5&&a<=0.0)||(cut>1.5&&cut<2.5&&a<0.5)
  ||(cut>2.5&&cut<3.5&&a>=0.5)||(cut>3.5&&cut<4.5&&a<0.35))discard;
 if((cut>4.5&&cut<5.5&&a<Alpha.x)||(cut>5.5&&cut<6.5&&a<=Alpha.x)
  ||(cut>6.5&&cut<7.5&&a>=Alpha.x)||(cut>7.5&&a>Alpha.x))discard;
 vec3 lighting=max(color.rgb,vec3(0.18));
 if(lm.z>0.5){float index=floor(lm.z-1.0+0.1);vec2 tile=vec2(mod(index,Atlas.x),floor(index/Atlas.x));
  vec2 sampleUV=(tile+clamp(lm.xy,vec2(0.5/128.0),vec2(127.5/128.0)))/Atlas.xy;
  lighting=min(vec3(1.0),texture2D(LightAtlas,sampleUV).rgb*2.0);}
 vec3 rgb=diffuse.rgb*mix(vec3(1.0),lighting,Surface.y*(1.0-Surface.w))*Gain.rgb;
 gl_FragColor=vec4(fogged(rgb,Alpha.z),a);
}"#;

const LEGACY_LIGHTMAP_SAMPLE: &str = "min(vec3(1.0),texture2D(LightAtlas,sampleUV).rgb*2.0)";

pub(super) fn lightmap_fragment(source: &str, mode: super::WorldLightmapMode) -> std::borrow::Cow<'_, str> {
    match mode {
        super::WorldLightmapMode::Legacy2x => source.into(),
        super::WorldLightmapMode::PcLm => {
            assert_eq!(source.matches(LEGACY_LIGHTMAP_SAMPLE).count(), 1);
            source.replace(LEGACY_LIGHTMAP_SAMPLE, "texture2D(LightAtlas,sampleUV).rgb").into()
        }
    }
}

pub(super) fn dlight_fragment(source: &str) -> String {
    const FOG_POSITION: &str = "varying highp vec3 worldPosition;";
    const STATIC_RGB: &str =
        " vec3 rgb=diffuse.rgb*mix(vec3(1.0),lighting,Surface.y*(1.0-Surface.w))*Gain.rgb;";
    assert_eq!(source.matches(STATIC_RGB).count(), 1);
    let varying = if source.contains(FOG_POSITION) { "" } else { FOG_POSITION };
    source.replace("precision mediump float;", &format!("precision mediump float;\n{varying}\nuniform highp vec4 WorldLightPos, WorldLightColor;"))
        .replace(STATIC_RGB, &format!("{STATIC_RGB}\n highp vec3 q=(worldPosition-WorldLightPos.xyz)*WorldLightPos.w;\n highp float d=max(0.0,1.0-dot(q,q));\n rgb+=diffuse.rgb*Gain.rgb*WorldLightColor.rgb*(d*d);"))
}

/// The world vertex shader. With `water_normals` it also applies `deformVertexes wavenormal`
/// (Deform.x = 4: spread in Deform.y, direction in MoveDir, wave in Wave) to the model-space
/// normal before the environment and dot-alpha terms read it, as `Deform::normal` does on the
/// desktop renderer. Without it the source is `VERTEX`, byte for byte.
pub fn vertex(water_normals: bool) -> std::borrow::Cow<'static, str> {
    if !water_normals {
        return VERTEX.into();
    }
    let mut source = VERTEX.to_string();
    for (old, new) in [
        (" }else if(Deform.x>2.5){\n", " }else if(Deform.x>2.5&&Deform.x<3.5){\n"),
        (" vec3 n=(Model*vec4(normal,0.0)).xyz;",
         " vec3 rippled=normal;\n if(Deform.x>3.5){\n  float normalPhase=Wave.z+Deform.z*Wave.w+(position.x+position.y+position.z)/Deform.y;\n  rippled+=MoveDir.xyz*(Wave.x+Wave.y*wave(normalPhase,Deform.w));\n  float size=length(rippled);rippled=size>0.000001?rippled/size:normal;\n }\n vec3 n=(Model*vec4(rippled,0.0)).xyz;"),
    ] {
        assert_eq!(source.matches(old).count(), 1, "world vertex shader anchor: {old}");
        source = source.replacen(old, new, 1);
    }
    source.into()
}

/// Low preset keeps diffuse/lightmaps and gain and omits discard for surfaces already
/// classified opaque with no alpha test. Foliage stays full. Without `fog` (the RC3 program)
/// it also omits fragment fog, so opaque walls and floors ignore the map's fog; with `fog`
/// (`low_fog`) it keeps the same fog code as the full program.
pub fn low_fragment(fog: bool) -> String {
    let result = low_fragment_body();
    if fog { crate::environment::fragment(&result) } else { result.replace("fogged(rgb,Alpha.z)", "rgb") }
}

fn low_fragment_body() -> String {
    let mut result = FRAGMENT.to_string();
    let start = result.find(" float cut=Surface.z;").unwrap();
    let end = result.find(" vec3 lighting=").unwrap();
    result.replace_range(start..end, "");
    result
}

pub fn low_fog_sources(c: &super::Config, volume_slots: usize) -> (std::borrow::Cow<'static, str>, String) {
    let vertex = vertex(c.water_normals);
    if c.low_fog_per_vertex {
        (crate::environment::vertex_fog(&vertex).into(),
            crate::environment::interpolated_fog(&low_fragment_body(), volume_slots))
    } else if c.low_fog_cheaper {
        (vertex, crate::environment::opaque_fog(&low_fragment_body(), volume_slots))
    } else {
        (vertex, low_fragment(c.low_fog))
    }
}

/// `fortress1_sky_fade`: the low fragment program writes the desktop `SkyFade` weight,
/// 1-(1-a)(1-b) over the two fog-volume factors, as its alpha. The pipeline blends One/SrcAlpha,
/// so the target gets fogged(rgb) + room x weight, the desktop sum. The per-vertex program reads
/// the interpolated factors. The per-fragment one (`fortress1_sky_fade_pixel`) keeps the two
/// factors `fogged` computes, so each volume's ray length is evaluated once per fragment.
pub fn sky_fade_fragment(fragment: &str) -> String {
    const VERTEX_OUT: &str = "gl_FragColor=vec4(fogged(rgb),a);";
    if fragment.contains(VERTEX_OUT) {
        assert_eq!(fragment.matches(VERTEX_OUT).count(), 1, "sky fade output anchor");
        return fragment.replace(VERTEX_OUT, "gl_FragColor=vec4(fogged(rgb),1.0-(1.0-FogFactors.y)*(1.0-FogFactors.z));");
    }
    let mut source = fragment.to_string();
    for (old, new) in [
        ("vec3 fogged(vec3 rgb,float additive){", "float fadeA,fadeB;\nvec3 fogged(vec3 rgb,float additive){"),
        (" if(FogA.w>0.0)rgb=mix(rgb,additive>1.5?neutral:FogA.rgb*(1.0-additive),clamp(fogLength(FogAMin,FogAMax)/FogA.w,0.0,1.0));",
         " fadeA=FogA.w>0.0?clamp(fogLength(FogAMin,FogAMax)/FogA.w,0.0,1.0):0.0;\n if(FogA.w>0.0)rgb=mix(rgb,additive>1.5?neutral:FogA.rgb*(1.0-additive),fadeA);"),
        (" if(FogB.w>0.0)rgb=mix(rgb,additive>1.5?neutral:FogB.rgb*(1.0-additive),clamp(fogLength(FogBMin,FogBMax)/FogB.w,0.0,1.0));",
         " fadeB=FogB.w>0.0?clamp(fogLength(FogBMin,FogBMax)/FogB.w,0.0,1.0):0.0;\n if(FogB.w>0.0)rgb=mix(rgb,additive>1.5?neutral:FogB.rgb*(1.0-additive),fadeB);"),
        (" gl_FragColor=vec4(fogged(rgb,Alpha.z),a);", " vec3 fogColour=fogged(rgb,Alpha.z);\n gl_FragColor=vec4(fogColour,1.0-(1.0-fadeA)*(1.0-fadeB));"),
    ] {
        assert_eq!(source.matches(old).count(), 1, "sky fade pixel anchor: {old}");
        source = source.replacen(old, new, 1);
    }
    source
}

#[repr(C)]
pub struct Uniforms {
    pub mvp: [f32; 16],
    pub model: [f32; 16],
    pub uv: [f32; 16],
    pub uv_after: [f32; 16],
    pub eye: [f32; 4],
    pub surface: [f32; 4],
    pub gain: [f32; 4],
    pub alpha: [f32; 4],
    pub dot_alpha: [f32; 4],
    pub vector_s: [f32; 4],
    pub vector_t: [f32; 4],
    pub turb: [f32; 4],
    pub deform: [f32; 4],
    pub wave: [f32; 4],
    pub move_dir: [f32; 4],
    pub atlas: [f32; 4],
    pub fog_eye: [f32; 3],
    pub distance_fog: [f32; 4],
    pub liquid_fog: [f32; 4],
    pub fog_a_min: [f32; 3],
    pub fog_a_max: [f32; 3],
    pub fog_a: [f32; 4],
    pub fog_b_min: [f32; 3],
    pub fog_b_max: [f32; 3],
    pub fog_b: [f32; 4],
}
impl Uniforms {
    /// repr(C) contains only adjacent f32 arrays, with no padding. The size
    /// assertion below binds this view to the shader's complete metadata layout.
    pub fn values(&self) -> &[f32; 143] {
        const { assert!(std::mem::size_of::<Uniforms>() == 143 * 4); }
        unsafe { &*(self as *const Self).cast::<[f32; 143]>() }
    }
    /// Borrow the complete uniform words without materializing a stack copy.
    /// `values` establishes the padding-free f32 layout; u32 has the same size
    /// and alignment and accepts every f32 bit pattern, including NaN payloads.
    pub fn bits_ref(&self) -> &[u32; 143] {
        unsafe { &*(self.values() as *const [f32; 143]).cast::<[u32; 143]>() }
    }
    // Field-wise, bit-exact comparison includes signed zero/NaN payloads and
    // avoids reading padding or depending on a Rust struct reinterpretation.
    pub fn bits(&self) -> [u32; 143] {
        let mut bits = [0; 143];
        let mut offset = 0;
        for field in [
            self.mvp.as_slice(),
            self.model.as_slice(),
            self.uv.as_slice(),
            self.uv_after.as_slice(),
            self.eye.as_slice(),
            self.surface.as_slice(),
            self.gain.as_slice(),
            self.alpha.as_slice(),
            self.dot_alpha.as_slice(),
            self.vector_s.as_slice(),
            self.vector_t.as_slice(),
            self.turb.as_slice(),
            self.deform.as_slice(),
            self.wave.as_slice(),
            self.move_dir.as_slice(),
            self.atlas.as_slice(),
            self.fog_eye.as_slice(),
            self.distance_fog.as_slice(),
            self.liquid_fog.as_slice(),
            self.fog_a_min.as_slice(),
            self.fog_a_max.as_slice(),
            self.fog_a.as_slice(),
            self.fog_b_min.as_slice(),
            self.fog_b_max.as_slice(),
            self.fog_b.as_slice(),
        ] {
            for value in field {
                bits[offset] = value.to_bits();
                offset += 1;
            }
        }
        debug_assert_eq!(offset, bits.len());
        bits
    }
    pub fn atmosphere(&mut self, atmosphere: &crate::environment::Atmosphere, eye: Vec3) {
        self.fog_eye = eye.to_array();
        self.distance_fog = atmosphere.distance.to_array();
        self.liquid_fog = atmosphere.liquid.to_array();
        for (i, (lo, hi, color)) in [
            (&mut self.fog_a_min, &mut self.fog_a_max, &mut self.fog_a),
            (&mut self.fog_b_min, &mut self.fog_b_max, &mut self.fog_b),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(volume) = atmosphere.volumes.get(i) {
                *lo = volume.min.to_array();
                *hi = volume.max.to_array();
                *color = volume.color.to_array();
            } else {
                *lo = [0.; 3];
                *hi = [0.; 3];
                *color = [0.; 4];
            }
        }
    }
}
pub fn meta() -> ShaderMeta {
    let mut uniforms = ["Mvp", "Model", "Uv", "UvAfter"]
        .into_iter()
        .map(|name| UniformDesc::new(name, UniformType::Mat4))
        .collect::<Vec<_>>();
    uniforms.extend(
        [
            "Eye", "Surface", "Gain", "Alpha", "DotAlpha", "VectorS", "VectorT", "Turb", "Deform",
            "Wave", "MoveDir", "Atlas",
        ]
        .into_iter()
        .map(|name| UniformDesc::new(name, UniformType::Float4)),
    );
    uniforms.extend(crate::environment::uniforms());
    ShaderMeta {
        images: vec!["Diffuse".into(), "LightAtlas".into()],
        uniforms: UniformBlockLayout { uniforms },
    }
}

pub(super) fn dlight_meta() -> ShaderMeta {
    let mut meta = meta();
    meta.uniforms.uniforms.extend([
        UniformDesc::new("WorldLightPos", UniformType::Float4),
        UniformDesc::new("WorldLightColor", UniformType::Float4),
    ]);
    meta
}

pub const SKY_VERTEX: &str = r#"#version 100
attribute vec2 position; varying lowp float height;
void main(){height=position.y*0.5+0.5;gl_Position=vec4(position,0.999,1.0);}"#;
pub const SKY_FRAGMENT: &str = r#"#version 100
precision mediump float; varying lowp float height; uniform vec4 Bottom, Top;
void main(){gl_FragColor=mix(Bottom,Top,clamp(height,0.0,1.0));}"#;

#[cfg(test)]
mod low_fog_tests {
    use super::*;
    use crate::render::vita_renderer::Config;

    #[test]
    fn calibrated_and_lit_variants_only_change_the_world_rgb_terms() {
        use super::super::WorldLightmapMode::{Legacy2x, PcLm};
        let full = crate::environment::fragment(FRAGMENT);
        let low = low_fragment(false);
        let config = Config { low_fog: true, low_fog_per_vertex: true, ..Config::default() };
        let (_, per_vertex_fog) = low_fog_sources(&config, 2);
        for source in [&full, &low, &per_vertex_fog, &sky_fade_fragment(&per_vertex_fog)] {
            assert_eq!(lightmap_fragment(source, Legacy2x), source.as_str());
            let calibrated = lightmap_fragment(source, PcLm);
            assert_eq!(calibrated.matches("texture2D(").count(), source.matches("texture2D(").count());
            assert_eq!(calibrated.replacen("texture2D(LightAtlas,sampleUV).rgb", LEGACY_LIGHTMAP_SAMPLE, 1), *source);
            assert!(!calibrated.contains("WorldLightPos"));
            let lit = dlight_fragment(&calibrated);
            assert_eq!(lit.matches("varying highp vec3 worldPosition;").count(), 1);
            assert!(lit.find("rgb+=diffuse").unwrap() < lit.find("gl_FragColor").unwrap());
            assert_eq!(lit.matches("texture2D(").count(), calibrated.matches("texture2D(").count());
        }
    }

    #[test]
    fn exact_fog_specialization_keeps_live_volume_slots_and_shares_ray_length() {
        let config = Config { low_fog: true, low_fog_cheaper: true, ..Config::default() };
        let (_, no_volume) = low_fog_sources(&config, 0);
        assert!(!no_volume.contains("fogLength") && !no_volume.contains("FogAMin"));
        let (_, one_volume) = low_fog_sources(&config, 1);
        assert!(one_volume.contains("fogLength(FogAMin,FogAMax,d,rayLength)"));
        assert!(!one_volume.contains("FogBMin"));
        let (_, two_volumes) = low_fog_sources(&config, 2);
        assert!(two_volumes.contains("fogLength(FogBMin,FogBMax,d,rayLength)"));
        assert_eq!(two_volumes.matches("length(d)").count(), 1);
        for source in [&no_volume, &one_volume, &two_volumes] {
            assert!(source.contains("DistanceFog.w>0.0") && source.contains("LiquidFog.w>0.0"));
            assert!(!source.contains("additive"));
        }
    }

    #[test]
    fn sky_fade_changes_only_the_low_output_alpha() {
        let config = Config { low_fog: true, low_fog_per_vertex: true, quality: "low".into(), ..Config::default() };
        for slots in 0..=2 {
            let (vertex, fragment) = low_fog_sources(&config, slots);
            let faded = sky_fade_fragment(&fragment);
            assert_eq!(faded.replace("1.0-(1.0-FogFactors.y)*(1.0-FogFactors.z));", "a);"), fragment);
            assert!(faded.contains("varying mediump vec4 FogFactors;") && vertex.contains("FogFactors=fogFactors((Mvp*vec4(p,1.0)).w);"));
        }
        let pixel = low_fragment(true);
        let faded = sky_fade_fragment(&pixel);
        assert!(faded.contains("gl_FragColor=vec4(fogColour,1.0-(1.0-fadeA)*(1.0-fadeB));"));
        for volume in ["fogLength(FogAMin,FogAMax)", "fogLength(FogBMin,FogBMax)"] {
            assert_eq!((pixel.matches(volume).count(), faded.matches(volume).count()), (1, 1), "{volume}");
        }
        assert!(!faded.contains("FogFactors"));
    }
}
