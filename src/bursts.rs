//! One-shot client effects that no save owns: hit blood from the victim's TIKI
//! `bloodmodel` (AUDIT-04 #1), the `fx_splashsmall` crown on water entry and the
//! `fx_lookingglass` poof on a Looking Glass pickup (AUDIT-04 5e).
//!
//! The simulation reports a burst once; this module ages it and draws it from the
//! stock TIKI art. A restored save starts with no bursts, as a retail client does
//! after a load. Every list is fixed-size, so a fight can never grow it.
//!
//! Blood rules adapted from upstream LookingGlass PR #22 by periodicalpanda (its
//! `blood.rs`; PR claims, not re-read in our Ghidra project): one burst per victim
//! per 0.2 s, the spray entity removed after 0.45 s, no blood for fire, eyebeam,
//! gas or slime damage.
use crate::{assets::Assets, combat::DamageKind, environment::Atmosphere, particles::Attached};
use anyhow::Result;
use macroquad::prelude::*;

/// Vita builds draw fewer and shorter sprays (AUDIT-04 5c: about 26 sprites per
/// spray under `fx_max_layers 1`). Port budget, not retail.
const VITA: bool = cfg!(any(feature = "vita_renderer", target_os = "vita"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Blood,
    GreenBlood,
    Sparks,
    Splash,
    GlassPoof,
}
impl Kind {
    const ALL: [Self; 5] = [Self::Blood, Self::GreenBlood, Self::Sparks, Self::Splash, Self::GlassPoof];
    fn tiki(self) -> &'static str {
        match self {
            Self::Blood => "blood_spray",
            Self::GreenBlood => "blood_spray_green",
            Self::Sparks => "blood_spray_sparks",
            Self::Splash => "fx_splashsmall",
            Self::GlassPoof => "fx_lookingglass",
        }
    }
    fn blood(self) -> bool {
        matches!(self, Self::Blood | Self::GreenBlood | Self::Sparks)
    }
    /// Seconds the burst keeps emitting.
    fn emits(self) -> f32 {
        match self {
            // PR #22: the spray entity is removed 0.45 s after the hit.
            k if k.blood() => if VITA { 0.15 } else { 0.45 },
            _ => 0.,
        }
    }
    /// Seconds the slot stays live: emission plus the longest sprite life.
    fn life(self) -> f32 {
        match self {
            // `bloodspurt1` drips live 0.75 s.
            k if k.blood() => k.emits() + 0.75,
            // `splashrings` live 2.5 s; the crown and the drops end sooner.
            Self::Splash => 2.5,
            // `life 1.5 random`: up to 3 s.
            _ => 3.,
        }
    }
    /// Live bursts of this kind at once; a new one replaces the oldest.
    fn cap(self) -> usize {
        match self {
            k if k.blood() => if VITA { 4 } else { 16 },
            Self::Splash => 2,
            // 300 sprites each (AUDIT-04 5e).
            _ => if VITA { 1 } else { 2 },
        }
    }
}

/// `bloodmodel` of an actor TIKI: `blood_spray.tik` (57 stock actors, Alice
/// included), `blood_spray_green.tik` (4) or `blood_spray_sparks.tik` (2).
pub(crate) fn blood_model(tiki: &str) -> Option<Kind> {
    tiki.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next()? == "bloodmodel").then_some(())?;
        let model = words.next()?.trim_matches('"').to_ascii_lowercase();
        match model.rsplit('/').next()?.trim_end_matches(".tik") {
            "blood_spray" => Some(Kind::Blood),
            "blood_spray_green" => Some(Kind::GreenBlood),
            "blood_spray_sparks" => Some(Kind::Sparks),
            _ => None,
        }
    })
}

/// The `bloodmodel` of every stock TIKI that declares one, by model name.
/// Owners without parsed model data (encounters, level controllers, Pool,
/// school2, the Duchess) look their victims up here, as `targeting` does for
/// `reticlesize`. `blood_models_match_the_stock_tikis` checks the table.
const BLOOD_MODELS: [(&str, Kind); 64] = [
    ("alice", Kind::Blood),
    ("c_antlion", Kind::GreenBlood),
    ("c_antlion-underground", Kind::GreenBlood),
    ("c_armyant", Kind::GreenBlood),
    ("c_armyantcorp", Kind::GreenBlood),
    ("c_bloodrose", Kind::Blood),
    ("c_boojum", Kind::Blood),
    ("c_centipede", Kind::Blood),
    ("c_chess_bishop", Kind::Blood),
    ("c_chess_king", Kind::Blood),
    ("c_chess_knight", Kind::Blood),
    ("c_chess_pawn", Kind::Blood),
    ("c_chess_red_bishop", Kind::Blood),
    ("c_chess_red_king", Kind::Blood),
    ("c_chess_red_knight", Kind::Blood),
    ("c_chess_red_pawn", Kind::Blood),
    ("c_chess_red_rook", Kind::Blood),
    ("c_chess_rook", Kind::Blood),
    ("c_clockwork", Kind::Sparks),
    ("c_demon_king", Kind::Blood),
    ("c_demon_lesser", Kind::Blood),
    ("c_demon_normal", Kind::Blood),
    ("c_duchess", Kind::Blood),
    ("c_evilmushroom", Kind::Blood),
    ("c_fireimp", Kind::Blood),
    ("c_firesnark", Kind::Blood),
    ("c_fishfootman", Kind::Blood),
    ("c_frogfootman", Kind::Blood),
    ("c_jabberspawn", Kind::Blood),
    ("c_jabberspawn-asleep", Kind::Blood),
    ("c_jabberspawn-asleep2", Kind::Blood),
    ("c_jabberspawn-asleep3", Kind::Blood),
    ("c_jabberspawn2", Kind::Blood),
    ("c_jabberspawn3", Kind::Blood),
    ("c_jabberwock", Kind::Blood),
    ("c_ladybug", Kind::Sparks),
    ("c_madhatter", Kind::Blood),
    ("c_magmamen", Kind::Blood),
    ("c_phantasm", Kind::Blood),
    ("c_q2_body", Kind::Blood),
    ("c_q2_t01", Kind::Blood),
    ("c_q2_t02", Kind::Blood),
    ("c_q2_t03", Kind::Blood),
    ("c_q2_t04", Kind::Blood),
    ("c_queen1", Kind::Blood),
    ("c_snark", Kind::Blood),
    ("c_snark_biteonly", Kind::Blood),
    ("c_spider", Kind::Blood),
    ("c_spider_wall", Kind::Blood),
    ("c_torchgnome", Kind::Blood),
    ("c_torchgnome2", Kind::Blood),
    ("c_torchgnome3", Kind::Blood),
    ("c_torchgnome4", Kind::Blood),
    ("c_torchgnome5", Kind::Blood),
    ("c_torchgnome6", Kind::Blood),
    ("c_tweedle_dee", Kind::Blood),
    ("c_tweedle_dum", Kind::Blood),
    ("c_tweedle_mini_dee", Kind::Blood),
    ("c_tweedle_mini_dum", Kind::Blood),
    ("cardguard_club", Kind::Blood),
    ("cardguard_diamond", Kind::Blood),
    ("cardguard_heart", Kind::Blood),
    ("cardguard_spade", Kind::Blood),
    ("fx_duchess_cranium", Kind::Blood),];

/// The spray of a stock model (`c_boojum`, `models/c_boojum.tik`), if it bleeds.
pub(crate) fn spray_of(model: &str) -> Option<Kind> {
    let model = model.strip_prefix("models/").unwrap_or(model);
    let model = model.strip_suffix(".tik").unwrap_or(model);
    BLOOD_MODELS.iter().find(|(name, _)| name.eq_ignore_ascii_case(model)).map(|(_, kind)| *kind)
}

/// Whether a hit of this means draws blood. PR #22 lists fire, eyebeam, lava, gas,
/// slime, drowning, falling, lifedrain, radiation and sling as bloodless; the
/// port's means map to them as Fire/OnFire (fire), EyeStaff (eyebeam), Poison
/// (gas) and Acid (slime). Liquid, fall and drowning damage never reach a contact.
pub(crate) fn bleeds(kind: DamageKind) -> bool {
    !matches!(kind, DamageKind::Fire | DamageKind::OnFire | DamageKind::EyeStaff | DamageKind::Poison | DamageKind::Acid)
}

/// The spray for owner strikes on a live Alice, if any of the damage bleeds.
/// `player_hits` lists the typed strikes that can ignite her (fire means); the
/// rest of `damage` comes from claws, bites, blades and bolts.
pub(crate) fn alice_struck(alive: bool, at: Vec3, f: &crate::combat::Feedback) -> Option<Request> {
    let bloodless: f32 = f.player_hits.iter().filter(|h| !bleeds(h.kind)).map(|h| h.damage).sum();
    (alive && f.damage.is_finite() && f.damage - bloodless > 0.).then_some(Request::Blood {
        victim: crate::dice::ALICE as u64,
        spray: Kind::Blood,
        at,
        means: DamageKind::Other,
    })
}

const VICTIM_GAP: f32 = 0.2;
const SLOTS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Burst {
    kind: Kind,
    at: Vec3,
    age: f32,
    victim: Option<u64>,
    /// Names this burst to the draw, which keeps one emitter instance per serial.
    serial: u32,
}

/// The live bursts, oldest first, in fixed storage.
#[derive(Debug, Default)]
pub(crate) struct Bursts {
    live: Vec<Burst>,
    serial: u32,
}
impl Bursts {
    fn with_capacity() -> Self {
        Self { live: Vec::with_capacity(SLOTS), serial: 0 }
    }
    fn push(&mut self, mut burst: Burst) {
        self.serial = self.serial.wrapping_add(1);
        burst.serial = self.serial;
        let cap = burst.kind.cap();
        let same = |b: &&Burst| b.kind.blood() == burst.kind.blood() && (burst.kind.blood() || b.kind == burst.kind);
        if self.live.iter().filter(same).count() >= cap {
            let oldest = self.live.iter().position(|b| same(&b)).unwrap();
            self.live.remove(oldest);
        }
        if self.live.len() == SLOTS {
            self.live.remove(0);
        }
        self.live.push(burst);
    }
    /// A hit on a live victim. Returns whether a spray started.
    pub(crate) fn blood(&mut self, victim: u64, spray: Kind, at: Vec3, means: DamageKind) -> bool {
        if !spray.blood() || !at.is_finite() || !crate::combat::blood_enabled() || !bleeds(means) {
            return false;
        }
        if self.live.iter().any(|b| b.victim == Some(victim) && b.age < VICTIM_GAP) {
            return false;
        }
        self.push(Burst { kind: spray, at, age: 0., victim: Some(victim), serial: 0 });
        true
    }
    pub(crate) fn spawn(&mut self, kind: Kind, at: Vec3) {
        if at.is_finite() && !kind.blood() {
            self.push(Burst { kind, at, age: 0., victim: None, serial: 0 });
        }
    }
    pub(crate) fn advance(&mut self, dt: f32) {
        if !(dt > 0.) || !dt.is_finite() {
            return;
        }
        for b in &mut self.live {
            b.age += dt;
        }
        self.live.retain(|b| b.age < b.kind.life());
    }
    #[cfg(test)]
    fn count(&self, blood: bool) -> usize {
        self.live.iter().filter(|b| b.kind.blood() == blood).count()
    }
}

/// The `fx_splashsmall` crown: its `idle` clip runs `11 fadeout 0.5 0`, then
/// `last remove`.
struct Crown {
    prop: crate::weapons::Prop,
    frame_time: f32,
    frames: usize,
}
impl Crown {
    fn alpha(&self, age: f32) -> Option<f32> {
        crown_alpha(age, self.frame_time, self.frames)
    }
}
/// Crown opacity at `age`: full until frame 11, then a linear 0.5 s fade (an
/// assumed curve); `None` from the last frame on, where the TIKI removes it.
fn crown_alpha(age: f32, frame_time: f32, frames: usize) -> Option<f32> {
    let last = frame_time * frames.saturating_sub(1) as f32;
    let alpha = 1. - ((age - 11. * frame_time) / 0.5).clamp(0., 1.);
    (age < last && alpha > 0.).then_some(alpha)
}

struct Art {
    sprays: [Option<Attached>; 5],
    crown: Option<Crown>,
    /// A new burst rewinds a free instance of its kind. Optimized hit sprays
    /// reserve every instance up front; the other bursts are warmed on demand.
    instances: Vec<Instance>,
}
struct Instance {
    kind: Kind,
    /// The burst drawing with this instance; `None` when it is free.
    serial: Option<u32>,
    effect: Attached,
}

/// A burst the simulation asks for. The step may run on the sim worker, so it queues
/// requests in Alice's weapon visuals; the graphics owner drains them into `LIVE`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Request {
    /// A hit on a live victim (`victim` is its combat id).
    Blood { victim: u64, spray: Kind, at: Vec3, means: DamageKind },
    /// A splash or a poof.
    Spawn { kind: Kind, at: Vec3 },
}

/// Requests held between two drains; more in one step are dropped.
pub(crate) const PENDING: usize = 16;
/// Room blood never takes, so a splash or a poof in a busy fight frame still lands.
const RESERVED: usize = 4;

/// Queue a request, bounded by `PENDING`. Blood stops at `PENDING - RESERVED`
/// queued sprays; a splash or a poof may use the whole queue.
pub(crate) fn queue(pending: &mut Vec<Request>, request: Request) {
    let blood = |r: &Request| matches!(r, Request::Blood { .. });
    if pending.len() >= PENDING
        || blood(&request)
            && (!crate::config_input::hit_blood_spray()
                || pending.iter().filter(|r| blood(r)).count() >= PENDING - RESERVED)
    {
        return;
    }
    pending.push(request);
}

impl Bursts {
    fn apply(&mut self, request: Request) {
        match request {
            Request::Blood { victim, spray, at, means } => { self.blood(victim, spray, at, means); }
            Request::Spawn { kind, at } => self.spawn(kind, at),
        }
    }
}

thread_local! {
    static LIVE: std::cell::RefCell<Bursts> = std::cell::RefCell::new(Bursts::with_capacity());
    static ART: std::cell::RefCell<Option<Art>> = const { std::cell::RefCell::new(None) };
}

/// Drop every burst: a map change or a restore.
pub(crate) fn clear() {
    LIVE.with(|l| l.borrow_mut().live.clear());
}

fn clip_frame(assets: &mut Assets, name: &str, clip: &str) -> f32 {
    crate::weapons::read_model_clip(assets, name, Some(clip)).map_or(0.05, |(_, tan)| tan.frame_time)
}

/// Load the burst art with the scene art, once. A missing model leaves its bursts undrawn.
pub(crate) fn load_art(assets: &mut Assets) -> Result<()> {
    if ART.with(|art| art.borrow().is_some()) {
        return Ok(());
    }
    let specs = crate::texture::read_materials(assets)?;
    let mut sprays: [Option<Attached>; 5] = Default::default();
    let hit_blood_spray = crate::config_input::hit_blood_spray();
    for (slot, kind) in sprays.iter_mut().zip(Kind::ALL) {
        if kind.blood() && !hit_blood_spray { continue; }
        let loaded = match kind {
            Kind::Splash => {
                let frame = clip_frame(assets, kind.tiki(), "idle");
                Attached::load_clip_bursts(assets, kind.tiki(), Some("idle"), frame, &specs)
            }
            Kind::GlassPoof => {
                let frame = clip_frame(assets, kind.tiki(), "splash");
                Attached::load_clip_bursts(assets, kind.tiki(), Some("splash"), frame, &specs)
            }
            _ => Attached::load(assets, kind.tiki(), &specs),
        };
        *slot = loaded.unwrap_or_else(|e| {
            eprintln!("[lg/bursts] {} did not load: {e:#}; its bursts stay undrawn", kind.tiki());
            None
        });
    }
    let crown = crate::weapons::read_model_clip(assets, "fx_splashsmall", Some("idle"))
        .and_then(|(_, clip)| {
            let frames = clip.surfaces.iter().map(|s| s.frames.len()).max().unwrap_or(0);
            let prop = crate::weapons::Prop::load_animation(assets, "fx_splashsmall", "idle", &specs)?;
            Ok(Crown { prop, frame_time: clip.frame_time, frames })
        })
        .map_err(|e| eprintln!("[lg/bursts] fx_splashsmall crown did not load: {e:#}"))
        .ok();
    #[cfg(feature="vita_renderer")]
    let instances = {
        let mut instances = Vec::with_capacity(SLOTS);
        if crate::render::vita_renderer::config().hit_blood_optimize {
            for (kind, template) in Kind::ALL.into_iter().zip(&sprays) {
                if let Some(template) = template.as_ref().filter(|_| kind.blood()) {
                    instances.extend((0..kind.cap()).map(|_| Instance { kind, serial: None,
                        effect: template.fork_hit_spray(kind.emits(), kind.life()) }));
                }
            }
        }
        instances
    };
    #[cfg(not(feature="vita_renderer"))]
    let instances = Vec::with_capacity(SLOTS);
    ART.with(|art| *art.borrow_mut() = Some(Art { sprays, crown, instances }));
    Ok(())
}

/// Age the bursts by `dt` and start the drained requests. Runs once per viewer
/// frame on the graphics owner, wherever the frame drains Alice's visuals.
pub(crate) fn update(dt: f32, pending: &mut Vec<Request>) {
    LIVE.with(|live| {
        let mut live = live.borrow_mut();
        live.advance(dt);
        for request in pending.drain(..) {
            live.apply(request);
        }
    });
}

/// Draw the live bursts. Call it in the particle phase, beside Alice's attached
/// effects: during the actor gather `Attached::draw` returns before it emits.
pub(crate) fn draw(camera: Vec3, atmosphere: &Atmosphere) {
    LIVE.with(|live| {
        let live = live.borrow();
        ART.with(|art| {
            let mut art = art.borrow_mut();
            let Some(Art { sprays, crown, instances }) = art.as_mut() else { return };
            for i in instances.iter_mut() {
                if i.serial.is_some_and(|s| !live.live.iter().any(|b| b.serial == s)) {
                    i.serial = None;
                }
            }
            for b in &live.live {
                let pose = crate::skeletal::Transform { translation: b.at, rotation: Quat::IDENTITY };
                if b.kind == Kind::Splash {
                    if let Some(crown) = crown {
                        if let Some(alpha) = crown.alpha(b.age) {
                            let prop = &mut crown.prop;
                            crate::render_fx::with_skin_opacity(alpha, || prop.draw_frame(pose, 1., false, b.age, false));
                        }
                    }
                }
                let index = Kind::ALL.iter().position(|k| *k == b.kind).unwrap();
                let Some(template) = &sprays[index] else { continue };
                let slot = instances.iter().position(|i| i.serial == Some(b.serial)).unwrap_or_else(|| {
                    if let Some(free) = instances.iter().position(|i| i.serial.is_none() && i.kind == b.kind) {
                        instances[free].effect.restart();
                        instances[free].serial = Some(b.serial);
                        free
                    } else {
                        instances.push(Instance { kind: b.kind, serial: Some(b.serial), effect: template.fork_cached() });
                        instances.len() - 1
                    }
                });
                let emits = b.kind.emits();
                #[cfg(feature="vita_renderer")]
                let _blood = (b.kind.blood() && (crate::render::vita_renderer::config().hit_blood_optimize
                    || cfg!(all(feature="sim_maps_probe", not(target_os="vita"))))).then(crate::render_fx::blood_scope);
                instances[slot].effect.draw(
                    b.age,
                    1.,
                    |_, _| pose,
                    |_, t, on| on && (emits <= 0. || t < emits),
                    camera,
                    atmosphere,
                );
            }
        });
    });
}

/// Install test art: `template` for every spray kind, no crown.
#[cfg(test)]
fn test_art(template: &Attached) {
    let sprays = std::array::from_fn(|_| Some(template.fork()));
    ART.with(|art| *art.borrow_mut() = Some(Art { sprays, crown: None, instances: Vec::with_capacity(SLOTS) }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bloodmodel_lines_name_the_three_sprays() {
        assert_eq!(blood_model("init {\n server {\n  bloodmodel models/blood_spray.tik\n }\n}"), Some(Kind::Blood));
        assert_eq!(blood_model("\tbloodmodel blood_spray_green.tik"), Some(Kind::GreenBlood));
        assert_eq!(blood_model("bloodmodel \"models/Blood_Spray_Sparks.tik\""), Some(Kind::Sparks));
        assert_eq!(blood_model("// no blood\nclassname Actor"), None);
        assert_eq!(blood_model("bloodmodel fx_dummy.tik"), None);
    }

    #[test]
    fn sprays_are_gated_throttled_capped_and_expire() {
        let mut b = Bursts::with_capacity();
        // Bloodless means and a disabled `com_blood` start nothing.
        for means in [DamageKind::Fire, DamageKind::OnFire, DamageKind::EyeStaff, DamageKind::Poison, DamageKind::Acid] {
            assert!(!b.blood(1, Kind::Blood, Vec3::ZERO, means), "{means:?}");
        }
        assert!(!b.blood(1, Kind::Splash, Vec3::ZERO, DamageKind::Knife));
        assert!(b.blood(1, Kind::Blood, Vec3::ZERO, DamageKind::Knife));
        // One spray per victim per 0.2 s.
        assert!(!b.blood(1, Kind::Blood, Vec3::X, DamageKind::Cards));
        b.advance(0.19);
        assert!(!b.blood(1, Kind::Blood, Vec3::X, DamageKind::Cards));
        b.advance(0.02);
        assert!(b.blood(1, Kind::GreenBlood, Vec3::X, DamageKind::Cards));
        // The cap replaces the oldest spray.
        for victim in 2..40 {
            assert!(b.blood(victim, Kind::Sparks, Vec3::Y, DamageKind::Blunderbuss));
            assert!(b.count(true) <= Kind::Blood.cap());
        }
        assert_eq!(b.count(true), Kind::Blood.cap());
        // Splashes and poofs keep their own caps beside the sprays.
        for _ in 0..5 {
            b.spawn(Kind::Splash, Vec3::Z);
            b.spawn(Kind::GlassPoof, Vec3::Z);
        }
        assert_eq!(b.count(false), Kind::Splash.cap() + Kind::GlassPoof.cap());
        assert!(b.live.len() <= SLOTS);
        b.advance(Kind::Blood.life());
        assert_eq!(b.count(true), 0);
        b.advance(3.);
        assert!(b.live.is_empty());
        if VITA {
            assert_eq!((Kind::Blood.cap(), Kind::Blood.emits(), Kind::GlassPoof.cap()), (4, 0.15, 1));
        } else {
            assert_eq!((Kind::Blood.cap(), Kind::Blood.emits(), Kind::GlassPoof.cap()), (16, 0.45, 2));
        }
    }

    #[test]
    fn com_blood_off_stops_every_spray() {
        let mut b = Bursts::with_capacity();
        crate::combat::set_blood(false);
        let refused = !b.blood(7, Kind::Blood, Vec3::ZERO, DamageKind::Knife);
        crate::combat::set_blood(true);
        assert!(refused);
        assert!(b.blood(7, Kind::Blood, Vec3::ZERO, DamageKind::Knife));
    }

    #[test]
    #[cfg(feature = "vita_renderer")]
    fn hit_blood_spray_off_leaves_other_bursts_on() {
        let run = |enabled| {
            crate::render::vita_renderer::with_config(|c| c.hit_blood_spray = enabled, || {
                let mut pending = Vec::new();
                for (victim, spray) in [Kind::Blood, Kind::GreenBlood, Kind::Sparks].into_iter().enumerate() {
                    queue(&mut pending, Request::Blood { victim: victim as u64, spray, at: Vec3::ZERO, means: DamageKind::Knife });
                }
                for kind in [Kind::Splash, Kind::GlassPoof] {
                    queue(&mut pending, Request::Spawn { kind, at: Vec3::ZERO });
                }
                let mut live = Bursts::with_capacity();
                for request in pending { live.apply(request); }
                assert_eq!(live.count(true), if enabled { 3 } else { 0 });
                assert_eq!(live.count(false), 2);
            });
        };
        run(false);
        run(true);
    }

    #[test]
    fn queued_requests_are_bounded_and_start_on_the_owner_drain() {
        let mut pending = Vec::new();
        for i in 0..PENDING + 4 {
            queue(&mut pending, Request::Blood { victim: i as u64, spray: Kind::Blood, at: Vec3::ZERO, means: DamageKind::Knife });
        }
        assert_eq!(pending.len(), PENDING - RESERVED);
        // A full fight frame still takes a splash and a poof, up to the hard bound.
        for _ in 0..RESERVED + 2 {
            queue(&mut pending, Request::Spawn { kind: Kind::Splash, at: Vec3::Z });
        }
        assert_eq!(pending.len(), PENDING);
        assert_eq!(pending.iter().filter(|r| matches!(r, Request::Spawn { .. })).count(), RESERVED);
        pending.truncate(2);
        queue(&mut pending, Request::Spawn { kind: Kind::Splash, at: Vec3::Z });
        let mut b = Bursts::with_capacity();
        for request in pending.drain(..) {
            b.apply(request);
        }
        assert_eq!((b.count(true), b.count(false)), (2, 1));
    }

    /// H1: under the ship profile the actor gather swallows effect draws, so the
    /// bursts must draw after it, and the instances must be reused, not forked.
    #[cfg(feature = "vita_renderer")]
    #[test]
    fn ship_profile_registers_burst_quads_in_the_particle_phase() {
        use crate::character::skinning::overlap;
        use crate::render_fx::test_support as ts;
        let registered = |snapshot: ts::FrameSnapshot| {
            snapshot.puffs.len() + snapshot.groups.iter().map(|(_, passes)| passes.len()).sum::<usize>()
        };
        crate::render::vita_renderer::with_ship_profile(|| {
            overlap::startup(2, false);
            overlap::reset_publications();
            ts::clear();
            test_art(&crate::particles::tests::burst_fixture(2));
            clear();
            let mut pending = Vec::new();
            queue(&mut pending, Request::Blood { victim: 1, spray: Kind::Blood, at: Vec3::Z * 10., means: DamageKind::Knife });
            queue(&mut pending, Request::Spawn { kind: Kind::GlassPoof, at: Vec3::X * 40. });
            let camera = vec3(0., -60., 15.);
            let atmosphere = Atmosphere::default();
            for frame_index in 0..4 {
                ts::begin_direct(camera, Vec3::Y, 4.5, crate::render_fx::Appearance::default());
                crate::render_fx::retained::host_reset();
                let mut frame = overlap::Frame::begin();
                assert!(overlap::single_preparing(), "the ship profile publishes actors");
                update(1. / 60., &mut pending);
                draw(camera, &atmosphere);
                assert_eq!(registered(ts::snapshot()), 0, "a gather draw registers nothing");
                frame.dispatch();
                frame.collect();
                drop(frame);
                draw(camera, &atmosphere);
                assert!(registered(ts::snapshot()) > 0, "frame {frame_index}: no burst quad registered");
                ART.with(|art| {
                    let art = art.borrow();
                    let instances = &art.as_ref().unwrap().instances;
                    assert_eq!(instances.len(), 2, "one instance per live burst");
                    assert!(instances.iter().all(|i| crate::particles::tests::sampled_puffs(&i.effect) > 0));
                });
            }
            // A later burst of the same kind takes the freed instance and starts over.
            for _ in 0..120 {
                update(1. / 30., &mut pending);
            }
            queue(&mut pending, Request::Blood { victim: 2, spray: Kind::Blood, at: Vec3::Y * 20., means: DamageKind::Knife });
            update(1. / 60., &mut pending);
            ts::begin_direct(camera, Vec3::Y, 4.5, crate::render_fx::Appearance::default());
            draw(camera, &atmosphere);
            assert!(registered(ts::snapshot()) > 0);
            ART.with(|art| {
                let art = art.borrow();
                let instances = &art.as_ref().unwrap().instances;
                assert_eq!(instances.len(), 2, "the freed blood instance was reused");
                let blood = instances.iter().find(|i| i.kind == Kind::Blood).unwrap();
                assert!(blood.serial.is_some());
                let poof = instances.iter().find(|i| i.kind == Kind::GlassPoof).unwrap();
                assert!(poof.serial.is_none());
            });
            clear();
            ART.with(|art| *art.borrow_mut() = None);
        });
    }

    #[test]
    fn enemy_strikes_bleed_alice_unless_all_of_it_burns() {
        let mut f = crate::combat::Feedback::default();
        assert_eq!(alice_struck(true, Vec3::Z, &f), None);
        f.strike(crate::dice::ALICE, 12., Vec3::ZERO, DamageKind::Other);
        assert!(matches!(alice_struck(true, Vec3::Z, &f), Some(Request::Blood { spray: Kind::Blood, .. })));
        assert_eq!(alice_struck(false, Vec3::Z, &f), None, "a dead Alice does not bleed");
        let mut fire = crate::combat::Feedback::default();
        fire.strike(crate::dice::ALICE, 8., Vec3::ZERO, DamageKind::Fire);
        if !fire.player_hits.is_empty() {
            assert_eq!(alice_struck(true, Vec3::Z, &fire), None, "fire alone draws no blood");
        }
        fire.absorb(f);
        assert!(alice_struck(true, Vec3::Z, &fire).is_some());
    }

    #[test]
    fn splash_crown_fades_from_frame_eleven_and_stops_at_its_last_frame() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
        let (_, clip) = crate::weapons::read_model_clip(&mut assets, "fx_splashsmall", Some("idle")).unwrap();
        let frames = clip.surfaces.iter().map(|s| s.frames.len()).max().unwrap();
        let alpha = |age: f32| crown_alpha(age, clip.frame_time, frames);
        let crown_end = clip.frame_time * (frames - 1) as f32;
        assert_eq!(frames, 23);
        assert_eq!(alpha(0.), Some(1.));
        assert_eq!(alpha(10.5 * clip.frame_time), Some(1.));
        let mid = alpha(11. * clip.frame_time + 0.25).unwrap();
        assert!((mid - 0.5).abs() < 1e-4, "{mid}");
        assert_eq!(alpha(crown_end), None);
        assert!(crown_end < Kind::Splash.life());
    }

    #[test]
    fn spray_lookup_accepts_bare_and_tiki_paths() {
        assert_eq!(spray_of("cardguard_club"), Some(Kind::Blood));
        assert_eq!(spray_of("models/c_ladybug.tik"), Some(Kind::Sparks));
        assert_eq!(spray_of("c_armyantcorp.tik"), Some(Kind::GreenBlood));
        assert_eq!(spray_of("c_larva"), None);
        assert_eq!(spray_of("c_chess_queen"), None);
    }

    #[test]
    fn blood_models_match_the_stock_tikis() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
        let names: Vec<String> = assets.names()
            .filter(|n| n.to_ascii_lowercase().starts_with("models/") && n.to_ascii_lowercase().ends_with(".tik"))
            .map(str::to_owned)
            .collect();
        let mut found = Vec::new();
        for name in names {
            let text = String::from_utf8_lossy(&assets.read(&name).unwrap()).into_owned();
            if let Some(kind) = blood_model(&text) {
                let model = name.to_ascii_lowercase();
                found.push((model["models/".len()..model.len() - ".tik".len()].to_owned(), kind));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found.dedup();
        let mut table: Vec<(String, Kind)> = BLOOD_MODELS.iter().map(|(m, k)| (m.to_string(), *k)).collect();
        table.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(found, table);
    }

    #[test]
    fn stock_actor_tikis_declare_the_three_sprays() {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
        let mut counts = [0; 3];
        let names: Vec<String> = assets.names()
            .filter(|n| n.starts_with("models/") && n.ends_with(".tik"))
            .map(str::to_owned)
            .collect();
        for name in names {
            let text = String::from_utf8_lossy(&assets.read(&name).unwrap()).into_owned();
            match blood_model(&text) {
                Some(Kind::Blood) => counts[0] += 1,
                Some(Kind::GreenBlood) => counts[1] += 1,
                Some(Kind::Sparks) => counts[2] += 1,
                _ => {}
            }
        }
        assert!(counts.iter().all(|&c| c > 0), "{counts:?}");
        let alice = String::from_utf8_lossy(&assets.read("models/alice.tik").unwrap()).into_owned();
        assert_eq!(blood_model(&alice), Some(Kind::Blood));
        for kind in Kind::ALL {
            assets.read(&format!("models/{}.tik", kind.tiki())).unwrap();
        }
    }
}
