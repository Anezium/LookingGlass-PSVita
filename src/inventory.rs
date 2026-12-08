//! Player resources and a narrow, data-driven inventory/pickup layer.
use crate::{
    assets::Assets,
    bsp::{tokens, Bsp},
    collision::World,
};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use std::collections::BTreeSet;

use crate::powerups::reaction::{FireMeans, FireSource, Ignition, PainState, Receiver};
use crate::water::{Immersion, Liquid};

pub const WEAPONS: [(&str, &str); 10] = [
    ("knife", "Vorpal Blade"),
    ("cards", "Cards"),
    ("mallet", "Croquet Mallet"),
    ("jackbomb", "Jackbomb"),
    ("icewand", "Ice Wand"),
    ("jacks", "Jacks"),
    ("demondice", "Demon Dice"),
    ("eyestaff", "Jabberwock's Eye Staff"),
    ("blunderbuss", "Blunderbuss"),
    ("watch", "Deadtime Watch"),
];
pub const MAX_CHEAT_HEALTH: f32 = 1_000_000.;
pub struct Weapon {
    pub primary: f32,
    pub alternate: Option<f32>,
}
pub struct Catalog {
    pub weapons: Vec<Weapon>,
    pub amounts: Vec<(String, f32)>,
}

/// Read command lines inside init/server, ignoring comments, macros and client scripts.
pub(crate) fn server_commands(text: &str) -> Result<Vec<Vec<String>>> {
    let t = tokens(text)?;
    let Some(init) = t.iter().position(|s| s.eq_ignore_ascii_case("init")) else {
        return Ok(Vec::new());
    };
    let mut depth = 0;
    let mut server = false;
    let mut result = Vec::new();
    let mut i = init + 1;
    while i < t.len() {
        match t[i].as_str() {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                if depth == 1 {
                    server = false;
                }
            }
            _ if depth == 1 && t[i].eq_ignore_ascii_case("server") => server = true,
            _ if depth == 2 && server => {
                let alternate = t[i].eq_ignore_ascii_case("alternate");
                let key = i + usize::from(alternate);
                if t.get(key).is_some_and(|s| {
                    ["ammorequired", "amount", "manatype"].contains(&s.to_ascii_lowercase().as_str())
                }) {
                    let value = t.get(key + 1).context("Truncated item command")?;
                    result.push(vec![
                        if alternate {
                            "alternate".into()
                        } else {
                            "primary".into()
                        },
                        t[key].to_ascii_lowercase(),
                        value.clone(),
                    ]);
                    i = key + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(result)
}
impl Catalog {
    pub fn load(assets: &mut Assets) -> Result<Self> {
        let mut weapons = Vec::new();
        for (id, _) in WEAPONS {
            let bytes = assets.read(&format!("models/w_{id}.tik"))?;
            let commands = server_commands(&String::from_utf8_lossy(&bytes))?;
            let mut primary = None;
            let mut alternate = None;
            for c in commands {
                if c[1] == "ammorequired" {
                    let v: f32 = c[2].parse()?;
                    ensure!(
                        v.is_finite() && (0.0..=100.).contains(&v),
                        "Invalid Will requirement"
                    );
                    if c[0] == "alternate" {
                        alternate = Some(v);
                    } else {
                        primary = Some(v);
                    }
                }
            }
            weapons.push(Weapon {
                primary: primary.context("Missing weapon Will cost")?,
                alternate,
            });
        }
        let mut amounts = Vec::new();
        for model in [
            "p_h1",
            "p_h2",
            "p_m1",
            "p_m2",
            "w_me_small",
            "w_me_medium",
            "w_me_large",
            "w_me_super",
        ] {
            let bytes = assets.read(&format!("models/{model}.tik"))?;
            let commands = server_commands(&String::from_utf8_lossy(&bytes))?;
            let c = commands
                .iter()
                .find(|c| c[1] == "amount")
                .context("Missing pickup amount")?;
            let amount: f32 = c[2].parse()?;
            ensure!(
                amount.is_finite() && (0.0..=100.).contains(&amount),
                "Invalid pickup amount"
            );
            amounts.push((model.to_owned(), amount));
        }
        Ok(Self { weapons, amounts })
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Stats {
    /// Recomputed by the current visit before movement; never carried in a save.
    #[serde(skip)]
    pub minimum_sanity: f32,
    #[serde(default)]
    pub difficulty: crate::powerups::Difficulty,
    #[serde(default)]
    pub powers: crate::powerups::State,
    #[serde(default)]
    pub loot: std::collections::BTreeMap<String, crate::loot::Loot>,
    #[serde(default)]
    pub turtle_air: bool,
    #[serde(default)]
    pub staff_component: bool,
    #[serde(default)]
    pub scripted_immunity: f32,
    #[serde(default)]
    pub(crate) pain: PainState,
    #[serde(default)]
    ignition: Ignition,
    #[serde(skip)]
    damage_context: (f32, bool, Liquid),
    #[serde(skip)]
    pub(crate) drug_fade: crate::drug_fade::State,
    pub god: bool,
    #[serde(default)]
    pub notarget: bool,
    pub invisible: f32,
    sanity: f32,
    will: f32,
    owned: [u8; 10],
    selected: usize,
    /// Legacy save field. Original Will recovery has no post-attack delay.
    regen_delay: f32,
    #[serde(default)]
    recovery_clock: f64,
    #[serde(default)]
    recovery_map: String,
    #[serde(default)]
    field_clock: f64,
    #[serde(default)]
    recharge_fields: std::collections::BTreeMap<String, ManaRecharge>,
    /// Runtime equipment at contact time, independent of the requested slot.
    #[serde(skip)]
    held_weapon: Option<usize>,
    pub collected: BTreeSet<String>,
    pub school_items: crate::school2_quest::Items,
}
impl Default for Stats {
    fn default() -> Self {
        // Minimal school/test baseline; game entry uses for_level's campaign profile.
        Self {
            minimum_sanity: 0.,
            difficulty: Default::default(),
            powers: Default::default(),
            loot: Default::default(),
            turtle_air: false,
            staff_component: false,
            scripted_immunity: 0.,
            pain: Default::default(),
            ignition: Default::default(),
            damage_context: Default::default(),
            drug_fade: Default::default(),
            god: false,
            notarget: false,
            invisible: 0.,
            sanity: 100.,
            will: 100.,
            owned: [1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            selected: 0,
            regen_delay: 0.,
            recovery_clock: 0.,
            recovery_map: String::new(),
            field_clock: 0.,
            recharge_fields: Default::default(),
            held_weapon: None,
            collected: BTreeSet::new(),
            school_items: Default::default(),
        }
    }
}
impl Stats {
    /// HUD-only owned value; avoid copying the campaign's collected/loot trees.
    /// Those trees are used by pickup rendering, never by draw/draw_inventory.
    pub(crate) fn hud_input(&self) -> Self {
        Self {
            minimum_sanity: self.minimum_sanity, difficulty: self.difficulty,
            powers: self.powers.clone(), loot: Default::default(),
            turtle_air: self.turtle_air, staff_component: self.staff_component,
            scripted_immunity: self.scripted_immunity, god: self.god,
            pain: Default::default(), ignition: Default::default(), damage_context: Default::default(),
            drug_fade: Default::default(),
            notarget: self.notarget, invisible: self.invisible,
            sanity: self.sanity, will: self.will, owned: self.owned,
            selected: self.selected, regen_delay: self.regen_delay,
            recovery_clock: 0., recovery_map: String::new(), held_weapon: None,
            field_clock: 0., recharge_fields: Default::default(),
            collected: Default::default(), school_items: self.school_items.clone(),
        }
    }

    pub fn validate_save(&self) -> Result<()> {
        ensure!((0. ..=2.).contains(&self.scripted_immunity), "Invalid scripted protection");
        self.powers.validate(self.invisible)?;
        ensure!(self.pain.valid() && self.ignition.valid(), "Invalid saved damage reaction");
        ensure!(self.recovery_clock.is_finite() && self.recovery_clock >= 0.
            && self.recovery_map.len() <= 128, "Invalid saved recovery clock");
        ensure!(self.field_clock.is_finite() && self.field_clock >= 0.
            && self.recharge_fields.len() <= 4096
            && self.recharge_fields.iter().all(|(id, field)| id.len() <= 128
                && (0.0..=100.).contains(&field.remaining)
                && (0.0..=self.field_clock + 0.2).contains(&field.next)),
            "Invalid saved Mana Recharge Field");
        ensure!(self.loot.len() <= 72, "Too many saved drop visits");
        for (visit, loot) in &self.loot {
            ensure!(visit.len() <= 128, "Invalid drop visit");
            loot.validate()?;
        }
        ensure!(
            (0.0..=MAX_CHEAT_HEALTH).contains(&self.sanity) && (0.0..=100.).contains(&self.will),
            "Invalid saved resources"
        );
        ensure!(
            (0.0..=45.).contains(&self.invisible) && (0.0..=2.).contains(&self.regen_delay),
            "Invalid saved resource timers"
        );
        ensure!(
            self.selected < 10
                && (self.owned[self.selected] > 0
                    || (self.selected == 0 && self.owned.iter().all(|&n| n == 0))),
            "Invalid saved weapon selection"
        );
        ensure!(
            self.owned
                .iter()
                .enumerate()
                .all(|(i, n)| *n <= if i == 6 { 3 } else { 1 }),
            "Invalid saved inventory"
        );
        ensure!(
            self.collected.len() <= 10000 && self.collected.iter().all(|s| s.len() <= 128),
            "Invalid saved pickups"
        );
        Ok(())
    }
    pub fn for_level(map: &str, entry: Option<&str>) -> Self {
        Self {
            turtle_air: crate::campaign::after_temple(map, entry),
            school_items: crate::school2_quest::Items {
                potion: map == "skool1" && entry == Some("skool1_start2"),
                star: map == "skool1" && entry == Some("skool1_start2"),
                ..Default::default()
            },
            owned: crate::campaign::loadout(map, entry).unwrap_or([1, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            ..Self::default()
        }
    }
    /// What entering a map grants on its own authority, whether or not the campaign baseline
    /// loadout is filled in (a strict chain skips only the baseline).
    pub fn arrival_grants(&mut self, map: &str) {
        // The original temple entry grants the breathing shell flag. It persists
        // with inventory, including when returning to earlier maps.
        if map == "utemple" {
            self.turtle_air = true;
        }
    }
    /// Real exits keep earned items, selection, resources and pickup history.
    /// Fill missing earlier milestones without counting a Dice pickup twice.
    pub fn ensure_level_weapons(&mut self, map: &str, entry: Option<&str>) {
        self.arrival_grants(map);
        if let Some(baseline) = crate::campaign::loadout(map, entry) {
            for (owned, minimum) in self.owned.iter_mut().zip(baseline) {
                *owned = (*owned).max(minimum);
            }
        }
    }
    pub fn weapon_summary(&self) -> String {
        if self.equipped().is_none() {
            return "Unarmed".into();
        }
        WEAPONS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.owned[*i] > 0)
            .map(|(i, (_, name))| {
                if i == 6 {
                    format!("{name} x{}", self.owned[i])
                } else {
                    (*name).into()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
    pub fn sanity(&self) -> f32 {
        self.sanity
    }
    pub fn will(&self) -> f32 {
        self.will
    }
    pub fn selected(&self) -> usize {
        self.selected
    }
    /// Keep the saved slot compatible while allowing the opening unarmed state.
    pub fn equipped(&self) -> Option<usize> {
        (self.copies(self.selected) > 0).then_some(self.selected)
    }
    pub(crate) fn aim_weapon(&self) -> Option<usize> {
        self.held_weapon.map_or_else(|| self.equipped(), |slot| (slot < WEAPONS.len()).then_some(slot))
    }

    pub fn copies(&self, i: usize) -> u8 {
        self.owned.get(i).copied().unwrap_or(0)
    }
    pub fn alive(&self) -> bool {
        self.sanity > 0.
    }
    pub fn select(&mut self, i: usize) -> bool {
        if self.alive() && self.copies(i) > 0 {
            self.selected = i;
            true
        } else {
            false
        }
    }
    pub fn cycle(&mut self, direction: i32) {
        for n in 1..=10 {
            let i = (self.selected as i32 + direction.signum() * n).rem_euclid(10) as usize;
            if self.select(i) {
                break;
            }
        }
    }
    pub(crate) fn damage_context(&mut self, yaw: f32, immersion: Immersion, feet_liquid: i32) {
        self.damage_context = (yaw, immersion.level > 0, Liquid::from_contents(feet_liquid));
    }

    pub(crate) fn liquid_damage(&mut self, amount: f32, liquid: Liquid) {
        self.receive_damage(amount, Vec3::ZERO, (liquid == Liquid::Lava)
            .then_some((FireMeans::Lava, FireSource::World)));
    }

    pub(crate) fn weapon_damage(&mut self, hit: crate::combat::Hit) {
        let source = if hit.kind.is_demon() { FireSource::Demon } else { FireSource::Alice };
        if self.receive_damage(hit.damage, hit.knockback, FireMeans::from_hit(hit.kind).map(|means| (means, source)))
            && hit.kind == crate::combat::DamageKind::Poison
        {
            self.drug_fade.trigger();
        }
    }

    pub(crate) fn pain_locks_movement(&self) -> bool {
        self.pain.current.is_some_and(|p| p.full_body && p.elapsed > 0.)
    }

    pub fn damage(&mut self, amount: f32) {
        self.receive_damage(amount, Vec3::ZERO, None);
    }

    /// Enemy feedback may ignite before the aggregate debit. Positive poison
    /// contacts start the presentation only if Alice took damage and survived.
    pub(crate) fn feedback_damage(&mut self, f: &crate::combat::Feedback) {
        for hit in &f.player_hits {
            if let Some(means) = FireMeans::from_hit(hit.kind) {
                let source = if hit.kind.is_demon() { FireSource::Demon } else { FireSource::Enemy };
                self.try_ignite(hit.damage, means, source);
            }
        }
        if self.receive_damage(f.damage, Vec3::ZERO, None)
            && f.player_hits.iter().any(|hit| hit.kind == crate::combat::DamageKind::Poison)
        {
            self.drug_fade.trigger();
        }
    }

    /// D23: the catch-fire gate runs before god, scripted protection and the
    /// health debit. Only a living receiver and a positive amount reach it.
    fn try_ignite(&mut self, amount: f32, means: FireMeans, source: FireSource) {
        if self.alive() && amount.is_finite() && amount > 0. {
            self.ignition.try_start(Receiver::Player, crate::combat::blood_enabled(), means, source);
        }
    }

    fn receive_damage(&mut self, amount: f32, incoming: Vec3, fire: Option<(FireMeans, FireSource)>) -> bool {
        if let Some((means, source)) = fire {
            self.try_ignite(amount, means, source);
        }
        let survived_debit = self.debit_damage(amount);
        if survived_debit && !self.ignition.burning() {
            let (yaw, wet, _) = self.damage_context;
            self.pain.request(amount * self.difficulty.incoming(), wet, yaw, incoming);
        }
        survived_debit
    }

    fn debit_damage(&mut self, amount: f32) -> bool {
        // Host oracle fixture only; the console build has no such branch.
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        if crate::sim_maps::probe::jabberwock_fire() { return false; }
        if self.god || !self.alive() || self.scripted_immunity != 0. || !amount.is_finite() || amount <= 0. {
            return false;
        }
        let before = self.sanity;
        self.sanity = (before - amount * self.difficulty.incoming()).max(self.minimum_sanity.clamp(0., before.min(100.)));
        if !self.alive() {
            self.powers.clear_effects();
            self.invisible = 0.;
            self.pain.clear();
            self.ignition.clear();
            self.drug_fade.clear();
        } else if self.sanity < before {
            self.pain.mark_damage();
            return true;
        }
        false
    }

    pub fn set_health(&mut self, value: f32) -> Result<()> {
        ensure!(
            (0. ..=MAX_CHEAT_HEALTH).contains(&value),
            "Health must be between 0 and {MAX_CHEAT_HEALTH}"
        );
        self.sanity = value;
        if !self.alive() {
            self.powers.clear_effects();
            self.invisible = 0.;
            self.pain.clear();
            self.ignition.clear();
            self.drug_fade.clear();
        }
        Ok(())
    }
    /// Wuss grants inventory without triggering a pickup's starting-ammo refill.
    pub fn grant_weapons(&mut self) {
        let unarmed = self.equipped().is_none();
        self.owned = [1; 10];
        self.owned[6] = 3;
        if unarmed {
            self.selected = 0;
        }
    }
    pub fn ignores_alice(&self) -> bool {
        self.notarget || (self.invisible > 0. && self.powers.stealth_pending == 0.)
    }
    pub fn fall(&mut self, speed: f32) -> f32 {
        // Route callers pass the dry-equivalent landing speed.
        use crate::movement::FallEvent;
        let event = if speed > 0. {
            FallEvent::from_score(0.0001 * (speed * speed))
        } else {
            FallEvent::None
        };
        self.fall_event(event)
    }
    pub(crate) fn fall_event(&mut self, event: crate::movement::FallEvent) -> f32 {
        use crate::movement::FallEvent::*;
        let amount = match event {
            None | Soft => return 0.,
            Light => 5.,
            Hard => 20.,
            Severe => 1000.,
        };
        let before = self.sanity;
        self.damage(amount);
        before - self.sanity
    }
    /// Debit an accepted gameplay action, never selection, a busy click or an unsupported attack.
    pub fn spend_will(&mut self, cost: f32) -> bool {
        if !self.alive() || !cost.is_finite() || cost < 0. {
            return false;
        }
        if self.god {
            return true;
        }
        if cost > self.will {
            return false;
        }
        self.will = (self.will - cost).max(0.);
        self.regen_delay = 0.;
        true
    }
    pub fn update(&mut self, dt: f32) {
        if !self.alive() || !dt.is_finite() || dt <= 0. {
            return;
        }
        self.scripted_immunity = (self.scripted_immunity - dt).max(0.);
        self.pain.tick(dt);
        for burn in self.ignition.advance(dt, self.damage_context.2, Receiver::Player) {
            let damage = if burn.source == FireSource::Alice { burn.damage * self.difficulty.outgoing() } else { burn.damage };
            self.debit_damage(damage);
        }
        if !self.alive() { return; }
        self.invisible = self.powers.update_glass(self.invisible, dt);
        self.powers.update(dt);
        self.regen_delay = 0.;
        // Use the visit's server clock rather than elapsed time after a cast.
        // The small tolerance absorbs f32 timestep rounding at exact seconds.
        let before = (self.recovery_clock + 0.000001).floor();
        self.recovery_clock += f64::from(dt);
        self.field_clock += f64::from(dt);
        let ticks = ((self.recovery_clock + 0.000001).floor() - before) as usize;
        let (grant, threshold) = self.difficulty.regen();
        for _ in 0..ticks.min(334) {
            if self.will >= threshold {
                break;
            }
            self.will = (self.will + grant).min(100.);
        }
    }
    pub(crate) fn update_for_visit(&mut self, dt: f32, visit: &str) {
        if self.recovery_map != visit {
            self.recovery_clock = 0.;
            self.recovery_map.clear();
            self.recovery_map.push_str(visit);
        }
        self.update(dt);
    }
    fn touch_recharge_field(&mut self, id: &str) {
        use crate::powerups::Difficulty::*;
        if self.god || !self.alive() {
            return;
        }
        let field = self.recharge_fields.entry(id.into()).or_insert(ManaRecharge {
            remaining: match self.difficulty {
                Easy | Normal => 100.,
                Hard | Nightmare => 50.,
            },
            next: 0.,
        });
        if self.field_clock + 0.000001 < field.next {
            return;
        }
        let grant = if self.difficulty == Easy { 5. } else { field.remaining.min(5.) };
        if self.difficulty != Easy {
            field.remaining -= grant;
        }
        self.will = (self.will + grant).min(100.);
        field.next = self.field_clock + 0.2;
    }
    pub fn restore(&mut self) {
        self.drug_fade.clear();
        self.pain.clear();
        self.ignition.clear();
        self.invisible = 0.;
        self.powers.clear_effects();
        self.sanity = 100.;
        self.will = 100.;
        self.regen_delay = 0.;
    }
    /// Scripted full_stats restores resources without removing timed powers.
    pub fn full_stats(&mut self) {
        self.sanity = 100.;
        self.will = 100.;
        self.regen_delay = 0.;
    }
    pub fn essence(&mut self, amount: f32) {
        if self.alive() && amount.is_finite() && amount > 0. {
            self.sanity = self.sanity.max((self.sanity + amount).min(100.));
            self.will = (self.will + amount).min(100.);
        }
    }
    pub fn active_power(&self) -> Option<(crate::powerups::Kind, f32)> {
        use crate::powerups::Kind;
        [
            (Kind::Rage, self.powers.rage),
            (Kind::Tea, self.powers.tea),
            (Kind::Glass, self.invisible),
        ]
        .into_iter()
        .find(|(_, t)| *t > 0.)
    }
    pub fn powerup(&mut self, kind: crate::powerups::Kind) -> bool {
        if !self.alive() || self.active_power().is_some() {
            return false;
        }
        let t = self.difficulty.power_countdown(kind);
        match kind {
            crate::powerups::Kind::Rage => self.powers.start_rage(self.difficulty),
            crate::powerups::Kind::Tea => self.powers.tea = t,
            crate::powerups::Kind::Glass => {
                self.invisible = t;
                self.powers.start_glass(t);
            }
        }
        true
    }
    pub fn watch(&mut self) -> std::result::Result<(), &'static str> {
        if !self.alive() || self.copies(9) == 0 {
            return Err("Pocket Watch unavailable");
        }
        if self.powers.recharge > 0. {
            return Err("Pocket Watch is recharging");
        }
        if !self.spend_will(1.) {
            return Err("Not enough Will");
        }
        self.powers.stopped = 20.;
        self.powers.recharge = 360.;
        Ok(())
    }
    pub(crate) fn hold_weapon(&mut self, weapon: usize) {
        self.held_weapon = Some(weapon);
    }
    pub(crate) fn weapon_hit_amount(&self, hit: crate::combat::Hit) -> f32 {
        if hit.kind.is_demon() { hit.damage } else { self.attack_damage(hit.damage) }
    }
    pub(crate) fn kick_player(&self, player: &mut crate::movement::Player, hit: crate::combat::Hit) {
        if player.uses_retail_motion() {
            // The movement bridge expects authored K, not a velocity already
            // divided by Alice's mass and weighted for self-damage.
            player.apply_authored_damage_kick(hit.knockback, !hit.kind.is_demon(), 0);
        } else {
            player.knockback(self.weapon_hit_impulse(hit));
        }
    }

    pub(crate) fn weapon_hit_impulse(&self, hit: crate::combat::Hit) -> Vec3 {
        let mass_scale = 500. / 200.;
        hit.knockback * mass_scale * if hit.kind.is_demon() { 1. } else { 0.25 }
    }
    pub fn attack_damage(&self, base: f32) -> f32 {
        let rage = if self.powers.rage > 0. {
            match self.held_weapon.unwrap_or(self.selected) {
                0 => 4.,
                2 => 3.,
                _ => 2.,
            }
        } else {
            1.
        };
        base * self.difficulty.outgoing() * rage
    }
    pub fn prepare_player(&self, player: &mut crate::movement::Player) {
        player.tea = self.powers.tea > 0.;
        player.breath.shell = self.turtle_air;
    }
    pub fn preview() -> Self {
        let mut s = Self {
            owned: [1; 10],
            ..Self::default()
        };
        s.damage(36.);
        s.spend_will(62.);
        s.select(1);
        s
    }
    pub fn weapon_preview() -> Self {
        Self {
            owned: [1; 10],
            ..Self::default()
        }
    }
    pub fn apply(&mut self, kind: PickupKind, amount: f32) -> bool {
        if !self.alive() || !amount.is_finite() || amount < 0. {
            return false;
        }
        let before = (self.sanity, self.will, self.owned);
        match kind {
            PickupKind::Power(kind) => return self.powerup(kind),
            PickupKind::Sanity => self.sanity = self.sanity.max((self.sanity + amount).min(100.)),
            PickupKind::Will => self.will = (self.will + amount).min(100.),
            PickupKind::Essence => {
                self.sanity = self.sanity.max((self.sanity + amount).min(100.));
                self.will = (self.will + amount).min(100.);
            }
            PickupKind::Weapon(i) if i < 10 => {
                let new = self.owned[i] == 0;
                self.owned[i] = (self.owned[i] + 1).min(if i == 6 { 3 } else { 1 });
                self.will = 100.;
                if new {
                    self.selected = i;
                }
            }
            _ => return false,
        }
        before != (self.sanity, self.will, self.owned)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ManaRecharge {
    remaining: f32,
    next: f64,
}

#[derive(Clone, Copy, Debug)]
pub enum PickupKind {
    Sanity,
    Will,
    Essence,
    Weapon(usize),
    Power(crate::powerups::Kind),
    Recharge { half: Vec3 },
}
#[derive(Clone)]
pub struct Pickup {
    pub id: String,
    pub model: String,
    pub origin: Vec3,
    pub kind: PickupKind,
    pub amount: f32,
}
pub fn weapon_pickup_index(class: &str) -> Option<usize> {
    let class = class.to_ascii_lowercase();
    let id = class.strip_prefix("item_weaponpickup_")?;
    // The map classname and the weapon definition use different Watch names.
    let id = if id == "deadtimewatch" { "watch" } else { id };
    WEAPONS.iter().position(|(name, _)| *name == id)
}
impl Pickup {
    pub fn name(&self) -> &str {
        match self.kind {
            PickupKind::Power(kind) => kind.name(),
            PickupKind::Sanity => "Sanity shard",
            PickupKind::Will => "Vial of Will",
            PickupKind::Essence => "Meta-essence",
            PickupKind::Weapon(i) => WEAPONS[i].1,
            PickupKind::Recharge { .. } => "Mana Recharge Field",
        }
    }
}
pub fn pickups_for_visit(
    map: &Bsp,
    name: &str,
    entry: Option<&str>,
    catalog: &Catalog,
) -> Vec<Pickup> {
    pickups(map, name, catalog)
        .into_iter()
        .filter(|p| {
            if name == "wforest" && entry != Some("wforest_start2") && p.id == "wforest:73" {
                return false;
            }
            if name != "skool1" {
                return true;
            }
            let Some(e) =
                p.id.rsplit(':')
                    .next()
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| map.entities.get(i))
            else {
                return false;
            };
            let target = e.get("targetname").map(String::as_str).unwrap_or("");
            if entry == Some("skool1_start2") {
                target != "mallet_skool1"
            } else {
                target != "mana_skool1"
            }
        })
        .collect()
}
pub fn pickups(map: &Bsp, name: &str, catalog: &Catalog) -> Vec<Pickup> {
    map.entities
        .iter()
        .enumerate()
        .filter_map(|(index, e)| {
            let flags = e
                .get("spawnflags")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            if !map.difficulty.allows(flags) || flags & 64 != 0 {
                return None;
            }
            let class = e.get("classname")?.to_ascii_lowercase();
            if class == "trigger_mana_recharge" {
                let model = e.get("model")?;
                let brush = map.models.get(model.strip_prefix('*')?.parse::<usize>().ok()?)?;
                let origin = e.get("origin").and_then(|s| {
                    let mut xyz = s.split_whitespace().map(str::parse::<f32>);
                    let point = vec3(xyz.next()?.ok()?, xyz.next()?.ok()?, xyz.next()?.ok()?);
                    (xyz.next().is_none() && point.is_finite()).then_some(point)
                }).unwrap_or(Vec3::ZERO);
                return Some(Pickup {
                    id: format!("{name}:{index}"),
                    model: model.clone(),
                    origin: origin + (brush.min + brush.max) * 0.5,
                    kind: PickupKind::Recharge { half: (brush.max - brush.min) * 0.5 },
                    amount: 5.,
                });
            }
            // This reviewed spawner is activated by fortress2's initial setup.
            // Keep its BSP identity; other delayed spawners need their own gates.
            let rage_spawn = name == "fortress2"
                && class == "func_spawn"
                && e.get("targetname").is_some_and(|n| n == "spawn_ragebox")
                && e.get("modelname").is_some_and(|n| n == "w_ragebox.tik");
            // School's secret shelf owns its own gated Glass and story reward.
            if name == "skool1" && class == "item_darkenedlookingglass" {
                return None;
            }
            let kind = if rage_spawn {
                PickupKind::Power(crate::powerups::Kind::Rage)
            } else if let Some(kind) = crate::powerups::Kind::class(&class) {
                PickupKind::Power(kind)
            } else if class.starts_with("item_weaponpickup_") {
                PickupKind::Weapon(weapon_pickup_index(&class)?)
            } else if class.starts_with("item_health_") {
                PickupKind::Sanity
            } else if class.starts_with("item_mana_") {
                PickupKind::Will
            } else if class.starts_with("item_metaessence_")
                || class.starts_with("item_metaessense-")
            {
                PickupKind::Essence
            } else {
                return None;
            };
            let xyz = e
                .get("origin")?
                .split_whitespace()
                .map(str::parse::<f32>)
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok()?;
            if xyz.len() != 3 {
                return None;
            }
            let origin = vec3(xyz[0], xyz[1], xyz[2]);
            if !origin.is_finite() {
                return None;
            }
            let model = e
                .get(if rage_spawn { "modelname" } else { "model" })?
                .trim_start_matches("models/")
                .trim_end_matches(".tik");
            let amount = if matches!(kind, PickupKind::Weapon(_) | PickupKind::Power(_)) {
                100.
            } else {
                catalog.amounts.iter().find(|(m, _)| m == model)?.1
            };
            Some(Pickup {
                id: format!("{name}:{index}"),
                model: model.to_owned(),
                origin,
                kind,
                amount,
            })
        })
        .collect()
}
pub fn collect(stats: &mut Stats, items: &[Pickup], feet: Vec3, world: &World) -> Vec<String> {
    collect_with(stats, items, feet, world, |_| {})
}
/// Presentation is notified only after a successful grant, never by save restore.
pub fn collect_with(
    stats: &mut Stats,
    items: &[Pickup],
    feet: Vec3,
    world: &World,
    mut collected: impl FnMut(&Pickup),
) -> Vec<String> {
    let mut messages = Vec::new();
    for p in items {
        if let PickupKind::Recharge { half } = p.kind {
            let body = crate::collision::PLAYER_HALF;
            if (feet + Vec3::Z * body.z - p.origin).abs().cmple(half + body).all() {
                stats.touch_recharge_field(&p.id);
            }
            continue;
        }
        if stats.collected.contains(&p.id) || !touches_pickup(feet, p.origin, world, p.kind) {
            continue;
        }
        let changed = stats.apply(p.kind, p.amount);
        // Story pickups must also work in old saves that already granted the toy.
        // The opening Blade used to be granted early; the Jackbomb starts its boss.
        if changed
            || (stats.alive()
                && ((p.id.starts_with("potears3:") && matches!(p.kind, PickupKind::Weapon(3)))
                    || (p.id.starts_with("gvillage:") && matches!(p.kind, PickupKind::Weapon(0)))))
        {
            stats.collected.insert(p.id.clone());
            collected(p);
            messages.push(format!("Collected {}", p.name()));
        }
    }
    messages
}

fn touches_pickup(feet: Vec3, origin: Vec3, world: &World, kind: PickupKind) -> bool {
    // The original item box is (-16,-16,0)..(16,16,64). Test it against
    // Alice's body, including the corners, rather than a smaller centre radius.
    let reach = crate::collision::PLAYER_HALF.truncate() + Vec2::splat(16.);
    let low = feet.z.max(origin.z);
    let high = (feet.z + crate::collision::PLAYER_HALF.z * 2.).min(origin.z + 64.);
    if (feet - origin).truncate().abs().cmpgt(reach).any() || low > high {
        return false;
    }
    if matches!(kind, PickupKind::Essence) {
        return true;
    }
    // Trace through the overlapping part of both boxes. Fixed-height endpoints
    // could put the item end inside a step even while Alice touched its top.
    // Multiple heights permit contact above low cover, never through a wall.
    [0.5, 0.1, 0.9].into_iter().any(|t| {
        let z = low + (high - low) * t;
        let hit = world.sweep(
            Vec3::new(feet.x, feet.y, z),
            Vec3::new(origin.x, origin.y, z),
            Vec3::ZERO,
        );
        !hit.start_solid && hit.fraction == 1.
    })
}

/// A contact notice is transient UI state, never part of a save or item grant.
#[derive(Default)]
pub struct PickupFeedback {
    full: Option<&'static str>,
}
impl PickupFeedback {
    pub fn update(
        &mut self,
        stats: &Stats,
        items: &[Pickup],
        visit: &str,
        feet: Vec3,
        world: &World,
    ) -> Option<&'static str> {
        let placed = items
            .iter()
            .filter(|p| !stats.collected.contains(&p.id))
            .map(|p| (p.kind, p.origin));
        let drops = stats
            .loot
            .get(visit)
            .into_iter()
            .flat_map(|loot| &loot.drops)
            .map(|drop| (PickupKind::Essence, drop.origin));
        let full = placed.chain(drops).find_map(|(kind, origin)| {
            let message = match kind {
                PickupKind::Sanity if stats.sanity() >= 100. => "Sanity full",
                PickupKind::Will if stats.will() >= 100. => "Will full",
                PickupKind::Essence if stats.sanity() >= 100. && stats.will() >= 100. => {
                    "Sanity and Will full"
                }
                _ => return None,
            };
            touches_pickup(feet, origin, world, kind).then_some(message)
        });
        let notice = full.filter(|_| self.full != full);
        self.full = full;
        notice
    }
}

pub fn check(assets: &mut Assets) -> Result<()> {
    let c = Catalog::load(assets)?;
    for (i, w) in c.weapons.iter().enumerate() {
        println!(
            "{}: base Will {}, alternate {:?}",
            WEAPONS[i].1, w.primary, w.alternate
        );
    }
    let mut count = 0;
    for name in assets.maps() {
        let mut map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        let n = pickups(&map, &name, &c).len();
        count += n;
        println!("{name}: {n} supported static pickups");
        for difficulty in crate::powerups::Difficulty::ALL {
            map.difficulty = difficulty;
            let items = pickups(&map, &name, &c);
            for (id, entity) in map.entities.iter().enumerate() {
                let class = entity.get("classname").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                if !class.starts_with("item_") { continue; }
                let flags = entity.get("spawnflags").and_then(|s| s.parse().ok()).unwrap_or(0);
                let owned = name == "skool1" && class == "item_darkenedlookingglass";
                let expected = difficulty.allows(flags) && flags & 64 == 0 && !owned;
                ensure!(items.iter().any(|p| p.id == format!("{name}:{id}")) == expected,
                    "Unaccounted item {name}:{id} {class} on {}", difficulty.name());
            }
        }
    }
    let mut stats = Stats::default();
    stats.damage(40.);
    ensure!(stats.spend_will(30.), "Will debit failed");
    ensure!(
        stats.apply(PickupKind::Essence, 25.) && stats.sanity() == 85. && stats.will() == 95.,
        "Resource restore failed"
    );
    println!("PASS: 10 weapon definitions, 8 pickup definitions, {count} supported placed pickups; resource transitions passed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collection_feedback_follows_real_grant_and_never_save_load() {
        let item = Pickup { id: "fixture:0".into(), model: "p_h1".into(),
            origin: Vec3::ZERO, kind: PickupKind::Sanity, amount: 15. };
        let items = [item];
        let open = World::fixture(&[]);
        let wall = World::fixture(&[(vec3(8., -100., -100.), vec3(12., 100., 100.))]);
        let mut stats = Stats::default();
        let mut events = Vec::new();
        collect_with(&mut stats, &items, Vec3::ZERO, &open, |p| events.push(p.id.clone()));
        assert!(events.is_empty());
        stats.damage(50.);
        collect_with(&mut stats, &items, Vec3::X * 20., &wall, |p| events.push(p.id.clone()));
        assert!(events.is_empty());
        collect_with(&mut stats, &items, Vec3::ZERO, &open, |p| events.push(p.id.clone()));
        assert_eq!(events, ["fixture:0"]);
        let mut restored: Stats = serde_json::from_slice(&serde_json::to_vec(&stats).unwrap()).unwrap();
        collect_with(&mut restored, &items, Vec3::ZERO, &open, |p| events.push(p.id.clone()));
        assert_eq!(events.len(), 1);
        assert_eq!(restored.sanity(), stats.sanity());
    }
    #[test]
    fn scripted_minimum_preserves_a_slide_without_healing_or_protecting_later_combat() {
        let mut s=Stats::default();s.minimum_sanity=30.;
        s.damage(1000.);assert_eq!(s.sanity(),30.);
        s.set_health(12.).unwrap();s.damage(1000.);assert_eq!(s.sanity(),12.);
        s.minimum_sanity=0.;s.damage(1000.);assert!(!s.alive());
        s.minimum_sanity=30.;s.damage(1.);assert!(!s.alive());
        let restored:Stats=serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(restored.minimum_sanity,0.);
    }
    #[test]
    fn full_pickup_notice_requires_contact_and_does_not_repeat_or_consume() {
        let mut stats = Stats::default();
        let world = World::fixture(&[]);
        let items = [Pickup {
            id: "essence".into(),
            model: "w_me_small".into(),
            origin: Vec3::ZERO,
            kind: PickupKind::Essence,
            amount: 15.,
        }];
        let mut feedback = PickupFeedback::default();
        assert_eq!(
            feedback.update(&stats, &items, "test", Vec3::X * 100., &world),
            None
        );
        assert_eq!(
            feedback.update(&stats, &items, "test", Vec3::ZERO, &world),
            Some("Sanity and Will full")
        );
        assert_eq!(
            feedback.update(&stats, &items, "test", Vec3::ZERO, &world),
            None
        );
        assert!(collect(&mut stats, &items, Vec3::ZERO, &world).is_empty());
        assert!(stats.collected.is_empty());
        stats.spend_will(20.);
        assert_eq!(
            feedback.update(&stats, &items, "test", Vec3::ZERO, &world),
            None
        );
        assert_eq!(collect(&mut stats, &items, Vec3::ZERO, &world).len(), 1);
        assert_eq!(stats.will(), 95.);
        assert_eq!(
            feedback.update(&stats, &items, "test", Vec3::ZERO, &world),
            None
        );
        let wall = World::fixture(&[(vec3(8., -100., -100.), vec3(12., 100., 100.))]);
        let mut feedback = PickupFeedback::default();
        assert_eq!(
            feedback.update(&Stats::default(), &items, "test", Vec3::X * 29., &wall),
            Some("Sanity and Will full")
        );
    }
    #[test]
    fn developer_god_mode_protects_health_and_energy_without_changing_quest() {
        let mut s = Stats::default();
        s.damage(12.);
        assert_eq!(s.sanity(), 88.);
        s.school_items.mushroom = true;
        s.god = true;
        s.damage(10000.);
        assert_eq!(s.fall(1000.), 0.);
        assert_eq!(s.sanity(), 88.);
        assert!(s.spend_will(20.));
        assert_eq!(s.will(), 100.);
        assert!(s.school_items.mushroom);
        s.god = false;
        s.damage(12.);
        assert_eq!(s.sanity(), 76.);
        assert!(!Stats::for_level("skool2", None).god);
    }
    #[test]
    fn wuss_health_and_zero_energy_god_keep_distinct_semantics() {
        let mut s = Stats::for_level("gvillage", None);
        s.damage(60.);
        s.spend_will(100.);
        s.grant_weapons();
        assert_eq!(
            (s.sanity(), s.will(), s.equipped(), s.copies(6)),
            (40., 0., Some(0), 3)
        );
        s.select(4);
        s.grant_weapons();
        assert_eq!((s.selected(), s.will()), (4, 0.));
        s.god = true;
        for _ in 0..20 {
            assert!(s.spend_will(99.));
            s.damage(1000.);
        }
        assert_eq!((s.sanity(), s.will()), (40., 0.));
        assert!(!s.spend_will(f32::NAN));
        assert!(!s.spend_will(-1.));
        s.god = false;
        assert!(!s.spend_will(1.));
        s.set_health(250.).unwrap();
        s.apply(PickupKind::Essence, 15.);
        assert_eq!(s.sanity(), 250.);
        s.damage(20.);
        assert_eq!(s.sanity(), 230.);
        s.notarget = true;
        let saved = serde_json::to_vec(&s).unwrap();
        let restored: Stats = serde_json::from_slice(&saved).unwrap();
        restored.validate_save().unwrap();
        assert_eq!(restored.sanity(), 230.);
        assert!(restored.notarget);
        s.set_health(0.).unwrap();
        assert!(!s.alive());
        s.set_health(100.).unwrap();
        assert!(s.alive());
    }
    #[test]
    fn fresh_level_loadouts_reset_future_toys_but_exits_preserve_earned_state() {
        let mut s = Stats::for_level("skool2", None);
        assert_eq!(s.copies(2), 1);
        s.apply(PickupKind::Weapon(6), 100.);
        s.apply(PickupKind::Weapon(9), 100.); // A previously earned bonus is retained at exits.
        s.select(2);
        s.damage(30.);
        s.spend_will(40.);
        s.collected.insert("skool2:dice".into());
        for _ in 0..3 {
            s.ensure_level_weapons("skool1", Some("skool1_start2"));
        }
        assert_eq!(s.copies(6), 1); // Already collected, not another free die per return.
        assert_eq!(
            (s.copies(9), s.selected(), s.sanity(), s.will()),
            (1, 2, 70., 60.)
        );
        assert!(s.collected.contains("skool2:dice"));
        s.ensure_level_weapons("hatter1", None);
        assert_eq!((s.copies(5), s.copies(6)), (1, 3));
        s.restore();
        assert_eq!(s.copies(6), 3);
        let early = Stats::for_level("skool1", None);
        assert_eq!((early.copies(2), early.copies(9)), (0, 0));
        assert!(early.collected.is_empty());
        assert!(early.copies(early.selected()) > 0);
    }
    #[test]
    fn village_starts_unarmed_and_pickup_equips_once_in_new_and_legacy_saves() {
        let world = World::fixture(&[]);
        let pickup = Pickup {
            id: "gvillage:knife".into(),
            model: "w_knife".into(),
            origin: Vec3::ZERO,
            kind: PickupKind::Weapon(0),
            amount: 100.,
        };
        let mut stats = Stats::for_level("gvillage", None);
        assert_eq!(stats.equipped(), None);
        stats.cycle(1);
        assert!(!stats.select(0));
        stats.validate_save().unwrap();
        let json = serde_json::to_string(&stats).unwrap();
        stats = serde_json::from_str(&json).unwrap();
        assert_eq!(stats.equipped(), None);
        for mut stats in [stats, Stats::for_level("pandemonium", None)] {
            let messages = collect(
                &mut stats,
                std::slice::from_ref(&pickup),
                Vec3::ZERO,
                &world,
            );
            assert_eq!(messages, ["Collected Vorpal Blade"]);
            assert_eq!(stats.equipped(), Some(0));
            stats.validate_save().unwrap();
            assert!(collect(
                &mut stats,
                std::slice::from_ref(&pickup),
                Vec3::ZERO,
                &world
            )
            .is_empty());
            let json = serde_json::to_string(&stats).unwrap();
            let restored: Stats = serde_json::from_str(&json).unwrap();
            assert_eq!(restored.equipped(), Some(0));
            assert!(restored.collected.contains(&pickup.id));
        }
    }
    #[test]
    fn watch_map_alias_is_collectible_and_preview_keeps_all_toys() {
        assert_eq!(
            weapon_pickup_index("Item_WeaponPickup_DeadtimeWatch"),
            Some(9)
        );
        assert_eq!(weapon_pickup_index("item_weaponpickup_watch"), Some(9));
        assert_eq!(weapon_pickup_index("item_weaponpickup_unknown"), None);
        let mut preview = Stats::weapon_preview();
        preview.ensure_level_weapons("gvillage", None);
        assert!((0..10).all(|i| preview.copies(i) > 0));
        assert_eq!(preview.sanity(), 100.);
        assert!(Stats::preview().sanity() < 100.);
    }
    #[test]
    fn ownership_selection_upgrades_and_resource_invariants() {
        let mut s = Stats::default();
        assert!(!s.select(9));
        s.cycle(1);
        assert_eq!(s.selected(), 1);
        s.cycle(1);
        assert_eq!(s.selected(), 0);
        s.cycle(-1);
        assert_eq!(s.selected(), 1);
        assert!(!s.select(100));
        s.damage(40.);
        s.damage(f32::NAN);
        assert!(s.spend_will(80.));
        assert!(!s.spend_will(30.));
        assert!(!s.spend_will(-1.));
        s.apply(PickupKind::Essence, 25.);
        assert_eq!((s.sanity(), s.will()), (85., 45.));
        s.apply(PickupKind::Sanity, 1000.);
        assert_eq!(s.sanity(), 100.);
        assert!(!s.apply(PickupKind::Sanity, 15.));
        s.apply(PickupKind::Weapon(6), 100.);
        assert_eq!(s.selected(), 6);
        assert_eq!(s.will(), 100.);
        for _ in 0..5 {
            s.apply(PickupKind::Weapon(6), 100.);
        }
        assert_eq!(s.copies(6), 3);
        s.damage(1000.);
        assert!(!s.alive());
        assert!(!s.apply(PickupKind::Sanity, 100.));
        assert!(!s.spend_will(0.));
        s.update(20.);
        assert_eq!(s.sanity(), 0.);
        s.restore();
        assert!(s.alive());
        assert_eq!(s.copies(6), 3);
    }
    #[test]
    fn recovery_is_frame_independent_and_never_heals_sanity() {
        use crate::powerups::Difficulty;
        for (difficulty, expected) in [(Difficulty::Easy, 15.), (Difficulty::Normal, 5.)] {
            for hz in [30, 60, 144] {
                let mut s = Stats { difficulty, ..Stats::default() };
                s.set_health(60.).unwrap();
                assert!(s.spend_will(100.));
                for _ in 0..50 * hz {
                    s.update(1. / hz as f32);
                }
                assert!((s.will() - expected).abs() < 0.002, "{difficulty:?}, {hz} Hz");
                assert_eq!(s.sanity(), 60.);
                let before = s.will();
                for dt in [0., -1., f32::NAN, f32::INFINITY] {
                    s.update(dt);
                    assert_eq!(s.will(), before);
                }
                s.damage(100.);
                s.update(50.);
                assert_eq!(s.will(), before);
                assert_eq!(s.sanity(), 0.);
            }
        }
    }
    #[test]
    fn saved_legacy_recovery_delay_does_not_block_recharge() {
        let mut s = Stats::default();
        s.spend_will(100.);
        s.regen_delay = 2.; // Save written by a build with the obsolete cooldown.
        let mut loaded: Stats = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        loaded.validate_save().unwrap();
        loaded.update(1.);
        assert!((loaded.will() - 0.1).abs() < 0.001);
        assert_eq!(loaded.regen_delay, 0.);
        assert!(loaded.spend_will(0.));
        loaded.update(1.);
        assert!((loaded.will() - 0.2).abs() < 0.001);
    }
    #[test]
    fn will_ticks_at_a_visit_second_and_normal_can_cross_ten() {
        let mut s = Stats::default();
        s.spend_will(90.05);
        s.update_for_visit(0.7, "a");
        s = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        let before = s.will();
        s.update_for_visit(0.299, "a");
        assert_eq!(s.will(), before);
        s.update_for_visit(0.001, "a");
        assert!((s.will() - 10.05).abs() < 0.00001);
        s.update_for_visit(3., "a");
        let held = s.will();
        s.spend_will(0.2);
        s.update_for_visit(0.5, "b");
        assert_eq!(s.will(), held - 0.2);
    }
    #[test]
    fn alice_damage_is_not_blocked_by_pain_and_old_saves_default_reactions() {
        let mut stats = Stats::default();
        stats.damage(20.);
        let first = stats.pain.current.unwrap();
        stats.pain.begin();
        stats.damage(30.);
        assert_eq!(stats.sanity(), 50.);
        assert_eq!(stats.pain.current.unwrap().clip, first.clip);
        let mut json = serde_json::to_value(&stats).unwrap();
        json.as_object_mut().unwrap().remove("pain");
        json.as_object_mut().unwrap().remove("ignition");
        let restored: Stats = serde_json::from_value(json).unwrap();
        restored.validate_save().unwrap();
        assert_eq!(restored.sanity(), stats.sanity());
        assert!(restored.pain.current.is_none());
    }

    #[test]
    fn alice_weapon_ignition_survives_reload_and_stops_at_wet_feet() {
        use crate::combat::{DamageKind, Hit};
        let mut stats = Stats::default();
        stats.weapon_damage(Hit { id: crate::dice::ALICE, damage: 1., kind: DamageKind::FireSword, knockback: Vec3::ZERO });
        stats.update(0.025);
        assert_eq!(stats.sanity(), 99.);
        let mut stats: Stats = serde_json::from_str(&serde_json::to_string(&stats).unwrap()).unwrap();
        stats.validate_save().unwrap();
        stats.update(0.025);
        assert!((stats.sanity() - 98.85).abs() < 1e-5);
        stats.damage_context(0., Immersion::default(), 32);
        stats.update(0.2);
        assert!((stats.sanity() - 98.85).abs() < 1e-5);
        assert!(!stats.ignition.burning());
    }

    #[test]
    fn catch_fire_precedes_immunity_and_burn_ticks_still_respect_it() {
        use crate::combat::{DamageKind, Hit};
        let hit = Hit { id: crate::dice::ALICE, damage: 30., kind: DamageKind::Blunderbuss, knockback: Vec3::ZERO };
        let god: fn(&mut Stats) = |s| s.god = true;
        let scripted: fn(&mut Stats) = |s| s.scripted_immunity = 2.;
        for protect in [god, scripted] {
            let mut stats = Stats::default();
            protect(&mut stats);
            stats.weapon_damage(hit);
            assert!(stats.ignition.burning(), "the gate runs before immunity");
            assert_eq!(stats.sanity(), 100.);
            stats.god = false;
            stats.scripted_immunity = 2.;
            stats.update(0.05);
            assert_eq!(stats.sanity(), 100., "each burn tick passes the receiver's gates");
        }
        // A dead receiver never catches fire.
        let mut dead = Stats::default();
        dead.set_health(0.).unwrap();
        dead.weapon_damage(hit);
        assert!(!dead.ignition.burning());
    }

    #[test]
    fn enemy_fire_strikes_ignite_alice_and_debit_the_frame_total_once() {
        use crate::combat::{DamageKind, Feedback};
        let mut f = Feedback::default();
        f.strike(crate::dice::ALICE, 20., Vec3::ZERO, DamageKind::Blunderbuss);
        f.strike(crate::dice::ALICE, 5., Vec3::ZERO, DamageKind::Other);
        assert_eq!((f.damage, f.player_hits.len()), (25., 1));
        let mut merged = Feedback::default();
        merged.absorb(f);
        let mut stats = Stats::default();
        stats.feedback_damage(&merged);
        assert_eq!(stats.sanity(), 75.);
        assert_eq!(stats.ignition.source(), Some(FireSource::Enemy));
        // A hostile burn tick takes the receiver's incoming scale, not Alice's outgoing one.
        stats.difficulty = crate::powerups::Difficulty::Hard;
        stats.update(0.05);
        assert!((stats.sanity() - (75. - 0.15 * 1.4)).abs() < 1e-4);
    }

    #[test]
    fn drug_fade_starts_only_on_living_alice_taking_poison() {
        use crate::combat::{DamageKind, Feedback, Hit};
        let incoming = |victim, damage, kind| {
            let mut f = Feedback::default();
            f.strike(victim, damage, Vec3::ZERO, kind);
            f
        };
        let mut stats = Stats::default();
        for f in [
            incoming(crate::dice::ALICE, 3., DamageKind::Acid),
            incoming(crate::dice::ALICE, 0., DamageKind::Poison),
            incoming(crate::dice::SUMMON, 5., DamageKind::Poison),
        ] {
            stats.feedback_damage(&f);
            assert!(stats.drug_fade.sample().is_none());
        }
        let mut mixed = incoming(crate::dice::ALICE, 3., DamageKind::Other);
        mixed.absorb(incoming(crate::dice::ALICE, 2., DamageKind::Poison));
        stats.god = true;
        stats.feedback_damage(&mixed);
        assert!(stats.drug_fade.sample().is_none());
        stats.god = false;
        stats.feedback_damage(&mixed);
        assert_eq!(stats.sanity(), 92.);
        assert!(stats.drug_fade.sample().is_some());

        let mut direct = Stats::default();
        direct.weapon_damage(Hit {
            id: crate::dice::ALICE,
            damage: 5.,
            kind: DamageKind::Poison,
            knockback: Vec3::ZERO,
        });
        assert!(direct.drug_fade.sample().is_some());
    }

    #[test]
    fn drug_fade_is_runtime_only_and_clears_on_death_and_recovery() {
        use crate::combat::{DamageKind, Feedback};
        let mut f = Feedback::default();
        f.strike(crate::dice::ALICE, 10., Vec3::ZERO, DamageKind::Poison);
        let mut stats = Stats::default();
        stats.feedback_damage(&f);
        stats.drug_fade.advance(2.);
        let save = serde_json::to_value(&stats).unwrap();
        assert!(save.get("drug_fade").is_none());
        let loaded: Stats = serde_json::from_value(save).unwrap();
        assert_eq!(loaded.sanity(), stats.sanity());
        assert!(loaded.drug_fade.sample().is_none());

        stats.damage(1000.);
        assert!(!stats.alive());
        assert!(stats.drug_fade.sample().is_none());
        stats.restore();
        stats.feedback_damage(&f);
        stats.set_health(0.).unwrap();
        assert!(stats.drug_fade.sample().is_none(), "scripted death clears too");
        stats.restore();
        stats.feedback_damage(&f);
        stats.restore();
        assert!(stats.drug_fade.sample().is_none(), "footing recovery clears too");

        stats.set_health(1.).unwrap();
        stats.feedback_damage(&f);
        assert!(stats.drug_fade.sample().is_none(), "lethal poison never starts");
    }

    /// Save a burning Alice one millisecond before her next 50 ms burn tick,
    /// restore it in a separate process, and compare the tick with an
    /// in-process continuation of the same save.
    #[test]
    fn burn_tick_matches_after_a_process_isolated_reload() {
        use crate::combat::{DamageKind, Hit};
        let mut stats = Stats::default();
        stats.weapon_damage(Hit { id: crate::dice::ALICE, damage: 1., kind: DamageKind::FireSword, knockback: Vec3::ZERO });
        stats.update(0.049);
        assert_eq!(stats.sanity(), 99.);
        let save = serde_json::to_string(&stats).unwrap();
        let mut local: Stats = serde_json::from_str(&save).unwrap();
        local.update(0.001);
        assert!((local.sanity() - 98.85).abs() < 1e-5, "the tick lands on the restored side");
        let dir = std::env::temp_dir().join(format!("lg-w2b-burn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("save.json");
        std::fs::write(&path, &save).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "inventory::tests::burn_reload_child", "--ignored", "--test-threads=1"])
            .env("LG_W2B_BURN_SAVE", &path)
            .output()
            .unwrap();
        let child = std::fs::read_to_string(path.with_extension("out"));
        std::fs::remove_dir_all(&dir).ok();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let child: Stats = serde_json::from_str(&child.unwrap()).unwrap();
        assert_eq!(serde_json::to_value(&child).unwrap(), serde_json::to_value(&local).unwrap());
    }

    #[test]
    #[ignore = "child process of burn_tick_matches_after_a_process_isolated_reload"]
    fn burn_reload_child() {
        let Some(path) = std::env::var_os("LG_W2B_BURN_SAVE") else { return; };
        let path = std::path::PathBuf::from(path);
        let mut stats: Stats = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        stats.validate_save().unwrap();
        stats.update(0.001);
        std::fs::write(path.with_extension("out"), serde_json::to_string(&stats).unwrap()).unwrap();
    }

    #[test]
    fn v1_0_burn_saves_without_newer_fields_still_load() {
        let mut json = serde_json::to_value(Stats::default()).unwrap();
        json["ignition"] = serde_json::json!({
            "active": { "source": "Alice", "duration": 3.0, "elapsed": 0.2, "next_frame": 5 },
            "seed": 9,
        });
        let stats: Stats = serde_json::from_value(json).unwrap();
        stats.validate_save().unwrap();
        assert_eq!(stats.ignition.source(), Some(FireSource::Alice));
    }

    #[test]
    fn retail_movement_receives_authored_kick_once_with_the_correct_owner_class() {
        use crate::combat::{DamageKind, Hit};
        let stats = Stats::default();
        for (kind, velocity) in [(DamageKind::Fire, 62.5), (DamageKind::DemonFire, 250.)] {
            let mut player = crate::movement::Player::retail(Vec3::ZERO);
            stats.kick_player(&mut player, Hit {
                id: crate::dice::ALICE, damage: 1., kind, knockback: Vec3::X * 100.,
            });
            assert_eq!(player.velocity, Vec3::X * velocity);
        }
    }

    #[test]
    fn alice_hit_composes_skill_by_side_and_rage_by_the_held_toy() {
        use crate::{combat::{DamageKind, Hit}, powerups::{Difficulty, Kind}};
        let hit = Hit { id: crate::dice::ALICE, damage: 20., kind: DamageKind::Fire, knockback: Vec3::X * 100. };
        for (skill, product) in Difficulty::ALL.into_iter().zip([0.9375, 1., 0.98, 0.9625]) {
            let mut stats = Stats::weapon_preview();
            stats.difficulty = skill;
            stats.damage(stats.weapon_hit_amount(hit));
            assert!((stats.sanity() - (100. - 20. * product)).abs() < 0.00001);
            assert_eq!(stats.weapon_hit_impulse(hit), Vec3::X * 62.5);
            let demon = Hit { kind: DamageKind::DemonFire, ..hit };
            assert_eq!(stats.weapon_hit_amount(demon), 20.);
            assert_eq!(stats.weapon_hit_impulse(demon), Vec3::X * 250.);
            stats.powerup(Kind::Rage);
            stats.select(0);
            stats.hold_weapon(2);
            assert_eq!(stats.weapon_hit_amount(hit), 20. * skill.outgoing() * 3.);
            assert_eq!(stats.weapon_hit_amount(demon), 20.);
        }
    }
    #[test]
    fn recharge_fields_are_independent_saveable_and_do_not_consume_a_pickup() {
        use crate::powerups::Difficulty;
        let world = World::fixture(&[]);
        let field = Pickup {
            id: "fixture:1".into(), model: "*1".into(), origin: Vec3::ZERO,
            kind: PickupKind::Recharge { half: Vec3::splat(60.) }, amount: 5.,
        };
        for (difficulty, budget) in Difficulty::ALL.into_iter().zip([125., 100., 50., 50.]) {
            let mut s = Stats { difficulty, ..Stats::default() };
            let mut granted = 0.;
            for _ in 0..25 {
                s.spend_will(s.will());
                assert!(collect(&mut s, std::slice::from_ref(&field), Vec3::ZERO, &world).is_empty());
                granted += s.will();
                let expected = s.will();
                collect(&mut s, std::slice::from_ref(&field), Vec3::ZERO, &world);
                assert_eq!(s.will(), expected);
                s.update(0.2);
                s = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
                s.validate_save().unwrap();
            }
            assert_eq!(granted, budget);
            assert!(s.collected.is_empty());
            let other = Pickup { id: "fixture:2".into(), ..field.clone() };
            let before = s.will();
            collect(&mut s, &[other], Vec3::ZERO, &world);
            assert_eq!(s.will(), before + 5.);
            s.god = true;
            let before = s.will();
            collect(&mut s, std::slice::from_ref(&field), Vec3::ZERO, &world);
            assert_eq!(s.will(), before);
        }
        let mut full = Stats { difficulty: Difficulty::Hard, ..Stats::default() };
        collect(&mut full, std::slice::from_ref(&field), Vec3::ZERO, &world);
        assert_eq!(full.will(), 100.);
        assert_eq!(full.recharge_fields[&field.id].remaining, 45.);
    }
    #[test]
    fn recovery_preserves_resources_above_the_difficulty_cap_and_normal_jumps_are_safe() {
        let mut a = Stats::default();
        a.spend_will(50.);
        let mut b = a.clone();
        a.update(3.);
        for _ in 0..180 {
            b.update(1. / 60.);
        }
        assert_eq!((a.will(), b.will()), (50., 50.));
        assert_eq!(a.fall(300.), 0.);
        assert_eq!(a.fall(800.), 5.);
        let before = a.will();
        a.update(0.);
        assert_eq!(a.will(), before);
    }
    #[test]
    fn definition_reader_ignores_comments_and_client_commands() {
        let s="init { server { // ammorequired 99\n ammorequired 3 alternate ammorequired 20 } client { amount 999 } }";
        let c = server_commands(s).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0][2], "3");
        assert_eq!(c[1][0], "alternate");
    }
    #[test]
    fn owned_jackbomb_at_full_will_still_consumes_boss_trigger_pickup_once() {
        let mut stats = Stats::for_level("potears3", None);
        stats.apply(PickupKind::Weapon(3), 1.);
        let pickup = Pickup {
            id: "potears3:21".into(),
            model: "w_jackbomb".into(),
            origin: Vec3::ZERO,
            kind: PickupKind::Weapon(3),
            amount: 1.,
        };
        let world = World::fixture(&[]);
        assert_eq!(
            collect(
                &mut stats,
                std::slice::from_ref(&pickup),
                Vec3::ZERO,
                &world
            )
            .len(),
            1
        );
        assert!(stats.collected.contains(&pickup.id));
        assert_eq!(stats.copies(3), 1);
        assert!(collect(&mut stats, &[pickup], Vec3::ZERO, &world).is_empty());
    }
    #[test]
    fn pickups_are_single_use_and_cannot_be_collected_through_walls() {
        let world = World::fixture(&[(vec3(10., -100., -100.), vec3(12., 100., 100.))]);
        let p = Pickup {
            id: "test:1".into(),
            model: "p_h1".into(),
            origin: vec3(20., 0., 0.),
            kind: PickupKind::Sanity,
            amount: 15.,
        };
        let mut s = Stats::default();
        s.damage(50.);
        assert!(collect(&mut s, &[p], Vec3::ZERO, &world).is_empty());
        assert_eq!(s.sanity(), 50.);
        let p = Pickup {
            id: "test:2".into(),
            model: "p_h1".into(),
            origin: Vec3::ZERO,
            kind: PickupKind::Sanity,
            amount: 15.,
        };
        assert_eq!(
            collect(&mut s, std::slice::from_ref(&p), Vec3::ZERO, &world).len(),
            1
        );
        assert!(collect(&mut s, &[p], Vec3::ZERO, &world).is_empty());
        assert_eq!(s.sanity(), 65.);
    }
}
