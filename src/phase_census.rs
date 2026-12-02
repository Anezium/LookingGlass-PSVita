//! Opt-in, main-thread elapsed census. No hot-path allocation, I/O, GL calls or locks.
//! Inclusive brackets and their exclusive portions are accumulated separately;
//! root union coverage, not a sum of inclusive children, defines the residual.
#![allow(dead_code)]
use std::{cell::{Cell, RefCell}, io::Write, sync::atomic::{AtomicUsize, Ordering::Relaxed}, time::Instant};
const CAPACITY: usize = 180;
const TABLE: usize = 4096;
const PROBES: usize = 16;
const DEPTH: usize = 32;
mod map_paths;
#[cfg(feature = "vita_renderer")]
pub(crate) mod replay_window;
#[cfg(all(test,feature="vita_renderer"))]
mod map_tests;
use map_paths::{ExactEntry,parent_bit};
pub(crate) use map_paths::{QueryCategory,query_category,npc_controller,solid_publication,query_sweep,query_key,path_count,count_under};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Region { Npc, PlayerMovement, FixedPhysics, Movers, Objects, AudioPrepare,
    Acoustics, Lights, WorldOpaque, WorldVisibility, WorldParameters, WorldSubmit,
    AlphaPrepare, AlphaSubmit, ActorGather, ActorCollect, ActorPublication, ActorSubmit,
    Fx, JointFinish, FxSubmit, Hud, Present, Swap, ActorPose, ActorScalesPalette, ActorNumeric,
    ActorSerial, ActorWorkerDispatch, ActorConsumers, ActorDirect, ActorFallback, ActorAttachments, FinishSort, FinishMergePack, FinishUploadCpu, FinishUploadGl, FinishUniforms, FinishPass, FinishRecycle, WorldStateBindings, WorldUniforms, WorldDraws, Input, StoryWeapons, Particles, CameraScene, RenderSetup, FirstPerson, FrameworkTail, BackendReport, ActorNpcOverlays, NpcGeneric, NpcLevels, FxWorld, FxAttachedSample, FxQuadBuild, FxRegistration, FxPairWait, PlayerPrepare, PlayerChecks, PlayerHooks, HudDraw, HudSearch, HudMenus, TailSave, TailProfiler,
    // Schema 7 (A7): appended so every schema-6 index keeps its meaning.
    MergePuffBuild, MergeObserve, MergeSignature, MergePlan, MergeCopy,
    CameraScripted, CameraFollow, CameraHandoff, CameraPresentation, CameraPrepare3d, CameraTransforms,
    GatherStoryPose, GatherFrameBegin, GatherAlice, GatherNpcs, GatherLevelArt, GatherDispatch,
    WorldDrawBetween,
    Render, WorldFrame, Sky, ActorWorkerDrain, ActorLayerMaterialize, RenderCapture,
    ActorCull, ActorGpuAdmission, ActorGpuTopology, ActorGpuPalette, ActorGpuPackets,
    ActorGpuSubmit, ActorGpuBinds, ActorGpuUniforms, Other }
const LEGACY_REGIONS: usize = Region::Render as usize;
const REPLAY_REGIONS: usize = Region::ActorCull as usize;
const REGIONS: usize = Region::Other as usize;
const NAMES: [&str; REGIONS] = ["npc_think_movement", "player_movement", "fixed_physics", "movers", "objects",
    "audio_prepare", "prepare_acoustics", "light_selection", "world_opaque", "world_visibility",
    "world_parameters", "world_submit", "alpha_prepare", "alpha_submit", "actor_gather", "actor_collect",
    "actor_publication", "actor_submit", "fx_gather", "joint_finish", "fx_submit", "hud", "present", "swap", "actor_pose", "actor_scales_palette",
    "actor_numeric_capture", "actor_serial_skin", "actor_worker_dispatch", "actor_consumers_publication", "actor_direct_prepare", "actor_fallback_skin_layers", "actor_npc_attachments", "joint_sort", "joint_merge_pack", "joint_upload_cpu", "joint_upload_gl", "joint_uniform_prep", "joint_pass_setup_end", "joint_recycle", "world_state_bindings", "world_uniforms", "world_draws", "input", "story_weapons", "particles", "camera_scene", "render_setup", "first_person", "framework_tail", "backend_timing_report", "actor_npc_overlays", "npc_generic_update", "npc_levels_step", "fx_world_particles", "fx_attached_sample_birth", "fx_quad_build", "fx_registration", "fx_worker_pair_wait", "player_input_prepare", "player_trigger_checks", "player_map_hooks", "hud_drawing", "hud_prompt_search", "hud_menus", "tail_save", "tail_profiler",
    "joint_merge_puff_build", "joint_merge_observe", "joint_merge_signature", "joint_merge_plan", "joint_merge_copy",
    "camera_scripted", "camera_follow", "camera_handoff", "camera_presentation", "camera_prepare_3d", "camera_transforms_ropes",
    "gather_story_pose", "gather_frame_begin", "gather_alice", "gather_npcs", "gather_level_art", "gather_dispatch",
    "world_draw_between", "render", "world_frame", "world_sky", "actor_worker_drain",
    "actor_layer_materialize", "render_capture",
    "actor_cull", "actor_gpu_admission", "actor_gpu_topology", "actor_gpu_palette", "actor_gpu_packets",
    "actor_gpu_submit", "actor_gpu_binds", "actor_gpu_uniforms"];
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Owner { Audio, Player, Npc, Camera, Other }
const OWNERS: [&str; 5] = ["audio", "player", "npc", "camera", "other"];
const ACTORS: usize = 128;
pub(crate) const MUTABLE: u32 = 1;
pub(crate) const PUPPET: u32 = 2;
pub(crate) const FROZEN: u32 = 4;
pub(crate) const ELECTRIC: u32 = 8;
pub(crate) const AMBIENT: u32 = 16;
pub(crate) const BOUNDS: u32 = 32;
pub(crate) const TOPOLOGY: u32 = 64;
pub(crate) const PUBLICATION: u32 = 128;
const REASONS: [&str;8] = ["mutable", "puppet_capability", "frozen", "electric", "ambient_refresh",
    "arena_or_identity", "topology", "publication_fallback"];
#[derive(Clone, Copy, serde::Serialize)]
struct Actor {
    id: u64, serial_vertices: u32, worker_vertices: u32, serial_reasons: u32,
    reason_vertices: [u32;8],
}
impl Actor { const ZERO: Self = Self { id:0,serial_vertices:0,worker_vertices:0,serial_reasons:0,reason_vertices:[0;8] }; }
pub(crate) const PUBLICATION_REJECTIONS: [&str;11] = ["missing_texture", "unregistered_surface", "opacity", "empty_recipe", "unsupported_recipe", "mixed_alpha", "bank_surface_capacity", "bank_held", "bank_vertex_capacity", "bank_index_capacity", "frame_vertex_budget"];
pub(crate) const COUNTERS: [&str;44] = ["upload_requests", "upload_hits", "upload_bytes", "world_draws", "world_texture_binds", "world_sampler_uniform_sets", "world_vbo_layout_changes", "actor_npc_overlay_calls", "ant_updates", "ant_substeps", "navigation_walks", "navigation_plans", "spawn_wave_calls", "world_live_particles", "world_new_particles", "attached_live_particles", "attached_new_birth_poses", "attached_sample_calls", "particle_quad_sets", "particle_pair_jobs", "trigger_visits", "trigger_eligible", "trigger_fires", "event_fact_builds", "player_prepare_calls", "player_map_hook_calls", "player_fixed_ticks", "hud_search_calls", "hud_draw_calls", "hud_menu_calls", "particle_registration_sets", "world_particle_sets",
    "merge_puffs", "merge_observed_passes", "merge_plan_hits", "merge_plan_builds", "merge_destinations",
    "merge_unchanged_groups", "merge_copied_vertices", "merge_copied_indices", "merge_kept_vertices",
    "tls_main_lookups", "tls_main_steps", "tls_other_lookups"];
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Counter { AntUpdates=8, AntSubsteps, NavigationWalks, NavigationPlans, SpawnWaves, WorldLive, WorldNew, AttachedLive, AttachedNew, AttachedSamples, QuadSets, PairJobs, TriggerVisits, TriggerEligible, TriggerFires, FactBuilds, PlayerPrepare, PlayerHooks, PlayerTicks, HudSearch, HudDraw, HudMenus, Registrations, WorldSets,
    MergePuffs, MergeObserved, MergePlanHits, MergePlanBuilds, MergeDestinations, MergeUnchanged,
    MergeCopiedVertices, MergeCopiedIndices, MergeKeptVertices, TlsMainLookups, TlsMainSteps, TlsOtherLookups }
#[derive(Clone, Copy)]
struct Row {
    sequence: u64, measured: bool, total: u64, coverage: u64,
    actors: [Actor;ACTORS], actor_count: usize, worker_skin_ns: [u64;2],
    inclusive: [u64; REGIONS], exclusive: [u64; REGIONS], calls: [u32; REGIONS], parents: [u64; REGIONS], parents_hi: [u64; REGIONS],
    sweeps: [u32; 5], sweep_ns: [u64; 5], acoustic_sweeps: u32, acoustic_sweep_ns: u64,
    static_ns:[u64;5], static_counts:[[u64;7];5],
    cache: [[u32; 3]; 3], queries: [[u32; 4]; 3], evictions: u32, errors: u32,
    serial_fallbacks: u64, rejections:[u64;11], counters:[u64;COUNTERS.len()], reused_brackets:u64,
    npc_queries:[[u64;12];15],
}
impl Row {
    const ZERO: Self = Self { sequence: 0, measured: false, total: 0, coverage: 0,
        actors:[Actor::ZERO;ACTORS], actor_count:0, worker_skin_ns:[0;2],
        inclusive: [0;REGIONS], exclusive: [0;REGIONS], calls: [0;REGIONS], parents: [0;REGIONS], parents_hi: [0;REGIONS],
        sweeps:[0;5], sweep_ns:[0;5], acoustic_sweeps:0, acoustic_sweep_ns:0,
        static_ns:[0;5],static_counts:[[0;7];5],
        cache:[[0;3];3], queries:[[0;4];3], evictions:0, errors:0, serial_fallbacks:0, rejections:[0;11], counters:[0;COUNTERS.len()], reused_brackets:0, npc_queries:[[0;12];15] };
}
#[derive(Clone, Copy)]
struct Entry { scene: usize, bits: [u32;6], last: u64, prior: u64 }
impl Entry { const EMPTY: Self = Self {scene:0,bits:[0;6],last:0,prior:0}; }
struct State {
    rows: [Row;CAPACITY], current: Row, count: usize, accepted: usize,
    start: Option<Instant>, pending: bool, overflow: bool, sequence: u64,
    owner: Owner, sweep_depth: usize, scene: usize, query_class: usize,
    stack: [usize;DEPTH], children: [u64;DEPTH], depth: usize,
    table: [Entry;TABLE],
    serial_fallback_base: u64,
    controller:usize, category:usize, epoch:u64, exact:[ExactEntry;1024],
    tls_base:crate::tls_count::Snapshot,
    /// TLS counting state when the survey window opened (the survey arms counting first).
    tls_window:bool,
    replay_window: bool,
    actor_cpu_detail: bool,
}
impl State {
    #[cfg(test)]
    const fn new() -> Self { Self { rows:[Row::ZERO;CAPACITY],current:Row::ZERO,count:0,accepted:0,
        start:None,pending:false,overflow:false,sequence:0,owner:Owner::Other,sweep_depth:0,scene:0,query_class:0,
        stack:[0;DEPTH],children:[0;DEPTH],depth:0,table:[Entry::EMPTY;TABLE],serial_fallback_base:0,controller:2,category:4,epoch:0,exact:[ExactEntry::EMPTY;1024],tls_base:crate::tls_count::Snapshot::ZERO,tls_window:false,replay_window:false,actor_cpu_detail:false } }
    fn boxed() -> Box<Self> {
        // Initialize bounded storage once, before gameplay. A full const State
        // would embed the enlarged actor rows in the native ELF's initializer.
        // Row/Entry and the integer arrays contain only zero-valid scalar fields;
        // initialize Option<Instant> and Owner explicitly in their own layouts.
        let mut storage=Box::<Self>::new_uninit();
        let p=storage.as_mut_ptr();
        unsafe {
            std::ptr::addr_of_mut!((*p).rows).write_bytes(0,1);
            std::ptr::addr_of_mut!((*p).current).write(Row::ZERO);
            std::ptr::addr_of_mut!((*p).count).write(0);
            std::ptr::addr_of_mut!((*p).accepted).write(0);
            std::ptr::addr_of_mut!((*p).start).write(None);
            std::ptr::addr_of_mut!((*p).pending).write(false);
            std::ptr::addr_of_mut!((*p).overflow).write(false);
            std::ptr::addr_of_mut!((*p).sequence).write(0);
            std::ptr::addr_of_mut!((*p).owner).write(Owner::Other);
            std::ptr::addr_of_mut!((*p).sweep_depth).write(0);
            std::ptr::addr_of_mut!((*p).scene).write(0);
            std::ptr::addr_of_mut!((*p).query_class).write(0);
            std::ptr::addr_of_mut!((*p).stack).write_bytes(0,1);
            std::ptr::addr_of_mut!((*p).children).write_bytes(0,1);
            std::ptr::addr_of_mut!((*p).depth).write(0);
            std::ptr::addr_of_mut!((*p).table).write_bytes(0,1);
            std::ptr::addr_of_mut!((*p).serial_fallback_base).write(0);
            std::ptr::addr_of_mut!((*p).controller).write(2);
            std::ptr::addr_of_mut!((*p).category).write(4);
            std::ptr::addr_of_mut!((*p).epoch).write(0);
            std::ptr::addr_of_mut!((*p).exact).write([ExactEntry::EMPTY;1024]);
            std::ptr::addr_of_mut!((*p).tls_base).write(crate::tls_count::Snapshot::ZERO);
            std::ptr::addr_of_mut!((*p).tls_window).write(false);
            std::ptr::addr_of_mut!((*p).replay_window).write(false);
            std::ptr::addr_of_mut!((*p).actor_cpu_detail).write(false);
            storage.assume_init()
        }
    }
    fn root_bit(&self) -> usize {
        if self.replay_window { self.replay_width() } else { LEGACY_REGIONS }
    }
    fn replay_width(&self) -> usize {
        if self.actor_cpu_detail { REGIONS } else { REPLAY_REGIONS }
    }
    fn close(&mut self, now: Instant) {
        if let Some(start) = self.start {
            if self.pending {
                self.current.total=now.duration_since(start).as_nanos() as u64;
                self.current.serial_fallbacks=crate::character::skinning::overlap::serial_fallbacks()
                    .saturating_sub(self.serial_fallback_base);
                let tls=crate::tls_count::snapshot();
                for (i,(now,base)) in [tls.main_lookups,tls.main_steps,tls.other_lookups].into_iter()
                    .zip([self.tls_base.main_lookups,self.tls_base.main_steps,self.tls_base.other_lookups]).enumerate() {
                    self.current.counters[Counter::TlsMainLookups as usize+i]=u64::from(now.wrapping_sub(base));
                }
                if self.depth != 0 || self.sweep_depth != 0 { self.current.errors += 1; }
                if self.count < CAPACITY {self.rows[self.count]=self.current;self.count+=1;} else {self.overflow=true;}
            }
        }
        self.pending=false;
    }
    fn query(&mut self, class:usize, bits:[u32;6]) {
        self.query_class = class;
        let mut hash=(self.scene as u64).wrapping_mul(0x9e3779b97f4a7c15);
        for b in bits {hash=(hash ^ b as u64).wrapping_mul(0x100000001b3);}
        let first=(hash as usize) & (TABLE-1);
        let mut slot=first;
        let mut oldest=u64::MAX;
        let mut found=false;
        for probe in 0..PROBES {
            let i=(first+probe)&(TABLE-1);let e=self.table[i];
            if e.last != 0 && e.scene==self.scene && e.bits==bits {slot=i;found=true;break;}
            if e.last<oldest {oldest=e.last;slot=i;}
        }
        let e=&mut self.table[slot];
        let previous=if found {if e.last==self.sequence {e.prior} else {e.last}} else {0};
        let q=&mut self.current.queries[class];q[0]+=1;
        if previous>0 {let age=self.sequence-previous;for (i,k) in [1,4,16].into_iter().enumerate() {q[i+1]+=u32::from(age<=k);}}
        if found {if e.last != self.sequence {e.prior=e.last;e.last=self.sequence;}}
        else {
            // A live eviction loses history and can only create false misses.
            if e.last>0 && self.sequence-e.last<=16 {self.current.evictions+=1;}
            *e=Entry{scene:self.scene,bits,last:self.sequence,prior:0};
        }
    }
}
thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static STATE: RefCell<Box<State>> = RefCell::new(State::boxed());
}
// Bit zero retains the legacy survey gate. The remaining bits count active
// replay frames so replay diagnostics return to the single-load path between arms.
const LEGACY_ARMED: usize = 1;
const REPLAY_FRAME: usize = 2;
static ARMED: AtomicUsize = AtomicUsize::new(0);
#[inline]
pub(crate) fn active() -> bool {
    ARMED.load(Relaxed) != 0 && ACTIVE.with(Cell::get)
}
pub(crate) fn is_active()->bool {active()}
fn replay_frame_active() -> bool {
    ARMED.load(Relaxed) >= REPLAY_FRAME && ACTIVE.with(Cell::get)
        && STATE.with(|s| s.borrow().replay_window)
}
fn configured() -> bool {
    #[cfg(feature="vita_renderer")]
    {crate::render::vita_renderer::config().phase_census}
    #[cfg(not(feature="vita_renderer"))]
    {false}
}
pub(crate) fn initialize() {if configured() {STATE.with(|_|{});}}
pub(crate) fn set_owner(owner:Owner) {
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    crate::collision::sah_probe::owner(owner as usize);
    if active(){STATE.with(|s|s.borrow_mut().owner=owner);}
}
pub(crate) fn reset() {
    if replay_frame_active() { return; }
    ACTIVE.with(|a|a.set(false));
    // Do not touch the large fixed table in the default-off arm.
    if configured() { STATE.with(|s| {let mut s=s.borrow_mut();s.count=0;s.accepted=0;s.start=None;
        s.pending=false;s.overflow=false;s.sequence=0;s.depth=0;s.sweep_depth=0;s.owner=Owner::Other;
        s.table.fill(Entry::EMPTY);s.exact.fill(ExactEntry::EMPTY);}); }
}
pub(crate) fn begin_configured() {
    if replay_frame_active() { return; }
    #[cfg(target_os="vita")]
    let enabled = configured() || crate::r13_survey::census_active();
    #[cfg(not(target_os="vita"))]
    let enabled = configured();
    begin(enabled);
}
#[cfg(target_os="vita")]
pub(crate) fn initialize_survey() { STATE.with(|_|{}); }
#[cfg(target_os="vita")]
pub(crate) fn export_survey(map:&str)->anyhow::Result<()> {
    let path=format!("ux0:data/alice/private/frame_profile/{map}-r13b-census.json");
    STATE.with(|s|->anyhow::Result<()> {let s=s.borrow();let mut out=std::io::BufWriter::new(std::fs::File::create(&path)?);
        write(&s,map,&mut out)?;out.flush()?;
        let mut csv=std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(&path).with_extension("csv"))?);
        write_csv(&s,&mut csv)?;csv.flush()?;Ok(())})?;
    ACTIVE.with(|a|a.set(false));Ok(())
}
// The explicit survey runs in Full mode, where the benchmark clock is inert.
// Its presentation timestamp owns BOTH the CSV interval and the census row.
#[cfg(any(target_os="vita",test))]
pub(crate) fn begin_survey(now:Instant) {
    STATE.with(|s| {let mut s=s.borrow_mut();s.count=0;s.accepted=0;s.start=None;s.tls_window=crate::tls_count::counting();
        s.pending=false;s.overflow=false;s.sequence=0;s.depth=0;s.sweep_depth=0;
        s.table.fill(Entry::EMPTY);s.exact.fill(ExactEntry::EMPTY);});
    begin_at(true,now);
}
#[cfg(any(target_os="vita",test))]
pub(crate) fn survey_presented(now:Instant,finished:bool) {
    if finished {
        STATE.with(|s|s.borrow_mut().close(now));
        ACTIVE.with(|a|a.set(false));
    } else {begin_at(true,now);}
}
fn begin(enabled:bool) {
    if !enabled {ACTIVE.with(|a|a.set(false));return;}
    begin_at(enabled,Instant::now());
}
fn begin_at(enabled:bool,now:Instant) {
    if !enabled { ACTIVE.with(|a| a.set(false)); return; }
    ARMED.fetch_or(LEGACY_ARMED, Relaxed);
    begin_row(now);
}
fn begin_row(now: Instant) {
    ACTIVE.with(|a| a.set(true));
    STATE.with(|s| {let mut s=s.borrow_mut();s.close(now);s.sequence+=1;
        s.current=Row{sequence:s.sequence,..Row::ZERO};s.controller=2;s.category=4;s.start=Some(now);s.owner=Owner::Other;
        s.depth=0;s.sweep_depth=0;
        s.serial_fallback_base=crate::character::skinning::overlap::serial_fallbacks();
        s.tls_base=crate::tls_count::snapshot();});
}
pub(crate) fn accept(accepted:bool,measured:bool) {
    if !active() {return;}
    STATE.with(|s|{let mut s=s.borrow_mut();
        // The generic profiler can nominate a frame before the survey supplies
        // its final attempted-frame decision. Count that frame only once.
        if accepted && !s.pending {s.accepted+=1;}
        if !accepted && s.pending {s.accepted-=1;}
        s.pending=accepted;s.current.measured=measured;});
}
#[derive(serde::Serialize)]
struct WorkerSpan {
    region: &'static str,
    inclusive_ns: u64,
    exclusive_ns: u64,
    calls: u32,
}

#[derive(serde::Serialize)]
pub(crate) struct WorkerRow {
    spans: Vec<WorkerSpan>,
    coverage_ns: u64,
    sweep_calls: [u32; 5],
    sweep_ns: [u64; 5],
    static_ns: [u64; 5],
    static_counts: [[u64; 7]; 5],
    counters: Vec<(&'static str, u64)>,
    hierarchy_errors: u32,
}

/// The worker samples one cut at a time. It never accepts an owner frame or
/// exports the owner census window.
pub(crate) fn worker_begin() {
    begin(true);
}

pub(crate) fn worker_finish() -> WorkerRow {
    ACTIVE.with(|active| active.set(false));
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.start = None;
        let r = &state.current;
        let spans = NAMES.iter().enumerate().filter(|&(i, _)| r.calls[i] != 0)
            .map(|(i, &region)| WorkerSpan {
                region, inclusive_ns: r.inclusive[i], exclusive_ns: r.exclusive[i], calls: r.calls[i],
            }).collect();
        WorkerRow {
            spans, coverage_ns: r.coverage,
            sweep_calls: r.sweeps, sweep_ns: r.sweep_ns,
            static_ns: r.static_ns, static_counts: r.static_counts,
            counters: COUNTERS.iter().copied().zip(r.counters).filter(|&(_, n)| n != 0).collect(),
            hierarchy_errors: r.errors + u32::from(state.depth != 0 || state.sweep_depth != 0),
        }
    })
}

pub(crate) struct Timer {start:Option<Instant>, region:usize, level:usize, _thread: std::marker::PhantomData<std::rc::Rc<()>>}
/// Publish disjoint Totals intervals. Only the full profiler owns reused reads.
pub(crate) fn world_publish(ns:&[u64;3], calls:&[u32;3], reused:bool) {
    publish_leaves(Region::WorldSubmit,
        [Region::WorldStateBindings,Region::WorldUniforms,Region::WorldDraws], ns, calls,
        if reused {calls.iter().map(|&n|u64::from(n)).sum()} else {0});
}
/// Schema 7: per-draw time outside the three Totals intervals (after draw i's
/// last lap up to draw i+1's first read). It reuses the existing boundary reads, so
/// it adds no clock read and is always counted as a reused bracket.
pub(crate) fn world_between_publish(ns:u64, calls:u32) {
    publish_leaves(Region::WorldSubmit,[Region::WorldDrawBetween],&[ns],&[calls],u64::from(calls));
}
fn publish_leaves<const N:usize>(parent:Region, regions:[Region;N], ns:&[u64;N], calls:&[u32;N], reused:u64) {
    if !active() {return;}
    STATE.with(|s| {let mut s=s.borrow_mut();let d=s.depth;
        if d==0 || s.stack[d-1]!=parent as usize {s.current.errors+=1;return;}
        for (j,region) in regions.into_iter().enumerate() {
            let i=region as usize;s.current.inclusive[i]+=ns[j];s.current.exclusive[i]+=ns[j];
            s.current.calls[i]+=calls[j];if calls[j]>0 {parent_bit(&mut s.current,i,parent as usize);}
            s.children[d-1]+=ns[j];
        }
        s.current.reused_brackets+=reused;
    });
}
/// Finish API/uniform leaves: fixed local accumulation, one TLS publication.
pub(crate) struct FinishLeaves {enabled:bool,ns:[u64;2],calls:[u32;2],reused:u64}
impl FinishLeaves {
    pub(crate) fn new()->Self {Self{enabled:active(),ns:[0;2],calls:[0;2],reused:0}}
    pub(crate) fn start(&self)->Option<Instant> {self.enabled.then(Instant::now)}
    pub(crate) fn add(&mut self,index:usize,start:Option<Instant>) {
        if let Some(start)=start {self.add_duration(index,start.elapsed(),false);}
    }
    pub(crate) fn add_duration(&mut self,index:usize,elapsed:std::time::Duration,reused:bool) {
        if self.enabled {self.ns[index]+=elapsed.as_nanos() as u64;self.calls[index]+=1;self.reused+=u64::from(reused);}
    }
    pub(crate) fn publish(&self) {
        if self.enabled {publish_leaves(Region::FinishUploadCpu,
            [Region::FinishUploadGl,Region::FinishUniforms],&self.ns,&self.calls,self.reused);}
    }
}
/// One calibration per arm, with fixed scratch and the census gated off.
/// Batched samples amortize the outer read pair; each sample is ns per operation.
#[cfg(any(target_os="vita",test))]
fn calibration_samples() -> [u64;4] {
    const N:usize=1024;
    const BATCH:usize=16;
    let mut clock=[0u64;N];let mut bracket=[0u64;N];
    for sample in &mut clock {
        let start=Instant::now();
        for _ in 0..BATCH {std::hint::black_box(Instant::now());}
        *sample=start.elapsed().as_nanos() as u64/BATCH as u64;
    }
    for sample in &mut bracket {
        let start=Instant::now();
        for _ in 0..BATCH {drop(std::hint::black_box(span(Region::Input)));}
        *sample=start.elapsed().as_nanos() as u64/BATCH as u64;
    }
    clock.sort_unstable();bracket.sort_unstable();
    [clock[N/2],clock[N*95/100],bracket[N/2],bracket[N*95/100]]
}
#[cfg(any(target_os="vita",test))]
pub(crate) fn calibrate() {
    if active() {return;}
    let [clock_median,clock_p95,span_median,span_p95]=calibration_samples();
    // Logging is outside the sample loop and before the initial wall timestamp.
    println!("[lg/phase-census] calibration clock_read_ns_median={clock_median} clock_read_ns_p95={clock_p95} empty_bracket_ns_median={span_median} empty_bracket_ns_p95={span_p95} samples=1024 batch=16 repetitions=16384 span_active=false scope=before_window includes_outer_clock_pair=true");
}
pub(crate) fn span(region:Region) -> Timer {
    let mut timer=Timer{start:None,region:region as usize,level:0,_thread:std::marker::PhantomData};
    if region==Region::Other || !active() {return timer;}
    STATE.with(|s| {let mut s=s.borrow_mut();
        // These are actor_gather subdivisions, not whole-frame pose/FX totals.
        if ((Region::ActorPose as usize..=Region::ActorAttachments as usize).contains(&(region as usize)) || region==Region::ActorNpcOverlays) && !s.stack[..s.depth].contains(&(Region::ActorGather as usize)) {return;}
        if region as usize>=REPLAY_REGIONS && !(s.replay_window && s.actor_cpu_detail) {return;}
        let required=match region {
            Region::ActorCull|Region::ActorGpuAdmission|Region::ActorGpuPackets=>Some(Region::ActorGather),
            Region::ActorGpuTopology|Region::ActorGpuPalette=>Some(Region::ActorGpuAdmission),
            Region::ActorGpuSubmit=>Some(Region::ActorSubmit),
            Region::ActorGpuBinds|Region::ActorGpuUniforms=>Some(Region::ActorGpuSubmit),
            Region::NpcGeneric|Region::NpcLevels=>Some(Region::Npc),
            Region::FxWorld|Region::FxAttachedSample|Region::FxQuadBuild|Region::FxRegistration|Region::FxPairWait=>Some(Region::Fx),
            Region::PlayerPrepare|Region::PlayerChecks|Region::PlayerHooks=>Some(Region::PlayerMovement),
            Region::HudDraw|Region::HudSearch|Region::HudMenus=>Some(Region::Hud),
            Region::TailSave|Region::TailProfiler=>Some(Region::FrameworkTail),
            Region::MergePuffBuild|Region::MergeObserve|Region::MergeSignature|Region::MergePlan|Region::MergeCopy=>Some(Region::FinishMergePack),
            Region::CameraScripted|Region::CameraFollow|Region::CameraHandoff|Region::CameraPresentation|Region::CameraPrepare3d|Region::CameraTransforms=>Some(Region::CameraScene),
            Region::GatherStoryPose|Region::GatherFrameBegin|Region::GatherAlice|Region::GatherNpcs|Region::GatherLevelArt|Region::GatherDispatch=>Some(Region::ActorGather),
            // Published only by world_between_publish, never as a pushed span.
            Region::WorldDrawBetween=>return,
            _=>None};
        if required.is_some_and(|r|!s.stack[..s.depth].contains(&(r as usize))) {return;}
        if region as usize >= LEGACY_REGIONS && !s.replay_window { return; }
        if s.depth==DEPTH {s.current.errors+=1;return;}
        timer.level=s.depth;let d=s.depth;s.stack[d]=region as usize;s.children[d]=0;s.depth+=1;
        let parent=if d==0 {s.root_bit()} else {s.stack[d-1]};parent_bit(&mut s.current,region as usize,parent);
        timer.start=Some(Instant::now());
    });timer
}
impl Drop for Timer {
    fn drop(&mut self) {if let Some(start)=self.start {
        let elapsed=start.elapsed().as_nanos() as u64;
        STATE.with(|s| {let mut s=s.borrow_mut();let d=self.level;
            if s.depth != d+1 || s.stack[d]!=self.region {s.current.errors+=1;return;}
            s.depth=d;let child=s.children[d];
            if child>elapsed {s.current.errors+=1;}
            s.current.inclusive[self.region]+=elapsed;s.current.exclusive[self.region]+=elapsed.saturating_sub(child);
            s.current.calls[self.region]+=1;
            if d==0 {s.current.coverage+=elapsed;} else {s.children[d-1]+=elapsed;}
        });
    }}
}
pub(crate) struct OwnerScope(Option<Owner>,
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))] usize);
pub(crate) fn owner(owner:Owner) -> OwnerScope {
    OwnerScope(if active() {Some(STATE.with(|s| {let mut s=s.borrow_mut();std::mem::replace(&mut s.owner,owner)}))} else {None},
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))] crate::collision::sah_probe::owner(owner as usize))
}
impl Drop for OwnerScope {fn drop(&mut self){
    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))] crate::collision::sah_probe::owner(self.1);
    if let Some(owner)=self.0 {STATE.with(|s|s.borrow_mut().owner=owner);}
}}
pub(crate) struct Sweep {start:Option<Instant>, entered:bool, owner:usize, acoustic:bool, bucket:usize}
pub(crate) fn sweep() -> Sweep {
    let mut result=Sweep{start:None,entered:false,owner:0,acoustic:false,bucket:0};if !active(){return result;}
    STATE.with(|s| {let mut s=s.borrow_mut();result.entered=true;
        if s.sweep_depth==0 {result.owner=s.owner as usize;result.bucket=s.controller*5+s.category;
            result.acoustic=s.stack[..s.depth].contains(&(Region::Acoustics as usize));result.start=Some(Instant::now());}
        s.sweep_depth+=1;
    });result
}
impl Drop for Sweep {fn drop(&mut self){if !self.entered{return;}let ns=self.start.map(|t|t.elapsed().as_nanos() as u64);
    STATE.with(|s|{let mut s=s.borrow_mut();s.sweep_depth-=1;if let Some(ns)=ns {
        if self.owner==Owner::Npc as usize {s.current.npc_queries[self.bucket][8]+=ns;}
        s.current.sweeps[self.owner]+=1;s.current.sweep_ns[self.owner]+=ns;
        if self.acoustic {s.current.acoustic_sweeps+=1;s.current.acoustic_sweep_ns+=ns;}
    }});
}}
/// Static misses only, before settled/dynamic/weapon completion. Cache hits do
/// not enter this bracket. These nested times never add to root coverage.
pub(crate) struct StaticTraversal {start:Option<Instant>,owner:usize,bucket:usize}
pub(crate) fn static_traversal()->StaticTraversal {
    if !active(){return StaticTraversal{start:None,owner:0,bucket:0};}
    let (owner,bucket)=STATE.with(|s|{let s=s.borrow();(s.owner as usize,s.controller*5+s.category)});
    StaticTraversal{start:Some(Instant::now()),owner,bucket}
}
impl StaticTraversal {
    pub(crate) fn finish(self,nodes:u64,tested:u64,clipped:u64,planes:u64,certificates:u64,fallbacks:u64) {
        if let Some(t)=self.start {let ns=t.elapsed().as_nanos() as u64;
            STATE.with(|s|{let mut s=s.borrow_mut();s.current.static_ns[self.owner]+=ns;
                if self.owner==Owner::Npc as usize {
                    let q=&mut s.current.npc_queries[self.bucket];
                    for (dst,src) in q[1..8].iter_mut().zip([1,nodes,tested,clipped,planes,certificates,fallbacks]) {*dst+=src;}
                    q[9]+=ns;
                }
                let row=&mut s.current.static_counts[self.owner];
                for (dst,src) in row.iter_mut().zip([1,nodes,tested,clipped,planes,certificates,fallbacks]){*dst+=src;}
            });
        }
    }
}
pub(crate) fn scene(scene:usize) {if active(){STATE.with(|s|s.borrow_mut().scene=scene);}}
pub(crate) fn query(class:usize,a:glam::Vec3,b:glam::Vec3) {
    if active(){STATE.with(|s|s.borrow_mut().query(class,[a.x.to_bits(),a.y.to_bits(),a.z.to_bits(),b.x.to_bits(),b.y.to_bits(),b.z.to_bits()]));}
}
pub(crate) fn cache_result(hit: bool, evicted: bool) {
    if active() { STATE.with(|s| { let mut s=s.borrow_mut(); let class=s.query_class;
        s.current.cache[class][if hit {0} else {1}]+=1;
        s.current.cache[class][2]+=u32::from(evicted);
    }); }
}
/// Main-thread counters only. Unknown identities use 0; overflow invalidates export.
pub(crate) fn skin(actor:Option<crate::character::skinning::identity::ActorId>,vertices:usize,reasons:u32) {
    if !active() { return; }
    STATE.with(|s| { let mut s=s.borrow_mut(); let r=&mut s.current;
        let id=actor.map_or(0,|a|a.census_id());
        let index=if let Some(i)=r.actors[..r.actor_count].iter().position(|a|a.id==id) {i}
        else {if r.actor_count==ACTORS {r.errors+=1;return;} let i=r.actor_count;r.actor_count+=1;r.actors[i].id=id;i};
        let a=&mut r.actors[index];
        if reasons==0 {a.worker_vertices+=vertices as u32;} else {
            a.serial_vertices+=vertices as u32;a.serial_reasons|=reasons;
            for i in 0..8 {if reasons&(1<<i)!=0 {a.reason_vertices[i]+=vertices as u32;}}
        }
    });
}
pub(crate) fn worker_skin(index:usize,ns:u64) {
    if active() { STATE.with(|s|s.borrow_mut().current.worker_skin_ns[index]+=ns); }
}
pub(crate) fn rejection(reason:usize) {
    if active() { STATE.with(|s|s.borrow_mut().current.rejections[reason]+=1); }
}
pub(crate) fn overlay_call() {
    if active() {STATE.with(|s| {let mut s=s.borrow_mut();
        if s.stack[..s.depth].contains(&(Region::ActorGather as usize)) {s.current.counters[7]+=1;}
    });}
}
pub(crate) fn count(index:usize,value:u64) {
    if active() { STATE.with(|s|s.borrow_mut().current.counters[index]+=value); }
}
/// Miniquad reports after swap, outside any viewer scope. The callback runs
/// synchronously on the render thread; reject overlap instead of double counting.
#[cfg(any(target_os="vita",test))]
pub(crate) fn backend_report(ns:u64) {
    if active() { STATE.with(|s| {let mut s=s.borrow_mut();
        if s.depth!=0 {s.current.errors+=1;return;}
        let i=Region::BackendReport as usize;
        s.current.inclusive[i]+=ns;s.current.exclusive[i]+=ns;s.current.calls[i]+=1;
        let root = s.root_bit();
        parent_bit(&mut s.current,i,root);s.current.coverage+=ns;
    }); }
}
#[cfg(target_os="vita")]
pub(crate) struct WorldCommands(bool);
#[cfg(target_os="vita")]
pub(crate) fn world_commands()->WorldCommands {
    let enabled=active();
    if enabled { unsafe { macroquad::miniquad::native::vita::begin_diagnostic_commands(); } }
    WorldCommands(enabled)
}
#[cfg(target_os="vita")]
impl Drop for WorldCommands {fn drop(&mut self) {
    if self.0 {let counts=unsafe {macroquad::miniquad::native::vita::end_diagnostic_commands()};
        if active() {STATE.with(|s| {let mut s=s.borrow_mut();for (i,n) in counts.into_iter().enumerate() {s.current.counters[i+3]+=n;}});}
    }
}}
fn write(s:&State,map:&str,out:&mut impl Write)->anyhow::Result<()> {
    anyhow::ensure!(!s.overflow && s.count==CAPACITY,"census requires exactly 60+120 accepted frames");
    anyhow::ensure!(s.rows[..60].iter().all(|r|!r.measured) && s.rows[60..].iter().all(|r|r.measured),"census warmup/measurement alignment");
    write_document(s, map, None, out)
}
fn row_json(i: usize, r: &Row, width: usize, warmup: usize) -> serde_json::Value {
    serde_json::json!({
        "accepted_frame":i+1,"sequence":r.sequence,"measured_frame":r.measured.then(|| i + 1 - warmup),
        "frame_total_ns":r.total,"bracket_union_ns":r.coverage,"unbracketed_residual_ns":r.total-r.coverage,
        "inclusive_ns":&r.inclusive[..width],"exclusive_ns":&r.exclusive[..width],"calls":&r.calls[..width],"parent_masks":&r.parents[..width],"parent_masks_hi":&r.parents_hi[..width],"npc_query_categories":r.npc_queries,
        "static_traversal_ns":r.static_ns,"static_traversal_counts":r.static_counts,
        "sweep_count":r.sweeps,"sweep_ns":r.sweep_ns,"acoustics_world_sweep_count":r.acoustic_sweeps,
        "acoustics_world_sweep_ns":r.acoustic_sweep_ns,"static_queries_total_hit1_hit4_hit16":r.queries,
        "static_cache_hit_miss_eviction":r.cache,
        "live_table_evictions":r.evictions,"hierarchy_errors":r.errors,
        "actors":&r.actors[..r.actor_count],"worker_skin_ns":r.worker_skin_ns,
        "serial_fallbacks":r.serial_fallbacks,"publication_rejections":r.rejections,"diagnostic_counters":&r.counters[..],
        "added_brackets":r.calls[30..].iter().map(|&n|n as u64).sum::<u64>()-r.reused_brackets,
        "reused_brackets":r.reused_brackets,
    })
}
fn write_document(s: &State, map: &str, replay: Option<serde_json::Value>, out: &mut impl Write) -> anyhow::Result<()> {
    use serde::{ser::{SerializeMap, SerializeSeq}, Serializer};
    let rows = &s.rows[..s.count];
    anyhow::ensure!(rows.iter().all(|r|r.errors==0 && r.total>=r.coverage && r.total>0 && r.exclusive.iter().sum::<u64>()==r.coverage),"census hierarchy/closure failure");
    let width = if replay.is_some() { s.replay_width() } else { LEGACY_REGIONS };
    let serial_fallbacks:u64=rows.iter().map(|r|r.serial_fallbacks).sum();
    #[cfg(feature="vita_renderer")]
    let audio_static_cache=crate::render::vita_renderer::config().audio_static_cache;
    #[cfg(not(feature="vita_renderer"))]
    let audio_static_cache=false;
    let fields = serde_json::json!({"schema":if replay.is_some() {if s.actor_cpu_detail {9} else {8}} else {7},"publication_rejection_columns":PUBLICATION_REJECTIONS,"diagnostic_counter_columns":&COUNTERS[..],"actor_capacity":ACTORS,"serial_reasons":REASONS,
        "audio_static_cache":audio_static_cache,"map":map,"regions":&NAMES[..width],"owners":OWNERS,
        "static_count_columns":["queries","nodes","hulls_tested","hulls_clipped","planes","legacy_certificates","fallbacks"],
        "query_classes":["room","ambient","effects"],"capacity":CAPACITY,"table_entries":TABLE,"table_probes":PROBES,
        "serial_fallbacks":serial_fallbacks,
        "world_clocks_reused":crate::frame_profile::enabled(),"world_clock_reads_per_draw":4,
        "parent_mask_frame_bit":width,"parent_mask_words":2,
        "npc_query_controllers":["generic","levels","other"],
        "npc_query_categories":["gravity_recoil","navigation_detour","sight_visibility","spawn_wave","other"],
        "npc_query_columns":["queries","static_queries","nodes","hulls_tested","hulls_clipped","planes","legacy_certificates","fallbacks","sweep_ns","static_ns","repeat_keys","table_evictions"],
        "npc_repeat_rule":"Within attempted frame; exact world identity, static geometry identity, global conservative solid-publication epoch, endpoint/extent bits, API mask and ignored obstacle. Cross-category repeats count at the repeated call. Bounded table evictions can only lose repeats. No trace is reused.","clock":"monotonic elapsed nanoseconds; includes preemption and API waits; no GPU timing",

        "residual":"frame_total minus union of root brackets; nested inclusive values must never be summed",
        "query_rule":"exact scene and endpoint bits; previous 1/4/16 attempted frames, excluding same-frame-only repeats; live evictions make hit opportunity a lower bound",
        "schema_notes":"World leaves use census-enabled Totals with four shared boundary reads per draw. With frame_total_only the full profiler is off, so world calls are added_brackets; reused_brackets applies only when the full profiler owns the clocks. Finish API/uniform leaves accumulate locally. With frame_total_only, old MetricInstant reads are inactive: upload API and uniform clocks are added. Otherwise buffer-update block reuses its existing MetricInstant pair. joint_upload_cpu exclusive and joint_uniform_prep are upper bounds including observer overhead. actor_npc_overlays includes electric/frozen entry and visibility restoration; overlay_calls counts these entries under actor_gather. Empty-bracket calibration measures the inactive span path, not active bookkeeping; clock samples include amortized outer reads. No automatic bias subtraction.",
        "schema7_notes":SCHEMA7_NOTES,"vertex_bytes":std::mem::size_of::<macroquad::prelude::Vertex>(),
        "tls_counting":s.tls_window,
        "observer_threshold_ms":1.0});

    // Stream the rows after the window. Keep only one encoded row in memory.
    struct Rows<'a> { rows: &'a [Row], width: usize, warmup: usize }
    impl serde::Serialize for Rows<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut seq = serializer.serialize_seq(Some(self.rows.len()))?;
            for (i, row) in self.rows.iter().enumerate() {
                seq.serialize_element(&row_json(i, row, self.width, self.warmup))?;
            }
            seq.end()
        }
    }
    let mut serializer = serde_json::Serializer::new(&mut *out);
    let mut doc = serializer.serialize_map(None)?;
    for (field, value) in fields.as_object().unwrap() {
        doc.serialize_entry(field, value)?;
    }
    let warmup = if let Some(replay) = replay {
        doc.serialize_entry("replay_window", &replay)?;
        0
    } else { 60 };
    doc.serialize_entry("rows", &Rows { rows, width, warmup })?;
    SerializeMap::end(doc)?;
    writeln!(out)?;
    Ok(())
}
const SCHEMA7_NOTES:&str="Schema 7 appends 18 leaves (67..84) and 12 counters (32..43); schema-6 indexes are unchanged. joint_merge_* nest under joint_merge_pack (signature/plan/copy run once per merge bank, normally 2 calls). camera_* nest under camera_scene; the audio listener update stays in camera_scene exclusive with its existing audio_prepare child. gather_* nest under actor_gather and may contain the older actor leaves. world_draw_between is the time between draw i's last world lap and draw i+1's first read; it reuses those reads (reused bracket). merge_*_vertices count vertices, multiply by vertex_bytes for bytes. tls_* are per-frame deltas of the pthread_getspecific counting wrapper and are zero unless the survey enabled tls_count; with census on they include the census's own lookups.";
fn write_csv(s:&State,out:&mut impl Write)->anyhow::Result<()> {
    write_csv_rows(s, LEGACY_REGIONS, out)
}
fn write_csv_rows(s: &State, width: usize, out: &mut impl Write) -> anyhow::Result<()> {
    write!(out,"accepted_frame,sequence,measured,frame_total_ns,bracket_union_ns,unbracketed_residual_ns,added_brackets,reused_brackets")?;
    for suffix in ["inclusive_ns","exclusive_ns","calls","parent_mask","parent_mask_hi"] {for name in &NAMES[..width] {write!(out,",{name}_{suffix}")?;}}
    for name in PUBLICATION_REJECTIONS {write!(out,",publication_reject_{name}")?;}
    for name in COUNTERS {write!(out,",{name}")?;}
    for controller in ["generic","levels","other"] {for category in ["gravity_recoil","navigation_detour","sight_visibility","spawn_wave","other"] {
        for column in ["queries","static_queries","nodes","hulls_tested","hulls_clipped","planes","legacy_certificates","fallbacks","sweep_ns","static_ns","repeat_keys","table_evictions"] {write!(out,",npc_{controller}_{category}_{column}")?;}
    }}
    writeln!(out)?;
    for (i,r) in s.rows[..s.count].iter().enumerate() {
        write!(out,"{},{},{},{},{},{},{},{}",i+1,r.sequence,r.measured,r.total,r.coverage,r.total-r.coverage,r.calls[30..].iter().map(|&n|n as u64).sum::<u64>()-r.reused_brackets,r.reused_brackets)?;
        for values in [&r.inclusive[..width],&r.exclusive[..width]] {for n in values {write!(out,",{n}")?;}}
        for n in &r.calls[..width] {write!(out,",{n}")?;}
        for n in &r.parents[..width] {write!(out,",{n}")?;}
        for n in &r.parents_hi[..width] {write!(out,",{n}")?;}
        for n in r.rejections {write!(out,",{n}")?;}
        for n in r.counters {write!(out,",{n}")?;}
        for bucket in r.npc_queries {for n in bucket {write!(out,",{n}")?;}}
        writeln!(out)?;
    }
    Ok(())
}
pub(crate) fn export(map:&str)->anyhow::Result<()> {
    if !active() || replay_frame_active(){return Ok(());}
    #[cfg(target_os="vita")]
    let path=std::path::PathBuf::from(format!("ux0:data/alice/private/frame_profile/{map}-fullbench-census-180.json"));
    #[cfg(not(target_os="vita"))]
    let path=std::path::PathBuf::from(format!("{map}-census-180.json"));
    STATE.with(|s|->anyhow::Result<()>{let s=s.borrow();let mut out=std::io::BufWriter::new(std::fs::File::create(&path)?);write(&s,map,&mut out)?;out.flush()?;
        let mut csv=std::io::BufWriter::new(std::fs::File::create(std::path::Path::new(&path).with_extension("csv"))?);
        write_csv(&s,&mut csv)?;csv.flush()?;Ok(())})?;
    ACTIVE.with(|a|a.set(false));Ok(())
}
#[cfg(not(target_os="vita"))]
pub(crate) fn host_finish(map:&str)->anyhow::Result<()> {if active() && !replay_frame_active(){STATE.with(|s|s.borrow_mut().close(Instant::now()));export(map)?;}Ok(())}

#[cfg(test)]
pub(crate) fn test_begin(enabled:bool) {begin(enabled);}
#[cfg(test)]
pub(crate) fn test_survey_json()->anyhow::Result<serde_json::Value> {
    STATE.with(|s| {let s=s.borrow();assert_eq!(s.accepted,s.count);
        let mut bytes=Vec::new();write(&s,"fixture",&mut bytes)?;
        Ok(serde_json::from_slice(&bytes)?)})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(feature="frame_total_only")]
    fn r14c_console_features_world_clocks_follow_census() {
        assert!(!crate::light_profile::full());
        begin(false);
        let mut off=crate::frame_profile::Totals::<3>::new();
        let mut start=off.start();assert!(start.is_none());
        for i in 0..3 {off.lap(i,&mut start);}
        assert!(off.census_values().is_none());
        begin_survey(Instant::now());
        {let _world=span(Region::WorldSubmit);
         let mut totals=crate::frame_profile::Totals::<3>::new();
         assert!(!totals.profile_active());
         for _ in 0..507 {let mut start=totals.start();for i in 0..3 {totals.lap(i,&mut start);}}
         let (ns,calls)=totals.census_values().expect("production clocks must run with census");
         assert_eq!(*calls,[507;3]);assert!(ns.iter().all(|&v|v>0));
         world_publish(ns,calls,totals.profile_active());}
        STATE.with(|s|{let s=s.borrow();
            assert_eq!(&s.current.calls[40..43],&[507;3]);
            assert!(s.current.inclusive[40..43].iter().all(|&ns|ns>0));
            assert_eq!(s.current.reused_brackets,0);assert_eq!(s.current.errors,0);
        });
        begin(false);
    }
    #[test]
    fn r14b_calibration_is_gated_off_and_does_not_allocate() {
        begin(false);
        let scope=crate::kernel_alloc::Scope::begin();
        let samples=calibration_samples();
        assert_eq!(scope.finish(),0);
        assert!(samples[1]>=samples[0] && samples[3]>=samples[2]);
        calibrate();
        assert!(!active());
    }
    #[test]
    fn r14b_reused_finish_intervals_do_not_count_as_added_brackets() {
        begin_survey(Instant::now());
        {let _cpu=span(Region::FinishUploadCpu);
         let mut leaves=FinishLeaves::new();
         let start=Instant::now();let elapsed=start.elapsed();
         leaves.add_duration(0,elapsed,true);leaves.publish();}
        STATE.with(|s| {let s=s.borrow();assert_eq!(s.current.reused_brackets,1);
            assert_eq!(s.current.calls[Region::FinishUploadGl as usize],1);
            assert_eq!(s.current.errors,0);});
        begin(false);
    }
    #[test]
    fn r14_all_new_leaves_and_csv_close_with_real_timer_bodies() {
        let mut now=Instant::now();begin_survey(now);
        let allocation_scope=crate::kernel_alloc::Scope::begin();
        for frame in 0..180 {
            {let _root=span(Region::ActorGather);
             let _consumer=span(Region::ActorConsumers);
             for leaf in [Region::ActorDirect,Region::ActorFallback,Region::ActorAttachments,Region::ActorNpcOverlays] {drop(span(leaf));}
             overlay_call();}
            {let _root=span(Region::JointFinish);
             for leaf in [Region::FinishSort,Region::FinishMergePack,Region::FinishPass,Region::FinishRecycle] {drop(span(leaf));}
             let _cpu=span(Region::FinishUploadCpu);
             let mut leaves=FinishLeaves::new();
             for i in 0..2 {let start=leaves.start();leaves.add(i,start);}
             leaves.publish();}
            {let _root=span(Region::WorldSubmit);
             let mut totals=crate::frame_profile::Totals::<3>::new();
             for _ in 0..507 {let mut start=totals.start();for i in 0..3 {totals.lap(i,&mut start);}}
             let (ns,calls)=totals.census_values().unwrap();world_publish(ns,calls,totals.profile_active());}
            for leaf in [Region::Input,Region::StoryWeapons,Region::Particles,Region::CameraScene,Region::RenderSetup,Region::FirstPerson,Region::FrameworkTail] {drop(span(leaf));}
            backend_report(7);
            for i in 0..11 {rejection(i);}
            for i in 0..7 {count(i,if i==3 {507}else{1});}
            accept(true,frame>=60);now+=std::time::Duration::from_secs(1);
            survey_presented(now,frame==179);
        }
        assert_eq!(allocation_scope.finish(),0,"diagnostic hot path allocated");
        println!("R14_CENSUS_STORAGE_BYTES state={} row={}",std::mem::size_of::<State>(),std::mem::size_of::<Row>());
        let v=test_survey_json().unwrap();
        for row in v["rows"].as_array().unwrap() {
            let sum:u64=row["exclusive_ns"].as_array().unwrap().iter().map(|n|n.as_u64().unwrap()).sum();
            assert_eq!(sum+row["unbracketed_residual_ns"].as_u64().unwrap(),row["frame_total_ns"].as_u64().unwrap());
            assert_eq!(row["added_brackets"],1540);
            assert_eq!(row["reused_brackets"],0);
            for i in 30..52 {assert_eq!(row["calls"][i],if (40..43).contains(&i) {507}else{1});}

            assert_eq!(row["diagnostic_counters"][7],1);
        }
        STATE.with(|s| {
            let s=s.borrow();let mut bytes=Vec::new();write_csv(&s,&mut bytes).unwrap();
            let csv=std::str::from_utf8(&bytes).unwrap();let mut lines=csv.lines();
            let header:Vec<_>=lines.next().unwrap().split(',').collect();
            assert_eq!(header.len(),8+5*LEGACY_REGIONS+11+COUNTERS.len()+15*12);
            for (i,line) in lines.enumerate() {
                let values:Vec<_>=line.split(',').collect();assert_eq!(values.len(),header.len());
                let row=&v["rows"][i];
                for (field,index) in [("frame_total_ns",3),("bracket_union_ns",4),("unbracketed_residual_ns",5),("added_brackets",6),("reused_brackets",7)] {assert_eq!(values[index].parse::<u64>().unwrap(),row[field].as_u64().unwrap());}
                for (field,base) in [("inclusive_ns",8),("exclusive_ns",8+LEGACY_REGIONS),("calls",8+2*LEGACY_REGIONS),("parent_masks",8+3*LEGACY_REGIONS),("parent_masks_hi",8+4*LEGACY_REGIONS),("publication_rejections",8+5*LEGACY_REGIONS),("diagnostic_counters",19+5*LEGACY_REGIONS)] {
                    for (j,n) in row[field].as_array().unwrap().iter().enumerate() {assert_eq!(values[base+j].parse::<u64>().unwrap(),n.as_u64().unwrap());}
                }
            }
            if let Ok(dir)=std::env::var("ALICE_TIMING_TEST_OUTPUT") {
                std::fs::write(std::path::Path::new(&dir).join("r14-synthetic-census.json"),serde_json::to_vec(&v).unwrap()).unwrap();
                std::fs::write(std::path::Path::new(&dir).join("r14-synthetic-census.csv"),bytes).unwrap();
            }
        });
        begin(false);backend_report(99);count(0,99);rejection(0);
    }
    #[test]
    fn r14_backend_overlap_and_exclusive_closure_are_fail_closed() {
        begin(true);
        {let _scope=span(Region::Input);backend_report(1);}
        STATE.with(|s|assert_eq!(s.borrow().current.errors,1));begin(false);
        let mut s=State::boxed();s.count=CAPACITY;
        for (i,r) in s.rows.iter_mut().enumerate() {*r=Row{total:10,measured:i>=60,..Row::ZERO};}
        s.rows[0].exclusive[30]=1;
        assert!(write(&s,"fixture",&mut Vec::new()).is_err());
    }
    #[test]
    fn exact_keys_previous_windows_same_frame_scene_and_eviction() {
        let mut s=State::boxed();s.scene=1;s.sequence=1;s.query(0,[0;6]);s.query(0,[0;6]);
        assert_eq!(s.current.queries[0],[2,0,0,0]);
        s.sequence=2;s.current=Row::ZERO;s.query(1,[0;6]);s.query(1,[0;6]);
        assert_eq!(s.current.queries[1],[2,2,2,2]);
        s.sequence=6;s.current=Row::ZERO;s.query(2,[0;6]);assert_eq!(s.current.queries[2],[1,0,1,1]);
        s.sequence=22;s.current=Row::ZERO;s.query(0,[0;6]);assert_eq!(s.current.queries[0],[1,0,0,1]);
        s.sequence=39;s.current=Row::ZERO;s.query(0,[0;6]);assert_eq!(s.current.queries[0],[1,0,0,0]);
        s.sequence=40;s.scene=2;s.current=Row::ZERO;s.query(0,[0;6]);assert_eq!(s.current.queries[0],[1,0,0,0]);
        s.sequence=41;s.current=Row::ZERO;s.query(0,[0x80000000,0,0,0,0,0]);assert_eq!(s.current.queries[0],[1,0,0,0]);
        for i in 0..10000 {s.query(0,[i,1,2,3,4,5]);}assert!(s.current.evictions>0);
    }
    #[test]
    fn nested_union_owner_sweeps_and_hot_allocations() {
        begin(true);scene(1);
        let scope=crate::kernel_alloc::Scope::begin();
        {let _a=span(Region::AudioPrepare);let _o=owner(Owner::Audio);
            {let _k=span(Region::Acoustics);let _s=sweep();{let _nested=sweep();}
                query(0,glam::Vec3::ZERO,glam::Vec3::ONE);}}
        assert_eq!(scope.finish(),0);
        STATE.with(|s|{let s=s.borrow();assert_eq!(s.current.sweeps,[1,0,0,0,0]);
            assert_eq!(s.current.acoustic_sweeps,1);assert_eq!(s.current.errors,0);
            assert_eq!(s.current.coverage,s.current.inclusive[Region::AudioPrepare as usize]);
            assert_eq!(s.current.exclusive[Region::AudioPrepare as usize]+s.current.inclusive[Region::Acoustics as usize],s.current.coverage);});
        begin(false);
    }
    #[test]
    fn accepted_window_final_boundary_and_export_rejection() {
        begin(true);
        STATE.with(|s|{let mut s=s.borrow_mut();s.count=0;s.accepted=0;s.pending=false;});
        accept(false,false);begin(true);
        for i in 0..180 {
            STATE.with(|s|s.borrow_mut().start=Some(Instant::now()-std::time::Duration::from_micros(1)));
            accept(true,i>=60);begin(true);}
        STATE.with(|s|{let mut s=s.borrow_mut();assert_eq!(s.count,180);assert!(!s.overflow);
            let mut bytes=Vec::new();write(&s,"fixture",&mut bytes).unwrap();
            let v:serde_json::Value=serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["rows"][60]["measured_frame"],1);assert_eq!(v["rows"][179]["measured_frame"],120);
            assert_eq!(v["schema"],7);assert_eq!(v["audio_static_cache"],true);
            assert_eq!(v["serial_fallbacks"],0);assert_eq!(v["rows"][0]["serial_fallbacks"],0);
            assert_eq!(v["regions"].as_array().unwrap().len(),LEGACY_REGIONS);
            assert_eq!(v["actor_capacity"],ACTORS);assert!(v.get("static_count_columns").is_some());
            s.overflow=true;assert!(write(&s,"fixture",&mut Vec::new()).is_err());});begin(false);
    }
    #[test]
    fn survey_validation_still_rejects_count_alignment_and_hierarchy_errors() {
        let mut s=State::boxed();
        for (i,r) in s.rows.iter_mut().enumerate() {*r=Row{total:10,measured:i>=60,..Row::ZERO};}
        s.count=CAPACITY;
        assert!(write(&s,"fixture",&mut Vec::new()).is_ok());
        s.count=179;assert!(write(&s,"fixture",&mut Vec::new()).is_err());s.count=CAPACITY;
        s.overflow=true;assert!(write(&s,"fixture",&mut Vec::new()).is_err());s.overflow=false;
        s.rows[59].measured=true;assert!(write(&s,"fixture",&mut Vec::new()).is_err());s.rows[59].measured=false;
        s.rows[60].measured=false;assert!(write(&s,"fixture",&mut Vec::new()).is_err());s.rows[60].measured=true;
        s.rows[0].errors=1;assert!(write(&s,"fixture",&mut Vec::new()).is_err());s.rows[0].errors=0;
        s.rows[0].coverage=11;assert!(write(&s,"fixture",&mut Vec::new()).is_err());s.rows[0].coverage=0;
        s.rows[0].total=0;assert!(write(&s,"fixture",&mut Vec::new()).is_err());
    }
    /// Schema 7: every new leaf nests under its declared parent, is inert outside it,
    /// world_draw_between is a reused bracket, rows close, nothing allocates.
    #[test]
    #[cfg(feature="frame_total_only")]
    fn a7_schema7_leaves_nest_under_declared_parents_and_close() {
        use Region::*;
        let mut now=Instant::now();begin_survey(now);
        let scope=crate::kernel_alloc::Scope::begin();
        for frame in 0..180 {
            // Outside their parents the new leaves record nothing.
            for leaf in [MergeCopy,CameraFollow,GatherNpcs] {drop(span(leaf));}
            {let _f=span(JointFinish);let _m=span(FinishMergePack);
             {let _p=span(MergePuffBuild);path_count(Counter::MergePuffs,3);}
             {let _o=span(MergeObserve);path_count(Counter::MergeObserved,9);}
             for _bank in 0..2 {
                 drop(span(MergeSignature));
                 {let _p=span(MergePlan);path_count(if frame%2==0 {Counter::MergePlanHits} else {Counter::MergePlanBuilds},1);}
                 {let _c=span(MergeCopy);path_count(Counter::MergeCopiedVertices,100);path_count(Counter::MergeCopiedIndices,150);}
             }}
            {let _c=span(CameraScene);
             for leaf in [CameraScripted,CameraFollow,CameraHandoff] {drop(span(leaf));}
             {let _a=span(AudioPrepare);}
             for leaf in [CameraPresentation,CameraPrepare3d,CameraTransforms] {drop(span(leaf));}}
            {let _g=span(ActorGather);
             for leaf in [GatherStoryPose,GatherFrameBegin,GatherAlice] {drop(span(leaf));}
             {let _n=span(GatherNpcs);drop(span(ActorPose));}
             for leaf in [GatherLevelArt,GatherDispatch] {drop(span(leaf));}}
            {let _w=span(WorldSubmit);
             let mut totals=crate::frame_profile::Totals::<3>::new();
             let (mut between,mut calls,mut previous)=(0u64,0u32,None::<Instant>);
             for _ in 0..40 {let mut start=totals.start();
                 if let (Some(p),Some(n))=(previous,start) {between+=n.duration_since(p).as_nanos() as u64;calls+=1;}
                 for i in 0..3 {totals.lap(i,&mut start);} previous=start;}
             let (ns,c)=totals.census_values().unwrap();world_publish(ns,c,totals.profile_active());
             world_between_publish(between,calls);
             // A pushed span of the published-only leaf is refused.
             drop(span(WorldDrawBetween));}
            accept(true,frame>=60);now+=std::time::Duration::from_secs(1);
            survey_presented(now,frame==179);
        }
        assert_eq!(scope.finish(),0,"schema-7 hot path allocated");
        let v=test_survey_json().unwrap();
        assert_eq!(v["schema"],7);assert_eq!(v["regions"].as_array().unwrap().len(),85);
        assert_eq!(v["diagnostic_counter_columns"].as_array().unwrap().len(),44);
        assert!(v["vertex_bytes"].as_u64().unwrap()>0);
        let parent=|i:usize,p:usize,row:&serde_json::Value| {
            let m=row["parent_masks"][i].as_u64().unwrap() as u128|(row["parent_masks_hi"][i].as_u64().unwrap() as u128)<<64;
            assert_eq!(m,1u128<<p,"{} parent",NAMES[i]);};
        for row in v["rows"].as_array().unwrap() {
            let calls=|r:Region|row["calls"][r as usize].as_u64().unwrap();
            for (r,n) in [(MergePuffBuild,1),(MergeObserve,1),(MergeSignature,2),(MergePlan,2),(MergeCopy,2),
                (CameraScripted,1),(CameraFollow,1),(CameraHandoff,1),(CameraPresentation,1),(CameraPrepare3d,1),(CameraTransforms,1),
                (GatherStoryPose,1),(GatherFrameBegin,1),(GatherAlice,1),(GatherNpcs,1),(GatherLevelArt,1),(GatherDispatch,1),
                (WorldDrawBetween,39),(ActorPose,1)] {assert_eq!(calls(r),n,"{}",NAMES[r as usize]);}
            for i in 67..72 {parent(i,FinishMergePack as usize,row);}
            for i in 72..78 {parent(i,CameraScene as usize,row);}
            for i in 78..84 {parent(i,ActorGather as usize,row);}
            parent(84,WorldSubmit as usize,row);parent(ActorPose as usize,GatherNpcs as usize,row);
            assert_eq!(row["reused_brackets"],39);assert_eq!(row["hierarchy_errors"],0);
            let c=&row["diagnostic_counters"];
            assert_eq!((c[32].as_u64(),c[33].as_u64(),c[34].as_u64().unwrap()+c[35].as_u64().unwrap(),c[38].as_u64(),c[39].as_u64()),
                (Some(3),Some(9),2,Some(200),Some(300)));
            let sum:u64=row["exclusive_ns"].as_array().unwrap().iter().map(|n|n.as_u64().unwrap()).sum();
            assert_eq!(sum,row["bracket_union_ns"].as_u64().unwrap());
        }
        if let Ok(dir)=std::env::var("ALICE_TIMING_TEST_OUTPUT") {
            std::fs::write(std::path::Path::new(&dir).join("a7-synthetic-census.json"),serde_json::to_vec(&v).unwrap()).unwrap();
            STATE.with(|s| {let s=s.borrow();let mut bytes=Vec::new();write_csv(&s,&mut bytes).unwrap();
                std::fs::write(std::path::Path::new(&dir).join("a7-synthetic-census.csv"),bytes).unwrap();});
        }
        begin(false);
    }
    /// Inactive cost of one census span on this host: the gated path (no window ever
    /// opened in the process) and the thread-local path the schema-6 build always took.
    /// Prints only. Run alone (`--exact`) so no other test has armed the census first.
    #[test]
    fn a7_inactive_span_cost_host() {
        const N:u32=4_000_000;
        let run=|| {let start=Instant::now();
            for _ in 0..N {drop(std::hint::black_box(span(std::hint::black_box(Region::CameraFollow))));}
            start.elapsed().as_nanos() as f64/f64::from(N)};
        let gated=ARMED.load(Relaxed) != 0;
        let first=[run(),run(),run()];
        // Arm on another thread: this thread's ACTIVE stays false, so spans take the TLS check.
        std::thread::spawn(|| {begin(true);begin(false);}).join().unwrap();
        let second=[run(),run(),run()];
        println!("A7_INACTIVE_SPAN_NS gated_first={} first={first:?} tls_path={second:?}",!gated);
    }
    #[test]
    fn observer_cost_microbenchmark() {
        // Fixed workload and alternating rounds: includes 28 region brackets,
        // 200 nested API sweep calls, 24 exact-key lookups and frame bookkeeping.
        let mut results=Vec::new();
        for round in 0..8 {let enabled=matches!(round%4,1|2);let start=Instant::now();
            for _ in 0..1000 {begin(enabled);scene(1);
                for _ in 0..28 {std::hint::black_box(span(Region::Objects));}
                for _ in 0..100 {let _s=sweep();std::hint::black_box(sweep());}
                for _ in 0..24 {query(0,glam::Vec3::ZERO,glam::Vec3::ONE);}
            }results.push((enabled,start.elapsed().as_nanos() as f64/1000.));}
        begin(false);println!("CENSUS_MICROBENCH_NS_PER_FRAME {:?}",results);
        println!("CENSUS_FIXED_STORAGE_BYTES {}",std::mem::size_of::<State>());
    }
}
