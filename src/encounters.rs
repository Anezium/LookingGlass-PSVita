//! Trigger-owned campaign enemies; logic is also usable without a renderer.
use crate::{
    assets::Assets,
    boojum::{self, Boojum},
    bsp::Bsp,
    collision::World,
    combat::{self, Guard, Target, Timing},
    interaction::vector,
    skeletal::{Animation, Definition, Skeleton, Transform},
};
use anyhow::{Context, Result};
use macroquad::prelude::*;
use std::collections::BTreeSet;
pub const BASE: usize = 3_000_000;
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Enemy {
    Guard(Guard),
    Boojum(Boojum),
    Ladybug(crate::ladybug::Ladybug),
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Actor {
    #[serde(skip, default = "entity_enabled")]
    pub enabled: bool,
    pub name: String,
    pub active: bool,
    pub enemy: Enemy,
}
fn entity_enabled() -> bool {
    true
}
pub struct Encounters {
    pub identities: Vec<crate::entity::Id>,
    pub actors: Vec<Actor>,
    pub activated: BTreeSet<String>,
    club: Timing,
    diamond: Timing,
    boojum: boojum::Timing,
    ladybug: Option<crate::ladybug::Timing>,
}
impl Encounters {
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            identities: Some(self.identities.clone()),
            actors: self.actors.clone(),
            activated: self.activated.clone(),
        }
    }
    pub fn restore(&mut self, s: &Snapshot) -> Result<()> {
        self.restore_cadence(s, crate::server_clock::Cadence::configured())
    }
    fn restore_cadence(&mut self, s: &Snapshot, cadence: crate::server_clock::Cadence) -> Result<()> {
        anyhow::ensure!(
            s.identities
                .as_ref()
                .is_none_or(|ids| ids == &self.identities),
            "Saved enemy identities do not match map"
        );
        anyhow::ensure!(
            self.actors.len() == s.actors.len(),
            "Saved enemy list does not match map"
        );
        for (a, b) in self.actors.iter().zip(&s.actors) {
            anyhow::ensure!(a.name == b.name, "Saved enemy identity does not match map");
            match (&a.enemy, &b.enemy) {
                (Enemy::Guard(a), Enemy::Guard(b)) => {
                    b.validate_save()?;
                    anyhow::ensure!(a.ranged == b.ranged, "Saved guard type changed");
                }
                (Enemy::Boojum(_), Enemy::Boojum(b)) => b.validate_save()?,
                (Enemy::Ladybug(a), Enemy::Ladybug(b)) => b.validate_save(a)?,
                _ => anyhow::bail!("Saved enemy type does not match map"),
            }
        }
        self.actors = s.actors.clone();
        for actor in &mut self.actors {
            if let Enemy::Guard(g) = &mut actor.enemy {
                g.restore_cadence(cadence);
            }
        }
        self.activated = s.activated.clone();
        Ok(())
    }
    pub fn notarget(&mut self, value: bool) {
        for a in &mut self.actors {
            match &mut a.enemy {
                Enemy::Guard(g) => g.notarget = value,
                Enemy::Boojum(b) => b.notarget = value,
                Enemy::Ladybug(b) => b.notarget = value,
            }
        }
    }
    pub fn load(assets: &mut Assets, map: &Bsp, name: &str, entry: Option<&str>) -> Result<Self> {
        let returning = entry == Some("skool1_start2");
        let mut actors = Vec::new();
        let mut identities = Vec::new();
        if matches!(
            name,
            "skool1"
                | "skool2"
                | "gvillage"
                | "potears1"
                | "pandemonium"
                | "fortress1"
                | "fortress2"
        ) {
            for (index, e) in map.entities.iter().enumerate() {
                let class = e.get("classname").map(String::as_str).unwrap_or("");
                let spawn = class == "func_spawn";
                if !class.to_lowercase().starts_with("enemies_") && !spawn {
                    continue;
                }
                let target = e
                    .get(if spawn {
                        "spawntargetname"
                    } else {
                        "targetname"
                    })
                    .or_else(|| spawn.then(|| e.get("targetname")).flatten())
                    .cloned()
                    .unwrap_or_default();
                let flags = e
                    .get("spawnflags")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0);
                // Quake-family spawn flags: bit 9 excludes medium difficulty, bit 6 delays spawn.
                if !map.difficulty.allows(flags) {
                    continue;
                }
                if name == "fortress1"
                    && !target.starts_with("end_spawn")
                    && !target.starts_with("s1_booj")
                    && e.get("model")
                        .is_none_or(|m| m.trim_start_matches("models/") != "c_boojum.tik")
                {
                    continue;
                }
                if name == "fortress1"
                    && entry == Some("fortress1_start2")
                    && matches!(target.as_str(), "end_spawn1" | "end_spawn2")
                {
                    continue;
                }
                if name == "gvillage"
                    && target != "guard_rabbit"
                    && !(name == "fortress2" && target == "boojum3")
                {
                    continue;
                }
                if name == "skool1"
                    && ((returning
                        && (target.starts_with("library_guard")
                            || target == "cgd_top1"
                            || spawn
                            || target == "t188"
                            || target == "t186"))
                        || (!returning && matches!(target.as_str(), "t187" | "t189")))
                {
                    continue;
                }
                let model = e
                    .get(if spawn { "modelname" } else { "model" })
                    .map(String::as_str)
                    .unwrap_or("");
                if name == "skool2"
                    && !crate::school2::encounters::owns(
                        index,
                        model.trim_start_matches("models/"),
                        &target,
                    )
                {
                    continue;
                }
                let feet = vector(e.get("origin").context("Enemy has no origin")?)
                    .context("Invalid enemy origin")?;
                let yaw = e
                    .get("angle")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.)
                    .to_radians();
                let scale = e
                    .get("scale")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(1.);
                let active = (name == "fortress2"
                    && spawn
                    && e.get("targetname").is_some_and(|n| n == "get_booj"))
                    || (name == "fortress1" && target.starts_with("end_spawn"))
                    || !spawn
                        && flags & 64 == 0
                        && target != "guard_rabbit"
                        && !(name == "fortress2" && target == "boojum3")
                        && !(name == "pandemonium"
                            && matches!(
                                target.as_str(),
                                "airship_cardguard1" | "airship_cardguard2" | "t129"
                            ));
                if name == "potears1" && model.trim_start_matches("models/") != "c_ladybug.tik" {
                    continue;
                }
                let enemy = match model.trim_start_matches("models/") {
                    "c_ladybug.tik" if name == "potears1" => {
                        Enemy::Ladybug(crate::ladybug::Ladybug::new(
                            feet,
                            yaw,
                            scale,
                            crate::ladybug::route_for(map, &target)?,
                        ))
                    }
                    "cardguard_club.tik" => Enemy::Guard(Guard::new(feet, yaw, scale)),
                    "cardguard_diamond.tik" => Enemy::Guard(Guard::diamond(feet, yaw, scale)),
                    "c_boojum.tik" => {
                        let mut b = Boojum::new(feet, 1.);
                        b.active = active;
                        Enemy::Boojum(b)
                    }
                    _ => continue,
                };
                actors.push(Actor {
                    enabled: true,
                    name: target,
                    active,
                    enemy,
                });
                identities.push(crate::entity::Id(index));
            }
        }
        let d = Definition::load(assets, "models/cardguard_diamond.tik")?;
        let skeleton = Skeleton::parse(&assets.read(&format!("{}/{}", d.path, d.model))?)?;
        let mut clip = |name: &str| {
            Animation::parse(
                &assets.read(&format!("{}/{}", d.path, d.animations[name]))?,
                skeleton.bones.len(),
            )
        };
        let attack = clip("stand_attack")?;
        let diamond = Timing {
            sever: None,
            alert: clip("alert1")?.clip_deadline(),
            attack: attack.clip_deadline(),
            hit: crate::server_clock::ClipDeadline::frames(5, attack.frame_time),
            pain: clip("pain1")?.clip_deadline(),
            death: clip("death_1")?.duration(),
        };
        Ok(Self {
            identities,
            actors,
            activated: BTreeSet::new(),
            club: crate::npc::guard_timing(assets)?,
            diamond,
            boojum: boojum::Timing::load(assets)?,
            ladybug: if name == "potears1" {
                Some(crate::ladybug::Timing::load(assets)?)
            } else {
                None
            },
        })
    }
    pub fn activate(&mut self, name: &str) {
        if !self.activated.insert(name.into()) {
            return;
        }
        for a in self.actors.iter_mut().filter(|a| a.name == name) {
            a.active = true;
            if let Enemy::Boojum(b) = &mut a.enemy {
                b.active = true;
            }
            if let Enemy::Ladybug(b) = &mut a.enemy {
                b.patrol_started = true;
            }
        }
    }
    pub fn activate_entity(&mut self, id: crate::entity::Id) {
        if let Some(index) = self.identities.iter().position(|i| *i == id) {
            let a = &mut self.actors[index];
            self.activated.insert(a.name.clone());
            a.active = true;
            if let Enemy::Boojum(b) = &mut a.enemy {
                b.active = true;
            }
            if let Enemy::Ladybug(b) = &mut a.enemy {
                b.patrol_started = true;
            }
        }
    }
    pub fn sync_enabled(&mut self, events: &crate::event::Runtime) {
        for (a, id) in self.actors.iter_mut().zip(&self.identities) {
            a.enabled = events.enabled(*id);
        }
    }
    pub fn loot_sources(&self) -> Vec<crate::loot::Source> {
        use crate::loot::{Grade, Source};
        self.actors
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let (feet, health, grade) = match &a.enemy {
                    Enemy::Guard(g) => (
                        g.feet,
                        g.health,
                        if g.ranged {
                            Grade::Medium
                        } else {
                            Grade::Small
                        },
                    ),
                    Enemy::Boojum(b) => (b.feet, b.health, Grade::Large),
                    Enemy::Ladybug(b) => (b.feet, b.health, Grade::Medium),
                };
                Source {
                    id: BASE + i,
                    feet,
                    grade,
                    dead: match &a.enemy {
                        Enemy::Ladybug(b) => b.death_finalized(),
                        _ => health <= 0.,
                    },
                }
            })
            .collect()
    }
    pub fn targets(&self) -> Vec<Target> {
        self.actors
            .iter()
            .enumerate()
            .filter(|(_, a)| a.active && a.enabled)
            .filter_map(|(i, a)| match &a.enemy {
                Enemy::Guard(g) if g.health > 0. => Some(g.target(BASE + i)),
                Enemy::Boojum(b) if b.health > 0. => Some(b.target(BASE + i)),
                Enemy::Ladybug(b) if b.health > 0. => Some(b.target(BASE + i)),
                _ => None,
            })
            .collect()
    }
    pub(crate) fn bodies(&self) -> impl Iterator<Item = Target> + '_ {
        self.actors.iter().enumerate().filter_map(|(i, a)| match &a.enemy {
            Enemy::Guard(g) if a.active && a.enabled && g.health > 0. => Some(g.target(BASE + i)),
            _ => None,
        })
    }
    /// The stock TIKI of the actor behind a target id.
    pub fn blood_model(&self, id: usize) -> Option<&'static str> {
        Some(match &self.actors.get(id.checked_sub(BASE)?)?.enemy {
            Enemy::Guard(g) => if g.ranged { "cardguard_diamond" } else { "cardguard_club" },
            Enemy::Boojum(_) => "c_boojum",
            Enemy::Ladybug(_) => "c_ladybug",
        })
    }
    pub fn hit(&mut self, hit: combat::Hit) -> Option<&'static str> {
        let a = self.actors.get_mut(hit.id.checked_sub(BASE)?)?;
        if !a.active || !a.enabled {
            return None;
        }
        match &mut a.enemy {
            Enemy::Guard(g) => g.hit(hit),
            Enemy::Boojum(b) => b.hit_attack(hit),
            Enemy::Ladybug(b) => b.hit_attack(hit),
        }
    }
    pub fn summon(&mut self, target: Option<Target>) {
        for a in &mut self.actors {
            match &mut a.enemy {
                Enemy::Guard(g) => g.opponents.summon = target,
                Enemy::Boojum(g) => g.opponents.summon = target,
                Enemy::Ladybug(g) => g.opponents.summon = target,
            }
        }
    }
    pub fn provoke_summon(&mut self, id: usize) {
        self.provoke_summon_cadence(id, crate::server_clock::Cadence::configured());
    }
    fn provoke_summon_cadence(&mut self, id: usize, cadence: crate::server_clock::Cadence) {
        if let Some(a) = id.checked_sub(BASE).and_then(|i| self.actors.get_mut(i)) {
            match &mut a.enemy {
                Enemy::Guard(g) => g.provoke_cadence(cadence),
                Enemy::Boojum(g) => g.opponents.demon = true,
                Enemy::Ladybug(g) => g.opponents.demon = true,
            }
        }
    }
    pub fn update(&mut self, dt: f32, world: &World, eye: Vec3) -> combat::Feedback {
        let _census = crate::phase_census::span(crate::phase_census::Region::Npc);
        let _owner = crate::phase_census::owner(crate::phase_census::Owner::Npc);
        let _sweep_memo = world.sweep_memo_scope();
        // The same actor scope as the NPC cast (EC-03).
        let _actor_queries = world.cast_queries();
        let mut out = combat::Feedback::default();
        for (i, a) in self.actors.iter_mut().enumerate().filter(|(_, a)| a.active && a.enabled) {
            let f = match &mut a.enemy {
                Enemy::Guard(g) => {
                    let id = BASE + i;
                    let mover = (g.health > 0.).then(|| world.body_mover_scope(id));
                    let f = g.advance(dt, world, eye, if g.ranged { self.diamond } else { self.club });
                    drop(mover);
                    world.sync_target_body(id, || (g.health > 0.).then(|| g.target(id)));
                    f
                }
                Enemy::Boojum(b) => b.advance(dt, world, eye, self.boojum),
                Enemy::Ladybug(b) => b.advance(dt, world, eye, self.ladybug.unwrap()),
            };
            out.summon_hits.extend(f.summon_hits);
            out.player_hits.extend(f.player_hits);
            out.damage += f.damage;
            out.impulse += f.impulse;
            let origin = match &a.enemy {
                Enemy::Guard(g) => g.target(0).center,
                Enemy::Boojum(b) => b.target(0).center,
                Enemy::Ladybug(b) => b.target(0).center,
            };
            out.spatial_sounds
                .extend(f.sounds.into_iter().map(|s| (s, origin)));
            out.spatial_sounds.extend(f.spatial_sounds);
        }
        out
    }
    pub(crate) fn extract_waves(&self,out:&mut Vec<crate::render_snapshot::WaveInput>) {
        for a in self.actors.iter().filter(|a|a.active && a.enabled) {
            if let Enemy::Boojum(b)=&a.enemy {b.extract_waves(out);}
            if let Enemy::Ladybug(b)=&a.enemy {crate::ladybug::Art::extract_effects(b,out);}
        }
    }
    pub fn draw_waves(&self) {
        for a in self.actors.iter().filter(|a| a.active && a.enabled) {
            if let Enemy::Boojum(b) = &a.enemy {
                b.draw_waves();
            }
            if let Enemy::Ladybug(b) = &a.enemy {
                crate::ladybug::Art::effects(b);
            }
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    identities: Option<Vec<crate::entity::Id>>,
    actors: Vec<Actor>,
    activated: BTreeSet<String>,
}
/// Owned encounter draw batch. Other visits keep the bounded Ladybug schema.
struct RenderInput {
    visit: u64,
    actors: Vec<crate::ladybug::RenderInput>,
    rejected: bool,
}

struct SchoolInput {
    actors: Vec<Actor>,
    boojum: boojum::Timing,
    ladybug: Option<crate::ladybug::Timing>,
    staging: bool,
}

const MAX_ACTORS: usize = 1024;
const MAX_BONES: usize = 65536;
const MAX_ACORNS: usize = 16384;
pub struct Art {
    club: crate::npc::Puppet,
    diamond: crate::npc::Puppet,
    boojum: crate::npc::Puppet,
    bolt: crate::weapons::Prop,
    material: crate::character::SkinMaterial,
    ladybug: crate::ladybug::Art,
    visit: crate::render_snapshot::RenderVisit,
    input: Option<RenderInput>,
    school: Option<SchoolInput>,
    pub school_staging: bool,
}
impl Art {
    pub fn load(assets: &mut Assets) -> Result<Self> {
        let specs = crate::texture::read_materials(assets)?;
        Ok(Self {
            visit: Default::default(),
            input: None,
            school: None,
            school_staging: false,
            ladybug: crate::ladybug::Art::load(assets, &specs)?,
            club: crate::npc::Puppet::load(assets, "cardguard_club", &[], &specs)?,
            diamond: crate::npc::Puppet::load(
                assets,
                "cardguard_diamond",
                &["walk", "run", "alert1", "stand_attack", "pain1", "death_1"],
                &specs,
            )?,
            boojum: crate::npc::Puppet::load(
                assets,
                "c_boojum",
                &[
                    "fly",
                    "attack_scream",
                    "pain1",
                    "death_part01",
                    "death_part02",
                ],
                &specs,
            )?,
            bolt: crate::weapons::Prop::load_animation(assets, "prj_diamond", "idle", &specs)?,
            material: crate::character::skin_material()?,
        })
    }
    pub(crate) fn clear_snapshot(&mut self) {
        self.input = None;
        self.school = None;
    }

    pub(crate) fn extract_school(&mut self, s: &Encounters, staging: bool) {
        self.clear_snapshot();
        if s.actors.len() > MAX_ACTORS || s.actors.iter().any(|actor| match &actor.enemy {
            Enemy::Guard(g) => g.shots.len() > 32,
            Enemy::Ladybug(_) => true,
            Enemy::Boojum(b) => b.waves.len() > 256,
        }) {
            return;
        }
        self.school = Some(SchoolInput {
            actors: s.actors.iter().filter(|a| a.active && a.enabled).cloned().collect(),
            boojum: s.boojum,
            ladybug: s.ladybug,
            staging,
        });
    }
    pub(crate) fn snapshot_ready(&self) -> bool {
        self.school.is_some() || self.input.as_ref().is_some_and(|i| !i.rejected && i.visit == self.visit.id()
            && i.actors.len() <= MAX_ACTORS
            && i.actors.iter().all(|a| self.ladybug.valid_input(a)))
    }
    pub(crate) fn snapshot_bytes(&self) -> usize {
        if let Some(s) = &self.school {
            return std::mem::size_of::<SchoolInput>() + s.actors.len() * std::mem::size_of::<Actor>()
                + s.actors.iter().map(|a| match &a.enemy {
                    Enemy::Guard(g) => std::mem::size_of_val(g.shots.as_slice()),
                    Enemy::Boojum(b) => std::mem::size_of_val(b.waves.as_slice()),
                    Enemy::Ladybug(_) => 0,
                } + a.name.len()).sum::<usize>();
        }
        self.input.as_ref().map_or(0, |i| std::mem::size_of::<RenderInput>()
            + i.actors.iter().map(|a| a.bytes()).sum::<usize>())
    }
    pub(crate) fn extract_snapshot(&mut self, s: &Encounters) {
        self.school = None;
        let mut input = RenderInput { visit: self.visit.id(), actors: Vec::new(), rejected: true };
        // Reject every unsupported shape/species and bound the whole batch before
        // any pose allocation or iteration over a malformed list.
        if s.actors.len() > MAX_ACTORS { self.input = Some(input); return; }
        let Some(timing) = s.ladybug else { self.input = Some(input); return; };
        let mut acorns = 0usize;
        for a in &s.actors {
            let Enemy::Ladybug(b) = &a.enemy else { self.input = Some(input); return; };
            if b.acorns.len() > MAX_ACORNS.saturating_sub(acorns) {
                self.input = Some(input); return;
            }
            if !(b.feet.is_finite() && b.yaw.is_finite()
                && b.scale.is_finite() && (0.01..=10.).contains(&b.scale)
                && b.time.is_finite() && (0. ..=1e8).contains(&b.time)
                && b.health.is_finite() && (0. ..=crate::ladybug::HEALTH).contains(&b.health)
                && b.electric.is_finite() && (0. ..=crate::electric::LIFE).contains(&b.electric)
                && b.acorns.iter().all(|p| p.position.is_finite()
                    && p.age.is_finite() && (0. ..=3.).contains(&p.age)))
            {
                self.input = Some(input); return;
            }
            acorns += b.acorns.len();
        }
        // Every selected Ladybug shares one skeleton; bound the whole batch.
        if s.actors.len().saturating_mul(self.ladybug.snapshot_bones()) > MAX_BONES {
            self.input = Some(input); return;
        }
        input.actors = s.actors.iter()
            .filter(|a| a.active && a.enabled)
            .filter(|a| !matches!(&a.enemy, Enemy::Ladybug(b)
                if b.health > 0. && crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::LiveActors)))
            .map(|a| {
                let Enemy::Ladybug(b) = &a.enemy else { unreachable!("ladybug-only batch") };
                self.ladybug.extract_input(b, timing)
            })
            .collect();
        input.rejected = false;
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        if std::env::var_os("LOOKING_GLASS_SNAPSHOT_REJECT_ENCOUNTERS").is_some() {
            input.visit = 0;
        }
        self.input = Some(input);
    }
    pub(crate) fn draw_snapshot(
        &mut self,
        fullbright: bool,
        atmosphere: &crate::environment::Atmosphere,
        camera: Vec3,
    ) -> bool {
        if let Some(input) = self.school.take() {
            self.draw_actors(&input.actors, input.boojum, input.ladybug, input.staging,
                fullbright, atmosphere, camera);
            self.school = Some(input);
            return true;
        }
        if !self.snapshot_ready() { return false; }
        self.material.atmosphere(atmosphere, camera);
        self.material.bind();
        for a in &self.input.as_ref().unwrap().actors {
            self.ladybug.draw_input(a, fullbright);
        }
        gl_use_default_material();
        true
    }
    pub fn draw(
        &mut self,
        s: &Encounters,
        fullbright: bool,
        atmosphere: &crate::environment::Atmosphere,
        camera: Vec3,
    ) {
        self.draw_actors(&s.actors, s.boojum, s.ladybug, self.school_staging,
            fullbright, atmosphere, camera);
    }

    fn draw_actors(
        &mut self,
        actors: &[Actor],
        boojum: boojum::Timing,
        ladybug: Option<crate::ladybug::Timing>,
        school_staging: bool,
        fullbright: bool,
        atmosphere: &crate::environment::Atmosphere,
        camera: Vec3,
    ) {
        self.material.atmosphere(atmosphere, camera);
        self.material.bind();
        for a in actors.iter().filter(|a| a.active && a.enabled) {
            let alive = match &a.enemy { Enemy::Ladybug(b)=>b.health>0., Enemy::Guard(g)=>g.health>0., Enemy::Boojum(b)=>b.health>0. };
            if alive && crate::draw_diagnostics::skip(crate::draw_diagnostics::Class::LiveActors) { continue; }
            match &a.enemy {
                Enemy::Ladybug(b) => self.ladybug.draw(b, ladybug.unwrap(), fullbright),
                Enemy::Guard(g) => {
                    let art = if g.ranged {
                        &mut self.diamond
                    } else {
                        &mut self.club
                    };
                    if school_staging
                        && a.name.starts_with("play_guard")
                        && g.state == crate::combat::State::Chase
                    {
                        art.atmosphere(atmosphere, camera);
                        art.draw(
                            "run",
                            g.time,
                            true,
                            Transform {
                                translation: g.feet,
                                rotation: Quat::from_rotation_z(g.yaw),
                            },
                            g.scale,
                            fullbright,
                        );
                    } else {
                        art.draw_guard(g, fullbright, camera, atmosphere);
                    }
                    for shot in &g.shots {
                        self.bolt.draw_frame(
                            Transform {
                                translation: shot.position,
                                rotation: Quat::from_rotation_arc(Vec3::X, shot.direction),
                            },
                            1.,
                            fullbright,
                            shot.age,
                            true,
                        );
                    }
                }
                Enemy::Boojum(b) => {
                    let (clip, time, looping) = b.clip(boojum);
                    let scale = if b.frozen {
                        (2.5 - b.time).clamp(0., 1.)
                    } else if b.health <= 0. {
                        1. - ((b.time - boojum.death) / 1.4).clamp(0., 1.)
                    } else {
                        1.
                    };
                    let electric_consumer = self.boojum.electric_consumer(b.electric);
                    self.boojum.draw(
                        clip,
                        time,
                        looping,
                        Transform {
                            translation: b.feet,
                            rotation: Quat::from_rotation_z(b.yaw),
                        },
                        scale,
                        fullbright,
                    );
                    drop(electric_consumer);
                    self.boojum.draw_electric(b.electric);
                }
            }
        }
        gl_use_default_material();
    }
}
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
mod snapshot_check;
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
pub(crate) use snapshot_check::check as snapshot_render_check;


#[cfg(test)]
mod server_clock_restore_tests {
    use super::*;
    use crate::server_clock::Cadence;

    fn encounter_fixture(ranged: bool) -> Encounters {
        let timings = Timing { sever: None, alert: 0.3.into(), attack: 0.8.into(), hit: 0.4.into(), pain: 0.3.into(), death: 1. };
        let mut guard = Guard::new(Vec3::Z * 0.1, 0., 1.);
        guard.ranged = ranged;
        Encounters {
            identities: vec![], activated: BTreeSet::new(),
            actors: vec![Actor { enabled: true, active: true, name: "test guard".into(),
                enemy: Enemy::Guard(guard) }],
            club: timings, diamond: timings, ladybug: None,
            boojum: boojum::Timing { frame: 0.05, attack: 1., pain: 1., death: 1. },
        }
    }

    #[test]
    fn server_clock_encounter_restore_validates_then_downgrades_or_upgrades() {
        let mut encounter = encounter_fixture(false);
        let timings = encounter.club;
        let legacy = encounter.snapshot();
        encounter.restore_cadence(&legacy, Cadence::Server).unwrap();
        let Enemy::Guard(g) = &mut encounter.actors[0].enemy else { unreachable!() };
        let world = World::fixture(&[]);
        let eye = vec3(500., 0., 48.);
        for step in 1..=6 {
            g.advance_cadence(1. / 120., &world, eye, eye - Vec3::Z * 48., timings, Cadence::Server);
            assert_eq!(g.think_ms(), if step == 6 { 50 } else { 0 });
        }
        let hit = combat::Hit { id: 0, damage: 30., kind: combat::DamageKind::Other, knockback: Vec3::ZERO };
        assert_eq!(g.hit_cadence(hit, Cadence::Server), None);
        let on = encounter.snapshot();
        let saved = serde_json::to_value(&on).unwrap();
        assert_eq!(saved["actors"][0]["enemy"]["Guard"]["server_think"]["pending_hits"][0]["damage"], 30.);
        encounter.restore_cadence(&on, Cadence::Step).unwrap();
        let off = serde_json::to_value(encounter.snapshot()).unwrap();
        assert!(off["actors"][0]["enemy"]["Guard"].get("server_think").is_none());

        for (path, value) in [
            ("/clock/now_ms", serde_json::json!(51)),
            ("/clock/pending/nanos", serde_json::json!(50_000_000)),
            ("/clock/pending/nanos", serde_json::json!(1)),
            ("/victim", serde_json::json!(7)),
            ("/victim", serde_json::Value::Null),
        ] {
            let mut bad = saved.clone();
            let clock = &mut bad["actors"][0]["enemy"]["Guard"]["server_think"];
            if value.is_null() {
                clock["aware"] = true.into();
                clock["visible"] = true.into();
            }
            *clock.pointer_mut(path).unwrap() = value;
            let bad: Snapshot = serde_json::from_value(bad).unwrap();
            assert!(encounter.restore_cadence(&bad, Cadence::Step).is_err(), "{path}");
            assert_eq!(serde_json::to_value(encounter.snapshot()).unwrap(), off);
        }
    }

    #[test]
    fn server_clock_encounter_loads_prior_club_and_diamond_sight_without_victim() {
        for ranged in [false, true] {
            let mut encounter = encounter_fixture(ranged);
            let mut old = serde_json::to_value(encounter.snapshot()).unwrap();
            old["actors"][0]["enemy"]["Guard"]["server_think"] = serde_json::json!({
                "clock": {"now_ms": 50, "pending": {"secs": 0, "nanos": 4}},
                "aware": true,
                "visible": true
            });
            let old = serde_json::from_value(old).unwrap();
            encounter.restore_cadence(&old, Cadence::Step).unwrap();
            let off = serde_json::to_value(encounter.snapshot()).unwrap();
            assert!(off["actors"][0]["enemy"]["Guard"].get("server_think").is_none());
            encounter.restore_cadence(&old, Cadence::Server).unwrap();
            let migrated = serde_json::to_value(encounter.snapshot()).unwrap();
            let pilot = &migrated["actors"][0]["enemy"]["Guard"]["server_think"];
            assert_eq!(pilot["clock"]["pending"]["nanos"], 0);
            assert_eq!(pilot["visible"], false);
            assert!(pilot.get("victim").is_none());
            assert_eq!(pilot["exact_clock"], true);
        }
    }

    #[test]
    fn server_clock_encounter_provocation_survives_save_without_early_hostility() {
        let mut encounter = encounter_fixture(false);
        let timings = encounter.club;
        let world = World::fixture(&[]);
        let eye = vec3(200., 0., 48.);
        let summon = Target { id: crate::dice::SUMMON, center: vec3(350., 0., 48.), half: Vec3::ONE };
        let step = |encounter: &mut Encounters| {
            let Enemy::Guard(g) = &mut encounter.actors[0].enemy else { unreachable!() };
            g.advance_cadence(1. / 120., &world, eye, eye - Vec3::Z * 48., timings, Cadence::Server);
        };
        for _ in 0..7 { step(&mut encounter); }
        encounter.summon(Some(summon));
        encounter.provoke_summon_cadence(BASE, Cadence::Server);
        let bytes = serde_json::to_vec(&encounter.snapshot()).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let guard = &saved["actors"][0]["enemy"]["Guard"];
        assert_eq!(guard["opponents"]["demon"], false);
        assert_eq!(guard["server_think"]["pending_provocation"], true);
        assert_eq!(guard["server_think"]["victim"], crate::dice::ALICE);
        encounter.restore_cadence(&serde_json::from_slice(&bytes).unwrap(), Cadence::Server).unwrap();
        encounter.summon(Some(summon));
        for n in 8..=12 {
            step(&mut encounter);
            let saved = serde_json::to_value(encounter.snapshot()).unwrap();
            let guard = &saved["actors"][0]["enemy"]["Guard"];
            assert_eq!(guard["opponents"]["demon"], n == 12);
            assert_eq!(guard["server_think"]["victim"], if n == 12 { crate::dice::SUMMON } else { crate::dice::ALICE });
        }
    }
}
