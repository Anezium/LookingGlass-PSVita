//! Default-off vertex-shader skinning (`gpu_skin_ants`, `gpu_skin_actors`). Off never
//! creates GL objects or reads limits. Five independent bone-local offsets are preserved;
//! no influence truncation. Each packet keeps the fragment program RC20 would pick for
//! its CPU twin (full, discard-free, lean, lean discard-free); only the vertex program changes.
use super::*;
use super::super::Group;

use crate::skeletal::{SkinSurface, Transform};
use std::{cell::{Cell,RefCell}, rc::{Rc,Weak}, sync::Arc};
/// Bones per surface: two vec4 each (rotation quaternion; translation and scale).
/// Vertex uniforms: 2*60 palette + 4 Projection + SkinOrigin + SkinEye + SkinCubeA/B
/// = 128 of the 128 vectors the Vita reports (the fragment uniforms are a separate budget).
const BONES: usize = 60;
const VERTEX_UNIFORM_VECTORS: usize = BONES*2+4+2+2;
const EXTRA: usize = BONES*8+4+4+8;
const ORIGIN: usize = BONES*8;
const EYE: usize = BONES*8+4;
const CUBE: usize = BONES*8+8;
/// One bone of an actor palette: the rotation quaternion with the model rotation folded
/// in, then the translation with the bone and model scale (`w` is that scale).
type Bone = [f32; 8];
thread_local! {
    static AVAILABLE: Cell<usize> = const {Cell::new(0)};
    static INPUTS: RefCell<BTreeMap<usize,Weak<Input>>> = RefCell::default();
    /// Refused surfaces, kept while the load-time surface lives (identity checked).
    static REFUSED: RefCell<BTreeMap<usize,(std::sync::Weak<SkinSurface>,Reason)>> = RefCell::default();
}
#[derive(Clone, Copy)]
#[repr(C)]
struct Vertex { offsets: [[f32;4];5], indices: [f32;4], fifth: f32, normal: [f32;3], uv: [f32;2] }
pub(crate) struct Input { source: Arc<SkinSurface>, vertices: Vec<Vertex>, bones: Vec<usize>, placeholder: Rc<crate::render_fx::prepared::Geometry>,
    /// Per palette bone, the longest bone-local offset that references it; `None` when a
    /// vertex has a negative weight or weights that do not sum to one (no cull bounds then).
    radius: Option<Vec<f32>> }
/// The bones of one actor draw, shared by all of its GPU surfaces and layers. A bone is
/// computed the first time a surface references it; the arithmetic is the per-surface
/// palette's, so every uploaded value is unchanged.
pub(crate) struct Palette { bones: RefCell<Vec<Option<Bone>>>, origin: [f32;4], eye: Vec3, cube: [f32;8] }
/// Per actor draw (one skeleton, one pose): the lazily built shared palette.
#[derive(Default)]
pub(crate) struct Share(Option<Rc<Palette>>);
pub(crate) struct Occurrence { input: Rc<Input>, palette: Rc<Palette>, bounds: Option<(Vec3,Vec3)> }
/// One GPU-skinned layer: the shared occurrence and whether this layer is an
/// environment (reflection) stage.
#[derive(Clone)]
pub(crate) struct Skin { pub(crate) occurrence: Rc<Occurrence>, pub(crate) environment: bool }
impl Occurrence {
    pub(crate) fn placeholder(&self)->Rc<crate::render_fx::prepared::Geometry> {self.input.placeholder.clone()}
    /// Conservative world box: every skinned vertex is a convex combination of its bones'
    /// transformed offsets, each inside a sphere around that bone's origin.
    pub(crate) fn bounds(&self)->Option<(Vec3,Vec3)> {self.bounds}
}
pub(crate) fn available()->bool { AVAILABLE.with(|v|v.get()>0) }
/// Why one skinned surface occurrence keeps CPU skinning (host census names).
#[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord)]
pub(crate) enum Reason { Gpu, Program, Corpse, Translucent, Mutable, Phase, Topology, Material, Influences, Bones, Pose, Light }
/// The immutable stream of one load-time surface, built once; a refusal is remembered.
pub(crate) fn input(source:Arc<SkinSurface>)->Result<Rc<Input>,Reason> {
    let id=Arc::as_ptr(&source) as usize;
    if let Some(input)=INPUTS.with(|c|c.borrow().get(&id).and_then(Weak::upgrade)) {return Ok(input);}
    if let Some(reason)=REFUSED.with(|c|c.borrow().get(&id).filter(|(w,_)|w.upgrade().is_some_and(|a|Arc::ptr_eq(&a,&source))).map(|(_,r)|*r)) {
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if census::enabled() {census::refused(reason,&source);}
        return Err(reason);
    }
    let refused=build(&source);
    if let Err(reason)=refused {
        REFUSED.with(|c| {let mut c=c.borrow_mut();if c.len()>512 {c.retain(|_,(w,_)|w.strong_count()>0);} c.insert(id,(Arc::downgrade(&source),reason));});
    }
    refused.map(|(vertices,bones,radius)| {
        let placeholder=Rc::new(crate::render_fx::prepared::Geometry::new(Mesh::new(crate::mesh::MeshData {upload_identity:None,surface:None,vertices:source.bind_vertices.clone(),indices:source.indices.clone(),texture:None})));
        let result=Rc::new(Input {source,vertices,bones,placeholder,radius});
        INPUTS.with(|c| {let mut c=c.borrow_mut();if c.len()>512 {c.retain(|_,v|v.strong_count()>0);} c.insert(id,Rc::downgrade(&result));});
        if crate::spike_log::on() || cfg!(all(feature="sim_maps_probe",not(target_os="vita"))) && std::env::var_os("LOOKING_GLASS_GPU_SKIN_CENSUS").is_some() {
            println!("[lg/gpu-skin] immutable vertices={} influences={} bones={}",result.vertices.len(),result.source.vertices.iter().map(|v|v.weights.len()).max().unwrap_or(0),result.bones.len());
        }
        result
    })
}
fn build(source:&SkinSurface)->Result<(Vec<Vertex>,Vec<usize>,Option<Vec<f32>>),Reason> {
    let refuse=|reason:Reason| {
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if census::enabled() {census::refused(reason,source);}
        Err(reason)
    };
    if source.vertices.iter().any(|v|v.weights.len()>5) {return refuse(Reason::Influences);}
    if source.used_bones.len()>BONES {return refuse(Reason::Bones);}
    if source.stored_normals.len()!=source.vertices.len() {return refuse(Reason::Topology);}
    let bones=source.used_bones.clone();
    let vertices=source.vertices.iter().zip(&source.stored_normals).map(|(v,n)| {
        let mut out=Vertex {offsets:[[0.;4];5],indices:[0.;4],fifth:0.,normal:n.to_array(),uv:v.uv.to_array()};
        for (i,w) in v.weights.iter().enumerate() {
            out.offsets[i]=w.offset.extend(w.amount).to_array();
            let index=bones.binary_search(&w.bone).unwrap() as f32;
            if i<4 {out.indices[i]=index;} else {out.fifth=index;}
        }
        out
    }).collect();
    let mut radius=vec![0f32;bones.len()];
    let convex=source.vertices.iter().all(|v| v.weights.iter().all(|w|w.amount>=0.)
        && (v.weights.iter().map(|w|w.amount).sum::<f32>()-1.).abs()<=1e-3);
    for v in &source.vertices { for w in &v.weights {
        let i=bones.binary_search(&w.bone).unwrap();radius[i]=radius[i].max(w.offset.length());
    }}
    Ok((vertices,bones,convex.then_some(radius)))
}
impl Occurrence {
    /// The vertex uniforms after the base payload: this surface's bones in palette order
    /// (two vec4 each), then SkinOrigin and SkinEye. `bones()*8` words of the palette are
    /// meaningful; the vertex program reads no other bone.
    fn table(&self,environment:bool)->[f32;EXTRA] {
        let mut out=[0.;EXTRA];self.bones_into(&mut out);
        out[ORIGIN..ORIGIN+4].copy_from_slice(&self.palette.origin);
        out[EYE..EYE+4].copy_from_slice(&self.eye(environment));
        out[CUBE..CUBE+8].copy_from_slice(&self.palette.cube);
        out
    }
    fn bones(&self)->usize {self.input.bones.len()}
    fn bones_into(&self,out:&mut [f32]) {
        let bones=self.palette.bones.borrow();
        for (i,&bone) in self.input.bones.iter().enumerate() {out[i*8..i*8+8].copy_from_slice(&bones[bone].expect("bone computed at capture"));}
    }
    fn eye(&self,environment:bool)->[f32;4] {let e=self.palette.eye;[e.x,e.y,e.z,f32::from(environment)]}
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn occurrence(input:Rc<Input>,share:&mut Share,pose:&[Transform],scales:&[f32],transform:Transform,scale:f32,fullbright:bool,alpha:f32,eye:Vec3,light:crate::lighting::CubeLight)->Result<Rc<Occurrence>,Reason> {
    let _span=crate::frame_profile::span("gpu_skin_palette");
    let _clock=Clock::new(0);
    // `bones` is sorted: the last one is the largest pose index this surface needs.
    if input.bones.last().is_some_and(|&b|b>=pose.len()) {return Err(Reason::Pose);}
    // Retail swaps the vertex function when a dynamic light is kept (`0x4a5ac0`): the
    // cube-only `0x4a5400` here, the per-vertex dlight term `0x4a4fb0` on the CPU skin.
    // The program keeps its 128 vectors; such a draw stays CPU-skinned for that frame.
    if light.has_dlights() {return Err(Reason::Light);}
    let cube=light.packed();
    let palette=share.0.get_or_insert_with(|| Rc::new(Palette {bones:RefCell::new(vec![None;pose.len()]),
        origin:[transform.translation.x,transform.translation.y,transform.translation.z,f32::from(fullbright)],eye,cube})).clone();
    // One share covers one actor draw: the same pose, model transform, light and eye.
    debug_assert!(palette.bones.borrow().len()==pose.len() && palette.eye==eye
        && palette.origin==[transform.translation.x,transform.translation.y,transform.translation.z,f32::from(fullbright)]
        && palette.cube==cube);
    let mut bones=palette.bones.borrow_mut();
    // The model rotation and scale are folded into each bone; the model translation is
    // added once (SkinOrigin), as Transform::point adds it once on the CPU.
    for &bone in &input.bones {
        if bones[bone].is_some() {continue;}
        let b=&pose[bone];let s=scales.get(bone).copied().unwrap_or(1.);
        let q=transform.rotation*b.rotation;let t=transform.rotation*(b.translation*scale);
        bones[bone]=Some([q.x,q.y,q.z,q.w,t.x,t.y,t.z,s*scale]);
    }
    let bounds=input.radius.as_ref().map(|radius| {
        let (mut lo,mut hi)=(Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY));
        for (r,&bone) in radius.iter().zip(&input.bones) {
            let b=bones[bone].unwrap();
            let c=Vec3::from_slice(&b[4..7])+transform.translation;
            // 1 % and one unit of slack for float rounding in the vertex program.
            let r=r*b[7].abs()*1.01+1.;
            lo=lo.min(c-Vec3::splat(r));hi=hi.max(c+Vec3::splat(r));
        }
        (lo,hi)
    });
    drop(bones);
    let _=alpha;
    Ok(Rc::new(Occurrence {input,palette,bounds}))
}
fn position_terms(normal: bool) -> String {
    let mut s = String::new();
    for (i,index) in ["Indices.x","Indices.y","Indices.z","Indices.w","Fifth"].iter().enumerate() {
        // Zero-filled unused lanes do not need dynamic bone access.
        let n = if normal { format!("n+=turn(q,BindNormal)*Offset{i}.w;") } else { String::new() };
        s += &format!("if(Offset{i}.w>0.0){{int b=int({index})*2;q=Bones[b];ts=Bones[b+1];p+=(turn(q,Offset{i}.xyz*ts.w)+ts.xyz)*Offset{i}.w;{n}}}\n");
    }
    s
}
pub(in crate::render_fx) fn shadow_vertex() -> String {
    let mut s = format!("#version 100\nattribute vec4 Offset0,Offset1,Offset2,Offset3,Offset4;\nattribute vec4 Indices; attribute float Fifth;\nuniform vec4 Bones[{}]; uniform vec4 SkinOrigin; uniform mat4 Project; uniform vec4 PlaneX, PlaneY;\nvarying highp vec2 ground;\nvec3 turn(vec4 q,vec3 v) {{vec3 t=2.0*cross(q.xyz,v);return v+q.w*t+cross(q.xyz,t);}}\nvoid main() {{vec3 p=vec3(0.0);vec4 q,ts;\n", BONES * 2);
    s += &position_terms(false);
    s += "vec4 world=vec4(p+SkinOrigin.xyz,1.0);ground=vec2(dot(PlaneX,world),dot(PlaneY,world));gl_Position=Project*world;}";
    s
}
pub(in crate::render_fx) fn shadow_stride() -> i32 { std::mem::size_of::<Vertex>() as i32 }
// Position-only shadow: 120 palette + 4 transform + 2 receiver rows + 1 origin.
const _: () = assert!(BONES * 2 + 4 + 2 + 1 <= 128);
pub(in crate::render_fx) fn shadow_layout(uniforms: &mut Vec<UniformDesc>) -> Vec<VertexAttribute> {
    uniforms.extend([UniformDesc::new("Bones", UniformType::Float4).array(BONES * 2),
        UniformDesc::new("SkinOrigin", UniformType::Float4)]);
    let mut a: Vec<_> = ["Offset0", "Offset1", "Offset2", "Offset3", "Offset4", "Indices"]
        .into_iter().map(|name| VertexAttribute::new(name, VertexFormat::Float4)).collect();
    a.push(VertexAttribute::new("Fifth", VertexFormat::Float1));
    a
}
fn vertex()->String {
    let mut s=format!("#version 100\nattribute vec4 Offset0,Offset1,Offset2,Offset3,Offset4;\nattribute vec4 Indices; attribute float Fifth; attribute vec3 BindNormal; attribute vec2 texcoord;\nuniform vec4 Bones[{}]; uniform vec4 SkinOrigin; uniform vec4 SkinEye; uniform vec4 SkinCubeA; uniform vec4 SkinCubeB; uniform mat4 Projection;\nvarying highp vec2 uv; varying highp vec3 lm; varying lowp vec4 color; varying highp vec3 worldPosition;\nvec3 turn(vec4 q,vec3 v) {{vec3 t=2.0*cross(q.xyz,v);return v+q.w*t+cross(q.xyz,t);}}\nvec3 unpack3(float w) {{return vec3(mod(w,256.0),mod(floor(w*0.00390625),256.0),floor(w*0.0000152587890625));}}\nvoid main() {{vec3 p=vec3(0.0),n=vec3(0.0);vec4 q,ts;\n",BONES*2);
    s += &position_terms(true);
    // SkinEye.w: an environment layer takes the CPU reflection coordinates
    // (Stage::view_uv) from the skinned normal and the eye. SkinOrigin.w: fullbright.
    s+="worldPosition=p+SkinOrigin.xyz;gl_Position=Projection*vec4(worldPosition,1.0);uv=texcoord;lm=vec3(0.0);n/=max(length(n),0.000001);\
if(SkinEye.w>0.5){vec3 view=SkinEye.xyz-worldPosition;view/=max(length(view),0.000001);vec3 r=n*(2.0*dot(n,view))-view;uv=vec2(0.5+r.y*0.5,0.5-r.z*0.5);}\
vec3 f0=unpack3(SkinCubeA.x);vec3 f1=unpack3(SkinCubeA.y);vec3 f2=unpack3(SkinCubeA.z);vec3 f3=unpack3(SkinCubeA.w);vec3 f4=unpack3(SkinCubeB.x);vec3 f5=unpack3(SkinCubeB.y);\
vec3 lit3=abs(n.x)*mix(f1,f0,step(0.0,n.x))+abs(n.y)*mix(f3,f2,step(0.0,n.y))+abs(n.z)*mix(f5,f4,step(0.0,n.z));color=SkinOrigin.w>0.5?vec4(1.0):vec4(min(floor(lit3)/255.0,vec3(1.0)),1.0);}";
    s
}
fn skin_meta()->ShaderMeta {
    let mut m=meta();
    m.uniforms.uniforms.extend([UniformDesc::new("Bones",UniformType::Float4).array(BONES*2),UniformDesc::new("SkinOrigin",UniformType::Float4),UniformDesc::new("SkinEye",UniformType::Float4),UniformDesc::new("SkinCubeA",UniformType::Float4),UniformDesc::new("SkinCubeB",UniformType::Float4)]);m
}
struct Buffers {
    _input: Rc<Input>,
    vertex: BufferId,
    index: BufferId,
    first: i32,
    owns_buffers: bool,
    /// Subset IBOs keep their load-time local indices. Nonzero page bases need a local VBO.
    subset_vertex: Option<BufferId>,
    needs_local_vertex: bool,
    bindings: Option<Bindings>,
}
/// Full, discard-free, lean pair and lean-lit pair, in retained route order.
const VARIANTS: [&str; 6] = [
    "retained-gpu-skin-ants", "retained-gpu-skin-discard-free",
    "retained-gpu-skin-lean", "retained-gpu-skin-lean-opaque",
    "retained-gpu-skin-lean-lit", "retained-gpu-skin-lean-lit-opaque",
];
/// The uniform state one skin program holds. GL keeps uniforms per program, so a CPU
/// program's draws between two skin draws leave it intact.
struct Uniforms {
    /// The base payload (`meta()`), uploaded per changed field like the CPU programs.
    fields: crate::render::uniform_fields::Cache,
    /// `Bones`, `SkinOrigin`, `SkinEye`, `SkinCubeA`, `SkinCubeB` locations, resolved on
    /// first use with this program current.
    locations: Option<[i32;5]>,
    /// The occurrence whose bones and origin this program holds (kept alive, so the
    /// pointer cannot be reused), and the SkinEye bits.
    occurrence: Option<Rc<Occurrence>>,
    eye: Option<[u32;4]>,
}
impl Uniforms {
    fn interrupt(&mut self) {self.fields.interrupt();self.occurrence=None;self.eye=None;}
}
/// Pipeline (variant, blend, depth equal, depth write) and bindings (vertex buffer, texture, index buffer) the
/// GL context holds from the last skin draw. Any other draw or GL user clears it.
#[derive(Default)]
struct State { pipeline: Option<(usize,usize,bool,bool)>, bindings: Option<(BufferId,TextureId,BufferId)> }

/// Direct sceGxm submission for GPU-skinned actor draws (`gpu_skin_gxm`).
/// Captures program reflection, buffer/index addresses, and GXM texture pointers from
/// vitaGL's first seed draw per pipeline/resource, then issues subsequent draws straight
/// to sceGxm without miniquad bindings, 5x glUniform4fv, or vitaGL uniform shadow copies.
#[allow(dead_code)]
mod direct {
    use super::*;
    use crate::render::vita_renderer::gxm;

    const VERT_NAMES: [&str; 6] = ["Projection", "Bones", "SkinOrigin", "SkinEye", "SkinCubeA", "SkinCubeB"];
    const PROJECTION_OFFSET: usize = 16;

    #[derive(Clone, Debug)]
    pub(super) struct VertexLayout {
        pub size: u32,
        pub projection: Option<u16>,
        pub bones: Option<u16>,
        pub origin: Option<u16>,
        pub eye: Option<u16>,
        pub cube_a: Option<u16>,
        pub cube_b: Option<u16>,
    }
    impl VertexLayout {
        pub(super) fn valid(&self) -> bool {
            let ok = |off: Option<u16>, bytes: u32| off.is_none_or(|o| u32::from(o) + bytes <= self.size);
            self.size > 0
                && ok(self.projection, 64)
                && ok(self.bones, (BONES * 32) as u32)
                && ok(self.origin, 16)
                && ok(self.eye, 16)
                && ok(self.cube_a, 16)
                && ok(self.cube_b, 16)
        }
        /// Pack only active vertex uniforms directly into the circular uniform buffer.
        #[inline]
        pub(super) unsafe fn write(&self, dst: *mut u8, proj: &[f32; 16], occ: &Occurrence, environment: bool) -> u64 {
            let mut bytes = 0u64;
            if let Some(off) = self.projection {
                std::ptr::copy_nonoverlapping(proj.as_ptr().cast::<u8>(), dst.add(off as usize), 64);
                bytes += 64;
            }
            if let Some(off) = self.bones {
                let bones = occ.palette.bones.borrow();
                let mut out = dst.add(off as usize);
                for &bone in &occ.input.bones {
                    let b = bones[bone].expect("bone computed at capture");
                    std::ptr::copy_nonoverlapping(b.as_ptr().cast::<u8>(), out, 32);
                    out = out.add(32);
                }
                bytes += (occ.input.bones.len() * 32) as u64;
            }
            if let Some(off) = self.origin {
                std::ptr::copy_nonoverlapping(occ.palette.origin.as_ptr().cast::<u8>(), dst.add(off as usize), 16);
                bytes += 16;
            }
            if let Some(off) = self.eye {
                let eye = occ.eye(environment);
                std::ptr::copy_nonoverlapping(eye.as_ptr().cast::<u8>(), dst.add(off as usize), 16);
                bytes += 16;
            }
            if let Some(off) = self.cube_a {
                std::ptr::copy_nonoverlapping(occ.palette.cube.as_ptr().cast::<u8>(), dst.add(off as usize), 16);
                bytes += 16;
            }
            if let Some(off) = self.cube_b {
                std::ptr::copy_nonoverlapping(occ.palette.cube.as_ptr().add(4).cast::<u8>(), dst.add(off as usize), 16);
                bytes += 16;
            }
            bytes
        }
    }

    #[derive(Clone, Debug)]
    pub(super) struct ProgramLayout {
        pub vertex: VertexLayout,
        pub fragment: gxm::Layout,
        pub diffuse_unit: u32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct GeoRecord {
        pub stream: usize,
        pub index_ptr: usize,
        pub streams: u32,
        pub primitive: u32,
        pub format: u32,
    }

    /// What a direct draw that reached `sceGxmDraw` did. A pre-draw rejection is `None` from
    /// `draw_with` instead: nothing was submitted and the caller draws the packet through vitaGL.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Submitted {
        /// Every setter and the draw returned 0. Carries the uniform bytes written.
        Accepted(u64),
        /// `sceGxmDraw` itself returned an error. The submission may or may not have reached the
        /// GPU, so the packet must not be drawn again; direct mode is latched off.
        Rejected,
    }

    pub(super) fn seed_fault_line(call: Option<gxm::ActorCall>, rc: i32, frame: Option<u32>) -> String {
        let call = call.map_or("unknown", gxm::ActorCall::name);
        let mut line = format!("[lg/arm3-first-fault] kind=seed call={call} rc={rc}");
        if let Some(frame) = frame {
            use std::fmt::Write as _;
            write!(line, " frame={frame}").unwrap();
        }
        line
    }

    pub(super) struct DirectGxm<G = (BufferId, BufferId, i32), T = TextureId> {
        fields: Vec<(String, u16, u16)>,
        pub(super) layouts: [Option<ProgramLayout>; VARIANTS.len()],
        layout_refused: [bool; VARIANTS.len()],
        /// Keyed by variant as well as geometry: vitaGL derives the native stream count from the
        /// linked program's attributes, so a record learned under one program never seeds another.
        pub(super) geo: std::collections::HashMap<(usize, G), GeoRecord>,
        pub(super) textures: std::collections::HashMap<T, usize>,
        pub(super) active_pipeline: Option<(usize, usize, bool, bool)>,
        pub(super) texture_ptr: usize,
        pub(super) stream_ptr: usize,
        last_vert: Option<(usize, Rc<Occurrence>, [u32; 4], [u32; 16])>,
        last_frag_variant: Option<usize>,
        last_frag_words: Vec<u32>,
        dirty_vitagl: bool,
        ever_drew: bool,
        pub(super) direct_draws: u64,
        pub(super) vitagl_draws: u64,
        pub(super) vert_skips: u64,
        pub(super) frag_skips: u64,
        pub(super) tex_skips: u64,
        pub(super) stream_skips: u64,
        /// Latched off after a null context, a null uniform reservation or a GXM error.
        /// Every later draw goes through vitaGL.
        pub(super) disabled: bool,
        /// Setter calls (texture, stream, uniform buffer) that returned an error before a draw.
        pub(super) gxm_errors: u32,
        /// `sceGxmDraw` calls that returned an error. Never resubmitted.
        pub(super) draw_errors: u32,
        /// Rejected seed captures with a native error. Only the first is logged.
        seed_errors: u32,
    }

    #[inline]
    fn as_bits(u: &[f32; UNIFORM_FLOATS]) -> &[u32; UNIFORM_FLOATS] {
        unsafe { &*(u as *const [f32; UNIFORM_FLOATS]).cast::<[u32; UNIFORM_FLOATS]>() }
    }

    #[inline]
    fn proj_slice(u: &[f32; UNIFORM_FLOATS]) -> &[f32; 16] {
        u[PROJECTION_OFFSET..PROJECTION_OFFSET + 16].try_into().unwrap()
    }

    impl<G: Copy + Eq + std::hash::Hash, T: Copy + Eq + std::hash::Hash> DirectGxm<G, T> {
        pub(super) fn new(enabled: bool) -> Self {
            Self {
                fields: if enabled { gxm::field_table(&meta()) } else { Vec::new() },
                layouts: std::array::from_fn(|_| None),
                layout_refused: [false; VARIANTS.len()],
                geo: std::collections::HashMap::new(),
                textures: std::collections::HashMap::new(),
                active_pipeline: None,
                texture_ptr: 0,
                stream_ptr: 0,
                last_vert: None,
                last_frag_variant: None,
                last_frag_words: Vec::new(),
                dirty_vitagl: false,
                ever_drew: false,
                direct_draws: 0,
                vitagl_draws: 0,
                vert_skips: 0,
                frag_skips: 0,
                tex_skips: 0,
                stream_skips: 0,
                disabled: false,
                gxm_errors: 0,
                draw_errors: 0,
                seed_errors: 0,
            }
        }

        /// Stop direct submission for good and hand the context back to vitaGL.
        pub(super) fn disable(&mut self) {
            self.disabled = true;
            self.leave_direct();
        }

        /// A setter returned an error before the draw: count it and latch direct mode off.
        fn setter_failed(&mut self) -> Option<Submitted> {
            self.gxm_errors = self.gxm_errors.saturating_add(1);
            self.disable();
            None
        }

        pub(super) fn leave_direct(&mut self) {
            if self.dirty_vitagl {
                #[cfg(target_os = "vita")]
                gxm::vita::uniforms_are_stale();
                self.dirty_vitagl = false;
            }
            self.active_pipeline = None;
            self.texture_ptr = 0;
            self.stream_ptr = 0;
            self.last_vert = None;
            self.last_frag_variant = None;
        }

        pub(super) fn wait_for_gpu_if_used(&self) {
            if self.ever_drew {
                #[cfg(target_os = "vita")]
                gxm::vita::wait_for_gpu();
            }
        }

        pub(super) fn teardown_counters(&self, enabled: bool, second_wraps: Option<u32>) -> Option<String> {
            enabled.then(|| {
                let second_wraps = second_wraps.map_or_else(|| "untracked".into(), |count| count.to_string());
                format!(
                "[lg/gpu-skin-gxm] direct_draws={} vitagl_draws={} vert_skips={} frag_skips={} tex_skips={} stream_skips={} geo={} textures={} seed_errors={} gxm_errors={} draw_errors={} disabled={} pool_second_wraps={second_wraps}",
                self.direct_draws, self.vitagl_draws, self.vert_skips, self.frag_skips,
                self.tex_skips, self.stream_skips, self.geo.len(), self.textures.len(),
                self.seed_errors, self.gxm_errors, self.draw_errors, self.disabled
                )
            })
        }

        #[inline]
        pub(super) fn can_capture(&self, variant: usize) -> bool {
            !self.disabled && !self.layout_refused[variant]
        }

        pub(super) fn record_layout(&mut self, variant: usize, layout: Option<ProgramLayout>) {
            self.layout_refused[variant] = layout.is_none();
            self.layouts[variant] = layout;
        }

        #[inline]
        pub(super) fn can_draw(
            &self,
            pipeline_key: (usize, usize, bool, bool),
            variant: usize,
            geo_key: G,
            texture: T,
        ) -> bool {
            !self.disabled
                && self.active_pipeline == Some(pipeline_key)
                && self.layouts[variant].is_some()
                && self.geo.contains_key(&(variant, geo_key))
                && self.textures.contains_key(&texture)
        }

        fn frag_matches(&self, variant: usize, frag: &gxm::Layout, bits: &[u32; UNIFORM_FLOATS]) -> bool {
            if self.last_frag_variant != Some(variant) {
                return false;
            }
            let mut cursor = 0usize;
            for slot in &frag.slots {
                let n = slot.words as usize;
                let src = &bits[slot.first as usize..slot.first as usize + n];
                if self.last_frag_words.get(cursor..cursor + n) != Some(src) {
                    return false;
                }
                cursor += n;
            }
            cursor == self.last_frag_words.len()
        }

        fn record_frag(&mut self, variant: usize, frag: &gxm::Layout, bits: &[u32; UNIFORM_FLOATS]) {
            self.last_frag_words.clear();
            for slot in &frag.slots {
                let first = slot.first as usize;
                self.last_frag_words.extend_from_slice(&bits[first..first + slot.words as usize]);
            }
            self.last_frag_variant = Some(variant);
        }

        /// One direct draw.
        ///
        /// `None`: nothing reached `sceGxmDraw`. A uniform reservation came back null or a
        /// texture, stream or uniform-buffer setter returned an error. Direct mode is latched
        /// off (the cached vitaGL uniform state is marked stale) and the caller must reapply its
        /// pipeline and bindings and draw this packet through vitaGL.
        ///
        /// `Some(Submitted::Accepted(bytes))`: every call returned 0.
        ///
        /// `Some(Submitted::Rejected)`: `sceGxmDraw` returned an error. Direct mode is latched off
        /// and `direct_draws` is not incremented, but the caller must not draw the packet again.
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub(super) fn draw_with<B: gxm::Backend>(
            &mut self,
            backend: &mut B,
            variant: usize,
            geo_key: G,
            texture: T,
            index_count: u32,
            skin: &Skin,
            u: &[f32; UNIFORM_FLOATS],
        ) -> Option<Submitted> {
            let layout = self.layouts[variant].as_ref().unwrap();
            let geo = *self.geo.get(&(variant, geo_key)).unwrap();
            let tex_ptr = *self.textures.get(&texture).unwrap();
            let u_bits = as_bits(u);
            let proj = proj_slice(u);
            let proj_bits: [u32; 16] = u_bits[PROJECTION_OFFSET..PROJECTION_OFFSET + 16].try_into().unwrap();
            let eye_bits = skin.occurrence.eye(skin.environment).map(f32::to_bits);
            let vert_same = self.last_vert.as_ref().is_some_and(|(v, o, e, p)| {
                *v == variant && Rc::ptr_eq(o, &skin.occurrence) && *e == eye_bits && *p == proj_bits
            });
            let frag_same = layout.fragment.size == 0 || self.frag_matches(variant, &layout.fragment, u_bits);

            // Reserve every uniform buffer before any context call or byte write, so a null
            // reservation leaves the GXM context and memory untouched.
            let vertex_size = layout.vertex.size;
            let fragment_size = layout.fragment.size;
            let vbuf = if vert_same { None } else {
                let buf = backend.reserve_uniforms(vertex_size);
                if buf.is_null() { self.disable(); return None; }
                Some(buf)
            };
            let fbuf = if frag_same { None } else {
                let buf = backend.reserve_uniforms(fragment_size);
                if buf.is_null() { self.disable(); return None; }
                Some(buf)
            };
            let layout = self.layouts[variant].as_ref().unwrap();
            // From here on the context differs from what vitaGL believes. `disable` on any
            // failure below marks vitaGL's uniform state stale; vitaGL sets its own textures and
            // streams again on its next draw, as after every successful direct run.
            self.dirty_vitagl = true;

            // Each setter's result is checked before the next call. A rejected setter means
            // nothing was submitted, so the packet can still go through vitaGL.
            if tex_ptr != self.texture_ptr {
                if !backend.texture(layout.diffuse_unit, tex_ptr) { return self.setter_failed(); }
                self.texture_ptr = tex_ptr;
            } else {
                self.tex_skips += 1;
            }

            if geo.stream != self.stream_ptr {
                for i in 0..geo.streams {
                    if !backend.stream(i, geo.stream) { return self.setter_failed(); }
                }
                self.stream_ptr = geo.stream;
            } else {
                self.stream_skips += 1;
            }

            let mut bytes = 0u64;
            if let Some(buf) = vbuf {
                bytes += unsafe { layout.vertex.write(buf, proj, &skin.occurrence, skin.environment) };
                if !backend.vertex_uniforms(buf) { return self.setter_failed(); }
                self.last_vert = Some((variant, skin.occurrence.clone(), eye_bits, proj_bits));
            } else {
                self.vert_skips += 1;
            }

            if let Some(buf) = fbuf {
                let frag = layout.fragment.clone();
                unsafe { frag.write_slice(buf, u_bits); }
                if !backend.fragment_uniforms(buf) { return self.setter_failed(); }
                bytes += u64::from(frag.size);
                self.record_frag(variant, &frag, u_bits);
            } else {
                self.frag_skips += 1;
            }

            // Whatever the result, the GPU may now read this packet's buffers and textures.
            self.ever_drew = true;
            if !backend.draw(geo.primitive, geo.format, geo.index_ptr, index_count, index_count) {
                self.draw_errors = self.draw_errors.saturating_add(1);
                self.disable();
                return Some(Submitted::Rejected);
            }
            self.direct_draws += 1;
            Some(Submitted::Accepted(bytes))
        }

        #[cfg(target_os = "vita")]
        #[inline]
        pub(super) fn draw_vita(
            &mut self,
            variant: usize,
            geo_key: G,
            texture: T,
            index_count: u32,
            skin: &Skin,
            u: &[f32; UNIFORM_FLOATS],
        ) -> Option<Submitted> {
            let mut real = gxm::vita::Real::new();
            if real.context.is_null() {
                self.disable();
                return None;
            }
            self.draw_with(&mut real, variant, geo_key, texture, index_count, skin, u)
        }

        /// A seed certifies the current uniform values as well as geometry and texture. An
        /// omitted setter is not evidence that the binding matches what vitaGL wanted.
        pub(super) fn capture_usable(capture: &gxm::Capture, layout: &ProgramLayout) -> bool {
            let stream_count = capture.stream_mask.count_ones();
            capture.learnable()
                && capture.vertex_uniforms != 0
                && (layout.fragment.size == 0 || capture.fragment_uniforms != 0)
                && stream_count != 0
                && u32::from(capture.stream_mask) == (1u32 << stream_count) - 1
                && (layout.diffuse_unit as usize) < capture.textures.len()
                && capture.textures[layout.diffuse_unit as usize] != 0
        }

        fn reject_seed(&mut self) {
            self.leave_direct();
            // vitaGL clears these flags even if sceGxm rejected a buffer. Force the next
            // draw to rebind both, and require the setters in that capture before publishing.
            #[cfg(target_os = "vita")]
            gxm::vita::uniforms_are_stale();
        }

        #[cfg(any(target_os = "vita", test))]
        #[must_use]
        pub(super) fn after_vitagl(
            &mut self,
            capture: &gxm::Capture,
            pipeline_key: (usize, usize, bool, bool),
            variant: usize,
            geo_key: G,
            texture: T,
            skin: &Skin,
            u: &[f32; UNIFORM_FLOATS],
        ) -> Option<i32> {
            self.vitagl_draws += 1;
            if self.disabled || !capture.learnable() {
                self.reject_seed();
                if capture.actor_error != 0 {
                    let first = self.seed_errors == 0;
                    self.seed_errors = self.seed_errors.saturating_add(1);
                    return first.then_some(capture.actor_error);
                }
                return None;
            }
            #[cfg(target_os = "vita")]
            if self.layouts[variant].is_none() && !self.layout_refused[variant] {
                let layout = gxm::vita::reflect_pair(
                    capture,
                    &self.fields,
                    UNIFORM_FLOATS as u32,
                    &VERT_NAMES,
                    "Texture",
                )
                .and_then(|(vsize, fragment, diffuse_unit, offs)| {
                    let vertex = VertexLayout {
                        size: vsize,
                        projection: offs[0],
                        bones: offs[1],
                        origin: offs[2],
                        eye: offs[3],
                        cube_a: offs[4],
                        cube_b: offs[5],
                    };
                    vertex.valid().then_some(ProgramLayout { vertex, fragment, diffuse_unit })
                });
                self.record_layout(variant, layout);
            }
            let Some(layout) = self.layouts[variant].as_ref() else {
                self.reject_seed();
                return None;
            };
            if !Self::capture_usable(capture, layout) {
                self.reject_seed();
                return None;
            }
            let tex_ptr = capture.textures[layout.diffuse_unit as usize];
            self.textures.insert(texture, tex_ptr);
            // The newest vitaGL witness for this program and geometry wins.
            self.geo.insert((variant, geo_key), GeoRecord {
                stream: capture.streams[0],
                index_ptr: capture.index,
                streams: capture.stream_mask.count_ones(),
                primitive: capture.primitive,
                format: capture.format,
            });
            self.active_pipeline = Some(pipeline_key);
            self.texture_ptr = tex_ptr;
            self.stream_ptr = capture.streams[0];
            let u_bits = as_bits(u);
            let proj_bits: [u32; 16] = u_bits[PROJECTION_OFFSET..PROJECTION_OFFSET + 16].try_into().unwrap();
            let eye_bits = skin.occurrence.eye(skin.environment).map(f32::to_bits);
            self.last_vert = Some((variant, skin.occurrence.clone(), eye_bits, proj_bits));
            let frag_clone = layout.fragment.clone();
            self.record_frag(variant, &frag_clone, u_bits);
            None
        }
    }
}

pub(crate) struct Gpu { shaders:[Option<ShaderId>; VARIANTS.len()],pipelines:BTreeMap<(usize,usize,bool),Pipeline>,buffers:BTreeMap<usize,Buffers>,
    uniforms:[Uniforms; VARIANTS.len()], state:State, direct:direct::DirectGxm, active:bool,
    /// Strong handles for every texture the direct route caches a `SceGxmTexture` pointer for,
    /// so vitaGL cannot free or recycle that slot while the pointer is live. Cleared in `Drop`
    /// after the GPU wait.
    texture_pins:std::collections::HashMap<TextureId,Texture2D> }
impl Gpu {
    pub(super) fn new(fragments:[Option<String>; VARIANTS.len()], active:bool)->Result<Self> {
        let mut attributes=0;let mut uniforms=0;
        unsafe {gl::glGetIntegerv(0x8869,&mut attributes);}
        #[cfg(target_os="vita")]
        unsafe {gl::glGetIntegerv(0x8DFB,&mut uniforms);}
        #[cfg(not(target_os="vita"))]
        unsafe {gl::glGetIntegerv(0x8B4A,&mut uniforms);uniforms/=4;}
        println!("[lg/gpu-skin] limits attributes={attributes} vertex_uniform_vectors={uniforms} required_attributes=9 palette_vectors={} vertex_program_vectors={VERTEX_UNIFORM_VECTORS}",BONES*2);
        ensure!(attributes>=9 && uniforms as usize>=VERTEX_UNIFORM_VECTORS,"insufficient queried limits");
        let ctx=unsafe{get_internal_gl()}.quad_context;
        let vertex=vertex();
        let mut shaders=[None; VARIANTS.len()];
        for (i,fragment) in fragments.iter().enumerate() {
            let Some(fragment)=fragment else {continue;};
            crate::frame_profile::shader_creation();
            let _name=crate::shader_cache::Name::new(VARIANTS[i]);
            match ctx.new_shader(ShaderSource::Glsl {vertex:&vertex,fragment},skin_meta()) {
                Ok(shader)=>shaders[i]=Some(shader),
                Err(e) if i==0=>return Err(e).context("GPU skin shader"),
                Err(e)=>eprintln!("[lg/gpu-skin] warning {} failed, full program kept: {e:?}",VARIANTS[i]),
            }
        }
        if active { AVAILABLE.with(|v|v.set(v.get()+1)); }
        println!("[lg/gpu-skin] READY programs={}",shaders.iter().flatten().count());
        let uniforms=std::array::from_fn(|_|Uniforms {fields:crate::render::uniform_fields::Cache::new(meta()),locations:None,occurrence:None,eye:None});
        Ok(Self {shaders,pipelines:BTreeMap::new(),buffers:BTreeMap::new(),uniforms,state:State::default(),direct:direct::DirectGxm::new(cfg!(target_os = "vita") && crate::render::vita_renderer::config().gpu_skin_gxm),active,
            texture_pins:std::collections::HashMap::new()})
    }
    pub(super) fn activate(&mut self) {
        if !self.active {
            AVAILABLE.with(|v| v.set(v.get() + 1));
            self.active = true;
        }
    }
    /// A variant past the six skin programs (a CPU-only route) is unsupported, never a panic.
    pub(super) fn supports(&self, variant: usize) -> bool {
        self.shaders.get(variant).is_some_and(Option::is_some)
    }

    /// Another program, pipeline, binding or depth mask may have been applied since the
    /// last skin draw: apply them again. Uniform values stay (they belong to the program).
    pub(super) fn interrupt_state(&mut self) {
        self.direct.leave_direct();
        self.state = State::default();
    }
    /// Pass and frame boundaries, where the CPU programs' uniform caches are cleared too.
    pub(super) fn interrupt(&mut self) {self.interrupt_state();for u in &mut self.uniforms {u.interrupt();}}
    pub(super) fn upload(&mut self,skin:&Occurrence) {
        let id=Rc::as_ptr(&skin.input) as usize;
        self.buffers.entry(id).or_insert_with(|| {
            let ctx=unsafe{get_internal_gl()}.quad_context;
            let vertex=ctx.new_buffer(BufferType::VertexBuffer,BufferUsage::Immutable,BufferSource::slice(&skin.input.vertices));
            let index=ctx.new_buffer(BufferType::IndexBuffer,BufferUsage::Immutable,BufferSource::slice(&skin.input.source.indices));
            Buffers {
                _input: skin.input.clone(), vertex, index, first: 0, owns_buffers: true,
                subset_vertex: None, needs_local_vertex: false, bindings: None,
            }
        });
    }
    /// Pack one bounded page from newly referenced inputs before the upload loop.
    /// Full draws keep their original count, primitive order and local bone indices.
    pub(super) fn pack_new_streams(&mut self, groups: &[Group]) {
        let mut inputs = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut vertex_count = 0;
        let mut index_count = 0;
        for pass in groups.iter().flat_map(|group| &group.passes) {
            let Some(skin) = &pass.gpu_skin else { continue };
            let input = &skin.occurrence.input;
            let id = Rc::as_ptr(input) as usize;
            if self.buffers.contains_key(&id) || !seen.insert(id) { continue; }
            let indices = &input.source.indices;
            // Keep the fixed primitive-restart index unused. Bound allocation and draw offsets.
            if indices.is_empty() || vertex_count + input.vertices.len() > u16::MAX as usize
                || index_count + indices.len() > 262_144
                || indices.iter().any(|&index| usize::from(index) >= input.vertices.len()) {
                continue;
            }
            inputs.push(input);
            vertex_count += input.vertices.len();
            index_count += indices.len();
        }
        if inputs.len() < 2 { return; }
        let (mut vertices, mut indices) = (Vec::with_capacity(vertex_count), Vec::with_capacity(index_count));
        let mut ranges = Vec::with_capacity(inputs.len());
        for input in inputs {
            let base = vertices.len() as u16;
            ranges.push((input, indices.len() as i32, base != 0));
            vertices.extend_from_slice(&input.vertices);
            indices.extend(input.source.indices.iter().map(|&index| base + index));
        }
        let ctx = unsafe { get_internal_gl() }.quad_context;
        let vertex = ctx.new_buffer(BufferType::VertexBuffer, BufferUsage::Immutable, BufferSource::slice(&vertices));
        let index = ctx.new_buffer(BufferType::IndexBuffer, BufferUsage::Immutable, BufferSource::slice(&indices));
        for (slot, (input, first, needs_local_vertex)) in ranges.into_iter().enumerate() {
            self.buffers.insert(Rc::as_ptr(input) as usize, Buffers {
                _input: input.clone(), vertex, index, first, owns_buffers: slot == 0,
                subset_vertex: None, needs_local_vertex, bindings: None,
            });
        }
    }
    pub(super) fn draw_shadow(&self, occurrence: &Occurrence, base: &[f32; crate::render_fx::silhouette::DRAW_WORDS]) {
        use crate::render_fx::silhouette::DRAW_WORDS;
        let b = &self.buffers[&(Rc::as_ptr(&occurrence.input) as usize)];
        let mut data = [0.; DRAW_WORDS + BONES * 8 + 4];
        data[..DRAW_WORDS].copy_from_slice(base);
        occurrence.bones_into(&mut data[DRAW_WORDS..]);
        data[DRAW_WORDS + BONES * 8..].copy_from_slice(&occurrence.palette.origin);
        let ctx = unsafe { get_internal_gl() }.quad_context;
        ctx.apply_pipeline(&super::super::silhouette::pipeline_for(true));
        unsafe { gl::glDepthMask(0); }
        ctx.apply_bindings_from_slice(&[b.vertex], b.index, &[]);
        ctx.apply_uniforms(UniformsSource::table(&data));
        super::super::silhouette::mark("silhouette_skin");
        ctx.draw(b.first, occurrence.input.source.indices.len() as i32, 1);
    }
    /// One GPU-skinned packet. `variant` is the fragment program the CPU twin would use.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw(&mut self,p:&Pass,skin:&Skin,variant:usize,u:&[f32;UNIFORM_FLOATS],depth_write:bool,
        white:&Texture2D,cull:bool,zero_glow:bool,subset:Option<&zero_glow::Subset>,
        resume: Option<&mut Option<super::silhouette::Resume>>) {
        let _span=crate::frame_profile::span("gpu_skin_upload_draw");
        let _clock=Clock::new(1);
        let variant=if self.shaders[variant].is_some() {variant} else {count("vita_gpu_skin_variant_fallbacks",1);0};
        count(["vita_gpu_skin_full_draws","vita_gpu_skin_discard_free_draws","vita_gpu_skin_lean_draws","vita_gpu_skin_lean_opaque_draws",
            "vita_gpu_skin_lean_lit_draws", "vita_gpu_skin_lean_lit_opaque_draws"][variant],1);
        let occurrence=&skin.occurrence;
        let texture_handle=p.mesh.texture.as_ref().unwrap_or(white);
        let texture=texture_handle.raw_miniquad_id();let white=white.raw_miniquad_id();
        let ctx=unsafe{get_internal_gl()}.quad_context;
        let shader=self.shaders[variant].unwrap();
        let c=crate::render::vita_renderer::config();
        let pipeline=self.pipelines.entry((variant,p.blend_index,p.depth_equal)).or_insert_with(||{
            crate::frame_profile::pipeline_creation();
            ctx.new_pipeline(
            &[BufferLayout {stride:std::mem::size_of::<Vertex>() as i32,..Default::default()}],
            &[VertexAttribute::new("Offset0",VertexFormat::Float4),VertexAttribute::new("Offset1",VertexFormat::Float4),VertexAttribute::new("Offset2",VertexFormat::Float4),VertexAttribute::new("Offset3",VertexFormat::Float4),VertexAttribute::new("Offset4",VertexFormat::Float4),VertexAttribute::new("Indices",VertexFormat::Float4),VertexAttribute::new("Fifth",VertexFormat::Float1),VertexAttribute::new("BindNormal",VertexFormat::Float3),VertexAttribute::new("texcoord",VertexFormat::Float2)],shader,
            PipelineParams {depth_test:if p.depth_equal {Comparison::Equal}else{Comparison::LessOrEqual},..crate::render::depth_pipeline(crate::render::blend(p.blend_index))})});
        let id=Rc::as_ptr(&occurrence.input) as usize;
        let b=self.buffers.get_mut(&id).unwrap();
        let bindings=b.bindings.get_or_insert_with(||Bindings {vertex_buffers:vec![b.vertex],index_buffer:b.index,images:vec![texture,white,white]});
        bindings.images[0]=texture;
        let subset = subset.filter(|_| matches!(variant, 2 | 4));
        let (index, index_count, first) = subset.map_or(
            (b.index, occurrence.input.source.indices.len() as i32, b.first),
            |subset| {
                let (index, count) = subset.draw_count(b.index);
                (index, count, 0)
            },
        );
        let vertex = if subset.is_some() && index_count != 0 && b.needs_local_vertex {
            *b.subset_vertex.get_or_insert_with(|| ctx.new_buffer(
                BufferType::VertexBuffer, BufferUsage::Immutable,
                BufferSource::slice(&occurrence.input.vertices),
            ))
        } else { b.vertex };
        bindings.vertex_buffers[0] = vertex;
        if let Some(resume) = resume {
            *resume = Some(super::silhouette::Resume { pipeline: *pipeline, vertex, index,
                images: [texture, white, white], depth_write });
        }
        // `fx_submit_state_cache`: the CPU programs' rule. A pipeline change reapplies the
        // bindings (vertex layout); otherwise only a changed stream or texture does.
        let key=(variant,p.blend_index,p.depth_equal,depth_write);
        let geo_key = (vertex, index, first);
        // Only geometry this object owns (deleted in `Drop` after the GPU wait) may seed or take
        // the direct route; a material's glow-subset index buffer can be freed and its id reused.
        #[cfg(target_os = "vita")]
        let direct_geometry = index == b.index;
        #[cfg(target_os = "vita")]
        if c.gpu_skin_gxm && !cull && index_count > 0 && direct_geometry
            && !crate::gpu_timing::masked(crate::gpu_timing::MASK_ACTORS)
            && self.direct.can_draw(key, variant, geo_key, texture)
        {
            let emit = emit_actor_geometry(zero_glow && subset.is_none() && variant == 2);
            let direct = if emit {
                let _upload = Clock::new(2);
                self.direct.draw_vita(variant, geo_key, texture, index_count as u32, skin, u)
            } else { Some(direct::Submitted::Accepted(0)) };
            match direct {
                Some(direct::Submitted::Accepted(bytes)) => {
                    if emit {
                        if let Some(subset) = subset { subset.record(true); }
                        self.state.bindings = None;
                    }
                    count("gpu_skin_draws", 1);
                    count("gpu_skin_logical_palette_bytes", (occurrence.bones() * 32) as u64);
                    count("gpu_skin_uniform_upload_bytes", bytes);
                    return;
                }
                Some(direct::Submitted::Rejected) => {
                    // `sceGxmDraw` was attempted and failed. Drawing again could double-draw, so
                    // this packet is reported, not resubmitted. `disable` already marked
                    // vitaGL's uniforms stale; the next packet reapplies pipeline and bindings.
                    count("vita_gpu_skin_gxm_draw_rejected", 1);
                    self.state = State::default();
                    return;
                }
                None => {}
            }
            // Nothing reached `sceGxmDraw` and direct mode is latched off (`disable` already
            // handed the context back): this packet goes through vitaGL below with its pipeline
            // and bindings applied again.
            count("vita_gpu_skin_gxm_fallbacks", 1);
            self.state = State::default();
        }
        let _ = geo_key;
        self.direct.leave_direct();
        let state=!c.fx_submit_state_cache || self.state.pipeline!=Some(key);
        let binding_key = (vertex, texture, index);
        let binding=state || self.state.bindings!=Some(binding_key);
        if state {ctx.apply_pipeline(pipeline);unsafe{gl::glDepthMask(u8::from(depth_write));}count("gpu_skin_pipeline_sets",1);}
        if binding {
            ctx.apply_bindings_from_slice(&bindings.vertex_buffers, index, &bindings.images);
            count("gpu_skin_binding_sets",1);
        }
        self.state=State {pipeline:Some(key),bindings:Some(binding_key)};
        let bytes={let _upload=Clock::new(2);self.uniforms(variant,skin,u,c.uniform_field_cache)};
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        crate::sim_maps::probe::gpu_skin_packet(occurrence.input.vertices.len(),occurrence.input.source.indices.len(),u,
            &[p.effect as u32,p.blend_index as u32,p.depth_equal as u32,(!depth_write) as u32,p.lit as u32,p.clamp as u32,p.cutout.to_bits(),p.cutout_reference.to_bits(),p.fog.to_bits(),p.model as u32,p.filter_fade.to_bits()],p.mesh.texture.as_ref());
        if !crate::gpu_timing::masked(crate::gpu_timing::MASK_ACTORS) {
            // Same opt-in front-face cull as the CPU actor draw, restored at once.
            unsafe { if cull { gl::glEnable(0x0B44); gl::glCullFace(0x0404); } }
            if emit_actor_geometry(zero_glow && subset.is_none() && variant == 2) {
                if let Some(subset) = subset { subset.record(true); }
                if index_count != 0 {
                    #[cfg(target_os = "vita")]
                    if c.gpu_skin_gxm && !cull && direct_geometry && self.direct.can_capture(variant) {
                        use crate::render::vita_renderer::gxm::vita;
                        vita::arm_actor();
                        ctx.draw(first, index_count, 1);
                        let capture = vita::take();
                        if let Some(rc) = self.direct.after_vitagl(&capture, key, variant, geo_key, texture, skin, u) {
                            println!("{}", direct::seed_fault_line(capture.actor_error_call, rc, Some(vita::native_frame())));
                        }
                        if self.direct.textures.contains_key(&texture) {
                            self.texture_pins.entry(texture).or_insert_with(|| texture_handle.clone());
                        }
                    } else {
                        ctx.draw(first, index_count, 1);
                    }
                    #[cfg(not(target_os = "vita"))]
                    ctx.draw(first, index_count, 1);
                }
            }
            unsafe { if cull { gl::glDisable(0x0B44); } }
        }
        count("gpu_skin_draws",1);count("gpu_skin_logical_palette_bytes",(occurrence.bones()*32) as u64);count("gpu_skin_uniform_upload_bytes",bytes);
    }
    /// Uploads what this program does not hold yet; returns the bytes sent. With
    /// `uniform_field_cache` the base payload goes per changed field, the bones only for a
    /// new occurrence and only the `2 x bones` vectors the surface references (the program
    /// reads no other bone); otherwise the whole table goes every draw, as before.
    fn uniforms(&mut self,variant:usize,skin:&Skin,u:&[f32;UNIFORM_FLOATS],cache:bool)->u64 {
        let ctx=unsafe{get_internal_gl()}.quad_context;
        let state=&mut self.uniforms[variant];
        let occurrence=&skin.occurrence;
        if !cache {
            state.interrupt();
            let mut words=[0.;UNIFORM_FLOATS+EXTRA];words[..UNIFORM_FLOATS].copy_from_slice(u);
            words[UNIFORM_FLOATS..].copy_from_slice(&occurrence.table(skin.environment));
            ctx.apply_uniforms(UniformsSource::table(&words));
            return ((UNIFORM_FLOATS+EXTRA)*4) as u64;
        }
        let mut bytes=state.fields.apply(ctx,u,true).bytes;
        let [bones,origin,eye,cube_a,cube_b]=*state.locations.get_or_insert_with(|| {
            let mut program=0;
            unsafe {gl::glGetIntegerv(0x8B8D,&mut program);}
            assert!(program!=0,"skin uniforms require the skin program");
            ["Bones","SkinOrigin","SkinEye","SkinCubeA","SkinCubeB"].map(|name| {let name=std::ffi::CString::new(name).unwrap();unsafe {gl::glGetUniformLocation(program as u32,name.as_ptr())}})
        });
        if !state.occurrence.as_ref().is_some_and(|o|Rc::ptr_eq(o,occurrence)) {
            let n=occurrence.bones();let mut words=[0.;BONES*8];occurrence.bones_into(&mut words);
            unsafe {
                if bones!=-1 && n>0 {gl::glUniform4fv(bones,(n*2) as i32,words.as_ptr());}
                if origin!=-1 {gl::glUniform4fv(origin,1,occurrence.palette.origin.as_ptr());}
                if cube_a!=-1 {gl::glUniform4fv(cube_a,1,occurrence.palette.cube.as_ptr());}
                if cube_b!=-1 {gl::glUniform4fv(cube_b,1,occurrence.palette.cube.as_ptr().add(4));}
            }
            bytes+=(n*32+48) as u64;
            state.occurrence=Some(occurrence.clone());
        }
        let e=occurrence.eye(skin.environment);
        if state.eye!=Some(e.map(f32::to_bits)) {
            if eye!=-1 {unsafe {gl::glUniform4fv(eye,1,e.as_ptr());}}
            bytes+=16;state.eye=Some(e.map(f32::to_bits));
        }
        bytes
    }
}
/// A renderer with no FX or skin shaders still reports zero direct submissions.
#[cfg(any(target_os = "vita", feature = "sim_maps_probe"))]
pub(super) fn report_direct_teardown(skin: Option<&Gpu>) {
    if !crate::render::vita_renderer::config().gpu_skin_gxm { return; }
    #[cfg(all(target_os = "vita", feature = "arm3_pool_observer"))]
    let wraps = Some(crate::render::vita_renderer::gxm::vita::uniform_pool_second_wraps());
    #[cfg(not(all(target_os = "vita", feature = "arm3_pool_observer")))]
    let wraps = None;
    let line = match skin {
        Some(skin) => skin.direct.teardown_counters(true, wraps),
        None => direct::DirectGxm::<(BufferId, BufferId, i32), TextureId>::new(false).teardown_counters(true, wraps),
    };
    if let Some(line) = line { println!("{line}"); }
}

impl Drop for Gpu {fn drop(&mut self) {
    self.direct.wait_for_gpu_if_used();
    // Only now, with the GPU idle, may the pinned textures go.
    self.texture_pins.clear();
    if self.active { AVAILABLE.with(|v|v.set(v.get()-1)); }
    let ctx=unsafe{get_internal_gl()}.quad_context;
    for (_, b) in std::mem::take(&mut self.buffers) {
        if let Some(vertex) = b.subset_vertex { ctx.delete_buffer(vertex); }
        if b.owns_buffers { ctx.delete_buffer(b.vertex); ctx.delete_buffer(b.index); }
    }
    for (_,p) in std::mem::take(&mut self.pipelines) {ctx.delete_pipeline(p);}
    for shader in self.shaders.iter().flatten() {ctx.delete_shader(*shader);}
}}

thread_local! {static CENSUS:Cell<[u64;4]>=const {Cell::new([0;4])};}
struct Clock(Option<std::time::Instant>,usize);
impl Clock {fn new(i:usize)->Self {Self(crate::spike_log::on().then(std::time::Instant::now),i)}}
impl Drop for Clock {fn drop(&mut self) {if let Some(t)=self.0 {CENSUS.with(|c| {let mut row=c.get();row[self.1]+=t.elapsed().as_nanos() as u64;if self.1==1 {row[3]+=1;}c.set(row);});}}}
pub(crate) fn census_begin() {CENSUS.with(|v|v.set([0;4]));}
pub(crate) fn census_append(out:&mut String) {
    let c=crate::render::vita_renderer::config();if !(c.gpu_skin_ants || c.gpu_skin_actors) {return;}
    use std::fmt::Write;let [palette,submit,upload,draws]=CENSUS.with(Cell::get);
    let _=write!(out," gpu_skin={draws}/{:.6}/{:.6}/{:.6}",palette as f64/1e6,upload as f64/1e6,submit as f64/1e6);
}
/// Host-only coverage census (`LOOKING_GLASS_GPU_SKIN_CENSUS`): per actor family and
/// reason, the skinned surface occurrences and vertices of each frame. Never on the Vita.
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
pub(crate) mod census {
    use super::Reason;
    use std::{cell::RefCell, collections::BTreeMap};
    thread_local! {
        static FAMILY: RefCell<Option<String>> = const {RefCell::new(None)};
        static ROWS: RefCell<BTreeMap<(String,Reason),[u64;2]>> = RefCell::default();
    }
    pub(crate) fn enabled()->bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(||std::env::var_os("LOOKING_GLASS_GPU_SKIN_CENSUS").is_some())
    }
    pub(crate) struct Family(Option<Option<String>>);
    impl Drop for Family { fn drop(&mut self) { if let Some(old)=self.0.take() {FAMILY.with(|f|*f.borrow_mut()=old);} } }
    pub(crate) fn family(name:&str)->Family {
        if !enabled() {return Family(None);}
        Family(Some(FAMILY.with(|f|f.borrow_mut().replace(name.to_owned()))))
    }
    pub(crate) fn note(reason:Reason,vertices:usize) {
        if !enabled() {return;}
        let family=FAMILY.with(|f|f.borrow().clone()).unwrap_or_else(||"unscoped".into());
        ROWS.with(|r| {let mut r=r.borrow_mut();let row=r.entry((family,reason)).or_default();row[0]+=1;row[1]+=vertices as u64;});
    }
    thread_local! { static REFUSED: RefCell<BTreeMap<(String,String),u64>> = RefCell::default(); }
    /// The surface facts behind a load-time refusal (bones, influences, vertices).
    pub(crate) fn refused(reason:Reason,source:&crate::skeletal::SkinSurface) {
        let family=FAMILY.with(|f|f.borrow().clone()).unwrap_or_else(||"unscoped".into());
        let influences=source.vertices.iter().map(|v|v.weights.len()).max().unwrap_or(0);
        let over=source.vertices.iter().filter(|v|v.weights.len()>5).count();
        let key=format!("{reason:?} bones={} influences={influences} vertices={} over5={over}",source.used_bones.len(),source.vertices.len());
        REFUSED.with(|b|*b.borrow_mut().entry((family,key)).or_default()+=1);
    }
    pub(crate) fn flush(frame:u64) {
        if enabled() {
            let rows=REFUSED.with(|b|std::mem::take(&mut *b.borrow_mut()));
            if !rows.is_empty() {println!("GPU_SKIN_REFUSED {}",serde_json::json!({"frame":frame,"rows":rows.into_iter().map(|((f,k),n)|serde_json::json!([f,k,n])).collect::<Vec<_>>()}));}
        }
        if !enabled() {return;}
        let rows=ROWS.with(|r|std::mem::take(&mut *r.borrow_mut()));
        let rows:Vec<_>=rows.into_iter().map(|((f,r),[n,v])|serde_json::json!([f,format!("{r:?}"),n,v])).collect();
        println!("GPU_SKIN_CENSUS {}",serde_json::json!({"frame":frame,"rows":rows}));
    }
}
#[cfg(not(all(feature="sim_maps_probe",not(target_os="vita"))))]
pub(crate) mod census {
    pub(crate) struct Family;
    pub(crate) fn family(_:&str)->Family {Family}
    pub(crate) fn note(_:super::Reason,_:usize) {}
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeletal::{SkinVertex,Weight};
    fn surface(n:usize)->Arc<SkinSurface> {
        Arc::new(SkinSurface {gpu_ant:true,stored_normals:vec![Vec3::Z],vertices:vec![SkinVertex {uv:Vec2::ZERO,weights:(0..n).map(|i|Weight {bone:i,amount:1./n as f32,offset:Vec3::splat(i as f32)}).collect()}],indices:vec![0,0,0],bind_vertices:vec![],used_bones:(0..n).collect()})
    }
    #[test]
    fn fifth_influence_is_preserved_and_sixth_falls_back() {
        let five=input(surface(5)).ok().unwrap();assert_eq!(five.vertices[0].fifth,4.);assert_eq!(five.vertices[0].offsets[4],[4.,4.,4.,0.2]);
        assert_eq!(input(surface(6)).err(),Some(Reason::Influences));
        let mut many=surface(1);Arc::get_mut(&mut many).unwrap().used_bones=(0..BONES+1).collect();assert_eq!(input(many).err(),Some(Reason::Bones));
    }
    /// The vertex program's position arithmetic, in Rust, for the CPU comparison below.
    fn emulate(v:&Vertex,palette:&[f32;EXTRA])->Vec3 {
        let turn=|q:Vec4,v:Vec3| {let t=2.*q.truncate().cross(v);v+q.w*t+q.truncate().cross(t)};
        let mut p=Vec3::ZERO;
        for lane in 0..5 {
            let o=Vec4::from_array(v.offsets[lane]);
            if o.w>0. {
                let b=(if lane<4 {v.indices[lane]} else {v.fifth}) as usize*8;
                let q=Vec4::from_slice(&palette[b..b+4]);let ts=Vec4::from_slice(&palette[b+4..b+8]);
                p+=(turn(q,o.truncate()*ts.w)+ts.truncate())*o.w;
            }
        }
        p+Vec3::from_slice(&palette[ORIGIN..ORIGIN+3])
    }
    #[test]
    fn vertex_program_positions_match_cpu_skinning() {
        let weights=||vec![Weight {bone:1,amount:0.5,offset:vec3(3.,-2.,7.)},Weight {bone:4,amount:0.3,offset:vec3(-1.,5.,0.5)},
            Weight {bone:6,amount:0.2,offset:vec3(0.,0.,-9.)}];
        let source=Arc::new(SkinSurface {gpu_ant:false,stored_normals:vec![Vec3::Z],vertices:vec![SkinVertex {uv:Vec2::ZERO,weights:weights()}],
            indices:vec![0,0,0],bind_vertices:vec![macroquad::prelude::Vertex::new(0.,0.,0.,0.,0.,WHITE)],used_bones:vec![1,4,6]});
        let pose:Vec<Transform>=(0..8).map(|i| Transform {rotation:Quat::from_euler(glam::EulerRot::XYZ,0.3*i as f32,-0.2*i as f32,0.7),
            translation:vec3(i as f32,2.*i as f32,-(i as f32))}).collect();
        let scales:Vec<f32>=(0..8).map(|i|1.+0.1*i as f32).collect();
        let model=Transform {rotation:Quat::from_rotation_z(1.1),translation:vec3(100.,-50.,20.)};
        let input=input(source).ok().unwrap();
        let o=occurrence(input.clone(),&mut Share::default(),&pose,&scales,model,1.25,false,1.,Vec3::ZERO,crate::lighting::CubeLight::IDENTITY).ok().unwrap();
        let cpu=model.point(weights().iter().map(|w|pose[w.bone].point(w.offset*scales[w.bone])*w.amount).sum::<Vec3>()*1.25);
        let gpu=emulate(&input.vertices[0],&o.table(false));
        assert!((cpu-gpu).length()<=1e-4*cpu.length().max(1.),"cpu {cpu} gpu {gpu}");
        let (lo,hi)=o.bounds().unwrap();
        assert!(cpu.cmpge(lo).all() && cpu.cmple(hi).all(),"vertex inside the cull box");
    }
    /// The shared actor palette uploads the bits the per-surface palette (d983eb0) did,
    /// for every surface of the draw, and gives the same cull box.
    #[test]
    fn shared_palette_matches_the_per_surface_palette_bit_for_bit() {
        let pose:Vec<Transform>=(0..9).map(|i| Transform {rotation:Quat::from_euler(glam::EulerRot::XYZ,0.11*i as f32,0.4,-0.3*i as f32),
            translation:vec3(-(i as f32),0.5*i as f32,3.)}).collect();
        let scales:Vec<f32>=(0..7).map(|i|0.9+0.05*i as f32).collect(); // bones 7 and 8 default to 1
        let model=Transform {rotation:Quat::from_rotation_y(-0.7),translation:vec3(12.,40.,-3.)};
        let surface=|bones:&[usize]| Arc::new(SkinSurface {gpu_ant:false,stored_normals:vec![Vec3::Z],
            vertices:vec![SkinVertex {uv:Vec2::ZERO,weights:bones.iter().map(|&b|Weight {bone:b,amount:1./bones.len() as f32,offset:vec3(b as f32,1.,-2.)}).collect()}],
            indices:vec![0,0,0],bind_vertices:vec![macroquad::prelude::Vertex::new(0.,0.,0.,0.,0.,WHITE)],used_bones:bones.to_vec()});
        let old=|input:&Input| {
            let mut palette=[0.;EXTRA];
            for (i,&bone) in input.bones.iter().enumerate() {
                let b=pose[bone];let s=scales.get(bone).copied().unwrap_or(1.);
                let q=model.rotation*b.rotation;let t=model.rotation*(b.translation*1.5);
                palette[i*8..i*8+8].copy_from_slice(&[q.x,q.y,q.z,q.w,t.x,t.y,t.z,s*1.5]);
            }
            palette[ORIGIN..ORIGIN+4].copy_from_slice(&[model.translation.x,model.translation.y,model.translation.z,1.]);
            palette[EYE..EYE+4].copy_from_slice(&[4.,5.,6.,0.]);
            palette[CUBE..CUBE+6].fill(255.+255.*256.+255.*65536.);
            palette
        };
        let mut share=Share::default();
        for bones in [&[1,2,5][..],&[0,2,3,8],&[5,6,7]] {
            let input=input(surface(bones)).ok().unwrap();
            let o=occurrence(input.clone(),&mut share,&pose,&scales,model,1.5,true,1.,vec3(4.,5.,6.),crate::lighting::CubeLight::IDENTITY).ok().unwrap();
            let alone=occurrence(input.clone(),&mut Share::default(),&pose,&scales,model,1.5,true,1.,vec3(4.,5.,6.),crate::lighting::CubeLight::IDENTITY).ok().unwrap();
            assert_eq!(o.table(false).map(f32::to_bits),old(&input).map(f32::to_bits),"bones {bones:?}");
            assert_eq!(o.bounds().map(|(a,b)|[a.to_array(),b.to_array()]),alone.bounds().map(|(a,b)|[a.to_array(),b.to_array()]));
            assert_eq!(o.table(true)[EYE+3],1.);
        }
        assert_eq!(share.0.as_ref().unwrap().bones.borrow().iter().filter(|b|b.is_some()).count(),8,"each bone computed once, bone 4 never");
        let far=input(surface(&[2,9])).ok().unwrap();
        assert_eq!(occurrence(far,&mut share,&pose,&scales,model,1.5,true,1.,vec3(4.,5.,6.),crate::lighting::CubeLight::IDENTITY).err(),Some(Reason::Pose));
        // A kept dynamic light selects the retail per-vertex function: CPU skin.
        let lit=crate::lighting::CubeLight::IDENTITY.with_test_dlight(vec3(4.,5.,6.),64.,Vec3::ONE);
        assert_eq!(occurrence(input(surface(&[1,2,5])).ok().unwrap(),&mut Share::default(),&pose,&scales,model,1.5,true,1.,vec3(4.,5.,6.),lit).err(),Some(Reason::Light));
    }
    /// Battle Royale's guards and Alice build vertex-program streams from the stock data;
    /// every other grounds2 skeleton either builds one or is refused at load (CPU skin),
    /// and a draw lit by a bolt's dynamic light stays on the CPU for that frame.
    #[test]
    fn stock_grounds2_actors_build_gpu_skin_streams() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).unwrap();
        let map = crate::bsp::Bsp::parse(&assets.read("maps/grounds2.bsp").unwrap()).unwrap();
        let mut models: std::collections::BTreeSet<String> = map.entities.iter()
            .filter_map(|e| e.get("model")).filter(|m| m.ends_with(".tik"))
            .map(|m| format!("models/{m}")).collect();
        for required in ["models/cardguard_spade.tik", "models/cardguard_heart.tik", "models/alice.tik", "models/c_magmamen.tik"] {
            models.insert(required.into());
        }
        let mut admitted = BTreeMap::<String, (usize, usize)>::new();
        for path in &models {
            let Ok(def) = crate::skeletal::Definition::load(&mut assets, path) else { continue };
            if def.model.is_empty() { continue; }
            let skeleton = assets.parsed_skeleton(&format!("{}/{}", def.path, def.model), false).unwrap();
            for surface in &skeleton.surfaces {
                let row = admitted.entry(path.clone()).or_default();
                match input(surface.cpu()) {
                    Ok(input) => {
                        row.0 += 1;
                        assert_eq!(input.vertices.len(), surface.cpu().vertices.len(), "{path} {}", surface.name);
                        let pose = vec![Transform {translation: Vec3::ZERO, rotation: Quat::IDENTITY}; input.bones.last().map_or(1, |b| b + 1)];
                        let model = Transform {translation: vec3(10., 20., 30.), rotation: Quat::from_rotation_z(0.5)};
                        let lit = crate::lighting::CubeLight::IDENTITY.with_test_dlight(vec3(10., 20., 60.), 144., Vec3::ONE);
                        assert_eq!(occurrence(input.clone(), &mut Share::default(), &pose, &[], model, 1., false, 1., Vec3::ZERO, lit).err(),
                            Some(Reason::Light), "{path} {}", surface.name);
                        assert!(occurrence(input, &mut Share::default(), &pose, &[], model, 1., false, 1., Vec3::ZERO,
                            crate::lighting::CubeLight::IDENTITY).is_ok(), "{path} {}", surface.name);
                    }
                    Err(reason) => {
                        row.1 += 1;
                        assert!(matches!(reason, Reason::Influences | Reason::Bones | Reason::Topology), "{path} {reason:?}");
                    }
                }
            }
        }
        println!("grounds2 gpu skin streams (built, refused): {admitted:?}");
        for path in ["models/cardguard_spade.tik", "models/cardguard_heart.tik", "models/alice.tik"] {
            let (built, refused) = admitted[path];
            assert!(built > 0 && refused == 0, "{path}: built {built}, refused {refused}");
        }
    }
    #[test]
    fn declaration_and_uniform_budget_fit_native_contract() {
        assert_eq!(std::mem::size_of::<Vertex>(),120);
        assert!(VERTEX_UNIFORM_VECTORS<=128);
        assert!(vertex().contains("SkinEye.w>0.5") && vertex().contains("uniform vec4 Bones[120]"));
        assert!(!vertex().contains("uniform mat4 Model"));
        let shader=vertex();assert!(shader.contains("Offset4"));assert!(shader.contains("Indices.w"));assert!(shader.contains("int(Fifth)"));
        assert!(shader.find("vec3 unpack3(").unwrap() < shader.find("void main()").unwrap(),
            "GLSL ES 1.00 / Cg forbid nested functions inside main()");
    }
    #[test]
    fn direct_gxm_packs_vertex_uniforms_and_skips_unchanged_state() {
        use crate::render::vita_renderer::gxm::{Backend, FieldSlot, Layout};
        #[derive(Default)]
        struct Tape { calls: Vec<String>, memory: Vec<Box<[u8]>> }
        impl Backend for Tape {
            fn texture(&mut self, unit: u32, texture: usize) -> bool { self.calls.push(format!("tex {unit} {texture}")); true }
            fn stream(&mut self, index: u32, data: usize) -> bool { self.calls.push(format!("stream {index} {data}")); true }
            fn reserve_uniforms(&mut self, size: u32) -> *mut u8 {
                self.memory.push(vec![0xaa; size as usize].into_boxed_slice());
                self.memory.last_mut().unwrap().as_mut_ptr()
            }
            fn vertex_uniforms(&mut self, _buf: *mut u8) -> bool { self.calls.push("vunif".into()); true }
            fn fragment_uniforms(&mut self, _buf: *mut u8) -> bool { self.calls.push("funif".into()); true }
            fn draw(&mut self, p: u32, f: u32, idx: usize, c: u32, w: u32) -> bool {
                self.calls.push(format!("draw {p} {f} {idx} {c} {w}"));
                true
            }
        }
        let pose: Vec<Transform> = (0..4).map(|i| Transform {
            rotation: Quat::from_rotation_z(0.25 * i as f32),
            translation: vec3(i as f32, -1., 2.),
        }).collect();
        let inp = input(surface(3)).ok().unwrap();
        let occ = occurrence(inp, &mut Share::default(), &pose, &[1.; 4],
            Transform { rotation: Quat::IDENTITY, translation: vec3(5., 6., 7.) },
            1., true, 1., vec3(1., 2., 3.), crate::lighting::CubeLight::IDENTITY).ok().unwrap();
        let skin = Skin { occurrence: occ.clone(), environment: false };
        let vlayout = direct::VertexLayout {
            size: 2048,
            projection: Some(0),
            bones: Some(64),
            origin: Some(1984),
            eye: Some(2000),
            cube_a: Some(2016),
            cube_b: Some(2032),
        };
        assert!(vlayout.valid());
        let flayout = Layout { slots: vec![FieldSlot { first: 39, words: 4, offset: 0 }], size: 16 };
        let mut d: direct::DirectGxm<(u32, u32, i32), u32> = direct::DirectGxm::new(true);
        d.layouts[2] = Some(direct::ProgramLayout { vertex: vlayout, fragment: flayout, diffuse_unit: 0 });
        let (buf, ibuf, tex1, tex2) = (1u32, 2u32, 10u32, 20u32);
        d.geo.insert((2, (buf, ibuf, 0)), direct::GeoRecord { stream: 0x1000, index_ptr: 0x2000, streams: 9, primitive: 0, format: 0 });
        d.textures.insert(tex1, 0x3000);
        d.textures.insert(tex2, 0x4000);
        d.active_pipeline = Some((2, 0, false, true));
        assert!(d.can_draw((2, 0, false, true), 2, (buf, ibuf, 0), tex1));

        let mut u = [0f32; UNIFORM_FLOATS];
        u[16..32].copy_from_slice(&Mat4::IDENTITY.to_cols_array());
        u[39..43].copy_from_slice(&[1., 0.5, 0.25, 1.]);
        let mut tape = Tape::default();
        assert!(matches!(d.draw_with(&mut tape, 2, (buf, ibuf, 0), tex1, 30, &skin, &u), Some(direct::Submitted::Accepted(_))));
        assert_eq!(tape.calls.iter().filter(|c| c.starts_with("stream ")).count(), 9, "all 9 skin streams set");
        assert!(tape.calls.contains(&"tex 0 12288".to_string()));
        assert!(tape.calls.contains(&"vunif".to_string()) && tape.calls.contains(&"funif".to_string()));
        // Verify packed vertex buffer bytes match Occurrence::table().
        let vbuf = &tape.memory[0];
        let expected_table = occ.table(false);
        let read_f32 = |off: usize| f32::from_le_bytes(vbuf[off..off + 4].try_into().unwrap());
        for i in 0..16 { assert_eq!(read_f32(i * 4).to_bits(), Mat4::IDENTITY.to_cols_array()[i].to_bits()); }
        for i in 0..(3 * 8) { assert_eq!(read_f32(64 + i * 4).to_bits(), expected_table[i].to_bits()); }
        for i in 0..4 { assert_eq!(read_f32(1984 + i * 4).to_bits(), expected_table[ORIGIN + i].to_bits()); }
        for i in 0..4 { assert_eq!(read_f32(2000 + i * 4).to_bits(), expected_table[EYE + i].to_bits()); }
        for i in 0..8 { assert_eq!(read_f32(2016 + i * 4).to_bits(), expected_table[CUBE + i].to_bits()); }

        // Identical second draw: skips texture, all 9 streams, vertex uniforms, and fragment uniforms.
        tape.calls.clear();
        d.draw_with(&mut tape, 2, (buf, ibuf, 0), tex1, 30, &skin, &u);
        assert_eq!(tape.calls, vec!["draw 0 0 8192 30 30"]);
        assert_eq!((d.tex_skips, d.stream_skips, d.vert_skips, d.frag_skips), (1, 1, 1, 1));

        // Second texture + changed gain: updates only texture and fragment uniforms.
        tape.calls.clear();
        u[39] = 0.75;
        d.draw_with(&mut tape, 2, (buf, ibuf, 0), tex2, 30, &skin, &u);
        assert_eq!(tape.calls, vec!["tex 0 16384", "funif", "draw 0 0 8192 30 30"]);
        assert_eq!((d.stream_skips, d.vert_skips), (2, 2));

        // Leave direct clears active pipeline.
        d.leave_direct();
        assert!(!d.can_draw((2, 0, false, true), 2, (buf, ibuf, 0), tex1));
    }

    /// A tape whose reservations can come back null and whose named call can return an error.
    struct FaultTape {
        calls: Vec<String>,
        memory: Vec<Box<[u8]>>,
        null_reservations: bool,
        /// The call kind ("tex", "stream", "vunif", "funif" or "draw") that returns an error.
        fail: Option<&'static str>,
    }
    impl FaultTape {
        fn result(&self, kind: &str) -> bool { self.fail != Some(kind) }
    }
    impl crate::render::vita_renderer::gxm::Backend for FaultTape {
        fn texture(&mut self, unit: u32, texture: usize) -> bool { self.calls.push(format!("tex {unit} {texture}")); self.result("tex") }
        fn stream(&mut self, index: u32, data: usize) -> bool { self.calls.push(format!("stream {index} {data}")); self.result("stream") }
        fn reserve_uniforms(&mut self, size: u32) -> *mut u8 {
            self.calls.push(format!("reserve {size}"));
            if self.null_reservations { return std::ptr::null_mut(); }
            self.memory.push(vec![0xaa; size as usize].into_boxed_slice());
            self.memory.last_mut().unwrap().as_mut_ptr()
        }
        fn vertex_uniforms(&mut self, _buf: *mut u8) -> bool { self.calls.push("vunif".into()); self.result("vunif") }
        fn fragment_uniforms(&mut self, _buf: *mut u8) -> bool { self.calls.push("funif".into()); self.result("funif") }
        fn draw(&mut self, p: u32, f: u32, idx: usize, c: u32, w: u32) -> bool {
            self.calls.push(format!("draw {p} {f} {idx} {c} {w}"));
            self.result("draw")
        }
    }
    fn fault_tape() -> FaultTape {
        FaultTape { calls: Vec::new(), memory: Vec::new(), null_reservations: false, fail: None }
    }
    type TestDirect = direct::DirectGxm<(u32, u32, i32), u32>;
    const KEY: (usize, usize, bool, bool) = (2, 0, false, true);
    const GEO: (u32, u32, i32) = (1, 2, 0);
    fn armed_direct() -> (TestDirect, Skin, [f32; UNIFORM_FLOATS]) {
        use crate::render::vita_renderer::gxm::{FieldSlot, Layout};
        let pose: Vec<Transform> = (0..4).map(|i| Transform {
            rotation: Quat::from_rotation_z(0.25 * i as f32),
            translation: vec3(i as f32, -1., 2.),
        }).collect();
        let occ = occurrence(input(surface(3)).ok().unwrap(), &mut Share::default(), &pose, &[1.; 4],
            Transform { rotation: Quat::IDENTITY, translation: vec3(5., 6., 7.) },
            1., true, 1., vec3(1., 2., 3.), crate::lighting::CubeLight::IDENTITY).ok().unwrap();
        let vertex = direct::VertexLayout { size: 2048, projection: Some(0), bones: Some(64), origin: Some(1984),
            eye: Some(2000), cube_a: Some(2016), cube_b: Some(2032) };
        let fragment = Layout { slots: vec![FieldSlot { first: 39, words: 4, offset: 0 }], size: 16 };
        let mut d = TestDirect::new(true);
        d.layouts[2] = Some(direct::ProgramLayout { vertex, fragment, diffuse_unit: 0 });
        d.geo.insert((2, GEO), direct::GeoRecord { stream: 0x1000, index_ptr: 0x2000, streams: 9, primitive: 0, format: 0 });
        d.textures.insert(10, 0x3000);
        d.active_pipeline = Some(KEY);
        let mut u = [0f32; UNIFORM_FLOATS];
        u[16..32].copy_from_slice(&Mat4::IDENTITY.to_cols_array());
        u[39..43].copy_from_slice(&[1., 0.5, 0.25, 1.]);
        (d, Skin { occurrence: occ, environment: false }, u)
    }
    #[test]
    fn direct_gxm_null_uniform_reservation_latches_fallback_without_writes() {
        let (mut d, skin, u) = armed_direct();
        assert!(d.can_draw(KEY, 2, GEO, 10));
        let mut tape = fault_tape();
        tape.null_reservations = true;
        assert_eq!(d.draw_with(&mut tape, 2, GEO, 10, 30, &skin, &u), None, "caller must draw through vitaGL");
        // Only the failed reservation reached the backend: no texture, stream, uniform or draw.
        assert_eq!(tape.calls, vec!["reserve 2048"]);
        assert!(tape.memory.is_empty());
        assert!(d.disabled && d.direct_draws == 0 && !d.can_draw(KEY, 2, GEO, 10));
        assert_eq!(d.active_pipeline, None);
        // A failed fragment reservation after a good vertex one also submits nothing.
        let (mut d, skin, u) = armed_direct();
        struct SecondNull(FaultTape, u32);
        impl crate::render::vita_renderer::gxm::Backend for SecondNull {
            fn texture(&mut self, a: u32, b: usize) -> bool { self.0.texture(a, b) }
            fn stream(&mut self, a: u32, b: usize) -> bool { self.0.stream(a, b) }
            fn reserve_uniforms(&mut self, size: u32) -> *mut u8 {
                self.1 += 1;
                if self.1 == 2 { self.0.calls.push(format!("reserve {size}")); return std::ptr::null_mut(); }
                self.0.reserve_uniforms(size)
            }
            fn vertex_uniforms(&mut self, b: *mut u8) -> bool { self.0.vertex_uniforms(b) }
            fn fragment_uniforms(&mut self, b: *mut u8) -> bool { self.0.fragment_uniforms(b) }
            fn draw(&mut self, p: u32, f: u32, i: usize, c: u32, w: u32) -> bool { self.0.draw(p, f, i, c, w) }
        }
        let mut tape = SecondNull(fault_tape(), 0);
        assert_eq!(d.draw_with(&mut tape, 2, GEO, 10, 30, &skin, &u), None);
        assert_eq!(tape.0.calls, vec!["reserve 2048", "reserve 16"]);
        assert!(tape.0.memory[0].iter().all(|&b| b == 0xaa), "reserved vertex bytes stay unwritten");
        assert!(d.disabled && d.direct_draws == 0);
    }
    #[test]
    fn direct_gxm_rejects_non_contiguous_stream_masks_and_missing_diffuse() {
        use crate::render::vita_renderer::gxm::{Capture, Layout, MAX_STREAMS, MAX_TEXTURES};
        let layout = direct::ProgramLayout {
            vertex: direct::VertexLayout { size: 64, projection: Some(0), bones: None, origin: None, eye: None, cube_a: None, cube_b: None },
            fragment: Layout::default(), diffuse_unit: 1,
        };
        let capture = |mask: u16| {
            let mut textures = [0; MAX_TEXTURES];
            textures[1] = 0x3000;
            Capture { vertex_program: 7, fragment_program: 8, textures, stream_mask: mask, streams: [0x1000; MAX_STREAMS],
                vertex_uniforms: 1, fragment_uniforms: 2, primitive: 3, format: 4, index: 0x2000, count: 30, wrap: 30, draws: 1, ..Capture::EMPTY }
        };
        assert!(TestDirect::capture_usable(&capture(0b1_1111_1111), &layout), "nine skin streams 0..8");
        assert!(TestDirect::capture_usable(&capture(u16::MAX), &layout));
        for mask in [0b1_1111_1101u16, 0b101, 0b1_0000_0001, 0] {
            assert!(!TestDirect::capture_usable(&capture(mask), &layout), "mask {mask:#b}");
        }
        let mut no_diffuse = capture(0b111);
        no_diffuse.textures[1] = 0;
        assert!(!TestDirect::capture_usable(&no_diffuse, &layout));
        let mut two_draws = capture(0b111);
        two_draws.draws = 2;
        assert!(!TestDirect::capture_usable(&two_draws, &layout));
    }
    #[test]
    fn teardown_reports_enabled_arm3_with_no_direct_draws() {
        let direct = TestDirect::new(false);
        let line = direct.teardown_counters(true, Some(3)).unwrap();
        assert!(line.starts_with("[lg/gpu-skin-gxm] direct_draws=0 vitagl_draws=0 "));
        assert!(line.contains(" seed_errors=0 "));
        assert!(line.ends_with("disabled=false pool_second_wraps=3"));
        assert!(direct.teardown_counters(true, None).unwrap().ends_with("pool_second_wraps=untracked"));
        assert!(direct.teardown_counters(false, None).is_none());
    }

    #[test]
    fn a_failed_vitagl_actor_call_invalidates_an_otherwise_complete_seed() {
        use crate::render::vita_renderer::gxm::{ActorCall, Capture, Layout, MAX_STREAMS};
        let layout = direct::ProgramLayout {
            vertex: direct::VertexLayout { size: 64, projection: Some(0), bones: None, origin: None, eye: None, cube_a: None, cube_b: None },
            fragment: Layout::default(), diffuse_unit: 1,
        };
        let good = Capture { vertex_program: 7, fragment_program: 8, textures: [0, 0x3000, 0, 0], stream_mask: 0b111,
            streams: [0x1000; MAX_STREAMS], vertex_uniforms: 0x4000, primitive: 3, format: 4, index: 0x2000, count: 30, wrap: 30, draws: 1,
            ..Capture::EMPTY };
        assert!(TestDirect::capture_usable(&good, &layout));
        // Texture, stream, vertex uniforms, fragment uniforms or draw can return an error.
        let calls = [ActorCall::Texture, ActorCall::Stream, ActorCall::VertexUniforms, ActorCall::FragmentUniforms, ActorCall::Draw];
        for failed in calls {
            let mut capture = good;
            for call in calls {
                capture.record_actor_result(call, if call == failed { -4 } else { 0 });
            }
            // Later successful calls (including a draw) cannot validate the stale binding.
            assert_eq!(capture.record_actor_result(ActorCall::Draw, -5), -5);
            assert_eq!(capture.actor_error, -4);
            assert_eq!(capture.actor_error_call, Some(failed));
            assert!(!TestDirect::capture_usable(&capture, &layout), "failed call {failed:?}");
        }
        assert!(TestDirect::capture_usable(&good, &layout), "the next clean capture may seed");
    }
    #[test]
    fn a_failed_fragment_binding_cannot_seed_a_retry_that_omits_the_setter() {
        use crate::render::vita_renderer::gxm::{ActorCall, Capture, MAX_STREAMS};
        let (mut d, skin, u) = armed_direct();
        d.leave_direct();
        let rebound = Capture {
            vertex_program: 7, fragment_program: 8, textures: [0x3000, 0, 0, 0],
            stream_mask: 0b111, streams: [0x1000; MAX_STREAMS],
            vertex_uniforms: 0x4000, fragment_uniforms: 0x5000,
            primitive: 3, index: 0x2000, count: 30, wrap: 30, draws: 1,
            ..Capture::EMPTY
        };
        // Packet 1: the driver recorded the requested pointer but the GXM setter failed.
        let mut failed = rebound;
        failed.record_actor_result(ActorCall::FragmentUniforms, -4);
        failed.record_actor_result(ActorCall::Draw, -5);
        let rc = d.after_vitagl(&failed, KEY, 2, GEO, 10, &skin, &u).expect("first seed fault");
        let line = direct::seed_fault_line(failed.actor_error_call, rc, Some(47));
        assert_eq!(line, "[lg/arm3-first-fault] kind=seed call=sceGxmSetFragmentDefaultUniformBuffer rc=-4 frame=47");
        assert_eq!(direct::seed_fault_line(failed.actor_error_call, rc, None),
                   "[lg/arm3-first-fault] kind=seed call=sceGxmSetFragmentDefaultUniformBuffer rc=-4");
        println!("{line}");
        assert!(!d.can_draw(KEY, 2, GEO, 10));
        assert!(d.can_capture(2), "a binding error must not permanently refuse the layout");

        // Packet 2: simulate vitaGL having cleared the fragment dirty flag despite the failure.
        // A successful vertex setter and draw cannot certify the unchanged fragment binding.
        let omitted = Capture { fragment_uniforms: 0, ..rebound };
        assert_eq!(d.after_vitagl(&omitted, KEY, 2, GEO, 10, &skin, &u), None);

        // Packet 3: the production eligibility gate must keep the stale binding off the direct path.
        let mut tape = fault_tape();
        let submitted = d.can_draw(KEY, 2, GEO, 10)
            .then(|| d.draw_with(&mut tape, 2, GEO, 10, 30, &skin, &u)).flatten();
        assert_eq!(submitted, None, "an omitted setter admitted a stale direct draw: {:?}", tape.calls);
        assert!(tape.calls.is_empty());

        // The vertex setter is also required, and a later successful rebind can seed again.
        let omitted_vertex = Capture { vertex_uniforms: 0, ..rebound };
        assert_eq!(d.after_vitagl(&omitted_vertex, KEY, 2, GEO, 10, &skin, &u), None);
        assert!(!d.can_draw(KEY, 2, GEO, 10));
        assert_eq!(d.after_vitagl(&rebound, KEY, 2, GEO, 10, &skin, &u), None);
        assert!(d.can_draw(KEY, 2, GEO, 10));
        assert_eq!(d.draw_with(&mut tape, 2, GEO, 10, 30, &skin, &u), Some(direct::Submitted::Accepted(0)));
        assert_eq!(tape.calls, ["draw 3 0 8192 30 30"]);
        let summary = d.teardown_counters(true, None).unwrap();
        assert!(summary.starts_with("[lg/gpu-skin-gxm] direct_draws=1 vitagl_draws=4 "));
        assert!(summary.contains(" seed_errors=1 gxm_errors=0 draw_errors=0 disabled=false "));
        println!("{summary}");
        assert_eq!(d.after_vitagl(&failed, KEY, 2, GEO, 10, &skin, &u), None, "no second fault line");
        assert!(d.teardown_counters(true, None).unwrap().contains(" seed_errors=2 "));
    }

    #[test]
    fn permanently_refused_layout_stops_capture_without_blocking_other_variants() {
        let (mut d, _, _) = armed_direct();
        let unknown = 2;
        d.layouts[unknown] = None;
        assert!(d.can_capture(unknown), "an untried layout can learn");
        d.record_layout(unknown, None);
        assert!(!d.can_capture(unknown), "permanent refusal bypasses the capture and rebind path");
        assert!(!d.can_draw(KEY, unknown, GEO, 10));
        assert!(d.can_capture(0), "an unrelated layout can still learn");
    }
    #[test]
    fn direct_gxm_pre_draw_setter_failure_aborts_before_draw_and_falls_back() {
        // Each setter kind, failing on a first draw that sets all of them.
        for (kind, calls_before_abort) in [("tex", 3), ("stream", 4), ("vunif", 13), ("funif", 14)] {
            let (mut d, skin, u) = armed_direct();
            // A fresh state sets every call: reserve x2, texture, 9 streams, both uniform buffers.
            assert_eq!((d.texture_ptr, d.stream_ptr), (0, 0));
            let mut tape = fault_tape();
            tape.fail = Some(kind);
            assert_eq!(d.draw_with(&mut tape, 2, GEO, 10, 30, &skin, &u), None, "{kind}: caller draws through vitaGL");
            assert!(!tape.calls.iter().any(|c| c.starts_with("draw ")), "{kind}: no sceGxmDraw after a rejected setter");
            assert_eq!(tape.calls.len(), calls_before_abort, "{kind}: stops at the failing call: {:?}", tape.calls);
            assert_eq!(d.direct_draws, 0, "{kind}");
            assert_eq!((d.gxm_errors, d.draw_errors), (1, 0), "{kind}");
            assert!(d.disabled && !d.can_draw(KEY, 2, GEO, 10), "{kind}");
            assert_eq!((d.active_pipeline, d.texture_ptr, d.stream_ptr), (None, 0, 0), "{kind}");
        }
    }
    #[test]
    fn direct_gxm_draw_failure_latches_off_without_counting_or_resubmitting() {
        let (mut d, skin, u) = armed_direct();
        let mut tape = fault_tape();
        // A clean draw leaves direct mode on.
        assert!(matches!(d.draw_with(&mut tape, 2, GEO, 10, 30, &skin, &u), Some(direct::Submitted::Accepted(_))));
        assert!(!d.disabled && d.direct_draws == 1 && d.can_draw(KEY, 2, GEO, 10));
        // A rejected sceGxmDraw is reported as such: one draw call, no count, latched off.
        tape.calls.clear();
        tape.fail = Some("draw");
        let mut u2 = u;
        u2[39] = 0.75;
        assert_eq!(d.draw_with(&mut tape, 2, GEO, 10, 30, &skin, &u2), Some(direct::Submitted::Rejected));
        assert_eq!(tape.calls.iter().filter(|c| c.starts_with("draw ")).count(), 1, "never a second draw: {:?}", tape.calls);
        assert_eq!(d.direct_draws, 1, "a rejected draw is not a valid native draw");
        assert_eq!((d.gxm_errors, d.draw_errors), (0, 1));
        assert!(d.disabled && !d.can_draw(KEY, 2, GEO, 10));
        assert_eq!((d.active_pipeline, d.texture_ptr, d.stream_ptr), (None, 0, 0));
        // Re-arming the pipeline cannot bring it back.
        d.active_pipeline = Some(KEY);
        assert!(!d.can_draw(KEY, 2, GEO, 10));
    }
    #[test]
    fn direct_gxm_geometry_is_learned_per_program_variant() {
        let (mut d, _, _) = armed_direct();
        d.layouts[4] = d.layouts[2].clone();
        // Variant 2 learned the geometry; variant 4 shares the buffers but not the record.
        assert!(d.can_draw(KEY, 2, GEO, 10));
        let key4 = (4, 0, false, true);
        d.active_pipeline = Some(key4);
        assert!(!d.can_draw(key4, 4, GEO, 10), "a record learned under another program never seeds this one");
        d.geo.insert((4, GEO), direct::GeoRecord { stream: 0x1000, index_ptr: 0x2000, streams: 7, primitive: 0, format: 0 });
        assert!(d.can_draw(key4, 4, GEO, 10));
        assert_eq!(d.geo[&(2, GEO)].streams, 9);
        assert_eq!(d.geo[&(4, GEO)].streams, 7);
    }
}
