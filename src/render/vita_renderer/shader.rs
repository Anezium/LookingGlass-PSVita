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

const STATIC_RGB: &str =
    " vec3 rgb=diffuse.rgb*mix(vec3(1.0),lighting,Surface.y*(1.0-Surface.w))*Gain.rgb;";

/// The line a lit world colour is final after: the folded detail when the program has one,
/// otherwise the static base times lightmap. Dynamic light scales that colour (`B`).
fn lit_colour_anchor(source: &str) -> &'static str {
    if source.contains(DETAIL_RGB) { DETAIL_RGB } else { STATIC_RGB }
}

pub(super) fn dlight_fragment(source: &str) -> String {
    const FOG_POSITION: &str = "varying highp vec3 worldPosition;";
    assert_eq!(source.matches(STATIC_RGB).count(), 1);
    let anchor = lit_colour_anchor(source);
    let varying = if source.contains(FOG_POSITION) { "" } else { FOG_POSITION };
    source.replace("precision mediump float;", &format!("precision mediump float;\n{varying}\nuniform highp vec4 WorldLightPos, WorldLightColor;"))
        .replace(anchor, &format!("{anchor}\n highp vec3 q=(worldPosition-WorldLightPos.xyz)*WorldLightPos.w;\n highp float d=max(0.0,1.0-dot(q,q));\n rgb+=diffuse.rgb*Gain.rgb*WorldLightColor.rgb*(d*d);"))
}

/// R3 (DR-03). Per-vertex detail coordinates: `tcGen base` times the stage's `tcMod scale`
/// product, carried in `Atlas.zw` (zero and unread outside a folded group).
pub(super) fn detail_vertex(source: &str) -> String {
    let mut source = source.to_string();
    for (old, new) in [
        ("varying highp vec3 worldPosition;", "varying highp vec3 worldPosition;\nvarying highp vec2 detailUv;"),
        (" lm=lightmap.xyz;", " lm=lightmap.xyz;\n detailUv=texcoord*Atlas.zw;"),
    ] {
        assert_eq!(source.matches(old).count(), 1, "detail vertex anchor: {old}");
        source = source.replacen(old, new, 1);
    }
    source
}

/// The folded detail stage. `Alpha.w` is 0 for a group without one (the colour is untouched),
/// 1 for the canonical order (lightmap, base, detail: `clamp(2 (b L) D)`, `GL_DST_COLOR
/// GL_SRC_COLOR` over the lit base), 2 for base, detail, then lightmap (`clamp(2 b D) L`).
pub(super) const DETAIL_RGB: &str = " if(Alpha.w>0.5){vec3 detail=texture2D(Detail,detailUv).rgb;\n  rgb=Alpha.w<1.5?clamp(2.0*rgb*detail,0.0,1.0):clamp(2.0*diffuse.rgb*Gain.rgb*detail,0.0,1.0)*mix(vec3(1.0),lighting,Surface.y*(1.0-Surface.w));}";

/// The world fragment with a third sampler, `Detail`, read only by folded groups. Everything
/// else is byte for byte the source's: a group with `Alpha.w` 0 draws the same colour.
pub(super) fn detail_fragment(source: &str) -> String {
    let mut source = source.to_string();
    for (old, new) in [
        ("uniform sampler2D Diffuse, LightAtlas;", "uniform sampler2D Diffuse, LightAtlas, Detail;\nvarying highp vec2 detailUv;".to_string()),
        (STATIC_RGB, format!("{STATIC_RGB}\n{DETAIL_RGB}")),
    ] {
        assert_eq!(source.matches(old).count(), 1, "detail fragment anchor: {old}");
        source = source.replacen(old, &new, 1);
    }
    source
}

/// R4 (DR-09, DR-10). The retail projection per vertex, for one light: the lobe coordinates
/// `0.5 + (0.75/r) project(L - P)` on the plane of the dominant normal axis (ties prefer Z, then
/// Y) and the byte-quantized plane-distance modulation `(r - |(L - P).N|) 1.333333373 (0.75/r)`
/// clamped to 0..1 (EXE `0x48ce53`-`0x48d181`). `light.w` is 1/r, 0 for an empty slot.
pub(super) const RETAIL_LIGHT_VERTEX: &str = r#"uniform highp vec4 WorldLightPos, WorldLight1Pos;
varying mediump vec3 dlight0;
varying mediump vec3 dlight1;
vec3 retailLight(highp vec4 light,highp vec3 p,highp vec3 n){
 if(light.w<=0.0)return vec3(0.0);
 highp vec3 d=light.xyz-p;
 highp vec3 a=abs(n);
 highp vec2 plane=a.z>=max(a.x,a.y)?d.xy:(a.y>=a.x?d.xz:d.yz);
 highp float k=0.75*light.w;
 highp float m=clamp((1.0/light.w-abs(dot(d,n)))*(1.333333373*k),0.0,1.0);
 return vec3(vec2(0.5)+k*plane,floor(255.0*m)/255.0);
}
"#;
/// Each light blends over the lit colour as its own retail pass would, saturating in between:
/// `B + B S` for a regular light (`DST_COLOR, ONE`), `B + (1 - B) S` for an additive one
/// (`ONE_MINUS_DST_COLOR, ONE`). `S` is colour times modulation times the filtered lobe.
/// `WorldLight*Color.w` is the blend: 0 regular, 1 additive. An empty slot has `dlight*.z == 0`,
/// and `proj_lobe.tga` has a black clamped border outside `(0, 1)`, so out-of-range pixels skip
/// the lobe fetch cleanly without changing a single shaded bit.
pub(super) const RETAIL_LIGHT_RGB: &str = " if(dlight0.z>0.0&&dlight0.x>0.0&&dlight0.x<1.0&&dlight0.y>0.0&&dlight0.y<1.0){vec3 s=WorldLightColor.rgb*(dlight0.z*texture2D(Lobe,dlight0.xy).r);rgb=min(rgb+mix(rgb,vec3(1.0)-rgb,WorldLightColor.w)*s,vec3(1.0));}\n if(dlight1.z>0.0&&dlight1.x>0.0&&dlight1.x<1.0&&dlight1.y>0.0&&dlight1.y<1.0){vec3 s=WorldLight1Color.rgb*(dlight1.z*texture2D(Lobe,dlight1.xy).r);rgb=min(rgb+mix(rgb,vec3(1.0)-rgb,WorldLight1Color.w)*s,vec3(1.0));}";

pub(super) fn retail_dlight_vertex(source: &str) -> String {
    let mut source = source.to_string();
    for (old, new) in [
        // Last, so a vertex-fog prelude has already restored highp.
        ("void main(){", format!("{RETAIL_LIGHT_VERTEX}void main(){{")),
        (" lm=lightmap.xyz;", " lm=lightmap.xyz;\n dlight0=retailLight(WorldLightPos,world.xyz,n);\n dlight1=retailLight(WorldLight1Pos,world.xyz,n);".into()),
    ] {
        assert_eq!(source.matches(old).count(), 1, "retail light vertex anchor: {old}");
        source = source.replacen(old, &new, 1);
    }
    source
}

pub(super) fn retail_dlight_fragment(source: &str) -> String {
    assert_eq!(source.matches(STATIC_RGB).count(), 1);
    let anchor = lit_colour_anchor(source);
    source.replacen("precision mediump float;", "precision mediump float;\nuniform sampler2D Lobe;\nuniform highp vec4 WorldLightColor, WorldLight1Color;\nvarying mediump vec3 dlight0;\nvarying mediump vec3 dlight1;", 1)
        .replacen(anchor, &format!("{anchor}\n{RETAIL_LIGHT_RGB}"), 1)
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
    world_meta(&["Diffuse", "LightAtlas"])
}
/// The world program's metadata with a third image, `Detail` (R3). Same uniform words.
pub(super) fn detail_meta() -> ShaderMeta {
    world_meta(&["Diffuse", "LightAtlas", "Detail"])
}
fn world_meta(images: &[&str]) -> ShaderMeta {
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
        images: images.iter().map(|&name| name.into()).collect(),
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

/// The lit program's metadata for a `world_dlight` variant. `images` is the world program's
/// list: the legacy radial light adds no image, the retail receiver adds `Lobe` after `Detail`
/// (its binding slot is the fourth, whether or not the program samples detail).
pub(super) fn lit_meta(retail: bool, detail: bool) -> ShaderMeta {
    let mut meta = dlight_meta();
    if detail || retail { meta.images.push("Detail".into()); }
    if retail {
        meta.images.push("Lobe".into());
        meta.uniforms.uniforms.extend([
            UniformDesc::new("WorldLight1Pos", UniformType::Float4),
            UniformDesc::new("WorldLight1Color", UniformType::Float4),
        ]);
    }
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

    /// Removes each inserted text once; what is left must be the source, byte for byte.
    fn without(text: &str, inserted: &[&str]) -> String {
        inserted.iter().fold(text.to_string(), |text, part| {
            assert_eq!(text.matches(part).count(), 1, "inserted once: {part}");
            text.replacen(part, "", 1)
        })
    }

    /// R3 and R4 only insert code: every fog line, the lightmap sample and the output of each
    /// world program the ship profile builds stay as they were, so the lit, folded and plain
    /// programs fog alike (DR-14) and a draw never pops between them.
    #[test]
    fn detail_and_retail_light_variants_insert_only_and_keep_the_fog() {
        use super::super::WorldLightmapMode::PcLm;
        let ship = Config { low_fog: true, low_fog_per_vertex: true, quality: "low".into(), water_normals: true,
            world_dlight: true, world_dlight_retail: true, world_detail_single_pass: true, ..Config::default() };
        let detail_vertex_parts = ["\nvarying highp vec2 detailUv;", "\n detailUv=texcoord*Atlas.zw;"];
        let detail_fragment_parts = [", Detail", "\nvarying highp vec2 detailUv;", &format!("\n{DETAIL_RGB}")];
        let retail_vertex_parts = [RETAIL_LIGHT_VERTEX, "\n dlight0=retailLight(WorldLightPos,world.xyz,n);\n dlight1=retailLight(WorldLight1Pos,world.xyz,n);"];
        let retail_fragment_parts = ["\nuniform sampler2D Lobe;\nuniform highp vec4 WorldLightColor, WorldLight1Color;\nvarying mediump vec3 dlight0;\nvarying mediump vec3 dlight1;",
            &format!("\n{RETAIL_LIGHT_RGB}")];
        let full = (vertex(true).into_owned(), crate::environment::fragment(FRAGMENT));
        let mut sources = vec![full];
        for slots in 0..=2 {
            let (vertex, fragment) = low_fog_sources(&ship, slots);
            sources.push((vertex.clone().into_owned(), fragment.clone()));
            // fortress1: the sky-fade programs, per vertex and per pixel.
            sources.push((vertex.into_owned(), sky_fade_fragment(&fragment)));
        }
        sources.push((super::vertex(true).into_owned(), sky_fade_fragment(&low_fragment(true))));
        for (vertex, fragment) in &sources {
            let fragment = lightmap_fragment(fragment, PcLm).into_owned();
            let detail_v = detail_vertex(vertex);
            let detail_f = detail_fragment(&fragment);
            assert_eq!(without(&detail_v, &detail_vertex_parts), *vertex);
            assert_eq!(without(&detail_f, &detail_fragment_parts), fragment);
            for (v, f) in [(vertex.clone(), fragment.clone()), (detail_v, detail_f)] {
                let lit_v = retail_dlight_vertex(&v);
                let lit_f = retail_dlight_fragment(&f);
                assert_eq!(without(&lit_v, &retail_vertex_parts), v);
                assert_eq!(without(&lit_f, &retail_fragment_parts), f);
                // The light reads the final world position and normal, and blends over the lit
                // (and folded) colour before the fog of the unchanged output line.
                assert!(lit_v.find(" vec3 n=").unwrap() < lit_v.find("dlight0=retailLight").unwrap());
                assert!(lit_v.find("vec4 world=").unwrap() < lit_v.find("dlight0=retailLight").unwrap());
                let light = lit_f.find(RETAIL_LIGHT_RGB).unwrap();
                assert!(lit_f.find(" vec3 rgb=").unwrap() < light && light < lit_f.find("gl_FragColor").unwrap());
                if let Some(detail) = lit_f.find(DETAIL_RGB) { assert!(detail < light); }
                // GLSL ES 100 limits stay modest: three samplers plus the lobe, two varyings more.
                assert!(lit_f.matches("texture2D(").count() <= f.matches("texture2D(").count() + 2);
            }
        }
        // Legacy single light over a folded program: still after the folded colour.
        let (_, low) = low_fog_sources(&ship, 1);
        let lit = dlight_fragment(&detail_fragment(&lightmap_fragment(&low, PcLm)));
        assert!(lit.find(DETAIL_RGB).unwrap() < lit.find("rgb+=diffuse").unwrap());
    }

    #[test]
    fn lit_and_detail_metadata_append_images_and_light_words_in_binding_order() {
        let names = |m: &ShaderMeta| m.images.clone();
        let words = |m: &ShaderMeta| m.uniforms.uniforms.iter().map(|u| u.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&meta()), ["Diffuse", "LightAtlas"]);
        assert_eq!(names(&detail_meta()), ["Diffuse", "LightAtlas", "Detail"]);
        assert_eq!(words(&detail_meta()), words(&meta()), "the detail words ride Atlas.zw and Alpha.w");
        assert_eq!(names(&lit_meta(false, false)), names(&meta()));
        assert_eq!(words(&lit_meta(false, false)), words(&dlight_meta()));
        assert_eq!(names(&lit_meta(false, true)), ["Diffuse", "LightAtlas", "Detail"]);
        assert_eq!(names(&lit_meta(true, false)), ["Diffuse", "LightAtlas", "Detail", "Lobe"]);
        assert_eq!(names(&lit_meta(true, true)), ["Diffuse", "LightAtlas", "Detail", "Lobe"]);
        let retail = words(&lit_meta(true, true));
        assert_eq!(retail[..retail.len() - 2], words(&dlight_meta()));
        assert_eq!(retail[retail.len() - 2..], ["WorldLight1Pos", "WorldLight1Color"]);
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

    #[test]
    fn vita_varying_declarations_are_never_comma_separated() {
        // vitaGL's glsl_translator records one varying name per declaration and
        // hands a literal `a,b` identifier to SceShaccCg, crashing the compiler.
        let config = Config { low_fog: true, low_fog_per_vertex: true, ..Config::default() };
        let (low_v, low_f) = low_fog_sources(&config, 2);
        let det_v = detail_vertex(&low_v);
        let det_f = detail_fragment(&low_f);
        let ret_v = retail_dlight_vertex(&det_v);
        let ret_f = retail_dlight_fragment(&det_f);
        for src in [VERTEX, FRAGMENT, &low_v, &low_f, &det_v, &det_f, &ret_v, &ret_f] {
            for line in src.lines() {
                if let Some(rest) = line.trim().strip_prefix("varying ") {
                    let decl = rest.split(';').next().unwrap_or(rest);
                    assert!(!decl.contains(','), "comma-separated varying breaks vitaGL: {line}");
                }
            }
        }
    }
}
