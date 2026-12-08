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
pub(crate) struct Gpu { shaders:[Option<ShaderId>; VARIANTS.len()],pipelines:BTreeMap<(usize,usize,bool),Pipeline>,buffers:BTreeMap<usize,Buffers>,
    uniforms:[Uniforms; VARIANTS.len()], state:State, active:bool }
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
        Ok(Self {shaders,pipelines:BTreeMap::new(),buffers:BTreeMap::new(),uniforms,state:State::default(),active})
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
    pub(super) fn interrupt_state(&mut self) {self.state=State::default();}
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
        let texture=p.mesh.texture.as_ref().unwrap_or(white).raw_miniquad_id();let white=white.raw_miniquad_id();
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
                if index_count != 0 { ctx.draw(first, index_count, 1); }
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
impl Drop for Gpu {fn drop(&mut self) {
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
}
