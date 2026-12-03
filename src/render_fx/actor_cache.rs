//! Actor-owned layer recipes. Appearance and skinned vertices remain live inputs.
use crate::mesh::Mesh;
use super::*;

// Empty containers only: resource-owning Pass values are destroyed on the game
// thread before recycling. Bound storage across view/map replacement.
thread_local! { static PASS_STORAGE: RefCell<Vec<Vec<Pass>>> = RefCell::new(Vec::with_capacity(256)); }
fn pass_storage(limit: usize) -> Vec<Pass> {
    let mut passes=PASS_STORAGE.with(|s|s.borrow_mut().pop()).unwrap_or_default();
    passes.reserve(limit);
    passes
}
pub(super) fn recycle(passes: &mut Vec<Pass>) {
    if !passes.is_empty() && passes.iter().all(|p|p.model && !p.effect) && passes.capacity()<=64 {
        passes.clear();
        recycle_empty(passes);
    }
}

/// Only callers that already classified and consumed an actor recipe use this.
pub(super) fn recycle_empty(passes:&mut Vec<Pass>) {
    if passes.is_empty() && passes.capacity()>0 && passes.capacity()<=64 {
        PASS_STORAGE.with(|s| {let mut s=s.borrow_mut();
            if s.len()<256 {s.push(std::mem::take(passes));}
        });
    }
}

#[derive(Clone,Copy)]
struct LayerState {
    blend:usize, equal:bool, lit:bool, clamp:bool, cutout:f32, reference:f32,
    gain:Vec4, fog:f32, frame:usize, vertex_alpha:bool, dynamic:bool,
}
pub(super) struct State { layers:Vec<LayerState>, time:u32, geometry:[prepared::Cache;2] }
fn gain(s:&Stage,t:f32)->Vec4 {
    (s.constant_rgb.unwrap_or(Vec3::ONE)*s.rgb.as_ref().map_or(1.,|w|w.sample(t)).clamp(0.,2.))
        .extend(s.alpha.as_ref().map(|w|w.sample(t)).or(s.constant_alpha).unwrap_or(1.).clamp(0.,1.))
}
pub(super) fn simple(s:&Stage)->bool {
    !s.environment && s.vector_uv.is_none() && s.dot_alpha.is_none() && s.mods.is_empty()
}
fn state(s:&Stage,t:f32)->LayerState {
    LayerState {blend:crate::render::blend_index(s.blend),equal:s.depth_equal,
        lit:!s.identity,clamp:s.clamp,cutout:s.alpha_test as f32,reference:s.alpha_reference,
        gain:gain(s,t),fog:fog(s.blend),frame:s.frame(t),vertex_alpha:s.vertex_alpha,
        dynamic:s.rgb.is_some()||s.alpha.is_some()||s.images.len()>1}
}
pub(super) fn prepare(surface:&Rc<Surface>,mesh:&Mesh,time:f32,appearance:Appearance,producer:Option<&actor_vertices::Publication<'_>>,unchanged:bool,opaque_vertices:bool)->Option<Vec<Pass>> {
    let c=crate::render::vita_renderer::config();
    let limit=super::actor_max_layers(c).min(surface.layers.len());
    if !surface.layers.iter().take(limit).all(|l|simple(&l.stage)){return None;}
    if surface.layers.len()>limit {retained::count("vita_fx_dropped_layers",(surface.layers.len()-limit) as u64);}
    let mut actors=surface.actors.borrow_mut();
    let id=mesh as *const Mesh as usize;
    // Surface lifetime owns the cache; no geometry or Actor/saved state is retained.
    if actors.len()>=256 && !actors.contains_key(&id){actors.clear();}
    let hit=actors.contains_key(&id);
    let cached=actors.entry(id).or_insert_with(||State {
        layers:surface.layers.iter().take(limit).map(|l|state(&l.stage,time)).collect(),time:time.to_bits(),geometry:Default::default()
    });
    let mut refreshed=0;
    if cached.time!=time.to_bits() {
        for (p,l) in cached.layers.iter_mut().zip(&surface.layers) {
            if p.dynamic {p.gain=gain(&l.stage,time);p.frame=l.stage.frame(time);refreshed+=1;}
        }
        cached.time=time.to_bits();
    }
    let mut shared:[Option<Rc<prepared::Geometry>>;2]=[None,None];
    let mut copies=0;
    let mut passes = if reuse_actor_pass_storage(c) {
        pass_storage(limit)
    } else {
        Vec::with_capacity(limit)
    };
    for (p,l) in cached.layers.iter().zip(&surface.layers) {
        let variant=usize::from(p.vertex_alpha);
        let geometry=if c.actor_layer_reuse && shared[variant].is_some() {
            shared[variant].as_ref().unwrap().clone()
        } else if c.fx_prepare_cache {
            let previous=cached.geometry[variant].version();
            let geometry=if let Some(producer)=producer.filter(|_|c.actor_layer_reuse) {
                cached.geometry[variant].publish(mesh,p.vertex_alpha,producer)
            } else {
                let vouched=if unchanged {cached.geometry[variant].unchanged()} else {None};
                vouched.unwrap_or_else(||cached.geometry[variant].observe(mesh, (!opaque_vertices).then_some(p.vertex_alpha)))
            };
            if previous!=Some(geometry.version) { copies+=1; }
            geometry
        } else if c.actor_shared_geometry {
            shared[variant].get_or_insert_with(||{
                copies+=1;
                let mut m=copy_mesh(mesh);
                for v in &mut m.vertices {
                    v.color[3]=if p.vertex_alpha{(255.*(v.color[3] as f32/255.).clamp(0.,1.)) as u8}else{255};
                }
                Rc::new(prepared::Geometry::new(m))
            }).clone()
        } else {
            copies+=1;
            let mut m=copy_mesh(mesh);
            for v in &mut m.vertices {v.color[3]=if p.vertex_alpha{(255.*(v.color[3] as f32/255.).clamp(0.,1.)) as u8}else{255};}
            Rc::new(prepared::Geometry::new(m))
        };
        if c.actor_layer_reuse {shared[variant]=Some(geometry.clone());}
        passes.push(Pass {#[cfg(feature="vita_renderer")] gpu_skin: None, _game_thread: crate::game_thread::GameThread::default(),geometry:Some(geometry),effect:false,blend_index:p.blend,depth_equal:p.equal,
            #[cfg(target_os="vita")]
            world_static:None,
            #[cfg(target_os="vita")]
            world_geometry_counted:false,
            mesh:Mesh::new(crate::mesh::MeshData { upload_identity: l.upload_identities.get(p.frame).copied().flatten(), surface: Some(surface.clone()),vertices:Vec::new(),indices:Vec::new(),texture:layer_texture(l, p.frame)}),
            material:None,lit:p.lit,clamp:p.clamp,cutout:p.cutout,cutout_reference:p.reference,
            gain:p.gain,fog:p.fog,model:true,appearance,filter_fade:0.});
    }
    #[cfg(target_os="vita")]
    crate::frame_profile::counts(&[
        ("vita_actor_layer_cache_hits",if hit{limit as u64}else{0}),
        ("vita_actor_layer_cache_builds",if hit{0}else{limit as u64}),
        ("vita_actor_dynamic_layer_refreshes",refreshed),
        ("vita_actor_geometry_copies",copies),
        ("vita_actor_geometry_copies_skipped",limit as u64-copies),
        ("vita_actor_attribute_vertices_skipped",(limit as u64-copies)*mesh.vertices.len() as u64),
    ]);
    #[cfg(not(target_os="vita"))]
    {
        for (k,v) in [("vita_actor_layer_cache_hits",if hit{limit as u64}else{0}),
            ("vita_actor_layer_cache_builds",if hit{0}else{limit as u64}),
            ("vita_actor_dynamic_layer_refreshes",refreshed),("vita_actor_geometry_copies",copies),
            ("vita_actor_geometry_copies_skipped",limit as u64-copies)] {retained::count(k,v);}
    }
    Some(passes)
}

fn reuse_actor_pass_storage(c: &crate::render::vita_renderer::Config) -> bool {
    // The single-prepare route already clears and returns actor pass lists at
    // finish. Reuse those containers without enabling layer geometry sharing.
    c.actor_layer_reuse || (c.actor_prop_cpu_fast && c.actor_single_prepare)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prop_key_only_borrows_storage_when_finish_recycles_it() {
        let mut c = crate::render::vita_renderer::Config::default();
        c.actor_layer_reuse = false;
        c.actor_single_prepare = true;
        assert!(!reuse_actor_pass_storage(&c));
        c.actor_prop_cpu_fast = true;
        assert!(reuse_actor_pass_storage(&c));
        release_storage();
        let mut old = Vec::with_capacity(2);
        let ptr = old.as_ptr();
        recycle_empty(&mut old);
        let reused = pass_storage(2);
        assert_eq!(ptr, reused.as_ptr());
        c.actor_single_prepare = false;
        assert!(!reuse_actor_pass_storage(&c));
        release_storage();
    }
    #[test]
    fn camera_or_normal_dependent_layers_require_exact_preparation() {
        assert!(simple(&Stage::default()));
        assert!(!simple(&Stage {environment:true,..Default::default()}));
        assert!(!simple(&Stage {dot_alpha:Some(Vec2::ONE),..Default::default()}));
        assert!(!simple(&Stage {mods:vec![crate::materials::TcMod::Scroll(Vec2::ONE)],..Default::default()}));
    }
}

/// Capture game-thread material/texture handles before dispatch. No geometry is read
/// until collection replaces the empty recipe with its owned immutable publication.
pub(super) fn recipe(surface:&Rc<Surface>,time:f32,appearance:Appearance)->Option<(Vec<Pass>,bool)> {
    let limit=super::actor_max_layers(crate::render::vita_renderer::config()).min(surface.layers.len());
    let layers=&surface.layers[..limit];
    let alpha=layers.first().or_else(||{crate::phase_census::rejection(3);None})?.stage.vertex_alpha;
    if !layers.iter().all(|l|simple(&l.stage)&&l.stage.vertex_alpha==alpha) {
        if crate::phase_census::active() {
            let reason=if layers.iter().any(|l|!simple(&l.stage)) {4}else{5};
            crate::phase_census::rejection(reason);
        }
        return None;}
    let mut passes=pass_storage(limit);
    for l in layers {
        let p=state(&l.stage,time);
        passes.push(Pass {#[cfg(feature="vita_renderer")] gpu_skin: None, _game_thread:crate::game_thread::GameThread::default(),geometry:None,effect:false,
            blend_index:p.blend,depth_equal:p.equal,
            #[cfg(target_os="vita")] world_static:None,
            #[cfg(target_os="vita")] world_geometry_counted:false,
            mesh:Mesh::new(crate::mesh::MeshData { upload_identity: l.upload_identities.get(p.frame).copied().flatten(), surface: Some(surface.clone()),vertices:Vec::new(),indices:Vec::new(),texture:layer_texture(l, p.frame)}),
            material:None,lit:p.lit,clamp:p.clamp,cutout:p.cutout,cutout_reference:p.reference,
            gain:p.gain,fog:p.fog,model:true,appearance,filter_fade:0.});
    }
    Some((passes,alpha))
}

pub(super) fn release_storage() { PASS_STORAGE.with(|s| *s.borrow_mut() = Vec::new()); }

/// Production layers always have one texture per declared image. Only a GL-less
/// test, which cannot create a texture, gives a layer none.
fn layer_texture(layer: &super::Layer, frame: usize) -> Option<Texture2D> {
    #[cfg(test)]
    if layer.textures.is_empty() { return None; }
    Some(layer.textures[frame].clone())
}
