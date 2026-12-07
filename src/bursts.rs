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
            // The crown's 23 frames, then the 1.0 s drops.
            Self::Splash => 2.2,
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

/// Whether a hit of this means draws blood. PR #22 lists fire, eyebeam, lava, gas,
/// slime, drowning, falling, lifedrain, radiation and sling as bloodless; the
/// port's means map to them as Fire/OnFire (fire), EyeStaff (eyebeam), Poison
/// (gas) and Acid (slime). Liquid, fall and drowning damage never reach a contact.
pub(crate) fn bleeds(kind: DamageKind) -> bool {
    !matches!(kind, DamageKind::Fire | DamageKind::OnFire | DamageKind::EyeStaff | DamageKind::Poison | DamageKind::Acid)
}

const VICTIM_GAP: f32 = 0.2;
const SLOTS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Burst {
    kind: Kind,
    at: Vec3,
    age: f32,
    victim: Option<u64>,
}

/// The live bursts, oldest first, in fixed storage.
#[derive(Debug, Default)]
pub(crate) struct Bursts {
    live: Vec<Burst>,
}
impl Bursts {
    fn with_capacity() -> Self {
        Self { live: Vec::with_capacity(SLOTS) }
    }
    fn push(&mut self, burst: Burst) {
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
        self.push(Burst { kind: spray, at, age: 0., victim: Some(victim) });
        true
    }
    pub(crate) fn spawn(&mut self, kind: Kind, at: Vec3) {
        if at.is_finite() && !kind.blood() {
            self.push(Burst { kind, at, age: 0., victim: None });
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

struct Art {
    sprays: [Option<Attached>; 5],
    crown: Option<crate::weapons::Prop>,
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

/// Queue a request, bounded by `PENDING`.
pub(crate) fn queue(pending: &mut Vec<Request>, request: Request) {
    if pending.len() < PENDING {
        pending.push(request);
    }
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
    for (slot, kind) in sprays.iter_mut().zip(Kind::ALL) {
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
    let crown = crate::weapons::Prop::load_animation(assets, "fx_splashsmall", "idle", &specs)
        .map_err(|e| eprintln!("[lg/bursts] fx_splashsmall crown did not load: {e:#}"))
        .ok();
    ART.with(|art| *art.borrow_mut() = Some(Art { sprays, crown }));
    Ok(())
}

/// One viewer frame on the graphics owner: age the bursts by `dt`, start the drained
/// requests and, when the world draws, draw them.
pub(crate) fn frame(dt: f32, pending: &mut Vec<Request>, camera: Vec3, atmosphere: &Atmosphere, draw: bool) {
    LIVE.with(|live| {
        let mut live = live.borrow_mut();
        live.advance(dt);
        for request in pending.drain(..) {
            live.apply(request);
        }
        if !draw || live.live.is_empty() {
            return;
        }
        ART.with(|art| {
            let mut art = art.borrow_mut();
            let Some(art) = art.as_mut() else { return };
            for b in &live.live {
                let pose = crate::skeletal::Transform { translation: b.at, rotation: Quat::IDENTITY };
                if b.kind == Kind::Splash {
                    if let Some(crown) = &mut art.crown {
                        crown.draw_frame(pose, 1., false, b.age, false);
                    }
                }
                let index = Kind::ALL.iter().position(|k| *k == b.kind).unwrap();
                let Some(template) = &art.sprays[index] else { continue };
                let emits = b.kind.emits();
                let mut p = template.fork();
                p.draw(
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
    fn queued_requests_are_bounded_and_start_on_the_owner_drain() {
        let mut pending = Vec::new();
        for i in 0..PENDING + 4 {
            queue(&mut pending, Request::Blood { victim: i as u64, spray: Kind::Blood, at: Vec3::ZERO, means: DamageKind::Knife });
        }
        assert_eq!(pending.len(), PENDING);
        pending.truncate(2);
        queue(&mut pending, Request::Spawn { kind: Kind::Splash, at: Vec3::Z });
        let mut b = Bursts::with_capacity();
        for request in pending.drain(..) {
            b.apply(request);
        }
        assert_eq!((b.count(true), b.count(false)), (2, 1));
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
