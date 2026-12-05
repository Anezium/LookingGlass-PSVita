//! Reviewed gameplay rules from the locally supplied gameplay DLL and item TIKs.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// Lava and slime share one native-frame damage deadline. Breath is separate.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct LiquidClock {
    step: u64,
    deadline: u64,
}
impl LiquidClock {
    pub(crate) fn damage(&mut self, immersion: crate::water::Immersion) -> f32 {
        use crate::water::Liquid;
        self.step = self.step.saturating_add(1);
        if self.step % 6 != 0 || self.step <= self.deadline || immersion.level == 0 {
            return 0.;
        }
        let (amount, steps) = match immersion.kind {
            Liquid::Lava => (10., 24),
            Liquid::Slime => (3., 48),
            _ => return 0.,
        };
        self.deadline = self.step.saturating_add(steps);
        amount * f32::from(immersion.level)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Difficulty {
    Easy,
    #[default]
    Normal,
    Hard,
    Nightmare,
}
impl Difficulty {
    pub const ALL: [Self; 4] = [Self::Easy, Self::Normal, Self::Hard, Self::Nightmare];
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "0" | "easy" => Ok(Self::Easy),
            "1" | "normal" | "medium" => Ok(Self::Normal),
            "2" | "hard" => Ok(Self::Hard),
            "3" | "nightmare" => Ok(Self::Nightmare),
            _ => anyhow::bail!("Choose Easy, Normal, Hard or Nightmare"),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Easy => "Easy",
            Self::Normal => "Normal",
            Self::Hard => "Hard",
            Self::Nightmare => "Nightmare",
        }
    }
    pub fn incoming(self) -> f32 {
        [0.75, 1., 1.4, 1.75][self as usize]
    }
    pub fn outgoing(self) -> f32 {
        [1.25, 1., 0.7, 0.55][self as usize]
    }
    pub fn duration(self, seconds: f32) -> f32 {
        if seconds == Kind::Rage.duration() {
            // Rage subtracts the truncated reduction, not a floored remainder.
            seconds - (seconds * [0., 0., 0.2, 0.4][self as usize]).trunc()
        } else {
            (seconds * [1., 1., 0.8, 0.6][self as usize]).floor()
        }
    }
    pub fn power_countdown(self, kind: Kind) -> f32 {
        if kind == Kind::Rage {
            [42., 42., 33., 25.][self as usize]
        } else {
            self.duration(kind.duration())
        }
    }
    /// Original inhibit bits; Hard and Nightmare share the hard spawn set.
    pub fn allows(self, flags: u32) -> bool {
        flags & (1 << [8, 9, 10, 10][self as usize]) == 0
    }
    pub fn regen(self) -> (f32, f32) {
        // The second value is the eligibility threshold, not the grant cap.
        match self {
            Self::Easy => (0.3, 100.),
            Self::Normal => (0.1, 10.),
            _ => (0., 0.),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Rage,
    Tea,
    Glass,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Rage => "Rage Box",
            Self::Tea => "Grasshopper Tea",
            Self::Glass => "Darkened Looking Glass",
        }
    }
    pub fn duration(self) -> f32 {
        match self {
            Self::Rage => 42.,
            Self::Tea => 26.,
            Self::Glass => 45.,
        }
    }
    pub fn model(self) -> &'static str {
        match self {
            Self::Rage => "w_ragebox",
            Self::Tea => "w_grasshopperteaitem",
            Self::Glass => "w_lookingglass",
        }
    }
    pub fn class(class: &str) -> Option<Self> {
        match class.to_ascii_lowercase().as_str() {
            "item_ragebox" => Some(Self::Rage),
            "item_grasshoppertea" => Some(Self::Tea),
            "item_darkenedlookingglass" => Some(Self::Glass),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub rage: f32,
    #[serde(default)]
    pub(crate) rage_cleanup: f64,
    #[serde(default)]
    pub(crate) rage_expiry: Option<f64>,
    #[serde(default)]
    pub(crate) stealth_pending: f64,
    #[serde(default)]
    pub(crate) glass_expiry: Option<f64>,
    pub tea: f32,
    pub stopped: f32,
    pub recharge: f32,
}
/// D21 Deadtime eligibility of one owner's deadlines and animation clock.
///
/// fgame `10066b40` handles `ignore_deadtime [flag]` with an inverted-sense
/// field: no argument or `0` keeps the entity out of the queue shift that
/// fgame `100927d0`-`10092934` applies when the Watch stops time. Every
/// authored use in the retail archives is one of those two forms. An owner
/// with no `ignore_deadtime` line is shifted: its deadlines wait for thaw.
/// The client `no_deadtime` emitter directive is a different clock and does
/// not decide gameplay eligibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deadtime {
    /// Deadlines and animation wait while time is stopped.
    Shifted,
    /// `ignore_deadtime` or `ignore_deadtime 0`: keeps running on real time.
    Exempt,
}
impl Deadtime {
    /// Policy from the argument of an `ignore_deadtime` line.
    #[cfg(test)]
    pub fn from_ignore_deadtime(argument: Option<&str>) -> Self {
        match argument.map(str::trim) {
            None | Some("") => Self::Exempt,
            Some(a) if a.parse::<f32>().is_ok_and(|v| v == 0.) => Self::Exempt,
            Some(_) => Self::Shifted,
        }
    }
    /// Seconds this owner advances in a frame of `real` seconds whose
    /// unfrozen portion is `world` (zero while stopped, the thawed tail on expiry).
    pub fn advance(self, real: f32, world: f32) -> f32 {
        match self {
            Self::Exempt => real,
            Self::Shifted => world.clamp(0., real.max(0.)),
        }
    }
    /// Whole-step owners: true when a step must wait while time is stopped.
    pub fn waits(self, stopped: bool) -> bool {
        self == Self::Shifted && stopped
    }
}

/// Live owners and their authored policy, checked against the retail TIKIs
/// by `deadtime_classes_follow_retail_ignore_deadtime_lines`.
#[cfg(test)]
pub(crate) const DEADTIME_CLASSES: &[(&str, &str, Deadtime)] = &[
    ("Alice and her burn", "models/alice.tik", Deadtime::Exempt),
    ("thrown knife", "models/prj_knife.tik", Deadtime::Exempt),
    ("playing card", "models/w_playingcard.tik", Deadtime::Exempt),
    ("card carrier", "models/prj_cardmirv.tik", Deadtime::Exempt),
    ("croquet ball", "models/croquetball.tik", Deadtime::Exempt),
    ("jacks", "models/prj_jacks.tik", Deadtime::Exempt),
    ("jack bomb fuse", "models/prj_jackbomb.tik", Deadtime::Exempt),
    ("thrown dice", "models/w_throwndice.tik", Deadtime::Exempt),
    ("Eyestaff comet", "models/prj_eyestaff_comet.tik", Deadtime::Exempt),
    ("Blunderbuss shot", "models/prj_blunderbuss.tik", Deadtime::Exempt),
    ("Hatter syringe", "models/prj_syringe.tik", Deadtime::Exempt),
    ("Hatter teacup", "models/prj_teacup.tik", Deadtime::Shifted),
    ("Demon Dice demon and its burn", "models/c_demon_normal.tik", Deadtime::Shifted),
];

/// World-owned events resume only after the actual Watch expiry inside
/// this frame. Player-owned callbacks can subdivide the same real-time slice.
pub(crate) struct WatchFrame {
    thaw: f32,
}
impl WatchFrame {
    pub(crate) fn new(real: f32, world: f32) -> Self {
        Self { thaw: real - world.clamp(0., real) }
    }
    pub(crate) fn world_between(&self, start: f32, end: f32) -> f32 {
        (end - self.thaw).max(0.) - (start - self.thaw).max(0.)
    }
}

impl State {
    pub fn validate(&self, invisible: f32) -> Result<()> {
        ensure!(
            (0.0..=42.).contains(&self.rage)
                && (0.0..=42.).contains(&self.rage_cleanup)
                && self.rage_expiry.is_none_or(|t| (0.0..=42.).contains(&t))
                && (0.0..=7.65).contains(&self.stealth_pending)
                && self.glass_expiry.is_none_or(|t| (0.0..=45.).contains(&t))
                && (0.0..=26.).contains(&self.tea)
                && (0.0..=20.).contains(&self.stopped)
                && (0.0..=360.).contains(&self.recharge)
                && self.stopped <= self.recharge
                && [self.rage, self.tea, invisible]
                    .iter()
                    .filter(|t| **t > 0.)
                    .count()
                    <= 1,
            "Invalid saved power-up or Watch timers"
        );
        Ok(())
    }
    pub fn update(&mut self, dt: f32) {
        let subtract = |remaining: f64| {
            let left = remaining - f64::from(dt);
            if left <= 0.000001 { 0. } else { left }
        };
        self.rage_cleanup = subtract(self.rage_cleanup);
        self.stealth_pending = subtract(self.stealth_pending);
        if let Some(t) = &mut self.rage_expiry {
            *t = subtract(*t);
            self.rage = *t as f32;
        } else {
            // Saves before the split carried only the live Rage timer.
            self.rage = (self.rage - dt).max(0.);
        }
        for t in [
            &mut self.tea,
            &mut self.stopped,
            &mut self.recharge,
        ] {
            *t = (*t - dt).max(0.);
        }
    }
    pub(crate) fn start_rage(&mut self, difficulty: Difficulty) {
        self.rage = difficulty.power_countdown(Kind::Rage);
        self.rage_expiry = Some(self.rage.into());
        self.rage_cleanup = difficulty.duration(Kind::Rage.duration()).into();
    }
    pub(crate) fn rage_visual_time(&self) -> f32 {
        if self.rage_expiry.is_some() {
            self.rage_cleanup as f32
        } else {
            self.rage
        }
    }
    pub(crate) fn start_glass(&mut self, time: f32) {
        self.glass_expiry = Some(time.into());
        self.stealth_pending = 153. / 20.;
    }
    pub(crate) fn update_glass(&mut self, visible_time: f32, dt: f32) -> f32 {
        if visible_time <= 0. {
            self.glass_expiry = None;
            self.stealth_pending = 0.;
            return 0.;
        }
        let Some(clock) = &mut self.glass_expiry else {
            return (visible_time - dt).max(0.);
        };
        *clock = (*clock - f64::from(dt)).max(0.);
        if *clock <= 0.000003 { 0. } else { *clock as f32 }
    }
    /// Advance only the unfrozen part of a frame, including the frame of expiry.
    pub fn world_dt(&self, dt: f32) -> f32 {
        (dt - self.stopped).max(0.)
    }
    pub fn clear_effects(&mut self) {
        self.rage = 0.;
        self.rage_cleanup = 0.;
        self.rage_expiry = None;
        self.stealth_pending = 0.;
        self.glass_expiry = None;
        self.tea = 0.;
        self.stopped = 0.;
    }
}

pub fn check(assets: &mut crate::assets::Assets) -> Result<()> {
    crate::beyond_check::check_rage(assets)?;
    use crate::inventory::{self, PickupKind};
    let catalog = inventory::Catalog::load(assets)?;
    ensure!(
        catalog.weapons[9].primary == 1.,
        "Original Watch cost changed"
    );
    let watch = String::from_utf8(assets.read("models/w_watch.tik")?)?;
    ensure!(
        watch
            .split_whitespace()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|w| w == ["cycletime", "360"]),
        "Watch recharge changed"
    );
    for (model, grade) in [
        ("cardguard_club", "small"),
        ("cardguard_diamond", "medium"),
        ("c_boojum", "large"),
        ("c_ladybug", "medium"),
        ("c_duchess", "super"),
    ] {
        let bytes = assets.read(&format!("models/{model}.tik"))?;
        let tokens = crate::bsp::tokens(&String::from_utf8_lossy(&bytes))?;
        ensure!(
            tokens
                .windows(2)
                .any(|w| w[0].eq_ignore_ascii_case("manatype") && w[1].eq_ignore_ascii_case(grade)),
            "Enemy essence definition changed: {model}"
        );
    }
    let mut counts = [0; 4];
    let mut power_counts = [0; 3];
    for name in assets.maps() {
        let mut map = crate::bsp::Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        for d in Difficulty::ALL {
            map.difficulty = d;
            let p = inventory::pickups(&map, &name, &catalog);
            counts[d as usize] += p.len();
            if d == Difficulty::Normal {
                for p in p {
                    if let PickupKind::Power(k) = p.kind {
                        power_counts[match k {
                            Kind::Rage => 0,
                            Kind::Tea => 1,
                            Kind::Glass => 2,
                        }] += 1;
                    }
                }
            }
        }
    }
    ensure!(
        power_counts.iter().all(|n| *n > 0),
        "Missing campaign power-ups"
    );
    for d in Difficulty::ALL {
        println!(
            "PASS {}: {} available pickups; damage in/out {}/{}",
            d.name(),
            counts[d as usize],
            d.incoming(),
            d.outgoing()
        );
    }
    println!("PASS Normal power-ups: {} Rage, {} Tea, {} Glass (plus school secret); Watch cost/recharge and all supported enemy reward tiers match archive",power_counts[0],power_counts[1],power_counts[2]);
    check_watch_world(assets)?;
    crate::loot::check_school_contacts(assets)?;
    Ok(())
}

fn check_watch_world(assets: &mut crate::assets::Assets) -> Result<()> {
    use crate::{bsp::Bsp, collision::World, inventory::Stats, movement::Player, school2::School2};
    use macroquad::prelude::*;
    let map = Bsp::parse(&assets.read("maps/skool2.bsp")?)?;
    let initial = School2::load(assets, &map)?;
    for fps in [30, 60, 144] {
        let mut school = initial.clone();
        school.boojums[0].active = true;
        let mut world = World::from_bsp(&map)?;
        world.set_dynamic(school.colliders().collect());
        let mut player = Player::new(vec3(-64., -3440., -24.));
        let mut stats = Stats::weapon_preview();
        stats.watch().unwrap();
        let before = serde_json::to_value(school.snapshot())?;
        for _ in 0..fps * 2 {
            let dt = 1. / fps as f32;
            let world_dt = stats.powers.world_dt(dt);
            school.advance(world_dt, &map, &mut world, &mut player, &[])?;
            let (_, feedback) = school.update(world_dt, &world, player.feet, false);
            ensure!(feedback.damage == 0., "Frozen enemy attacked Alice");
            stats.update(dt);
        }
        ensure!(
            before == serde_json::to_value(school.snapshot())?,
            "Watch advanced school movers or enemies at {fps} Hz"
        );
        // Damage remains possible during the stop; only the enemy's own clock is frozen.
        school.hit(crate::school2::ENEMY_BASE, 1000.);
        ensure!(
            school.boojums[0].health == 0.,
            "Frozen enemy could not be defeated"
        );
        let frozen = serde_json::to_value(school.snapshot())?;
        let saved = serde_json::to_vec(&stats)?;
        let mut restored: Stats = serde_json::from_slice(&saved)?;
        restored.update(20.);
        let resumed_dt = restored.powers.world_dt(0.1);
        school.advance(resumed_dt, &map, &mut world, &mut player, &[])?;
        school.update(resumed_dt, &world, player.feet, false);
        ensure!(
            frozen != serde_json::to_value(school.snapshot())? && resumed_dt == 0.1,
            "Watch failed to resume the school after reload/expiry"
        );
    }
    println!("PASS Watch freezes real school movers/enemies at 30/60/144 Hz, permits damage and resumes after saved expiry");
    Ok(())
}

/// Original item meshes share ordinary world depth and fog.
mod snapshot;
pub(crate) mod reaction;
pub(crate) use snapshot::{CollectionEvent, Input as PickupInput};

fn collection_models() -> impl Iterator<Item = &'static str> {
    ["p_h1", "p_h2", "p_m1", "p_m2"].into_iter()
        .chain(crate::loot_art::GRADES.iter().map(|grade| grade.model()))
}
#[cfg(all(test, target_os = "linux"))]
pub(crate) use snapshot::test_pickup_capture;
pub struct Art {
    snapshot_visit: crate::render_snapshot::RenderVisit,
    props: Vec<crate::weapons::Prop>,
    resources: Vec<crate::weapons::Prop>,
    material: crate::character::SkinMaterial,
    essence: crate::loot_art::Art,
    collection_fx: std::collections::BTreeMap<String, crate::pickup_effects::Effect>,
    collected: Vec<CollectionEvent>,
    next_effect: u64,
    effect_visit: String,
    effect_clock: f32,
}
impl Art {
    pub fn load(assets: &mut crate::assets::Assets) -> Result<Self> {
        let specs = crate::texture::read_materials(assets)?;
        let mut props = Vec::new();
        for model in [Kind::Rage.model(), Kind::Tea.model(), Kind::Glass.model()] {
            props.push(crate::weapons::Prop::load_animation(
                assets, model, "idle", &specs,
            )?);
        }
        Ok(Self {
            snapshot_visit:Default::default(),
            props,
            resources: ["p_h1", "p_h2", "p_m1", "p_m2"]
                .iter()
                .map(|name| crate::weapons::Prop::load_animation(assets, name, "idle", &specs))
                .collect::<Result<_>>()?,
            material: crate::character::skin_material()?,
            essence: crate::loot_art::Art::load(assets, &specs)?,
            collection_fx: collection_models()
                .map(|name| {
                    Ok((
                        name.into(),
                        crate::pickup_effects::Effect::load(assets, name, "pickup", &specs)?,
                    ))
                })
                .collect::<Result<_>>()?,
            collected: Vec::new(),
            next_effect: 0,
            effect_visit: String::new(),
            effect_clock: 0.,
        })
    }
    pub fn collected(&mut self, item: &crate::inventory::Pickup, clock: f32) {
        if self.collection_fx.contains_key(&item.model) {
            self.collected
                .push((item.model.clone(), item.origin, clock, self.next_effect));
            self.next_effect = self.next_effect.wrapping_add(1);
        }
    }
    pub fn clear_effects(&mut self) {
        self.snapshot_visit=Default::default();
        self.collected.clear();
        self.essence.clear_effects();
        for e in self.collection_fx.values() { e.clear(); }
    }
    pub fn draw(
        &mut self,
        items: &[crate::inventory::Pickup],
        stats: &crate::inventory::Stats,
        visit: &str,
        atmosphere: &crate::environment::Atmosphere,
        camera: macroquad::prelude::Vec3,
        clock: f32,
    ) {
        use macroquad::prelude::*;
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        let _profile = crate::frame_profile::span("pickup_prepare");
        let _objects = crate::frame_profile::object_totals();
        if self.effect_visit != visit || clock < self.effect_clock {
            self.essence.clear_effects();
            for e in self.collection_fx.values() { e.clear(); }
        }
        if self.effect_visit != visit {
            self.effect_visit.clear();
            self.effect_visit.push_str(visit);
        }
        self.effect_clock = clock;
        self.essence.begin_frame();
        for e in self.collection_fx.values() { e.begin_frame(); }
        self.material.atmosphere(atmosphere, camera);
        self.material.bind();
        let mut essences = Vec::new();
        for item in items {
            if stats.collected.contains(&item.id)
                || camera.distance_squared(item.origin) > 2500. * 2500.
            {
                continue;
            }
            let prop = match item.kind {
                crate::inventory::PickupKind::Power(kind) => {
                    &mut self.props[match kind {
                        Kind::Rage => 0,
                        Kind::Tea => 1,
                        Kind::Glass => 2,
                    }]
                }
                crate::inventory::PickupKind::Sanity | crate::inventory::PickupKind::Will => {
                    let Some(i) = ["p_h1", "p_h2", "p_m1", "p_m2"]
                        .iter()
                        .position(|name| *name == item.model)
                    else {
                        continue;
                    };
                    &mut self.resources[i]
                }
                crate::inventory::PickupKind::Essence => {
                    if let Some(grade) = crate::loot_art::GRADES
                        .iter()
                        .find(|g| g.model() == item.model)
                    {
                        essences.push((*grade, item.origin, format!("placed:{}", item.id)));
                    }
                    continue;
                }
                crate::inventory::PickupKind::Weapon(_) | crate::inventory::PickupKind::Recharge { .. } => continue,
            };
            let _mesh = crate::frame_profile::object_timer(crate::frame_profile::ObjectWork::MeshLayers);
            prop.draw_frame(
                crate::skeletal::Transform {
                    translation: item.origin,
                    rotation: Quat::IDENTITY,
                },
                1.,
                false,
                clock,
                true,
            );
        }
        if let Some(loot) = stats.loot.get(visit) {
            essences.extend(loot.drops.iter().map(|d| (d.grade, d.origin, format!("drop:{}", d.id))));
        }
        // Placed and dropped translucent items share both the material passes
        // and ordering, including when they overlap in the same view.
        essences.sort_by(|a, b| {
            camera
                .distance_squared(b.1)
                .total_cmp(&camera.distance_squared(a.1))
        });
        for (grade, origin, identity) in essences {
            self.essence.draw_item(&identity, grade, origin, atmosphere, camera, clock);
        }
        // These authored bursts live at most 3 seconds. Keep a short tail,
        // bounded even if many items are collected between rendered frames.
        self.collected
            .retain(|(_, _, start, _)| (0. ..=4.).contains(&(clock - start)));
        crate::render::depth_read_only(|| {
            for (model, origin, start, id) in &self.collected {
                self.collection_fx[model].draw(Some(&format!("collection:{id}")), clock - start, *origin, 0., camera, atmosphere);
            }
        });
        self.essence.end_frame();
        for e in self.collection_fx.values() { e.end_frame(); }
        gl_use_default_material();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ignore_deadtime_without_argument_or_zero_opts_out_of_the_shift() {
        for (argument, expected) in [
            (None, Deadtime::Exempt),
            (Some(""), Deadtime::Exempt),
            (Some("0"), Deadtime::Exempt),
            (Some(" 0.0 "), Deadtime::Exempt),
            (Some("1"), Deadtime::Shifted),
        ] {
            assert_eq!(Deadtime::from_ignore_deadtime(argument), expected, "{argument:?}");
        }
        // A frame of 0.1 s whose last 0.04 s is after thaw.
        assert_eq!(Deadtime::Exempt.advance(0.1, 0.04), 0.1);
        assert_eq!(Deadtime::Shifted.advance(0.1, 0.04), 0.04);
        assert_eq!(Deadtime::Shifted.advance(0.1, 0.), 0.);
        assert!(Deadtime::Shifted.waits(true) && !Deadtime::Exempt.waits(true));
        assert!(!Deadtime::Shifted.waits(false));
    }

    #[test]
    fn deadtime_classes_follow_retail_ignore_deadtime_lines() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        for (owner, tik, expected) in DEADTIME_CLASSES {
            let text = String::from_utf8_lossy(&assets.read(tik)?).into_owned();
            let authored = text.lines().find_map(|line| {
                let line = line.split("//").next().unwrap_or("").trim();
                let mut words = line.split_whitespace();
                (words.next() == Some("ignore_deadtime")).then(|| words.next().map(str::to_owned))
            });
            let policy = authored.map_or(Deadtime::Shifted, |a| Deadtime::from_ignore_deadtime(a.as_deref()));
            assert_eq!(policy, *expected, "{owner}: {tik}");
        }
        Ok(())
    }

    #[test]
    fn watch_thaws_at_the_tail_of_a_subdivided_frame() {
        let clock = super::WatchFrame::new(0.1, 0.02);
        assert_eq!(clock.world_between(0., 0.04), 0.);
        assert_eq!(clock.world_between(0.04, 0.07), 0.);
        assert!((clock.world_between(0.07, 0.1) - 0.02).abs() < 1e-6);
        assert!((clock.world_between(0.09, 0.1) - 0.01).abs() < 1e-6);
    }

    use super::*;
    #[test]
    fn power_exclusivity_damage_expiry_death_and_resume() {
        use crate::inventory::{PickupKind, Stats};
        for d in Difficulty::ALL {
            for kind in [Kind::Rage, Kind::Tea, Kind::Glass] {
                let mut s = Stats::for_level("skool1", None);
                s.difficulty = d;
                assert!(s.powerup(kind));
                assert!(!s.powerup(kind));
                assert!(!s.powerup(Kind::Glass));
                s.select(0);
                assert!(
                    (s.attack_damage(20.)
                        - 20. * d.outgoing() * if kind == Kind::Rage { 4. } else { 1. })
                    .abs()
                        < 0.001
                );
                s.apply(PickupKind::Weapon(2), 100.);
                assert!(
                    (s.attack_damage(20.)
                        - 20. * d.outgoing() * if kind == Kind::Rage { 3. } else { 1. })
                    .abs()
                        < 0.001
                );
                s.damage(10.);
                assert!((s.sanity() - (100. - 10. * d.incoming())).abs() < 0.001);
                s.update(d.power_countdown(kind) - 0.25);
                let mut restored: Stats =
                    serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
                restored.validate_save().unwrap();
                let before = serde_json::to_value(&restored).unwrap();
                restored.update(0.);
                assert_eq!(before, serde_json::to_value(&restored).unwrap());
                restored.update(0.3);
                assert!(restored.active_power().is_none());
                assert!(restored.powerup(kind));
                restored.damage(10000.);
                assert!(restored.active_power().is_none());
            }
        }
    }
    #[test]
    fn watch_cost_repetition_recharge_pause_and_difficulty_saved() {
        use crate::inventory::{PickupKind, Stats};
        for d in Difficulty::ALL {
            let mut s = Stats::for_level("skool1", None);
            s.difficulty = d;
            assert!(s.watch().is_err());
            s.apply(PickupKind::Weapon(9), 100.);
            assert!(s.watch().is_ok());
            assert_eq!(s.will(), 99.);
            for _ in 0..100 {
                assert!(s.watch().is_err());
            }
            assert_eq!(s.will(), 99.);
            s.update(19.75);
            let mut r: Stats = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(r.difficulty, d);
            r.update(0.);
            assert_eq!(r.powers.stopped, 0.25);
            r.update(0.5);
            assert_eq!(r.powers.stopped, 0.);
            assert!(r.watch().is_err());
            r.restore(); // Retry cancels effects; it must not recharge the Watch.
            assert!(r.watch().is_err());
            r.update(339.75);
            assert!(r.watch().is_ok());
        }
        let mut s = Stats::weapon_preview();
        s.spend_will(100.);
        assert!(s.watch().is_err());
        assert_eq!(s.powers.recharge, 0.);
    }
    #[test]
    fn will_recovery_has_original_difficulty_caps() {
        use crate::inventory::Stats;
        for d in Difficulty::ALL {
            let mut s = Stats::for_level("skool1", None);
            s.difficulty = d;
            s.spend_will(100.);
            s.update(2.);
            assert!((s.will() - [0.6, 0.2, 0., 0.][d as usize]).abs() < 0.001);
            s.update(48.);
            assert!((s.will() - [15., 5., 0., 0.][d as usize]).abs() < 0.001);
            s.update(1000.);
            assert!((s.will() - [100., 10., 0., 0.][d as usize]).abs() < 0.0001);
        }
    }
    #[test]
    fn rage_damage_and_visual_deadlines_diverge_on_high_skill() {
        use crate::inventory::Stats;
        for (difficulty, duration) in [(Difficulty::Hard, 33.), (Difficulty::Nightmare, 25.)] {
            let mut s = Stats::default();
            s.difficulty = difficulty;
            assert!(s.powerup(Kind::Rage));
            for _ in 0..(duration * 120.) as usize - 1 {
                s.update(1. / 120.);
            }
            assert!(s.attack_damage(10.) > 10.);
            assert!(s.powers.rage_visual_time() > 1.);
            s = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
            s.update(1. / 120.);
            assert_eq!(s.attack_damage(10.), 10. * difficulty.outgoing());
            assert!((s.powers.rage_visual_time() - 1.).abs() < 0.00001);
            s.update(1.);
            assert_eq!(s.powers.rage_visual_time(), 0.);
        }
    }
    #[test]
    fn glass_sight_suppression_starts_on_frame_153_and_ends_on_deadline() {
        use crate::inventory::Stats;
        for difficulty in Difficulty::ALL {
            let mut s = Stats::default();
            s.difficulty = difficulty;
            assert!(s.powerup(Kind::Glass));
            assert!(s.invisible > 0. && !s.ignores_alice());
            s.update(7.6);
            s = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
            assert!(!s.ignores_alice());
            s.update(0.05);
            assert!(s.ignores_alice());
            s.update(difficulty.duration(45.) - 7.65);
            assert!(!s.ignores_alice());
            assert_eq!(s.invisible, 0.);
        }
    }
    #[test]
    fn lava_and_slime_use_one_strict_native_frame_deadline() {
        use crate::water::{Immersion, Liquid};
        let lava = Immersion { level: 2, kind: Liquid::Lava };
        let slime = Immersion { level: 3, kind: Liquid::Slime };
        let mut clock = LiquidClock::default();
        for _ in 0..5 { assert_eq!(clock.damage(lava), 0.); }
        assert_eq!(clock.damage(lava), 20.);
        for _ in 0..6 { assert_eq!(clock.damage(Immersion::default()), 0.); }
        for _ in 0..23 { assert_eq!(clock.damage(slime), 0.); }
        assert_eq!(clock.damage(slime), 9.);
        clock = serde_json::from_value(serde_json::to_value(&clock).unwrap()).unwrap();
        for _ in 0..53 { assert_eq!(clock.damage(lava), 0.); }
        assert_eq!(clock.damage(lava), 20.);
    }
    #[test]
    fn tea_does_not_change_the_deep_water_cap() {
        use crate::{collision::{Collider, Liquid, World}, movement::{Controls, Player}};
        use macroquad::prelude::*;
        let mut world = World::fixture(&[]);
        world.set_dynamic_liquids(vec![Liquid {
            contents: 32,
            volume: Collider::box_bounds(Vec3::splat(-1000.), Vec3::splat(1000.)),
        }]);
        let mut ordinary = Player::new(Vec3::ZERO);
        let mut powered = ordinary.clone();
        powered.tea = true;
        for _ in 0..90 {
            let input = Controls { swim: Vec3::X, ..Default::default() };
            ordinary.tick(&world, input);
            powered.tick(&world, input);
        }
        assert_eq!(ordinary.immersion.level, 3);
        assert_eq!(ordinary.velocity, powered.velocity);
        assert!((powered.velocity.x - 200.).abs() < 1e-5);
    }
    #[test]
    fn tea_changes_actual_jump_and_speed_and_remains_collision_safe() {
        use crate::{
            collision::World,
            movement::{Controls, Player},
        };
        use macroquad::prelude::*;
        let world = World::fixture(&[(vec3(-2000., -2000., -100.), vec3(2000., 2000., 0.))]);
        let mut ordinary = Player::new(vec3(0., 0., 0.1));
        let mut tea = ordinary.clone();
        tea.tea = true;
        for _ in 0..120 {
            ordinary.tick(
                &world,
                Controls {
                    wish: Vec2::X,
                    ..Default::default()
                },
            );
            tea.tick(
                &world,
                Controls {
                    wish: Vec2::X,
                    ..Default::default()
                },
            );
        }
        assert!((tea.velocity.x / ordinary.velocity.x - 2.).abs() < 0.001);
        ordinary.tick(
            &world,
            Controls {
                jump: true,
                ..Default::default()
            },
        );
        tea.tick(
            &world,
            Controls {
                jump: true,
                ..Default::default()
            },
        );
        assert!(tea.velocity.z > ordinary.velocity.z * 1.49);
        for _ in 0..120 {
            tea.tick(&world, Controls::default());
            assert!(world.body_clear(tea.feet));
        }
    }
    #[test]
    fn recovered_difficulty_rules() {
        for (i, d) in Difficulty::ALL.into_iter().enumerate() {
            assert_eq!(d.duration(42.), [42., 42., 34., 26.][i]);
            assert_eq!(d.duration(26.), [26., 26., 20., 15.][i]);
            assert_eq!(d.duration(45.), [45., 45., 36., 27.][i]);
            assert!(!d.allows(1 << [8, 9, 10, 10][i]));
            assert!(d.allows(64)); // Activation flags are independent.
        }
    }
    #[test]
    fn watch_frame_of_expiry_and_saved_validation() {
        let mut s = State {
            stopped: 0.01,
            recharge: 341.,
            ..Default::default()
        };
        assert!((s.world_dt(0.02) - 0.01).abs() < 0.0001);
        s.update(0.02);
        assert_eq!(s.stopped, 0.);
        s.recharge = f32::NAN;
        assert!(s.validate(0.).is_err());
    }
}
