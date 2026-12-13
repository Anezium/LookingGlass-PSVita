//! Audio from the user's archives. No original DLL, executable, or script execution.
mod acoustics;
mod offmain;
#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
mod proof;
mod static_cache;
mod director;
mod dialogue;
mod lab;
mod spatial;
pub(crate) mod footstep;
pub(crate) use director::SavedMusic;
use director::{Mood, Pair};

pub(crate) mod step;
mod queue;
pub mod sink;
mod output;
#[cfg(target_os = "vita")]
pub(crate) use output::background_service_policy;
mod block;
mod music;
pub mod events;
mod reaction;
pub mod regression;
pub mod world;
pub(crate) mod voice;
mod wav;
use crate::{assets::Assets, bsp::Bsp, collision::{AcousticView, StaticGeometry, Trace, World}};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::{vec3, Vec3};
use rodio::{Decoder, OutputStream, Source};
use sink::Sink;
use rodio::cpal::traits::{DeviceTrait, HostTrait};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Cursor,
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

pub(crate) trait AcousticWorld {
    fn acoustic_scene_key(&self) -> usize;
    fn audio_geometry(&self) -> Arc<StaticGeometry>;
    fn audio_complete(&self, trace: Trace, start: Vec3, end: Vec3) -> Trace;
    fn audio_sweep(&self, start: Vec3, end: Vec3) -> Trace;
}

impl AcousticWorld for World {
    fn acoustic_scene_key(&self) -> usize {
        World::acoustic_scene_key(self)
    }

    fn audio_geometry(&self) -> Arc<StaticGeometry> {
        World::audio_geometry(self)
    }

    fn audio_complete(&self, trace: Trace, start: Vec3, end: Vec3) -> Trace {
        World::audio_complete(self, trace, start, end)
    }

    fn audio_sweep(&self, start: Vec3, end: Vec3) -> Trace {
        self.sweep(start, end, Vec3::ZERO)
    }
}

impl AcousticWorld for AcousticView {
    fn acoustic_scene_key(&self) -> usize {
        AcousticView::acoustic_scene_key(self)
    }

    fn audio_geometry(&self) -> Arc<StaticGeometry> {
        AcousticView::audio_geometry(self)
    }

    fn audio_complete(&self, trace: Trace, start: Vec3, end: Vec3) -> Trace {
        AcousticView::audio_complete(self, trace, start, end)
    }

    fn audio_sweep(&self, start: Vec3, end: Vec3) -> Trace {
        self.sweep(start, end)
    }
}

static GAME_STAGE: AtomicU32 = AtomicU32::new(0);
static GAME_STAGE_AT: AtomicU32 = AtomicU32::new(0);
static GAME_ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
pub fn game_stage(stage:u32) {
    let origin=GAME_ORIGIN.get_or_init(std::time::Instant::now);
    GAME_STAGE_AT.store(origin.elapsed().as_millis() as u32,Ordering::Relaxed);
    GAME_STAGE.store(stage,Ordering::Release);
}
fn game_stage_snapshot()->(u32,u32) {
    let stage=GAME_STAGE.load(Ordering::Acquire);
    let at=GAME_STAGE_AT.load(Ordering::Relaxed);
    let age=if stage==0 {0} else {(GAME_ORIGIN.get_or_init(std::time::Instant::now).elapsed().as_millis() as u32).wrapping_sub(at)};
    (stage,age)
}
struct UpdateStage;
impl Drop for UpdateStage {fn drop(&mut self){game_stage(0);}}

const EFFECTS: [&str; 22] = [
    "sound/character/alice/footstep1.wav",
    "sound/character/alice/footstep2.wav",
    "sound/character/alice/jump.wav",
    "sound/character/alice/small_land.wav",
    "sound/character/alice/weapon_switch.wav",
    "sound/weapon/knife/knife_swing1.wav",
    "sound/weapon/knife/knife_swing2.wav",
    "sound/weapon/knife/knife_swing3.wav",
    "sound/weapon/knife/knife_throw.wav",
    "sound/weapon/knife/knife_hit_world1.wav",
    "sound/weapon/cards/cards_toss1.wav",
    "sound/weapon/cards/cards_hit_world1.wav",
    "sound/weapon/mallet/mallet_swing1.wav",
    "sound/weapon/mallet/mallet_swing2.wav",
    "sound/weapon/mallet/mallet_ball_swing.wav",
    "sound/weapon/jackbomb/jackbomb_toss.wav",
    "sound/weapon/mallet/mallet_hit_world1.wav",
    "sound/weapon/mallet/mallet_ball_bounce.wav",
    "sound/character/alice/splash1.wav",
    "sound/character/alice/leavewater.wav",
    "sound/character/alice/swim1.wav",
    "sound/character/alice/swim2.wav",
];
// Shared by sanity/health/will shards and every meta-essence size. Reserve
// these before level speakers so the bounded cache cannot evict a core pickup.
const PICKUP_EFFECTS: &[&str] = &[
    "sound/item/essence/small/mtespu.wav",
    "sound/item/essence/small/mtesactive.wav",
    "sound/item/essence/medium/mtespu.wav",
    "sound/item/essence/medium/mtesactive.wav",
    "sound/item/essence/large/mtespu.wav",
    "sound/item/essence/large/mtesactive.wav",
    "sound/item/essence/super/mtespu.wav",
    "sound/item/essence/super/mtesactive.wav",
];
const WORLD_EFFECTS: &[&str] = &[
    "sound/character/alice/drink.wav",
    "sound/world/machine/globe_open.wav",
    "sound/ambience/special/observatory_lift.wav",
    "sound/world/door/door wood open 01.wav",
    "sound/weapon/jackbomb/jackbomb_music.wav",
    "sound/weapon/jackbomb/jackbomb_pop.wav",
    "sound/weapon/jackbomb/jackbomb_breath.wav",
    "sound/weapon/jackbomb/jackbomb_explode.wav",
    "sound/item/ragebox/ragebox_power.wav",
    "sound/item/ragebox/ragebox_pickup.wav",
    "sound/item/tea/powerup.wav",
    "sound/item/glass/powerup.wav",
    "sound/item/watch/use_watch.wav",
    "sound/item/essence/small/mtespu.wav",
    "sound/character/alice/choke1.wav",
    "sound/character/cheshire_cat/appear.wav",
    "sound/character/cheshire_cat/disappear.wav",
    "sound/world/machine/lever1.wav",
    "sound/world/mover/bleacher.wav",
    "sound/character/boojum/attack.wav",
    "sound/character/boojum/pain01.wav",
    "sound/character/boojum/death.wav",
    "sound/character/cardguard/club/alert1.wav",
    "sound/character/cardguard/club/attack1.wav",
    "sound/character/cardguard/club/pain1.wav",
    "sound/character/cardguard/club/death1.wav",
    "sound/character/cardguard/diamond/alert1.wav",
    "sound/character/cardguard/diamond/stand_attack.wav",
    "sound/character/cardguard/diamond/pain1.wav",
    "sound/character/cardguard/diamond/death1.wav",
    "sound/character/cardguard/diamond/prj_hit_flesh1.wav",
    "sound/ambience/special/slow scrape.wav",
    "sound/character/gnome/elder/vanish.wav",
    "sound/character/gnome/elder/mixing.wav",
    "sound/ambience/special/lollipop_grow.wav",
    "sound/world/machine/condenser.wav",
    "sound/ambience/special/door_flip.wav",
    "sound/item/pickup.wav",
    "sound/weapon/knife/knife_hit_flesh1.wav",
    "sound/world/door/door wood open 02.wav",
];
/// `audio_combat_preload`: the cues any fight can request on its first hit or death, whatever the enemy.
/// Alice's pain cries (`Audio::sanity`) and the weapon flesh hits (`weapons.rs`).
const COMBAT_EFFECTS: &[&str] = &[
    "sound/character/alice/pain1.wav",
    "sound/character/alice/pain_strong1.wav",
    "sound/character/alice/pain_water1.wav",
    "sound/weapon/knife/knife_hit_flesh1.wav",
    "sound/weapon/knife/knife_phit_flesh1.wav",
    "sound/weapon/mallet/mallet_hit_flesh1.wav",
    "sound/weapon/mallet/mallet_ball_flesh1.wav",
    "sound/weapon/cards/cards_hit_flesh1.wav",
];
/// The combat sounds to preload for a map: the code-defined cries and attacks of the enemy kinds placed in
/// it (Ants, Ant corporals, Ladybugs), then [`COMBAT_EFFECTS`] when any enemy is placed. Empty without one.
fn combat_preload(map: &Bsp) -> Vec<&'static str> {
    let (mut ant, mut corporal, mut ladybug, mut enemy) = (false, false, false, false);
    for e in &map.entities {
        let class = e.get("classname").map(|c| c.to_lowercase()).unwrap_or_default();
        if !(class.starts_with("characters_") || class.starts_with("enemies_")) { continue; }
        enemy |= class.starts_with("enemies_");
        let model = e.get("model").map(|m| m.to_lowercase()).unwrap_or_default();
        match model.trim_start_matches("models/").trim_end_matches(".tik") {
            "c_armyant" => ant = true,
            "c_armyantcorp" => corporal = true,
            "c_ladybug" => ladybug = true,
            _ => {}
        }
    }
    let mut out = Vec::new();
    if ant { out.extend(crate::ant::sounds(false)); }
    if corporal { out.extend(crate::ant::sounds(true)); }
    if ladybug { out.extend(crate::ladybug::SOUNDS); }
    if enemy || ant || corporal || ladybug { out.extend(COMBAT_EFFECTS); }
    out
}
const EXTRA_EFFECTS: &[&str] = &[
    "sound/character/cardguard/club/death_3a.wav",
    "sound/character/cardguard/club/death_3b.wav",
    "sound/character/cardguard/club/death_3c.wav",
    "sound/world/machine/mine_lift1.wav",
    "sound/world/machine/mine_lift2.wav",
    "sound/world/machine/mine_lift3.wav",
    "sound/ambience/special/splash_1.wav",
    "sound/ambience/special/lift_1.wav",
    "sound/world/mover/bookcase_fall_1.wav",
    "sound/world/mover/bookcase_fall_2.wav",
    "sound/world/mover/roll_1.wav",
    "sound/world/mover/roll_2.wav",
    "sound/weapon/cards/cards_loop1.wav",
    "sound/weapon/mallet/mallet_ball_loop.wav",
    "sound/ambience/special/roomsplit.wav",
    "sound/weapon/mallet/mallet_hit_flesh1.wav",
    "sound/weapon/mallet/mallet_ball_flesh1.wav",
    "sound/weapon/cards/cards_hit_flesh1.wav",
    "sound/character/alice/pain1.wav",
    "sound/character/alice/pain_strong1.wav",
    "sound/character/alice/pain_water1.wav",
    "sound/character/alice/submerge.wav",
    "sound/character/alice/gasp1.wav",
    "sound/character/alice/swimloop.wav",
    "sound/character/duchess/attack_1.wav",
    "sound/character/duchess/attack_2.wav",
    "sound/character/duchess/attack_3.wav",
    "sound/character/duchess/attack_4.wav",
    "sound/character/duchess/pain1.wav",
    "sound/character/duchess/death.wav",
    "sound/character/duchess/pig_explode.wav",
    "sound/character/duchess/sneeze1.wav",
    "sound/character/duchess/sneeze2.wav",
    "sound/character/duchess/sneeze3.wav",
    "sound/character/duchess/sneeze4.wav",
    "sound/character/duchess/deathfall1.wav",
    "sound/character/duchess/deathfall2.wav",
];
fn settings_path() -> PathBuf {
    crate::preferences::path("audio-settings.txt")
}
// Decoded mono effects only. Music and dialogue keep their compressed sources
// and decode incrementally through rodio; never predecode those into this cache.
const CACHE_SAMPLES: usize = 24 * 1024 * 1024 / std::mem::size_of::<f32>();
fn audio_memory(event: &str, cache_samples: usize, player: Option<PlayerPcm>, in_play: bool) {
    // Audio installation can finish after the transition's resource phase has closed.
    let log = |args| {
        if in_play {
            crate::spike_log::play_line(crate::spike_log::Stream::Err, args);
        } else {
            eprintln!("{args}");
        }
    };
    let time_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_millis();
    // Key off: `player` is None and the line keeps its earlier bytes.
    let player = player.map_or_else(String::new, |p| format!(" player_bytes={} audio_pcm_bytes={}",
        p.resident, cache_samples * 4 + p.unshared));
    #[cfg(target_os = "vita")]
    {
        // VitaSDK newlib malloc.h: ten 32-bit size_t fields.
        #[repr(C)]
        struct MallInfo { arena: usize, ordblks: usize, smblks: usize, hblks: usize,
            hblkhd: usize, usmblks: usize, fsmblks: usize, uordblks: usize,
            fordblks: usize, keepcost: usize }
        extern "C" { fn mallinfo() -> MallInfo; }
        let heap = unsafe { mallinfo() };
        log(format_args!("[lg/audio-memory] time_ms={time_ms} event={event} cache_samples={cache_samples} cache_bytes={} cap_bytes={} heap_used={} heap_free_arena={} heap_arena={}{player}",
            cache_samples * 4, CACHE_SAMPLES * 4, heap.uordblks, heap.fordblks, heap.arena));
    }
    #[cfg(not(target_os = "vita"))]
    log(format_args!("[lg/audio-memory] time_ms={time_ms} event={event} cache_samples={cache_samples} cache_bytes={} cap_bytes={} heap_used=unavailable heap_free_arena=unavailable{player}",
        cache_samples * 4, CACHE_SAMPLES * 4));
}
#[cfg(test)]
mod named_prefetch_tests {
    use super::*;

    fn clip(value: f32, len: usize) -> Clip {
        Clip { samples: vec![value; len].into(), rate: 22_050 }
    }

    #[test]
    fn arena_sounds_fit_the_inventory_slot_exactly_and_are_optional() {
        let map = crate::levels::synthetic::map();
        let kit = LevelWeapons { jacks: true, ..LevelWeapons::default() };
        for (enabled, inventory) in [(true, LevelWeapons::default()), (false, kit)] {
            let group = NamedPrefetch::for_level("hatter2", &map, enabled, inventory);
            assert!(group.cues.iter().all(|c| c.paths.is_empty()));
        }
        let mut cache = BTreeMap::new();
        let mut samples = 0;
        let arena = NamedPrefetch::for_level("hatter2", &map, true, kit);
        let mut sizes = [141_684, 45_256, 80_188, 111_452].into_iter();
        arena.finish("hatter2", &PlayerCache::default(), &mut cache, &mut samples, |path| {
            assert!(JACKS_COMBAT.contains(&path));
            Some(clip(0., sizes.next().unwrap() / 4))
        });
        assert_eq!(samples * 4, 378_580);
        assert!(JACKS_COMBAT.iter().all(|path| cache.contains_key(*path)));
    }

    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA"]
    fn automaton_combat_cache_preserves_stock_pcm() -> Result<()> {
        let root = std::path::PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets = Assets::open(&root)?;
        let map = Bsp::parse(&assets.read("maps/hatter2.bsp")?)?;
        let pre = NamedPrefetch::for_visit("hatter2", &map, true, LevelWeapons::default(), true);
        let mut cache = BTreeMap::new();
        let mut samples = 0;
        pre.finish("hatter2", &PlayerCache::default(), &mut cache, &mut samples, |path| {
            assets.read(path).and_then(decode_clip).ok()
        });
        let mut bytes = 0;
        for &path in GEAR_COMBAT_CUES {
            let sound = cache.get(path).and_then(Option::as_ref).context("missing clockwork sound")?;
            let reference = decode_clip(assets.read(path)?)?;
            assert_eq!(sound.rate, reference.rate, "{path}");
            assert!(sound.samples.iter().map(|s| s.to_bits())
                .eq(reference.samples.iter().map(|s| s.to_bits())), "{path}");
            bytes += std::mem::size_of_val(&*sound.samples);
        }
        assert_eq!(bytes, 689_404);
        Ok(())
    }

    #[test]
    fn gear_prefetch_requires_both_flags_wave_markers_and_available_ice() {
        let mut map = crate::levels::synthetic::map();
        let kit = LevelWeapons { icewand: true, jacks: true, knife: false };
        for key in ["clockwork_east", "clockwork_west", "t85", "t86"] {
            let partial = NamedPrefetch::for_visit("hatter2", &map, true, kit, true);
            assert!(partial.cues[GEAR_WAVE..].iter().all(|c| c.paths.is_empty()));
            map.entities.push(BTreeMap::from([("targetname".into(), key.into())]));
        }
        for (name, enabled, gear) in [("hatter2", false, true), ("hatter2", true, false), ("hatter1", true, true)] {
            let off = NamedPrefetch::for_visit(name, &map, enabled, kit, gear);
            assert!(off.cues[GEAR_WAVE..].iter().all(|c| c.paths.is_empty()));
        }
        let bare = NamedPrefetch::for_visit("hatter2", &map, true, LevelWeapons::default(), true);
        assert_eq!(bare.cues[GEAR_WAVE].paths, GEAR_CUES);
        assert!(bare.cues[GEAR_ICE].paths.is_empty());
        assert_eq!(bare.cues[GEAR_COMBAT].paths, GEAR_COMBAT_CUES);
        let on = || NamedPrefetch::for_visit("hatter2", &map, true, kit, true);
        let mut cache = BTreeMap::new();
        let mut samples = 0;
        let mut sizes = [141_684, 45_256, 80_188, 111_452, 136_712, 43_520, 95_612,
            103_036, 82_428, 92_672, 214_216, 103_608, 88_312,
            95_996, 283_136, 86_272, 224_000].into_iter();
        on().finish("hatter2", &PlayerCache::default(), &mut cache, &mut samples, |_| {
            Some(clip(0., sizes.next().unwrap() / 4))
        });
        assert_eq!(samples * 4, 378_580 + 960_116 + 689_404);
        assert_eq!(cache.len(), 17);
        assert!(JACKS_COMBAT.iter().chain(GEAR_CUES).chain(ICEWAND_CUES)
            .chain(GEAR_COMBAT_CUES).all(|p| cache.contains_key(*p)));

        // One sample short for the final group. The launch, inventory and
        // earlier clips must still fit, and no new sound may even be read.
        cache.clear();
        let mut partial = CACHE_SAMPLES - RUNTIME_RESERVE - samples + 1;
        let mut original = [141_684, 45_256, 80_188, 111_452, 136_712, 43_520, 95_612,
            103_036, 82_428, 92_672, 214_216, 103_608, 88_312].into_iter();
        on().finish("hatter2", &PlayerCache::default(), &mut cache, &mut partial, |path| {
            assert!(!GEAR_COMBAT_CUES.contains(&path));
            Some(clip(0., original.next().unwrap() / 4))
        });
        assert_eq!(cache.len(), 13);
        assert_eq!(partial, CACHE_SAMPLES - RUNTIME_RESERVE - 689_404 / 4 + 1);
        // Only the original jacks fit. The optional reads must not take their place.
        let mut samples = CACHE_SAMPLES - RUNTIME_RESERVE - 378_580 / 4;
        cache.clear();
        let mut sizes = [141_684, 45_256, 80_188, 111_452].into_iter();
        on().finish("hatter2", &PlayerCache::default(), &mut cache, &mut samples, |path| {
            assert!(JACKS_COMBAT.contains(&path));
            Some(clip(0., sizes.next().unwrap() / 4))
        });
        assert_eq!(samples, CACHE_SAMPLES - RUNTIME_RESERVE);
        assert_eq!(cache.len(), 4);
    }

    #[test]
    fn duplicate_reject_keeps_the_first_clip_and_counts_it_once() {
        let mut named = NamedPrefetch::for_map("utemple", true, false);
        let path = UTEMPLE_CUES[0];
        named.stage_reject(path, Some(clip(0.5, 20_000)));
        named.stage_reject(path, Some(clip(0.25, 20_000)));
        assert_eq!(named.staged_bytes[0], 80_000);
        assert!(named.staged_bytes[1..].iter().all(|&n| n == 0));
        let mut cache = BTreeMap::new();
        let mut samples = 0;
        named.finish("utemple", &PlayerCache::default(), &mut cache, &mut samples, |_| panic!("staged clip decoded again"));
        assert_eq!(samples, 20_000);
        assert_eq!(cache[path].as_ref().unwrap().samples[0].to_bits(), 0.5f32.to_bits());
    }

    #[test]
    fn load_preserves_existing_entries_and_enforces_both_caps() {
        let mut named = NamedPrefetch::for_map("utemple", true, true);
        let existing = KNIFE_CUES[0].to_owned();
        let mut cache = BTreeMap::from([(existing.clone(), Some(clip(1., 1)))]);
        let mut samples = CACHE_SAMPLES - 2;
        named.stage_reject(UTEMPLE_CUES[0], Some(clip(0., 25_000)));
        named.finish("utemple", &PlayerCache::default(), &mut cache, &mut samples, |path| {
            assert_eq!(path, KNIFE_CUES[1]);
            Some(clip(0., 3))
        });
        assert_eq!(samples, CACHE_SAMPLES - 2);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[&existing].as_ref().unwrap().samples[0].to_bits(), 1.0f32.to_bits());

        let mut cache = BTreeMap::new();
        let mut samples = 0;
        NamedPrefetch::for_map("wchess1", true, true).finish("wchess1", &PlayerCache::default(), &mut cache, &mut samples, |path| {
            Some(clip(0., if path == KNIFE_CUES[0] { 60_050 } else { 2 }))
        });
        assert_eq!(samples, 2);
        assert!(!cache.contains_key(KNIFE_CUES[0]));
        assert!(cache.contains_key(KNIFE_CUES[1]));
        for (enabled, has_knife) in [(false, true), (true, false)] {
            NamedPrefetch::for_map("wchess1", enabled, has_knife).finish(
                "wchess1", &PlayerCache::default(), &mut cache, &mut samples, |_| panic!("inactive path decoded"),
            );
        }
        assert_eq!(samples, 2);
    }

    #[test]
    fn map_named_lists_and_allowances_cover_round_two_entries() {
        let cases: &[(&str, &[(&str, usize)], usize)] = &[
            ("potears1", &[
                ("sound/character/walking_rock/small/walk.wav", 22_063),
                ("sound/character/walking_rock/small/run.wav", 11_325),
                ("sound/character/walking_rock/large/step1.wav", 11_008),
                ("sound/character/walking_rock/large/step2.wav", 11_031),
                ("sound/character/walking_rock/large/getting_down.wav", 11_743),
                ("sound/character/walking_rock/small/getting_down.wav", 17_701),
                ("sound/character/walking_rock/small/getting_up.wav", 7_727),
                ("sound/character/walking_rock/large/getting_up.wav", 12_320),
                ("sound/ambience/special/quake_step1.wav", 38_656),
            ], 574_296),
            ("garden1", &[
                ("sound/character/mock_turtle/idle_nosewipe.wav", 33_471),
                ("sound/character/mock_turtle/idle_horn.wav", 52_934),
                ("sound/character/mock_turtle/jump.wav", 23_996),
                ("sound/character/mock_turtle/swim.wav", 20_221),
            ], 522_488),
            ("utemple", &[
                ("sound/character/mock_turtle/swim.wav", 20_221),
            ], 80_884),
            ("jlair2", &[
                ("sound/character/jabberspawn/idle2.wav", 24_991),
                ("sound/character/jabberwock/idle.wav", 33_089),
                ("sound/character/jabberwock/attack4b.wav", 37_376),
            ], 381_824),
            ("skool1", &[
                ("sound/character/cardguard/diamond/prj_hit_flesh1.wav", 16_230),
                ("sound/world/mover/flapping_door_loop.wav", 45_757),
            ], 247_948),
        ];
        for &(map, entries, limit) in cases {
            let mut named = NamedPrefetch::for_map(map, true, false);
            assert_eq!(named.cues[0].limit, limit, "{map}");
            assert_eq!(named.cues[0].paths.len(), entries.len(), "{map}");
            assert_eq!(
                entries.iter().map(|&(_, len)| len * 4).sum::<usize>(),
                limit,
                "{map} allowance must match measured PCM bytes"
            );
            let mut seen = BTreeSet::new();
            for &(path, len) in entries {
                assert!(named.cues[0].paths.contains(&path), "{map} missing {path}");
                assert!(seen.insert(path), "{map} duplicate {path}");
                named.stage_reject(path, Some(clip(0.25, len)));
            }
            assert_eq!(named.staged_bytes[0], limit, "{map}");
            assert!(named.staged_bytes[1..].iter().all(|&n| n == 0));
            let mut cache = BTreeMap::new();
            let mut samples = 0;
            named.finish(map, &PlayerCache::default(), &mut cache, &mut samples, |_| panic!("staged clip decoded again"));
            assert_eq!(cache.len(), entries.len(), "{map}");
            assert_eq!(samples * 4, limit, "{map}");

            // One extra sample over the exact allowance rejects the last clip.
            let over = NamedPrefetch::for_map(map, true, false);
            let mut over_cache = BTreeMap::new();
            let mut over_samples = 0;
            let last = entries.last().unwrap().0;
            over.finish(map, &PlayerCache::default(), &mut over_cache, &mut over_samples, |path| {
                let len = entries.iter().find(|&&(p, _)| p == path).unwrap().1;
                Some(clip(0.25, len + usize::from(path == last)))
            });
            assert!(!over_cache.contains_key(last), "{map} admitted over-limit clip");
            assert_eq!(over_cache.len(), entries.len() - 1, "{map}");

            // Key off performs no decoding or admission on any targeted map.
            let mut off_cache = BTreeMap::new();
            let mut off_samples = 0;
            NamedPrefetch::for_map(map, false, true).finish(
                map, &PlayerCache::default(), &mut off_cache, &mut off_samples, |_| panic!("key off decoded on {map}"),
            );
            assert!(off_cache.is_empty() && off_samples == 0);
        }
    }
}

#[cfg(test)]
mod player_prefetch_tests {
    use super::*;

    const MEASURED_PLAYER_CUES: &[(&str, usize)] = &[
        ("sound/character/alice/submerge.wav", 30_783),
        ("sound/character/alice/gasp1.wav", 28_545),
        ("sound/character/alice/swimloop.wav", 69_633),
        ("sound/character/alice/pain1.wav", 10_384),
        ("sound/character/alice/idle_knife_rub.wav", 32_959),
        ("sound/character/alice/idle_knife_spin.wav", 36_353),
        ("sound/character/alice/idle_swish_1.wav", 14_720),
        ("sound/character/alice/idle_swish_2.wav", 16_548),
        ("sound/character/alice/idle_toss.wav", 7_061),
        ("sound/character/alice/idle_knife_click2.wav", 6_136),
        ("sound/weapon/knife/knife_phit_world1.wav", 14_813),
    ];

    fn clip(value: f32, len: usize) -> Clip {
        Clip { samples: vec![value; len].into(), rate: 22_050 }
    }

    fn empty_assets() -> (PathBuf, Assets) {
        let dir = std::env::temp_dir().join(format!(
            "lg-player-prefetch-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id(),
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut empty_zip = [0u8; 22];
        empty_zip[..4].copy_from_slice(b"PK\x05\x06");
        std::fs::write(dir.join("pak0.pk3"), empty_zip).unwrap();
        let assets = Assets::open(&dir).unwrap();
        (dir, assets)
    }

    #[test]
    fn player_cues_match_measured_sizes_and_enforce_allowance() {
        assert_eq!(PLAYER_CUES.len(), MEASURED_PLAYER_CUES.len());
        assert_eq!(
            MEASURED_PLAYER_CUES.iter().map(|&(_, len)| len * 4).sum::<usize>(),
            PLAYER_PREFETCH_BYTES,
        );
        let mut seen = BTreeSet::new();
        for &(path, _) in MEASURED_PLAYER_CUES {
            assert!(PLAYER_CUES.contains(&path), "missing {path}");
            assert!(seen.insert(path), "duplicate {path}");
            assert!((path.starts_with("sound/character/alice/") || path.starts_with("sound/weapon/knife/"))
                && path.ends_with(".wav"));
            assert!(path.chars().all(|c| !c.is_ascii_uppercase()));
        }
        assert_eq!(PLAYER_PREFETCH_BYTES, 1_071_740, "ten Alice cues plus the knife world impact");
        assert!(!block::settings().player_prefetch, "off by default");

        // Key off performs no decoding or admission.
        let mut off = PlayerCache::default();
        off.ensure("wchess1", false, |_| panic!("key off decoded"));
        assert!(off.clips.is_empty() && off.samples == 0 && !off.loaded);

        // Exact allowance admits every measured cue.
        let mut exact = PlayerCache::default();
        exact.ensure("wchess1", true, |path| {
            let len = MEASURED_PLAYER_CUES.iter().find(|&&(p, _)| p == path).unwrap().1;
            Some(clip(0.25, len))
        });
        assert_eq!(exact.clips.len(), MEASURED_PLAYER_CUES.len());
        assert_eq!(exact.bytes(), PLAYER_PREFETCH_BYTES);

        // One extra sample over the exact allowance rejects the last cue.
        let last = MEASURED_PLAYER_CUES.last().unwrap().0;
        let mut over = PlayerCache::default();
        over.ensure("wchess1", true, |path| {
            let len = MEASURED_PLAYER_CUES.iter().find(|&&(p, _)| p == path).unwrap().1;
            Some(clip(0.25, len + usize::from(path == last)))
        });
        assert!(!over.clips.contains_key(last));
        assert_eq!(over.clips.len(), MEASURED_PLAYER_CUES.len() - 1);
    }

    #[test]
    fn memory_logs_count_resident_player_pcm_once_and_only_with_the_key_on() {
        #[cfg(feature = "native_timing")]
        let _music_serial = output::native_music_test_guard();
        let mut audio = Audio::new(true, None);
        audio.player_cache.ensure("wchess1", false, |_| panic!("key off decoded"));
        assert!(audio.player_pcm().is_none());
        assert!(audio.census_payload().get("player_pcm_bytes").is_none());

        audio.player_cache.ensure("wchess1", true, |path| {
            let len = MEASURED_PLAYER_CUES.iter().find(|&&(p, _)| p == path).unwrap().1;
            Some(clip(0.25, len))
        });
        let pain = "sound/character/alice/pain1.wav";
        let pain_clip = audio.player_cache.get(pain).unwrap().clone();
        let pain_bytes = pain_clip.samples.len() * 4;
        assert_eq!(pain_bytes, 41_536);
        let all = audio.player_pcm().unwrap();
        assert_eq!((all.resident, all.unshared), (PLAYER_PREFETCH_BYTES, PLAYER_PREFETCH_BYTES));

        // A load-time list charges pain1 to the level cache as the same Arc: count it once.
        audio.world_clips.insert(pain.into(), pain_clip);
        audio.world_clips.insert("sound/world/level_only.wav".into(), clip(0.1, 100));
        audio.cache_samples = pain_bytes / 4 + 100;
        let shared = audio.player_pcm().unwrap();
        assert_eq!((shared.resident, shared.unshared), (PLAYER_PREFETCH_BYTES, PLAYER_PREFETCH_BYTES - pain_bytes));
        let census = audio.census_payload();
        assert_eq!(census["player_pcm_bytes"], PLAYER_PREFETCH_BYTES);
        assert_eq!(census["audio_pcm_bytes"], PLAYER_PREFETCH_BYTES + 400);
        assert_eq!(census["cache_pcm_bytes"], pain_bytes + 400);
    }

    #[test]
    fn player_cache_decodes_once_and_survives_level_and_scene_release() {
        #[cfg(feature = "native_timing")]
        let _music_serial = output::native_music_test_guard();
        let mut audio = Audio::new(true, None);
        let mut decodes = 0usize;
        audio.player_cache.ensure("wchess1", true, |path| {
            decodes += 1;
            let len = MEASURED_PLAYER_CUES.iter().find(|&&(p, _)| p == path).unwrap().1;
            Some(clip(0.25, len))
        });
        assert_eq!(decodes, MEASURED_PLAYER_CUES.len());
        assert_eq!(audio.player_cache.bytes(), PLAYER_PREFETCH_BYTES);

        // Level cache holds separate clips; release_level and release_scene clear them
        // while leaving the resident player cache intact.
        audio.world_clips.insert("sound/world/level_only.wav".into(), clip(0.1, 100));
        audio.cache_samples = 100;
        audio.release_level();
        assert!(audio.world_clips.is_empty() && audio.cache_samples == 0);
        assert_eq!(audio.player_cache.clips.len(), MEASURED_PLAYER_CUES.len());
        assert_eq!(audio.player_cache.bytes(), PLAYER_PREFETCH_BYTES);

        audio.world_clips.insert("sound/world/level_two.wav".into(), clip(0.2, 200));
        audio.cache_samples = 200;
        audio.release_scene();
        assert!(audio.world_clips.is_empty() && audio.cache_samples == 0);
        assert_eq!(audio.player_cache.clips.len(), MEASURED_PLAYER_CUES.len());

        // Subsequent map loads must not decode any player cue again.
        audio.player_cache.ensure("skool1", true, |_| panic!("decoded on second map"));
        assert_eq!(audio.player_cache.clips.len(), MEASURED_PLAYER_CUES.len());
    }

    #[test]
    fn player_cache_hits_all_play_paths_before_archive_across_map_release() {
        #[cfg(feature = "native_timing")]
        let _music_serial = output::native_music_test_guard();
        let (dir, mut assets) = empty_assets();
        let mut audio = Audio::new(true, None);
        let (mixer, _source) = output::mixer();
        audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
        audio.player_cache.ensure("wchess1", true, |_| Some(clip(0.25, 128)));
        assert_eq!(audio.player_cache.clips.len(), MEASURED_PLAYER_CUES.len());

        // Exercise every play path with an empty Assets directory (any archive read fails):
        // water (submerge, gasp1), player_state (pain1 + swimloop via looping_clip),
        // animation (all six idle cues) and the spatial knife impact, both before and after release_level().
        let world = World::fixture(&[]);
        for round in 0..2 {
            if round == 1 {
                audio.release_level();
                assert!(audio.world_clips.is_empty() && audio.swim_bed.is_none());
            }
            let before_resolved = audio.resolved;
            audio.player_state(&mut assets, 100., true, false, false);
            assert!(audio.swim_bed.is_some(), "round {round}: swimloop did not hit player cache");
            audio.player_state(&mut assets, 90., false, false, false);
            assert!(audio.swim_bed.is_none());
            audio.water(0.033, 2, 3, 0.);
            audio.water(0.033, 3, 2, 0.);
            for idle in [
                "sound/character/alice/idle_knife_rub.wav",
                "sound/character/alice/idle_knife_spin.wav",
                "sound/character/alice/idle_swish_1.wav",
                "sound/character/alice/idle_swish_2.wav",
                "sound/character/alice/idle_toss.wav",
                "sound/character/alice/idle_knife_click2.wav",
            ] {
                audio.animation(events::Cue { path: idle.into(), volume: 1. });
            }
            // A thrown knife hitting the world (weapons.rs projectile_impact_sound).
            audio.world_effect_at("sound/weapon/knife/knife_phit_world1.wav", Vec3::X);
            audio.prepare(&mut assets, &world, Vec3::ZERO, false, 0.033);
            // 2 water + 1 pain + 6 idle + 1 knife impact = 10 queued one-shots resolved from player_cache.
            assert_eq!(audio.resolved - before_resolved, 10, "round {round}");
            assert!(audio.missing.is_empty(), "round {round}: unexpected archive miss");
            assert!(audio.world_clips.is_empty(), "round {round}: player cue polluted world_clips");
            assert_eq!(audio.cache_samples, 0, "round {round}: player cue charged level cache");
        }

        // Direct looping_clip call hits player_cache without touching world_clips or assets.
        let mut samples = 0usize;
        let mut world_clips = BTreeMap::new();
        let swim = looping_clip(
            &mut assets,
            "sound/character/alice/swimloop.wav",
            &mut samples,
            &audio.player_cache,
            &mut world_clips,
            audio.cache_limit,
            true,
        ).expect("swimloop must hit resident player cache");
        assert!(std::sync::Arc::ptr_eq(
            &swim.samples,
            &audio.player_cache.get("sound/character/alice/swimloop.wav").unwrap().samples,
        ));
        assert!(world_clips.is_empty() && samples == 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `audio_cue_prefetch`: sounds a level's own code can emit that no authored
/// speaker list or actor animation names. Extend only when a measured window
/// reads one of these on its first play. `audio_level_cues_extra` adds each
/// map's measured first-use clips after this legacy pass; see
/// `measured_level_cues` and `prefetch_level_clips`.
fn level_cues(name: &str) -> Vec<&'static str> {
    let cues: &'static [&'static str] = match name {
        // The clock arena's fight gong and the Hatter's malfunction loop.
        "hatter2" => &[
            "sound/ambience/special/clock_gong_2.wav",
            "sound/character/mad_hatter/death_malfunction.wav",
        ],
        _ => &[],
    };
    cues.to_vec()
}
/// `audio_level_cues_extra`: the measured first-use clips of each map, in measured first-use
/// order, from the `runtime:` decodes of the RC18/RC19 qualification logs (2026-11-16/18).
/// A map keeps its clips only where that map's largest device-measured `cache_bytes`
/// (the `[lg/audio-memory]` peaks of the rc18/rc19 logs) plus the extras stays at least
/// 4 MiB under the 24 MiB cache cap, so no extra can take space a later runtime clip
/// needs, and only clips whose measured first-use decode cost at least 10 ms; the
/// jabberwock idle loop (12.3 MB decoded), every cheaper clip and every clip that does
/// not fit the cue budget stays on the ordinary runtime read-and-decode path. The
/// legacy cue pass always runs first, so these spend only the budget it actually left.
fn measured_level_cues(name: &str) -> &'static [&'static str] {
    match name {
        // peak 11,992,620 + 1,035,580; a4-garden3-01 frames 668/809: 34.48/180.38 ms.
        "garden3" => &[
            "sound/ambience/special/marble1.wav",
            "sound/ambience/special/quake1.wav",
        ],
        // peak 14,578,852 + 1,061,560; a4-gvillage-01 frames 185-625: 18.49-73.22 ms.
        "gvillage" => &[
            "sound/world/mover/roll_2.wav",
            "sound/character/alice/pain_knockdown.wav",
            "sound/world/mover/roll_1.wav",
            "sound/character/cheshire_cat/appear.wav",
        ],
        // peaks 11,276,304 / 7,845,600 + 602,300; a4-tower1/2-01: 67.31, 54.21 / 53.84 ms.
        "tower1" | "tower2" => &[
            "sound/character/cheshire_cat/appear.wav",
            "sound/character/cheshire_cat/disappear.wav",
        ],
        // peak 12,081,600 + 691,140; a4-tower3-01 frames 23/160/204: 68.00/20.37/53.93 ms.
        "tower3" => &[
            "sound/character/cheshire_cat/appear.wav",
            "sound/ambience/special/fork_hit.wav",
            "sound/character/cheshire_cat/disappear.wav",
        ],
        // peak 14,742,456 + 73,696; a4-keep-01 frame 233: 17.93 ms.
        "keep" => &["sound/ambience/special/lift_end.wav"],
        // peak 16,182,576 + 175,496; rw-20261116-wchess1-01 frame 27: 36.59 ms; the
        // spike (7.66 ms) and knife click (4.90 ms) stay runtime, under 10 ms.
        "wchess1" => &["sound/ui/quit_c.wav"],
        _ => &[],
    }
}
/// Every `sound` command of the animation models placed in this map, hostile
/// actors first. Sorted so the retained prefix is identical for identical input.
fn placed_actor_cues(assets: &mut Assets, map: &Bsp, laboratory: bool) -> Vec<String> {
    let mut actors: Vec<(bool, String, String)> = map
        .entities
        .iter()
        .filter_map(|e| {
            let model = e.get("model")?.to_lowercase();
            if !model.ends_with(".tik") {
                return None;
            }
            let class = e.get("classname").map(|c| c.to_lowercase()).unwrap_or_default();
            Some((!class.starts_with("enemies_"), class, model))
        })
        .collect();
    actors.sort();
    actors.dedup();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (_, _, model) in actors {
        let path = format!(
            "models/{}",
            model.trim_start_matches("models/").replace('\\', "/")
        );
        let Ok(mut events) = events::Model::load(assets, &path) else {
            continue;
        };
        // This visit only uses the Hatter as a puppet. Keep the same animation
        // list as the scene loader. A second Hatter restores the full scan.
        if laboratory && path == "models/c_madhatter.tik" {
            let mut placed = map.entities.iter().filter(|e| e.get("model").is_some_and(|m| {
                m.replace('\\', "/").to_ascii_lowercase().trim_start_matches("models/") == "c_madhatter.tik"
            }));
            if placed.next().is_some_and(|e| e.get("targetname").is_some_and(|n| n == "loco_hatter"))
                && placed.next().is_none()
            {
                events.retain(crate::levels::hatter1::PUPPET_CLIPS);
            }
        }
        for sound in events.paths() {
            if seen.insert(sound.to_owned()) {
                out.push(sound.to_owned());
            }
        }
    }
    out
}
const ROCK_CUES: &[&str] = &[
    "sound/character/walking_rock/small/walk.wav",
    "sound/character/walking_rock/small/run.wav",
    "sound/character/walking_rock/large/step1.wav",
    "sound/character/walking_rock/large/step2.wav",
    "sound/character/walking_rock/large/getting_down.wav",
    "sound/character/walking_rock/small/getting_down.wav",
    "sound/character/walking_rock/small/getting_up.wav",
    "sound/character/walking_rock/large/getting_up.wav",
    "sound/ambience/special/quake_step1.wav",
];
const GARDEN1_CUES: &[&str] = &[
    "sound/character/mock_turtle/idle_nosewipe.wav",
    "sound/character/mock_turtle/idle_horn.wav",
    "sound/character/mock_turtle/jump.wav",
    "sound/character/mock_turtle/swim.wav",
];
const UTEMPLE_CUES: &[&str] = &["sound/character/mock_turtle/swim.wav"];
const JLAIR2_CUES: &[&str] = &[
    "sound/character/jabberspawn/idle2.wav",
    "sound/character/jabberwock/idle.wav",
    "sound/character/jabberwock/attack4b.wav",
];
const SKOOL1_CUES: &[&str] = &[
    "sound/character/cardguard/diamond/prj_hit_flesh1.wav",
    "sound/world/mover/flapping_door_loop.wav",
];
const KNIFE_CUES: &[&str] = &[crate::weapons::KNIFE_SPIN, crate::weapons::WEAPON_REAPPEAR];
#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
const ALL_NAMED_CUES: &[&[&str]] = &[
    ROCK_CUES, GARDEN1_CUES, UTEMPLE_CUES, JLAIR2_CUES, SKOOL1_CUES, KNIFE_CUES,
];

/// Availability at load time, including pickups on the destination map.
#[derive(Clone, Copy, Default)]
pub(crate) struct LevelWeapons {
    pub knife: bool,
    pub icewand: bool,
    pub jacks: bool,
}

// Preserve the pre-existing cue priority. Optional combat sounds go last.
const NAMED_GROUPS: usize = 9;
const LAB_EFFECTS: usize = 8;
const STAGED_ACTOR: usize = 4;
const GEAR_WAVE: usize = 5;
const GEAR_ICE: usize = 6;
const GEAR_COMBAT: usize = 7;
// A hit, a death and steam can occur in the same encounter. Keep both
// death variants so the choice of a sound never depends on the replay.
// Group admission leaves RUNTIME_RESERVE untouched even on a full level.
const GEAR_COMBAT_CUES: &[&str] = &[
    "sound/character/clockwork/clk_pain02.wav",
    "sound/character/clockwork/clk_death01.wav",
    "sound/character/clockwork/clk_steam_start.wav",
    "sound/character/clockwork/clk_death02.wav",
];
const GEAR_CUES: &[&str] = &[
    "sound/character/clockwork/clk_ready.wav",
    "sound/character/clockwork/clk_steam_ready.wav",
    "sound/character/clockwork/clk_projectile.wav",
    "sound/character/clockwork/clk_pain03.wav",
    "sound/character/clockwork/clk_pain01.wav",
    "sound/character/clockwork/clk_attack_punch.wav",
];
const RUNTIME_RESERVE: usize = 320 * 1024 / std::mem::size_of::<f32>();
const HATTER_LEVER: &[&str] = &["sound/world/machine/lever1.wav"];
const JACKS_CUES: &[&str] = &[
    "sound/weapon/jacks/jacks_toss.wav",
    "sound/weapon/jacks/jacks_ball_bounce.wav",
    "sound/weapon/jacks/jacks_ricochet1.wav",
];
const JACKS_COMBAT: &[&str] = &[
    JACKS_CUES[0], JACKS_CUES[1], JACKS_CUES[2],
    "sound/weapon/jacks/jacks_flesh1.wav",
];
const ICEWAND_CUES: &[&str] = &[
    "sound/weapon/icewand/icewand_fire.wav",
    "sound/weapon/icewand/icewand_flesh1.wav",
    "sound/weapon/icewand/icewand_world1.wav",
];
const SPIDER_MOTION: &[&str] = &[
    "sound/character/nightmare_spider/land.wav",
    "sound/character/nightmare_spider/walk.wav",
    "sound/character/nightmare_spider/run.wav",
    "sound/character/nightmare_spider/fall.wav",
    "sound/character/nightmare_spider/attack_pounce_land.wav",
];

#[derive(Clone, Copy, Default)]
struct NamedCues {
    paths: &'static [&'static str],
    limit: usize,
}

#[derive(Default)]
struct NamedPrefetch {
    laboratory: bool,
    cues: [NamedCues; NAMED_GROUPS],
    staged_bytes: [usize; NAMED_GROUPS],
    rejected: BTreeMap<&'static str, Option<Clip>>,
}
/// Global Alice player cues measured over 8 ms in the int2 logs and A2 scan,
/// plus the thrown knife's world impact (13.2-13.8 ms on potears2, FIX-A2).
/// Decoded once into a resident cache when `audio_player_prefetch` is enabled
/// so they survive map loads and hit cache on every one-shot, loop, sanity/pain
/// and animation-driven play path.
const PLAYER_CUES: &[&str] = &[
    "sound/character/alice/submerge.wav",
    "sound/character/alice/gasp1.wav",
    "sound/character/alice/swimloop.wav",
    "sound/character/alice/pain1.wav",
    "sound/character/alice/idle_knife_rub.wav",
    "sound/character/alice/idle_knife_spin.wav",
    "sound/character/alice/idle_swish_1.wav",
    "sound/character/alice/idle_swish_2.wav",
    "sound/character/alice/idle_toss.wav",
    "sound/character/alice/idle_knife_click2.wav",
    "sound/weapon/knife/knife_phit_world1.wav",
];
/// Exact mono f32 PCM size of the 11 cues in `PLAYER_CUES` (267,935 samples).
const PLAYER_PREFETCH_BYTES: usize = 1_071_740;

/// `resident`: every cue the player cache holds. `unshared`: the part the level
/// cache does not also charge, so cache bytes plus `unshared` counts each PCM block once.
#[derive(Clone, Copy)]
struct PlayerPcm {
    resident: usize,
    unshared: usize,
}

#[derive(Default)]
struct PlayerCache {
    clips: BTreeMap<String, Clip>,
    samples: usize,
    loaded: bool,
}

impl PlayerCache {
    fn get(&self, path: &str) -> Option<&Clip> {
        self.clips.get(path)
    }
    fn bytes(&self) -> usize {
        self.samples * std::mem::size_of::<f32>()
    }
    /// Resident PCM for the memory logs once the key has loaded the cache. `charged`
    /// names the cues the level cache also counts, as the same shared `Arc`.
    fn pcm(&self, charged: impl Fn(&str) -> bool) -> Option<PlayerPcm> {
        self.loaded.then(|| PlayerPcm {
            resident: self.bytes(),
            unshared: self.clips.iter().filter(|(path, _)| !charged(path))
                .map(|(_, clip)| std::mem::size_of_val(&*clip.samples)).sum(),
        })
    }
    fn ensure(&mut self, map: &str, enabled: bool, mut decode: impl FnMut(&str) -> Option<Clip>) {
        if !enabled {
            return;
        }
        if self.loaded {
            println!(
                "[lg/audio-player-prefetch] map={map} clips={} bytes={} allowance={PLAYER_PREFETCH_BYTES} reused=true",
                self.clips.len(),
                self.bytes(),
            );
            return;
        }
        self.loaded = true;
        for &path in PLAYER_CUES {
            if self.clips.contains_key(path) {
                continue;
            }
            let Some(clip) = decode(path) else {
                continue;
            };
            let size = clip.samples.len() * std::mem::size_of::<f32>();
            if self.bytes() + size > PLAYER_PREFETCH_BYTES {
                continue;
            }
            self.samples += clip.samples.len();
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            proof::decode("player", path, &clip.samples);
            self.clips.insert(path.to_owned(), clip);
        }
        println!(
            "[lg/audio-player-prefetch] map={map} clips={} bytes={} allowance={PLAYER_PREFETCH_BYTES} reused=false",
            self.clips.len(),
            self.bytes(),
        );
    }
}

impl NamedPrefetch {
    fn for_map(name: &str, enabled: bool, knife_available: bool) -> Self {
        if !enabled {
            return Self::default();
        }
        let flavor = match name {
            "potears1" => NamedCues { paths: ROCK_CUES, limit: 574_296 },
            "garden1" => NamedCues { paths: GARDEN1_CUES, limit: 522_488 },
            "utemple" => NamedCues { paths: UTEMPLE_CUES, limit: 80_884 },
            "jlair2" => NamedCues { paths: JLAIR2_CUES, limit: 381_824 },
            "skool1" => NamedCues { paths: SKOOL1_CUES, limit: 247_948 },
            _ => NamedCues::default(),
        };
        let knife = if knife_available {
            NamedCues { paths: KNIFE_CUES, limit: 240_196 }
        } else {
            NamedCues::default()
        };
        let mut out = Self::default();
        out.cues[0] = flavor;
        out.cues[1] = knife;
        out
    }

    fn for_level(name: &str, map: &Bsp, enabled: bool, weapons: LevelWeapons) -> Self {
        let mut out = Self::for_map(name, enabled, weapons.knife);
        if !enabled { return out; }
        let placed = |field: &str, value: &str| map.entities.iter()
            .any(|e| e.get(field).is_some_and(|s| s.eq_ignore_ascii_case(value)));
        match name {
            "hatter1" => {
                if placed("classname", "Objects_Lever") {
                    out.cues[2] = NamedCues { paths: HATTER_LEVER, limit: 274_724 };
                }
                if weapons.jacks {
                    out.cues[3] = NamedCues { paths: JACKS_CUES, limit: 267_128 };
                }
                // Only retain cues already offered by the placed model's animation events.
                out.cues[STAGED_ACTOR] = NamedCues { paths: SPIDER_MOTION, limit: 371_548 };
            }
            "hatter2" if weapons.jacks => {
                // In the arena all four first-use sounds can occur in two
                // seconds. Reserve no space on visits without this toy.
                out.cues[3] = NamedCues { paths: JACKS_COMBAT, limit: 378_580 };
            }
            _ => {}
        }
        out
    }

    fn for_visit(name: &str, map: &Bsp, enabled: bool, weapons: LevelWeapons, gear: bool) -> Self {
        let mut out = if gear && name == "hatter2" || lab::active(name) {
            Self::for_level(name, map, enabled, weapons)
        } else {
            Self::for_map(name, enabled, weapons.knife)
        };
        // Only maps with both scripted launches need the automata's extra sounds.
        if enabled && gear && name == "hatter2"
            && ["clockwork_east", "clockwork_west", "t85", "t86"].iter().all(|&key| {
                map.entities.iter().any(|e| e.get("targetname").is_some_and(|s| s == key))
            })
        {
            out.cues[GEAR_WAVE] = NamedCues { paths: GEAR_CUES, limit: 553_980 };
            out.cues[GEAR_COMBAT] = NamedCues { paths: GEAR_COMBAT_CUES, limit: 689_404 };
            if weapons.icewand {
                out.cues[GEAR_ICE] = NamedCues { paths: ICEWAND_CUES, limit: 406_136 };
            }
        }
        out
    }

    fn stage_reject(&mut self, path: &str, clip: Option<Clip>) {
        let Some((group, named)) = self.cues.iter().enumerate()
            .find_map(|(group, cues)| cues.paths.iter().copied().find(|&cue| cue == path)
                .map(|named| (group, named))) else { return };
        self.rejected.entry(named).or_insert_with(|| {
            clip.filter(|clip| {
                let bytes = std::mem::size_of_val(&*clip.samples);
                if self.staged_bytes[group] + bytes > self.cues[group].limit {
                    return false;
                }
                self.staged_bytes[group] += bytes;
                true
            })
        });
    }

    fn finish(
        mut self,
        name: &str,
        player_cache: &PlayerCache,
        cache: &mut BTreeMap<String, Option<Clip>>,
        cache_samples: &mut usize,
        mut decode: impl FnMut(&str) -> Option<Clip>,
    ) {
        if self.cues.iter().all(|cues| cues.paths.is_empty()) {
            return;
        }
        // Give each group its own allowance after both legacy passes. They still
        // share the same level PCM cap and keep the map's original cue priority.
        let mut clips = [0; NAMED_GROUPS];
        let mut bytes = [0; NAMED_GROUPS];
        for (group, cues) in self.cues.iter().enumerate() {
            // Reserve room for later runtime cues. Decline an optional group
            // before any new reads if its full allowance cannot fit.
            if group >= 2 && *cache_samples + RUNTIME_RESERVE
                + cues.limit / std::mem::size_of::<f32>() > CACHE_SAMPLES {
                continue;
            }
            for &path in cues.paths {
                if cache.contains_key(path) {
                    continue;
                }
                let clip = match self.rejected.remove(path) {
                    Some(staged) => staged,
                    None if group == STAGED_ACTOR => continue,
                    None => decode(path),
                };
                let Some(clip) = clip else { continue };
                let size = std::mem::size_of_val(&*clip.samples);
                if bytes[group] + size > cues.limit || *cache_samples + clip.samples.len() > CACHE_SAMPLES {
                    continue;
                }
                clips[group] += 1;
                bytes[group] += size;
                *cache_samples += clip.samples.len();
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                proof::decode("named", path, &clip.samples);
                cache.insert(path.to_owned(), Some(clip));
                audio_memory(&format!("named:{path}"), *cache_samples,
                    player_cache.pcm(|p| matches!(cache.get(p), Some(Some(_)))), false);
            }
        }
        let allowance: usize = self.cues.iter().map(|cues| cues.limit).sum();
        println!(
            "[lg/audio-named-prefetch] map={name} clips={} bytes={} allowance={allowance} knife_clips={} knife_bytes={}",
            clips.iter().sum::<usize>(), bytes.iter().sum::<usize>(), clips[1], bytes[1],
        );
    }
}
/// `audio_cue_prefetch`: decode the level's own cue clips on the load path, before
/// their first request. `limit` bounds the added decoded bytes; a cue that does not
/// fit is skipped and keeps the ordinary runtime read-and-decode path, so the
/// playback samples and every parameter are unchanged. The whole legacy candidate
/// pass of `559b004` runs first — the level's own code cues, the placed enemy
/// kinds' code tables and Alice's combat cries, then the placed actors' animation
/// sounds — so the prefetched set and bytes are exactly the key-off ones, by
/// construction. `extra` then spends only the budget and cache room that pass
/// actually left on the map's measured first-use clips (`audio_level_cues_extra`),
/// so an extra can never displace a legacy cue. Returns (clips, bytes).
fn prefetch_level_clips(
    assets: &mut Assets,
    name: &str,
    map: &Bsp,
    player_cache: &PlayerCache,
    cache: &mut BTreeMap<String, Option<Clip>>,
    cache_samples: &mut usize,
    limit: usize,
    extra: bool,
    named: &mut NamedPrefetch,
) -> (usize, usize) {
    let mut candidates: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for path in level_cues(name) {
        if seen.insert((*path).to_owned()) {
            candidates.push((*path).to_owned());
        }
    }
    // The placed enemy kinds' own code tables (Ants, corporals, Ladybugs) and
    // Alice's combat cries, exactly the set `audio_combat_preload` names.
    for path in combat_preload(map) {
        if seen.insert(path.to_owned()) {
            candidates.push(path.to_owned());
        }
    }
    for path in placed_actor_cues(assets, map, named.laboratory) {
        if seen.insert(path.clone()) {
            candidates.push(path);
        }
    }
    let (mut clips, mut bytes) = (0usize, 0usize);
    // One admission rule for both passes: a clip that does not fit the budget the
    // clips before it left, or the cache cap, stays on the runtime path.
    let mut admit = |path: &str| {
        if cache.contains_key(path) {
            return;
        }
        let (clip, from_player) = if let Some(clip) = player_cache.get(path) {
            (clip.clone(), true)
        } else {
            match assets.read(path).and_then(decode_clip) {
                Ok(clip) => (clip, false),
                Err(_) => {
                    named.stage_reject(path, None);
                    return;
                }
            }
        };
        let size = clip.samples.len() * std::mem::size_of::<f32>();
        if bytes + size > limit || *cache_samples + clip.samples.len() > CACHE_SAMPLES {
            named.stage_reject(path, Some(clip));
            return;
        }
        bytes += size;
        clips += 1;
        *cache_samples += clip.samples.len();
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        if !from_player {
            proof::decode("prefetch", path, &clip.samples);
        }
        let _ = from_player;
        cache.insert(path.to_owned(), Some(clip));
        audio_memory(&format!("prefetch:{path}"), *cache_samples,
            player_cache.pcm(|p| matches!(cache.get(p), Some(Some(_)))), false);
    };
    for path in &candidates {
        admit(path);
    }
    // `audio_level_cues_extra`: the measured first-use clips, in measured
    // first-use order, spend only what the legacy pass actually left.
    if extra {
        for path in measured_level_cues(name) {
            admit(*path);
        }
    }
    (clips, bytes)
}
/// `audio_cue_prefetch` retains at most this many decoded bytes of level cue
/// samples on top of the authored preload. Six MiB covers the measured fight
/// cues (hatter2: code cues, Alice's combat cries and every Hatter attack are
/// under 2 MiB); the worst map keeps about 20 MiB of heap headroom.
const PREFETCH_BYTES: usize = 6 * 1024 * 1024;
const MAX_PCM: usize = 8_000_000; // 32 MB per decoded effect, with a separate level cache budget.

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub music: f32,
    pub effects: f32,
    pub muted: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            music: 0.5,
            effects: 0.7,
            muted: false,
        }
    }
}
impl Settings {
    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                if key == "muted" {
                    s.muted = value == "true";
                }
                if let Ok(n) = value.parse::<f32>() {
                    if n.is_finite() {
                        match key {
                            "music" => s.music = n.clamp(0., 1.),
                            "effects" => s.effects = n.clamp(0., 1.),
                            _ => {}
                        }
                    }
                }
            }
        }
        s
    }
    pub fn save(self) -> Result<()> {
        std::fs::create_dir_all(settings_path().parent().unwrap())?;
        std::fs::write(
            settings_path(),
            format!(
                "music={}\neffects={}\nmuted={}\n",
                self.music, self.effects, self.muted
            ),
        )?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct Music {
    restart: bool,
    interrupt: bool,
    path: String,
    volume: f32,
    fade: f32,
    looping: bool,
}
#[derive(Clone, Debug)]
struct Speaker {
    path: String,
    origin: Vec3,
    volume: f32,
    /// Authored `min_dist`, or 0 when the entity leaves it to the sound
    /// record (`global/sound0.txt`), as the EXE's sample start does.
    radius: f32,
    random: bool,
    delay: (f32, f32),
    chance: f32,
}
#[derive(Default)]
struct LevelAudio {
    music: BTreeMap<String, Music>,
    speakers: Vec<Speaker>,
    triggered: BTreeMap<String, Vec<Speaker>>,
    /// Ambient speakers that start off (spawnflags bit 32, fgame tests
    /// `spawnflags & 0x21` at `0x10063f6f`). Each `trigger` toggles the loop.
    toggled: BTreeMap<String, Vec<Speaker>>,
}
const GET_SMART_SPEAKERS: [&str; 3] = ["gs_sound3a", "gs_sound4a", "gs_sound5a"];

// Small data-only lexer: quoted paths may contain spaces; // starts a comment outside quotes.
fn words(line: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut present = false;
    let mut chars = line.trim_end_matches('\0').chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            quoted = !quoted;
            present = true;
        } else if !quoted && c == '/' && chars.peek() == Some(&'/') {
            break;
        } else if !quoted && c.is_whitespace() {
            if present {
                out.push(std::mem::take(&mut word));
                present = false;
            }
        } else {
            word.push(c);
            present = true;
        }
    }
    ensure!(!quoted, "Unclosed audio-data quote");
    if present {
        out.push(word);
    }
    Ok(out)
}
fn finite(s: &str) -> Result<f32> {
    let n: f32 = s.parse()?;
    ensure!(n.is_finite(), "Non-finite audio value");
    Ok(n)
}
fn music_cues(text: &str) -> Result<BTreeMap<String, Music>> {
    let mut base = String::new();
    let mut cues = BTreeMap::<String, Music>::new();
    // Definitions can precede their options; resolve paths only after all rows.
    for line in text.lines() {
        let w = words(line)?;
        if w.len() == 2 && w[0] == "path" {
            base = w[1].replace('\\', "/");
        } else if w.len() == 2 && w[1].to_lowercase().ends_with(".mp3") {
            cues.entry(w[0].clone()).or_insert(Music {
                path: w[1].clone(),
                volume: 1.,
                fade: 0.,
                looping: false,
                restart: false,
                interrupt: false,
            });
        }
    }
    for line in text.lines() {
        let w = words(line)?;
        if let Some(m) = w
            .first()
            .and_then(|s| s.strip_prefix('!'))
            .and_then(|s| cues.get_mut(s))
        {
            match w.get(1).map(String::as_str) {
                Some("loop") => m.looping = true,
                Some("restart") => m.restart = true,
                Some("interrupt") => {
                    m.restart = true;
                    m.interrupt = true;
                    m.fade = 0.;
                }
                Some("volume") if w.len() == 3 => m.volume = finite(&w[2])?.clamp(0., 1.),
                Some("fadetime") if w.len() == 3 => m.fade = finite(&w[2])?.clamp(0., 30.),
                _ => (),
            }
        }
    }
    for m in cues.values_mut() {
        m.path = format!("{}/{}", base.trim_end_matches('/'), m.path).to_lowercase();
    }
    Ok(cues)
}
#[cfg(test)]
#[test]
fn action_pair_prefers_action_then_falls_back_to_stock_normal_and_parses_options() {
    let stock = music_cues("path sound/music\nnormal normal.mp3\n!normal loop").unwrap();
    assert_eq!(resolve_music(&stock, Mood::Action, Mood::Normal).unwrap().0, Mood::Normal);
    let extended = music_cues("path sound/music\nnormal normal.mp3\naction combat.mp3\n!action fadetime 5\n!action interrupt\n!normal restart").unwrap();
    let (selected, action) = resolve_music(&extended, Mood::Action, Mood::Normal).unwrap();
    assert_eq!(selected, Mood::Action);
    assert!(action.restart && action.interrupt);
    assert_eq!(action.fade, 0.);
    assert!(extended["normal"].restart && !extended["normal"].interrupt);
}

fn resolve_music(cues: &BTreeMap<String, Music>, requested: Mood, fallback: Mood) -> Option<(Mood, Music)> {
    [requested, fallback].into_iter().filter(|mood| *mood != Mood::None)
        .find_map(|mood| cues.get(mood.name()).cloned().map(|cue| (mood, cue)))
}
/// Story films retain their small MP3 in memory; the video itself is streamed.
pub fn movie_soundtrack(assets: &mut Assets, path: &str) -> Result<Decoder<Cursor<Vec<u8>>>> {
    let bytes = assets.read(path)?;
    let name = path.strip_prefix("video/").unwrap_or(path);
    let name = name.strip_suffix(".mp3").unwrap_or(name);
    eprintln!("movie soundtrack {name}: {} bytes in memory", bytes.len());
    if bytes.len() > 16 * 1024 * 1024 {
        eprintln!("warning: movie soundtrack {name} exceeds 16 MiB in memory");
    }
    Ok(Decoder::new(Cursor::new(bytes))?)
}

#[cfg(test)]
fn music_spec(text: &str) -> Result<Option<Music>> {
    Ok(music_cues(text)?.remove("normal"))
}
fn number(p: &BTreeMap<String, String>, key: &str, default: f32) -> Result<f32> {
    p.get(key).map(|s| finite(s)).unwrap_or(Ok(default))
}
fn speaker_spec(
    p: &BTreeMap<String, String>,
    random: bool,
    sound_key: &str,
) -> Result<Option<Speaker>> {
    let flags = p
        .get("spawnflags")
        .map(|s| s.parse::<u32>())
        .transpose()?
        .unwrap_or(0);
    if !random && flags & 1 == 0 {
        return Ok(None);
    }
    read_speaker(p, random, sound_key)
}
fn read_speaker(
    p: &BTreeMap<String, String>,
    random: bool,
    sound_key: &str,
) -> Result<Option<Speaker>> {
    let Some(path) = p.get(sound_key) else {
        return Ok(None);
    };
    if path.is_empty() {
        return Ok(None);
    }
    let origin = p
        .get("origin")
        .context("Speaker missing origin")?
        .split_whitespace()
        .map(finite)
        .collect::<Result<Vec<_>>>()?;
    ensure!(origin.len() == 3, "Invalid speaker origin");
    let min = number(p, "mindelay", 5.)?.clamp(0.1, 3600.);
    let max = number(p, "maxdelay", 15.)?.clamp(min, 3600.);
    Ok(Some(Speaker {
        path: path.replace('\\', "/").to_lowercase(),
        origin: vec3(origin[0], origin[1], origin[2]),
        volume: number(p, "volume", 1.)?.clamp(0., 1.),
        radius: match number(p, "min_dist", 0.)? {
            r if r > 0. => r.clamp(1., 16384.),
            _ => 0.,
        },
        random,
        delay: (min, max),
        chance: number(p, "chance", 1.)?.clamp(0., 1.),
    }))
}
fn ambient_off(p: &BTreeMap<String, String>) -> bool {
    p.get("spawnflags").and_then(|f| f.parse::<u32>().ok()).is_some_and(|f| f & 0x21 == 0x20)
}
fn sound_specs(text: &str) -> Result<Vec<Speaker>> {
    let mut result = Vec::new();
    for line in text.lines() {
        let w = words(line)?;
        if w.first().map(String::as_str) != Some("spawn") {
            continue;
        }
        ensure!(
            w.len() >= 2 && w.len() % 2 == 0,
            "Invalid sound manager row"
        );
        if !matches!(w[1].as_str(), "TriggerSpeaker" | "RandomSpeaker") {
            continue;
        }
        let p = w[2..]
            .chunks_exact(2)
            .map(|v| (v[0].clone(), v[1].clone()))
            .collect();
        if let Some(s) = speaker_spec(&p, w[1] == "RandomSpeaker", "sound")? {
            result.push(s);
        }
    }
    ensure!(result.len() <= 512, "Too many sound emitters");
    Ok(result)
}
fn relocate_speaker(assets: &Assets, speaker: &mut Speaker) -> bool {
    if assets.contains(&speaker.path) {
        return false;
    }
    let relocated = match speaker.path.as_str() {
        "sound/050800transfer/ambience/ambience_airelement.wav" => {
            Some("sound/ambience/background/ambience_airelement.wav")
        }
        "sound/050800transfer/ambience/ambience_forcefield.wav" => {
            Some("sound/ambience/background/ambience_forcefield.wav")
        }
        _ => None,
    };
    if let Some(path) = relocated.filter(|path| assets.contains(path)) {
        speaker.path = path.into();
        true
    } else {
        false
    }
}
fn add_map_speaker(speakers: &mut Vec<Speaker>, speaker: Speaker, relocated: bool) {
    // The village's obsolete forcefield BSP reference and its sound-manager
    // replacement are 113 units apart. Prefer the authored .snd position/gain.
    // Only migrated legacy references allow this tolerance; separate ordinary
    // emitters (even nearby ones using the same file) must remain independent.
    if !speakers.iter().any(|existing| {
        existing.path == speaker.path
            && existing.random == speaker.random
            && existing.origin.distance(speaker.origin) < if relocated { 128. } else { 1. }
    }) {
        speakers.push(speaker);
    }
}
fn level_spec(assets: &mut Assets, name: &str, map: &Bsp) -> Result<LevelAudio> {
    let mut level = LevelAudio::default();
    // tower3 explicitly reuses hedge1 in the authored map soundtrack command.
    let soundtrack = if name == "tower3" { "hedge1" } else { name };
    let mus = format!("sound/music/{soundtrack}.mus");
    if assets.contains(&mus) {
        level.music = music_cues(std::str::from_utf8(&assets.read(&mus)?)?)?;
    }
    let snd = format!("maps/{name}.snd");
    if assets.contains(&snd) {
        level.speakers = sound_specs(std::str::from_utf8(&assets.read(&snd)?)?)?;
    }
    for speaker in &mut level.speakers {
        relocate_speaker(assets, speaker);
    }
    // .snd is a separate sound-manager layer, alongside map-entity speakers.
    for p in &map.entities {
        let class = p.get("classname").map(String::as_str).unwrap_or("");
        if matches!(class, "sound_speaker" | "sound_randomspeaker") {
            if let Some(mut s) = speaker_spec(p, class == "sound_randomspeaker", "noise")? {
                let relocated = relocate_speaker(assets, &mut s);
                add_map_speaker(&mut level.speakers, s, relocated);
            } else if class == "sound_speaker" && ambient_off(p) {
                if let Some(target) = p.get("targetname").filter(|n| !n.is_empty()) {
                    if let Some(mut spec) = read_speaker(p, false, "noise")? {
                        relocate_speaker(assets, &mut spec);
                        level.toggled.entry(target.clone()).or_default().push(spec);
                    }
                }
            } else if class == "sound_speaker"
                && p.get("spawnflags").is_none_or(|f| f == "0")
            {
                if let Some(target) = p.get("targetname").filter(|n| !n.is_empty()) {
                    if let Some(mut spec) = read_speaker(p, false, "noise")? {
                        relocate_speaker(assets, &mut spec);
                        level.triggered.entry(target.clone()).or_default().push(spec);
                    }
                }
            }
        }
    }
    ensure!(level.speakers.len() <= 512, "Too many sound emitters");
    Ok(level)
}

#[derive(Clone)]
struct Clip {
    samples: Arc<[f32]>,
    rate: u32,
}
/// Exact clip for a looping voice: a clone of the resident samples when present,
/// otherwise one read and decode. `audio_loop_resident` retains that decode in the
/// same bounded level cache used by load-time prefetch, so a reissued loop does not read and decode the file
/// again on a later frame. The samples and every playback parameter stay identical.
fn looping_clip(
    assets: &mut Assets,
    path: &str,
    cache_samples: &mut usize,
    player_cache: &PlayerCache,
    world_clips: &mut BTreeMap<String, Clip>,
    cache_limit: usize,
    retain: bool,
) -> Option<Clip> {
    if let Some(clip) = player_cache.get(path) {
        return Some(clip.clone());
    }
    if let Some(clip) = world_clips.get(path) {
        return Some(clip.clone());
    }
    let late = crate::spike_log::on().then(std::time::Instant::now);
    let decoded = assets.read(path).and_then(decode_clip);
    if let Some(start) = late {
        crate::spike_log::late(crate::spike_log::AUDIO_CLIP, start.elapsed().as_secs_f64() * 1000.,
            Some(path), decoded.as_ref().ok().map(|c| c.samples.len() * 4));
    }
    let clip = decoded.ok()?;
    if retain && *cache_samples + clip.samples.len() <= cache_limit {
        *cache_samples += clip.samples.len();
        world_clips.insert(path.to_owned(), clip.clone());
        audio_memory(&format!("loop:{path}"), *cache_samples,
            player_cache.pcm(|p| world_clips.contains_key(p)), true);
    }
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    proof::decode("loop", path, &clip.samples);
    Some(clip)
}
fn decode_clip(data: Vec<u8>) -> Result<Clip> {
    decode_clip_with(data, block::settings().wav_direct)
}
/// `direct` reads 8/16-bit integer PCM WAVs without the per-sample rodio iterator. It only
/// takes files the rodio path decodes successfully, and yields the same samples bit for bit.
fn decode_clip_with(data: Vec<u8>, direct: bool) -> Result<Clip> {
    let _r13_memory = crate::allocation_census::Scope::new(7);
    let fast = direct.then(|| wav::parse(&data)).flatten().filter(|w| {
        (1..=2).contains(&w.channels) && (8000..=96000).contains(&w.rate)
            && w.len() != 0 && w.len() <= MAX_PCM
    }).map(|w| (w.mono(), w.rate));
    let (mono, rate) = match fast {
        Some(clip) => clip,
        None => rodio_mono(data)?,
    };
    // Integer-ratio clips stay at their native rate in the level cache; the block
    // effect interpolates them on the fly with the same arithmetic as below.
    let (mono, rate) = if block::settings().preresample && block::step(rate).is_none() {
        let n = ((mono.len() as u64 * 44100 / rate as u64) as usize).max(1);
        ensure!(n <= MAX_PCM, "Resampled sound too large");
        (resample_linear(&mono, rate), 44100)
    } else {(mono,rate)};
    Ok(Clip { samples: mono.into(), rate })
}
fn rodio_mono(data: Vec<u8>) -> Result<(Vec<f32>, u32)> {
    let decoder = Decoder::new(Cursor::new(data))?;
    let channels = decoder.channels() as usize;
    let rate = decoder.sample_rate();
    ensure!(
        (1..=2).contains(&channels) && (8000..=96000).contains(&rate),
        "Unsupported audio layout"
    );
    let pcm = decoder
        .convert_samples::<f32>()
        .take(MAX_PCM + 1)
        .collect::<Vec<_>>();
    ensure!(
        !pcm.is_empty() && pcm.len() <= MAX_PCM && pcm.len() % channels == 0,
        "Empty or oversized sound"
    );
    ensure!(
        pcm.iter().all(|s| s.is_finite()),
        "Non-finite decoded sound"
    );
    let mono = pcm
        .chunks_exact(channels)
        .map(|s| s.iter().sum::<f32>() / channels as f32)
        .collect::<Vec<_>>();
    Ok((mono, rate))
}
/// Character voices placed as map speakers (idle chatter such as the Queen's
/// `q2_idle.wav`) are speech, never ambience the voice cap may cull.
fn speech(path: &str) -> bool {
    path.starts_with("sound/character/")
}
/// Linear interpolation of a decoded mono clip to 44.1 kHz.
fn resample_linear(mono: &[f32], rate: u32) -> Vec<f32> {
    let n = ((mono.len() as u64 * 44100 / rate as u64) as usize).max(1);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let pos=i as u64*rate as u64;
        let j=(pos/44100) as usize;
        let f=(pos%44100) as f32/44100.;
        let a=mono[j]; let b=mono[(j+1).min(mono.len()-1)];
        out.push(a+(b-a)*f);
    }
    out
}
struct Pan {
    left: AtomicU32,
    right: AtomicU32,
}
impl Pan {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            left: AtomicU32::new(1f32.to_bits()),
            right: AtomicU32::new(1f32.to_bits()),
        })
    }
    fn set(&self, left: f32, right: f32) {
        self.left.store(left.to_bits(), Ordering::Relaxed);
        self.right.store(right.to_bits(), Ordering::Relaxed);
    }
}
struct Pcm {
    clip: Clip,
    index: usize,
    looping: bool,
    pan: Arc<Pan>,
}
impl Iterator for Pcm {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.index / 2 >= self.clip.samples.len() {
            if self.looping {
                self.index = 0;
            } else {
                return None;
            }
        }
        let gain = if self.index % 2 == 0 {
            &self.pan.left
        } else {
            &self.pan.right
        };
        let sample =
            self.clip.samples[self.index / 2] * f32::from_bits(gain.load(Ordering::Relaxed));
        self.index += 1;
        Some(sample)
    }
}
impl Source for Pcm {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        2
    }
    fn sample_rate(&self) -> u32 {
        self.clip.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        if self.looping {
            None
        } else {
            Some(Duration::from_secs_f64(
                self.clip.samples.len() as f64 / self.clip.rate as f64,
            ))
        }
    }
}

// Monitor only our application's mixed samples, never the microphone/system loopback.
#[derive(Default)]
struct MonitorData {
    samples: Mutex<Vec<f32>>,
    count: AtomicU64,
    peak: AtomicU32,
}
struct Monitor<S> {
    source: S,
    data: Arc<MonitorData>,
    block: Vec<f32>,
    record: bool,
}
impl<S> Monitor<S> {
    fn flush(&mut self) {
        self.data
            .count
            .fetch_add(self.block.len() as u64, Ordering::Relaxed);
        let peak = self.block.iter().fold(0f32, |p, s| p.max(s.abs()));
        self.data.peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
        if self.record {
            let mut target = self.data.samples.lock().unwrap();
            let n = self
                .block
                .len()
                .min((44100usize * 2 * 30).saturating_sub(target.len()));
            target.extend_from_slice(&self.block[..n]);
        }
        self.block.clear();
    }
}
impl<S: Source<Item = f32>> Iterator for Monitor<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        // The buffered producer uses pcm_block; this is the direct device path.
        #[cfg(target_os = "vita")]
        if self.block.is_empty() {
            crate::skin_worker::audio_callback_startup();
        }
        let sample = acoustics::limit(self.source.next().unwrap_or(0.));
        self.block.push(sample);
        if self.block.len() == 1024 {
            self.flush();
        }
        Some(sample)
    }
}
impl output::PcmSource for Monitor<output::Mixer> {
    fn pcm_block(&mut self, epoch: u32) -> output::Block {
        let mut pcm = self.source.premix(epoch);
        // Limiting is nonlinear: prepare both sums independently, never
        // subtract movie samples from a limited mix in the device callback.
        for sample in &mut pcm.samples {
            *sample = acoustics::limit(*sample);
            self.block.push(*sample);
            if self.block.len() == output::SAMPLES { self.flush(); }
        }
        if let Some(samples) = &mut pcm.without_movie {
            for sample in samples { *sample = acoustics::limit(*sample); }
        }
        // Capture records the producer's normal premix, before the callback's
        // later selective revocation. It is not final device PCM evidence.
        pcm
    }
}
impl<S: Source<Item = f32>> Source for Monitor<S> {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        2
    }
    fn sample_rate(&self) -> u32 {
        44100
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}
impl<S> Drop for Monitor<S> {
    fn drop(&mut self) {
        self.flush();
    }
}
struct Playback {
    _stream: Option<OutputStream>,
    mixer: output::Control,
    _worker: Option<output::Worker>,
}
impl Playback {
    fn open(data: Arc<MonitorData>, record: bool) -> Result<Self> {
        let host = rodio::cpal::default_host();
        let default = host.default_output_device().context("No default audio output device")?;
        // Keep the default-first fallback, but record the configuration that
        // actually opened, rather than a guessed mixer or device sample rate.
        let mut devices = vec![default];
        if let Ok(others) = host.output_devices() { devices.extend(others); }
        let mut opened = None;
        let mut failure = String::new();
        for device in devices {
            let result = device.default_output_config().map_err(anyhow::Error::from)
                .and_then(|config| {
                    let rate = config.sample_rate().0;
                    let channels = config.channels();
                    let stream = OutputStream::try_from_device_config(&device, config)?;
                    println!("Audio device opened: {} / {} Hz / {} channels",
                        device.name().unwrap_or_else(|_| "unnamed".into()), rate, channels);
                    Ok(stream)
                });
            match result {
                Ok(stream) => { opened = Some(stream); break; }
                Err(error) => failure = format!("{error:#}"),
            }
        }
        let (stream, handle) = opened.with_context(|| format!("No usable audio output: {failure}"))?;
        let (mixer, mut source) = output::mixer();
        let jobs = source.acoustics.take();
        let monitor = Monitor { source, data, block: Vec::with_capacity(1024), record };
        #[cfg(feature = "vita_renderer")]
        let buffered = crate::render::vita_renderer::config().audio_pcm_worker;
        #[cfg(not(feature = "vita_renderer"))]
        let buffered = false;
        let worker = if buffered {
            let (worker, callback) = output::buffered_audio(monitor, mixer.metrics.clone(), jobs)?;
            handle.play_raw(callback)?;
            Some(worker)
        } else {
            handle.play_raw(monitor)?;
            None
        };
        let config=block::settings();
        eprintln!("[lg/audio-offmain] requested={} active={} mode=static-traces-only pcm-priority=first",config.offmain,buffered && config.offmain);
        eprintln!("[lg/audio-policy] block_mix={} preresample={} block_parameters={} ambient_cap={} cull_gain={} producer_priority={} producer_affinity={:#x} cushion_blocks={} cushion_ms={:.3}",config.mix,config.preresample,config.parameters,config.voices,config.gain,config.priority,config.affinity,config.cushion,config.cushion as f64*512./44.1);
        eprintln!("[lg/audio-output] buffered={buffered} callback_shared_game_locks=0 game_audio_lock_attempts=0 game_audio_lock_wait_max_us=0");
        Ok(Self { _stream: Some(stream), mixer, _worker: worker })
    }
    fn sink(&self) -> Sink {
        self.mixer.sink()
    }
}
struct Emitter {
    spec: Speaker,
    range: spatial::Range,
    clip: Clip,
    pan: Arc<Pan>,
    sink: Sink,
    remaining: f32,
    acoustics: Arc<acoustics::Controls>,
    obstruction: f32,
}

struct Effect {
    sink: Sink,
    pan: Arc<Pan>,
    acoustics: Arc<acoustics::Controls>,
    origin: Option<Vec3>,
    volume: f32,
    distance: spatial::Range,
    obstruction: f32,
}
pub struct LoopCue {
    pub clock: Option<f32>,
    pub id: usize,
    pub path: &'static str,
    pub origin: Vec3,
}
fn authored_loop_mix(cue: &LoopCue) -> Option<(f32, spatial::Range)> {
    let (volume, minimum) = match cue.path {
        // Both king ball variants declare the same loop parameters.
        "sound/character/chess_piece/king/king_ball_loop.wav" => (0.6, 64.),
        // Queen blaster carries a projectile-age clock, unlike the Alice mallet
        // projectile using the same sample. Its three clips all specify this mix.
        "sound/weapon/mallet/mallet_ball_loop.wav" if cue.clock.is_some() => (0.3, 512.),
        _ => return None,
    };
    Some((volume, spatial::Range::from_min(minimum)))
}
/// A start-off ambient speaker; `trigger` toggles it (see `LevelAudio::toggled`).
struct ToggledSpeaker {
    path: &'static str,
    origin: Vec3,
    volume: f32,
    range: spatial::Range,
}
const TOGGLED_LOOP_ID: usize = 900_000;
/// Loop cues carry static paths. Map speaker paths are interned once per
/// distinct path in this owner's set, so repeated level loads do not grow it.
fn intern(paths: &mut BTreeSet<&'static str>, path: &str) -> &'static str {
    if let Some(&known) = paths.get(path) {
        return known;
    }
    let leaked: &'static str = Box::leak(path.to_owned().into_boxed_str());
    paths.insert(leaked);
    leaked
}
struct Loop {
    clock: Option<f32>,
    path: &'static str,
    effect: Effect,
}
struct Request {
    path: String,
    origin: Option<Vec3>,
    volume: f32,
    distance: spatial::Range,
}
struct FadingMusic {
    sink: Sink,
    volume: f32,
    elapsed: f32,
    duration: f32,
}

pub struct Audio {
    playback: Option<Playback>,
    scene_presented: bool,
    dialogue: dialogue::Dialogue,
    sound_defaults: spatial::Defaults,
    story_voices: BTreeMap<String, voice::Pcm>,
    music: Option<(Sink, Music)>,
    director: SavedMusic,
    applied_pair: Option<Pair>,
    played_mood: Option<Mood>,
    mood_override: bool,
    emitters: Vec<Emitter>,
    triggered: BTreeMap<String, Vec<Speaker>>,
    toggled: BTreeMap<String, Vec<ToggledSpeaker>>,
    toggled_mix: BTreeMap<usize, (f32, spatial::Range)>,
    /// Kept across level loads; see `intern`.
    interned: BTreeSet<&'static str>,
    effects: Vec<Effect>,
    pending: Vec<Request>,
    missing: BTreeSet<String>,
    cache_samples: usize,
    cache_limit: usize,
    limit_rejects: usize,
    transient_decodes: usize,
    prefetch_clips: usize,
    prefetch_bytes: usize,
    retiring: Vec<FadingMusic>,
    cues: BTreeMap<String, Music>,
    room: f32,
    acoustic_clock: f32,
    static_cache: Option<Box<static_cache::Cache>>,
    submerged: bool,
    last_sanity: Option<f32>,
    reaction_gate: reaction::Gate,
    reaction: Option<Effect>,
    swim_bed: Option<Sink>,
    loops: BTreeMap<usize, Loop>,
    world_sounds: world::State,
    resolved: u64,
    clips: Vec<Option<Clip>>,
    world_clips: BTreeMap<String, Clip>,
    player_cache: PlayerCache,
    pub settings: Settings,
    pub status: String,
    fade_elapsed: f32,
    footstep_aliases: footstep::Aliases,
    swim_clock: f32,
    rng: u32,
    monitor: Arc<MonitorData>,
    capture: Option<PathBuf>,
    steps: u64,
    jumps: u64,
    landings: u64,
}
pub(crate) struct TransitionCheckpoint {
    fade_elapsed: f32, scene_presented: bool,
    music_position: Option<Duration>,
    director: SavedMusic,
    applied_pair: Option<Pair>,
    played_mood: Option<Mood>,
    mood_override: bool,
}
#[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
thread_local!{static SAH_MIXER:std::cell::RefCell<Option<output::Mixer>>=const{std::cell::RefCell::new(None)};}
impl Audio {
    fn player_pcm(&self) -> Option<PlayerPcm> {
        self.player_cache.pcm(|path| self.world_clips.contains_key(path))
    }
    pub(crate) fn census_payload(&self)->serde_json::Value {
        let mut payload = self.census_level_payload();
        // Key on only: the resident player cues outlive the level cache counted above.
        if let Some(player) = self.player_pcm() {
            payload["player_pcm_bytes"] = player.resident.into();
            payload["audio_pcm_bytes"] = (self.cache_samples * 4 + player.unshared).into();
        }
        payload
    }
    fn census_level_payload(&self)->serde_json::Value {
        serde_json::json!({"cache_pcm_bytes":self.cache_samples*4,"cache_limit_bytes":self.cache_limit*4,
            "world_clips":self.world_clips.len(),"retiring_sinks":self.retiring.len(),
            "effects":self.effects.len(),"ambient_emitters":self.emitters.len(),
            "music_streams_sampled":music::STATS.streams.load(std::sync::atomic::Ordering::Relaxed),
            "music_ring_bytes_per_stream":65536*4,"music_worker_stack_bytes":1024*1024,
            "worker_inventory":output::census_payload(),
            "scope":"PCM sample payload, not sinks/DSP/decoder overhead; audio constructor/load exclusive-net brackets include those"})
    }

    #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
    pub(crate) fn memory_counts(&self) -> [usize; 5] {
        [self.cache_samples, self.world_clips.len(), self.retiring.len(), self.effects.len(), self.emitters.len()]
    }
    pub(crate) fn transition_checkpoint(&self) -> TransitionCheckpoint {
        TransitionCheckpoint { fade_elapsed: self.fade_elapsed,
            scene_presented: self.scene_presented,
            music_position: self.music.as_ref().map(|(s, _)| s.get_pos()),
            director: self.director, applied_pair: self.applied_pair, played_mood: self.played_mood,
            mood_override: self.mood_override }
    }
    /// Release decoded level PCM while retaining the bounded music sources.
    /// Commit retires these at load(); rollback keeps their decoder and clock.
    pub(crate) fn release_scene(&mut self) {
        let music = self.music.take();
        let fade = self.fade_elapsed;
        if let Some((sink, _)) = &music { sink.pause(); }
        self.release_level();
        self.music = music;
        self.fade_elapsed = fade;
    }
    pub(crate) fn restore_transition(&mut self, checkpoint: TransitionCheckpoint) {
        self.fade_elapsed = checkpoint.fade_elapsed;
        self.scene_presented = checkpoint.scene_presented;
        self.director = checkpoint.director;
        self.applied_pair = checkpoint.applied_pair;
        self.played_mood = checkpoint.played_mood;
        self.mood_override = checkpoint.mood_override;
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        eprintln!("[lg/transition-audio] music_source_retained=true before_ns={:?} after_ns={:?}",
            checkpoint.music_position.map(|p|p.as_nanos()), self.music.as_ref().map(|(s,_)|s.get_pos().as_nanos()));
        let _ = checkpoint.music_position;
    }
    pub(crate) fn reload_failed_transition(&mut self, assets: &mut Assets, name: &str, map: &Bsp, weapons: LevelWeapons) {
        let music = self.music.take();
        let retiring = std::mem::take(&mut self.retiring);
        let cues = std::mem::take(&mut self.cues);
        self.load_for_inventory(assets, name, map, weapons);
        self.music = music;
        self.retiring = retiring;
        self.cues = cues;
    }
    /// Binding observes only events AFTER activation. Playback may already be
    /// running; no earlier counter values or audio lifetime are reconstructed.
    #[cfg(feature = "native_timing")]
    pub fn bind_native_counters(&self, timing: &mut crate::native_timing::Session) {
        timing.with(|r| r.bind_raw_counters(
            self.playback.as_ref().filter(|p| p._worker.is_some()).map(|p| &p.mixer.metrics.raw_starvation),
            block::settings().music_thread.then_some(&music::RAW_UNDERRUNS),
        ));
        timing.with(|r| {
            if r.producer_requested {
                if let Some(owner)=&mut r.audio_producer {owner.status="DuplicateSessionClaim";return;}
                r.audio_producer = Some(Box::new(match self.playback.as_ref().and_then(|p| p._worker.as_ref()) {
                    Some(worker) => worker.prepare_native(&mut r.clock,r.run_id),
                    None => crate::native_timing::audio_producer::Owner::unavailable("NoBufferedWorker"),
                }));
                r.audio_producer.as_mut().unwrap().associate_counters(r.raw_counters.as_ref());
                if r.actual_storage_bytes()+crate::native_timing::AUX_RESERVE>crate::native_timing::BUDGET {
                    r.audio_producer.as_mut().unwrap().status="AllocationBudgetExceeded";
                }
            }
        });
    }
    pub fn new(disabled: bool, capture: Option<PathBuf>) -> Self {
        let _r13_memory = crate::allocation_census::Scope::new(6);
        let monitor = Arc::new(MonitorData::default());
        if capture.is_some() {
            monitor.samples.lock().unwrap().reserve(44100 * 2 * 30);
        }
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        let silent = if std::env::var_os("LOOKING_GLASS_SAH_SILENT_AUDIO").is_some() {
            let (mixer,source)=output::mixer();SAH_MIXER.with(|s|*s.borrow_mut()=Some(source));
            Some((Some(Playback{_stream:None,mixer,_worker:None}),"Silent deterministic collision probe".into()))
        }else{None};
        #[cfg(not(all(feature="sim_maps_probe",not(target_os="vita"))))]
        let silent:Option<(Option<Playback>,String)>=None;
        let (playback, status) = if let Some(silent)=silent {silent} else if disabled {
            (None, "Sound disabled by launch option".into())
        } else {
            match Playback::open(monitor.clone(), capture.is_some()) {
                Ok(p) => (Some(p), "Sound ready".into()),
                Err(e) => {
                    eprintln!("Audio output unavailable: {e:#}");
                    (None, "No audio output available".into())
                }
            }
        };
        Self {
            playback,
            scene_presented: true,
            dialogue: Default::default(),
            sound_defaults: Default::default(),
            story_voices: BTreeMap::new(),
            music: None,
            director: SavedMusic::default(),
            applied_pair: None,
            played_mood: None,
            mood_override: false,
            emitters: Vec::new(),
            triggered: BTreeMap::new(),
            toggled: BTreeMap::new(),
            toggled_mix: BTreeMap::new(),
            interned: BTreeSet::new(),
            effects: Vec::new(),
            pending: Vec::new(),
            missing: BTreeSet::new(),
            cache_samples: 0,
            cache_limit: CACHE_SAMPLES,
            limit_rejects: 0,
            transient_decodes: 0,
            prefetch_clips: 0,
            prefetch_bytes: 0,
            retiring: Vec::new(),
            cues: BTreeMap::new(),
            room: 0.,
            acoustic_clock: 0.,
            static_cache: block::settings().static_cache.then(|| Box::new(static_cache::Cache::new())),
            submerged: false,
            last_sanity: None,
            reaction_gate: reaction::Gate::default(),
            reaction: None,
            swim_bed: None,
            loops: BTreeMap::new(),
            world_sounds: world::State::default(),
            resolved: 0,
            clips: vec![None; 4],
            world_clips: BTreeMap::new(),
            player_cache: PlayerCache::default(),
            settings: std::fs::read_to_string(settings_path())
                .map(|s| Settings::parse(&s))
                .unwrap_or_default(),
            status,
            fade_elapsed: 0.,
            footstep_aliases: footstep::Aliases::default(),
            swim_clock: 0.,
            rng: 0x137bc459,
            monitor,
            capture,
            steps: 0,
            jumps: 0,
            landings: 0,
        }
    }
    pub fn load(&mut self, assets: &mut Assets, name: &str, map: &Bsp, knife_available: bool) {
        self.load_for_inventory(assets, name, map, LevelWeapons { knife: knife_available, ..Default::default() });
    }

    pub(crate) fn load_for_inventory(&mut self, assets: &mut Assets, name: &str, map: &Bsp, weapons: LevelWeapons) {
        let _r13_memory = crate::allocation_census::Scope::new(6);
        self.release_level();
        let started = std::time::Instant::now();
        if self.playback.is_none() {
            audio_memory(&format!("level:{name}:disabled"), self.cache_samples, self.player_pcm(), false);
            return;
        }
        if let Err(e) = self.load_inner(assets, name, map, weapons) {
            eprintln!("Audio level error in {name}: {e:#}");
            self.status = "Some level audio could not be loaded".into();
        }
        audio_memory(&format!("level:{name}"), self.cache_samples, self.player_pcm(), false);
        eprintln!("[lg/audio-load] level={name} elapsed_ms={:.3}", started.elapsed().as_secs_f64() * 1000.);
    }
    /// The same level boundary as load(), before destination scene construction.
    /// Keep the output/mixer, settings and paused retiring music for the normal fade.
    pub(crate) fn release_level(&mut self) {
        game_stage(5);
        let _stage=UpdateStage;
        self.dialogue = Default::default();
        self.story_voices.clear();
        if let Some(cache) = &mut self.static_cache { cache.reset(); }
        if let Some(client) = self.playback.as_mut().and_then(|p| p.mixer.acoustics.as_mut()) { client.reset(); }
        self.retire_music();
        self.director = SavedMusic::default();
        self.applied_pair = None;
        self.played_mood = None;
        self.mood_override = false;
        self.scene_presented = false;
        for old in &self.retiring { old.sink.pause(); }
        self.world_sounds = world::State::default();
        self.pending.clear();
        self.missing.clear();
        self.cache_samples = 0;
        self.cache_limit = CACHE_SAMPLES;
        self.limit_rejects = 0;
        self.transient_decodes = 0;
        self.prefetch_clips = 0;
        self.prefetch_bytes = 0;
        self.last_sanity = None;
        self.reaction_gate = reaction::Gate::default();
        self.reaction = None;
        self.swim_bed = None;
        self.loops.clear();
        self.acoustic_clock = 0.;
        self.room = 0.;
        self.emitters.clear();
        self.triggered.clear();
        self.toggled.clear();
        self.toggled_mix.clear();
        self.effects.clear();
        self.clips = vec![None; 4];
        self.world_clips.clear();
        // Keep self.player_cache resident across map loads.
        self.fade_elapsed = 0.;
        self.swim_clock = 0.;
    }
    fn load_inner(&mut self, assets: &mut Assets, name: &str, map: &Bsp, weapons: LevelWeapons) -> Result<()> {
        let spec = level_spec(assets, name, map)?;
        self.triggered = spec.triggered;
        // Player TIKI aliases are global; stock data registers no footstep_* alias.
        self.footstep_aliases = assets.read("models/alice.tik")
            .map(|b| footstep::Aliases::parse(&String::from_utf8_lossy(&b)))
            .unwrap_or_default();
        if assets.contains("global/sound0.txt") {
            self.sound_defaults = spatial::Defaults::parse(&String::from_utf8_lossy(&assets.read("global/sound0.txt")?))?;
        }
        let mut toggled = BTreeMap::new();
        for (target, speakers) in spec.toggled {
            let speakers = speakers.iter().map(|s| ToggledSpeaker {
                path: intern(&mut self.interned, &s.path), origin: s.origin, volume: s.volume, range: self.speaker_range(s),
            }).collect();
            toggled.insert(target, speakers);
        }
        self.toggled = toggled;
        let mut failures = 0;
        self.cues = spec.music;
        self.play_pair(assets, Pair::default(), false)?;
        self.player_cache.ensure(name, block::settings().player_prefetch, |path| {
            assets.read(path).and_then(decode_clip).ok()
        });
        let mut cache: BTreeMap<String, Option<Clip>> = BTreeMap::new();
        let mut cache_samples = 0;
        let laboratory = lab::active(name);
        let story_room = if laboratory { lab::STORY_ROOM / std::mem::size_of::<f32>() } else { 0 };
        self.cache_limit = CACHE_SAMPLES - story_room;
        #[cfg(feature = "vita_renderer")]
        let summary_only = crate::render::vita_renderer::config().load_audio_summary_only;
        #[cfg(not(feature = "vita_renderer"))]
        let summary_only = false;
        let mut alice_sounds = events::Model::load(assets, "models/alice.tik")?;
        crate::character::retain_motion_sounds(&mut alice_sounds);
        let combat = if block::settings().combat_preload { combat_preload(map) } else { Vec::new() };
        // Preload authored emitters and core player cues. Global enemy/weapon
        // libraries belong to unrelated levels too; prepare() resolves those on
        // actual requests, retaining them only while the same 24 MiB budget fits.
        for path in PICKUP_EFFECTS.iter().copied()
            .chain(spec.speakers.iter().map(|s| s.path.as_str()))
            .chain(EFFECTS)
            .chain(alice_sounds.paths())
            .chain(
                map.entities
                    .iter()
                    .filter_map(|e| e.get("sound_move").map(String::as_str)),
            )
            .chain(combat.iter().copied())
        {
            if cache.contains_key(path) {
                continue;
            }
            let (decoded, from_player) = if let Some(clip) = self.player_cache.get(path) {
                (Ok(clip.clone()), true)
            } else {
                (assets.read(path).and_then(decode_clip), false)
            };
            let result = decoded.and_then(|mut clip| {
                let shared = laboratory && lab::reuse_pickup(&cache, path, &mut clip);
                if !shared {
                    ensure!(
                        cache_samples + clip.samples.len() <= self.cache_limit,
                        "Level audio cache limit reached"
                    );
                    cache_samples += clip.samples.len();
                }
                if !summary_only {
                    audio_memory(&format!("preload:{path}"), cache_samples,
                        self.player_cache.pcm(|p| matches!(cache.get(p), Some(Some(_)))), false);
                }
                Ok(clip)
            });
            match result {
                Ok(clip) => {
                    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                    if !from_player {
                        proof::decode("preload", path, &clip.samples);
                    }
                    let _ = from_player;
                    cache.insert(path.into(), Some(clip));
                }
                Err(e) => {
                    failures += 1;
                    if e.to_string().contains("cache limit") {
                        self.limit_rejects += 1;
                    }
                    eprintln!("Sound unavailable: {path}: {e:#}");
                    cache.insert(path.into(), None);
                    // Pickup misses must never retry a decode during play.
                    // Other level sounds retain their existing fallback policy.
                    if PICKUP_EFFECTS.contains(&path) { self.missing.insert(path.into()); }
                }
            }
        }
        let options = block::settings();
        let mut named = NamedPrefetch::for_visit(
            name, map, options.named_prefetch, weapons, options.gear_prefetch,
        );
        // The prefetch helpers check the original ceiling. Charge the story's
        // reservation while they admit cues, then keep actual effect bytes.
        cache_samples += story_room;
        if laboratory {
            lab::select(&mut named, weapons);
        }
        if block::settings().cue_prefetch {
            let limit = if laboratory { lab::CUE_LIMIT } else { PREFETCH_BYTES };
            let (clips, bytes) = prefetch_level_clips(
                assets, name, map, &self.player_cache, &mut cache, &mut cache_samples, limit,
                block::settings().level_cues_extra, &mut named,
            );
            self.prefetch_clips = clips;
            self.prefetch_bytes = bytes;
            println!(
                "[lg/audio-prefetch] map={name} clips={clips} bytes={bytes} cap_bytes={limit} cache_bytes={}",
                (cache_samples - story_room) * std::mem::size_of::<f32>()
            );
        }
        named.finish(name, &self.player_cache, &mut cache, &mut cache_samples, |path| {
            assets.read(path).and_then(decode_clip).ok()
        });
        self.cache_samples = cache_samples - story_room;
        if laboratory {
            println!("[lg/lab-audio] effects={} effect_limit={} story_reserve={}",
                self.cache_samples * 4, self.cache_limit * 4, lab::STORY_ROOM);
        }
        self.world_clips = cache
            .iter()
            .filter_map(|(path, clip)| clip.clone().map(|c| (path.clone(), c)))
            .collect();
        self.add_speakers(spec.speakers, &cache);
        self.clips = EFFECTS
            .iter()
            .map(|p| cache.get(*p).and_then(Clone::clone))
            .collect();
        self.status = if failures == 0 {
            "Sound ready".into()
        } else {
            format!("{failures} sound files unavailable")
        };
        println!(
            "Audio {name}: {} ambient emitters, {} player effects, {failures} unavailable files",
            self.emitters.len(),
            self.clips.iter().flatten().count()
        );
        Ok(())
    }
    /// Positive authored minimum distance, else the per-sound record.
    fn speaker_range(&self, speaker: &Speaker) -> spatial::Range {
        if speaker.radius > 0. {
            spatial::Range::from_min(speaker.radius)
        } else {
            self.sound_defaults.cue(&speaker.path).0
        }
    }
    /// One paused sink per map speaker; character speech is never ambience.
    fn add_speakers(&mut self, speakers: Vec<Speaker>, cache: &BTreeMap<String, Option<Clip>>) {
        for speaker in speakers {
            if let Some(clip) = cache.get(&speaker.path).and_then(Clone::clone) {
                let Some(playback) = self.playback.as_ref() else { return };
                let sink = playback.sink();
                if !speech(&speaker.path) {
                    sink.set_ambient();
                }
                sink.pause();
                sink.set_volume(0.);
                let pan = Pan::new();
                let acoustics = acoustics::Controls::new();
                if !speaker.random {
                    sink.append_effect(Pcm {
                            clip: clip.clone(),
                            index: 0,
                            looping: true,
                            pan: pan.clone(),
                        }, acoustics.clone());
                }
                let remaining =
                    speaker.delay.0 + random(&mut self.rng) * (speaker.delay.1 - speaker.delay.0);
                let range = self.speaker_range(&speaker);
                self.emitters.push(Emitter {
                    range,
                    spec: speaker,
                    clip,
                    pan,
                    sink,
                    remaining,
                    acoustics,
                    obstruction: 0.,
                });
            }
        }
    }
    /// Called only after the viewer has yielded a complete world/HUD frame.
    pub fn scene_presented(&mut self) {
        if !self.scene_presented {
            self.scene_presented = true;
            eprintln!("[lg/audio-load] scene_presented=true level_sinks_ready=true");
        }
    }
    pub fn update(&mut self, dt: f32, listener: Vec3, yaw: f32, paused: bool, voice_paused: bool) {
        self.update_clocks(dt, dt, listener, yaw, paused, voice_paused);
    }
    pub fn update_clocks(
        &mut self,
        dt: f32,
        world_dt: f32,
        listener: Vec3,
        yaw: f32,
        paused: bool,
        voice_paused: bool,
    ) {
        game_stage(1);
        let _stage=UpdateStage;
        let paused = paused || !self.scene_presented;
        let dt = if paused { 0. } else { dt.clamp(0., 0.25) };
        let world_dt = world_dt.clamp(0., dt);
        self.fade_elapsed += dt;
        self.reaction_gate.tick(dt);
        let master = if self.settings.muted { 0. } else { 1. };
        if let Some((sink, music)) = &self.music {
            set_paused(sink, paused);
            let fade = if music.fade > 0. {
                (self.fade_elapsed / music.fade).min(1.)
            } else {
                1.
            };
            sink.set_volume(master * self.settings.music * music.volume * fade * self.director.gain());
        }
        for old in &mut self.retiring {
            old.elapsed += dt;
            set_paused(&old.sink, paused);
            old.sink.set_volume(
                master
                    * self.settings.music
                    * old.volume
                    * (1. - old.elapsed / old.duration).max(0.)
                    * self.director.gain(),
            );
        }
        self.retiring
            .retain(|old| old.elapsed < old.duration && !old.sink.empty());
        if let Some(sink) = &self.swim_bed {
            sink.set_volume(master * self.settings.effects * 0.24);
            set_paused(sink, paused);
        }
        for sink in self.dialogue.sinks() {
            sink.set_volume(master * self.settings.effects);
            set_paused(sink, paused || voice_paused);
        }
        for e in &mut self.emitters {
            let delta = e.spec.origin - listener;
            let (left, right) = stereo_pan(delta, yaw);
            let attenuation = e.range.gain(delta.length());
            e.pan.set(left, right);
            e.sink.set_volume(
                master
                    * self.settings.effects
                    * e.spec.volume
                    * attenuation
                    * (1. - 0.7 * e.obstruction)
                    * 0.5,
            );
            set_paused(&e.sink, paused);
            if e.spec.random && !paused {
                // RandomSpeaker schedules server events. Existing PCM, music,
                // speech and loops keep playing; the next emission waits.
                e.remaining -= world_dt;
                if e.remaining <= 0. {
                    e.remaining =
                        e.spec.delay.0 + random(&mut self.rng) * (e.spec.delay.1 - e.spec.delay.0);
                    if random(&mut self.rng) < e.spec.chance
                        && e.sink.empty()
                        && attenuation > 0.001
                    {
                        e.sink.append_effect(Pcm {
                                clip: e.clip.clone(),
                                index: 0,
                                looping: false,
                                pan: e.pan.clone(),
                            }, e.acoustics.clone());
                    }
                }
            }
        }
        self.effects.retain(|e| !e.sink.empty());
        if self.reaction.as_ref().is_some_and(|e| e.sink.empty()) {
            self.reaction = None;
        }
        for e in self
            .effects
            .iter()
            .chain(self.reaction.iter())
            .chain(self.loops.values().map(|l| &l.effect))
        {
            let (l, r, attenuation) = e.origin.map_or((0.70710677, 0.70710677, 1.), |p| {
                let delta = p - listener;
                let (left, right) = stereo_pan(delta, yaw);
                (left, right, e.distance.gain(delta.length()))
            });
            e.pan.set(l, r);
            e.sink.set_volume(
                master
                    * self.settings.effects
                    * e.volume
                    * attenuation
                    * (1. - 0.7 * e.obstruction)
                    * 0.7,
            );
            set_paused(&e.sink, paused);
        }
    }
    /// Jump and landing cues plus at most one fallback footstep. The stride
    /// and the floor query belong to the simulation step (`AudioStep::feet`).
    pub fn movement(&mut self, step: Option<footstep::Step>, jumped: bool, landed: bool) {
        if jumped {
            self.play_effect(2);
            self.jumps += 1;
        }
        if landed {
            self.play_effect(3);
            self.landings += 1;
        }
        if let Some(step) = step {
            match step.surface.and_then(|s| self.footstep_aliases.resolve(s, step.foot)) {
                Some(path) => {
                    let path = path.to_owned();
                    self.world_effect(&path);
                }
                None => self.play_effect((step.foot & 1) as usize),
            }
            self.steps += 1;
        }
    }
    pub fn water(&mut self, _dt: f32, before: u8, now: u8, _speed: f32) {
        if before == 0 && now > 0 {
            self.play_effect(17);
        }
        if before > 0 && now == 0 {
            self.play_effect(18);
        }
        if before < 3 && now == 3 {
            self.world_effect("sound/character/alice/submerge.wav");
        }
        if before == 3 && now < 3 {
            self.world_effect("sound/character/alice/gasp1.wav");
        }
    }
    pub fn world_effect(&mut self, path: &str) {
        self.queue(path, None, 1.);
    }
    pub fn world_effect_at(&mut self, path: &str, origin: Vec3) {
        self.queue(path, Some(origin), 1.);
    }
    fn trigger_speaker(&mut self, target: &str) {
        if self.playback.is_none() { return; }
        let Some(speakers) = self.triggered.get(target) else { return; };
        for speaker in speakers.iter().take(128usize.saturating_sub(self.pending.len())) {
            self.pending.push(Request {
                path: speaker.path.clone(),
                origin: Some(speaker.origin),
                volume: speaker.volume,
                distance: self.speaker_range(speaker),
            });
        }
    }
    pub fn animation(&mut self, cue: events::Cue) {
        // Health changes choose the context-appropriate cry even when Alice is
        // swimming, in first person, or attacking without a pain animation.
        if reaction::kind(&cue.path) != Some(reaction::Kind::Pain) {
            self.queue(&cue.path, None, cue.volume);
        }
    }
    fn queue(&mut self, path: &str, origin: Option<Vec3>, volume: f32) {
        let volume = volume
            * match path {
                "sound/weapon/jackbomb/jackbomb_music.wav" => 0.1,
                "sound/weapon/jackbomb/jackbomb_pop.wav" => 0.2,
                "sound/weapon/jackbomb/jackbomb_explode.wav" => 0.8,
                "sound/weapon/jackbomb/jackbomb_toss.wav" => 0.3,
                "sound/weapon/blunderbuss/bb_fire.wav" => 0.3,
                "sound/weapon/staff/charge_off.wav" => 0.6,
                "sound/weapon/staff/liftoff.wav" | "sound/weapon/staff/explode1.wav" => 0.5,
                _ => 1.,
            };
        if self.playback.is_some() && self.pending.len() < 128 && !path.is_empty() {
            let path = path.replace('\\', "/").to_lowercase();
            let (distance, authored_volume) = self.sound_defaults.cue(&path);
            self.pending.push(Request { path, origin, volume: volume * authored_volume, distance });
        }
    }
    /// Resolve every requested sound, including level-specific sounds outside the preload list.
    /// At the cache limit, transient clips remain owned only by their bounded playback sink.
    pub fn prepare(
        &mut self,
        assets: &mut Assets,
        world: &impl AcousticWorld,
        listener: Vec3,
        submerged: bool,
        dt: f32,
    ) {
        let _census = crate::phase_census::span(crate::phase_census::Region::AudioPrepare);
        let _owner = crate::phase_census::owner(crate::phase_census::Owner::Audio);
        crate::phase_census::scene(world.acoustic_scene_key());
        game_stage(4);
        let _stage=UpdateStage;
        if self.playback.is_none() {
            self.pending.clear();
            return;
        }
        self.submerged = submerged;
        let mut pending = std::mem::take(&mut self.pending);
        for request in pending.drain(..) {
            if let Some(clip) = self.player_cache.get(&request.path).cloned() {
                self.resolved += u64::from(self.play_clip(clip, &request));
                continue;
            }
            if !self.world_clips.contains_key(&request.path)
                && !self.missing.contains(&request.path)
            {
                let late = crate::spike_log::on().then(std::time::Instant::now);
                let decoded = assets.read(&request.path).and_then(decode_clip);
                if let Some(start) = late {
                    crate::spike_log::late(crate::spike_log::AUDIO_CLIP, start.elapsed().as_secs_f64() * 1000.,
                        Some(&request.path), decoded.as_ref().ok().map(|c| c.samples.len() * 4));
                }
                match decoded {
                    Ok(clip) => {
                        if self.cache_samples + clip.samples.len() > self.cache_limit {
                            // Over the cap the clip still plays, from a transient
                            // allocation owned by its sink; count the attempt,
                            // it can never become resident.
                            self.transient_decodes += 1;
                            self.resolved += u64::from(self.play_clip(clip, &request));
                            continue;
                        }
                        self.cache_samples += clip.samples.len();
                        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                        proof::decode("runtime", &request.path, &clip.samples);
                        self.world_clips.insert(request.path.clone(), clip);
                        audio_memory(&format!("runtime:{}", request.path), self.cache_samples, self.player_pcm(), true);
                    }
                    Err(error) => {
                        eprintln!("Requested audio unavailable: {}: {error:#}", request.path);
                        self.missing.insert(request.path.clone());
                        self.status =
                            format!("{} requested sounds unavailable", self.missing.len());
                    }
                }
            }
            if let Some(clip) = self.world_clips.get(&request.path).cloned() {
                self.resolved += u64::from(self.play_clip(clip, &request));
            }
        }
        self.pending = pending;
        if self.static_cache.is_some() {
            self.prepare_cached_acoustics(world, listener, submerged, dt);
            return;
        }
        // Decide once for this preparation pass. The synchronous kernel has no
        // optional-client branch per trace, and never takes/restores client state.
        let offmain = self.playback.as_ref().is_some_and(|p| p._worker.is_some() && p.mixer.acoustics.is_some());
        if !offmain {
            self.prepare_acoustics(listener, submerged, dt, |a,b| world.audio_sweep(a,b));
            return;
        }
        let mut client = self.playback.as_mut().and_then(|p| p.mixer.acoustics.take());
        if let Some(c) = &mut client {
            c.begin(world);
            if self.acoustic_clock - dt <= 0. {
                acoustics::room_with(listener, |a,b| c.query(a,b));
                for e in &self.emitters {
                    if e.spec.origin.distance(listener) < e.range.min * 4. {
                        acoustics::obstruction_with(listener,e.spec.origin,|a,b| c.query(a,b));
                    }
                }
            }
            for e in self.effects.iter().chain(self.reaction.iter()).chain(self.loops.values().map(|l| &l.effect)) {
                if let Some(p) = e.origin { acoustics::obstruction_with(listener,p,|a,b| c.query(a,b)); }
            }
            c.execute();
        }
        if let Some(c) = client.as_mut() {
            self.prepare_acoustics(listener, submerged, dt, |a,b| c.complete(world,a,b));
        } else {
            self.prepare_acoustics(listener, submerged, dt, |a,b| world.audio_sweep(a,b));
        }
        if let Some(p) = &mut self.playback { p.mixer.acoustics = client; }
    }
    fn prepare_cached_acoustics(&mut self, world: &impl AcousticWorld, listener: Vec3, submerged: bool, dt: f32) {
        // Move ownership without allocating; the generic kernel keeps the same ray order.
        let mut cache = self.static_cache.take().unwrap();
        cache.begin(world);
        self.prepare_acoustics(listener, submerged, dt, |a,b| cache.sweep(world,a,b));
        self.static_cache = Some(cache);
    }
    fn prepare_acoustics(&mut self, listener:Vec3, submerged:bool, dt:f32,
        mut sweep: impl FnMut(Vec3,Vec3)->crate::collision::Trace) {
        let _census = crate::phase_census::span(crate::phase_census::Region::Acoustics);
        let _owner = crate::phase_census::owner(crate::phase_census::Owner::Audio);
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        SAH_MIXER.with(|s|{if let Some(s)=s.borrow_mut().as_mut(){for _ in 0..(dt*44100.*2.)as usize{let sample=s.next().unwrap_or(0.);proof::mix_sample(sample);}}});
        #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
        proof::mix_end();
        self.acoustic_clock -= dt;
        if self.acoustic_clock <= 0. {
            self.acoustic_clock = 0.1;
            self.room = acoustics::room_with(listener, |a,b| { crate::phase_census::query(0,a,b); sweep(a,b) });
            for e in &mut self.emitters {
                // Obstruction rays stay bounded at four minimum distances.
                let target = if e.spec.origin.distance(listener) < e.range.min * 4. {
                    acoustics::obstruction_with(listener, e.spec.origin, |a,b| { crate::phase_census::query(1,a,b); sweep(a,b) })
                } else {
                    0.
                };
                e.obstruction += (target - e.obstruction) * 0.6;
            }
        }
        for e in &self.emitters {
            e.acoustics.set(e.obstruction, submerged, self.room);
        }
        for e in self
            .effects
            .iter_mut()
            .chain(self.reaction.iter_mut())
            .chain(self.loops.values_mut().map(|l| &mut l.effect))
        {
            let target = e
                .origin
                .map_or(0., |p| acoustics::obstruction_with(listener, p, |a,b| { crate::phase_census::query(2,a,b); sweep(a,b) }));
            e.obstruction += (target - e.obstruction) * (1. - (-dt * 12.).exp());
            e.acoustics.set(e.obstruction, submerged, self.room);
        }
    }
    pub fn world(
        &mut self,
        assets: &mut Assets,
        clocks: Vec<world::Clock>,
        mood: Option<&str>,
        mut loops: Vec<LoopCue>,
        speakers_on: &[&str],
    ) {
        self.toggled_loops(speakers_on, &mut loops);
        if let Some(pair) = match mood {
            Some("suspense") => Some(Pair::SUSPENSE),
            Some("normal") => Some(Pair::default()),
            // Old synthetic action hints aren't authored soundtrack commands.
            _ => None,
        } {
            self.director.configure(pair);
            if let Err(e) = self.play_pair(assets, self.director.pair(), false) {
                eprintln!("Scene music unavailable: {e:#}");
            }
        }
        for (path, origin) in self.world_sounds.update(clocks) {
            // The village introduction declares this cry level-wide. Its camera
            // is high above the playable landing, outside ordinary falloff.
            if path == "sound/character/alice/death_fall.wav" {
                self.world_effect(path);
            } else {
                self.world_effect_at(path, origin);
            }
        }
        self.loops(assets, loops);
    }
    /// Loops for toggled speakers that are on, with their authored volume and
    /// minimum distance. The on/off state is owned and saved by the level.
    fn toggled_loops(&mut self, on: &[&str], loops: &mut Vec<LoopCue>) {
        self.toggled_mix.clear();
        let mut id = TOGGLED_LOOP_ID;
        for (target, speakers) in &self.toggled {
            let lit = on.contains(&target.as_str());
            for speaker in speakers {
                if lit {
                    loops.push(LoopCue { clock: None, id, path: speaker.path, origin: speaker.origin });
                    self.toggled_mix.insert(id, (speaker.volume, speaker.range));
                }
                id += 1;
            }
        }
    }
    pub fn loops(&mut self, assets: &mut Assets, cues: Vec<LoopCue>) {
        self.loops
            .retain(|id, l| cues.iter().any(|c| c.id == *id && c.path == l.path));
        let Some(playback) = &self.playback else {
            return;
        };
        for cue in cues.into_iter().take(32) {
            let authored = self.toggled_mix.get(&cue.id).copied().or_else(|| authored_loop_mix(&cue));
            let volume = if let Some((volume, _)) = authored {
                volume
            } else if cue.path == "sound/weapon/staff/beam_loop.wav" {
                0.8
            } else if matches!(
                cue.path,
                "sound/weapon/blunderbuss/bb_loop.wav"
                    | "sound/weapon/jackbomb/jackbomb_breath.wav"
            ) {
                0.5
            } else if cue.id < 1000 {
                0.28
            } else {
                0.6
            };
            if let Some(l) = self.loops.get_mut(&cue.id) {
                l.effect.volume = if cue.clock.is_some() && l.clock == cue.clock {
                    0.
                } else {
                    volume
                };
                l.clock = cue.clock;
                l.effect.origin = Some(cue.origin);
                continue;
            }
            let clip = looping_clip(assets, cue.path, &mut self.cache_samples, &self.player_cache,
                &mut self.world_clips, self.cache_limit, block::settings().loop_resident);
            if let Some(clip) = clip {
                let index = cue
                    .clock
                    .map_or(0, |clock| (clock.max(0.) * clip.rate as f32) as usize * 2)
                    % (clip.samples.len().max(1) * 2);
                let sink = playback.sink();
                sink.set_volume(0.);
                let pan = Pan::new();
                let acoustics = acoustics::Controls::new();
                let pcm = Pcm { clip, index, looping: true, pan: pan.clone() };
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                {
                    proof::named_enqueue(cue.path, &pcm, Some(cue.origin), volume, Some(cue.id));
                    proof::player_enqueue(cue.path, &pcm, Some(cue.origin), volume, Some(cue.id));
                }
                sink.append_effect(pcm, acoustics.clone());
                self.loops.insert(
                    cue.id,
                    Loop {
                        clock: cue.clock,
                        path: cue.path,
                        effect: Effect {
                            sink,
                            pan,
                            acoustics,
                            origin: Some(cue.origin),
                            volume,
                            distance: authored.map_or_else(|| self.sound_defaults.cue(cue.path).0, |(_, range)| range),
                            obstruction: 0.,
                        },
                    },
                );
            }
        }
    }
    pub fn player_state(
        &mut self,
        assets: &mut Assets,
        sanity: f32,
        swimming: bool,
        underwater: bool,
        drowning: bool,
    ) {
        if let Some(previous) = self.last_sanity {
            if sanity > 0. && previous <= 0. {
                self.reaction = None;
                self.reaction_gate = reaction::Gate::default();
            }
            // Drowning already supplies choke events at its damage contacts.
            // Do not insert a normal pain cry between those contacts.
            if sanity > 0. && sanity < previous && !drowning {
                let path = if underwater {
                    "sound/character/alice/pain_water1.wav"
                } else if previous - sanity >= 20. {
                    "sound/character/alice/pain_strong1.wav"
                } else {
                    "sound/character/alice/pain1.wav"
                };
                self.queue(path, None, 0.7);
            }
        }
        self.last_sanity = Some(sanity);
        if swimming && sanity > 0. {
            if self.swim_bed.is_none() {
                if let Some(playback) = &self.playback {
                    if let Some(clip) = looping_clip(
                        assets,
                        "sound/character/alice/swimloop.wav",
                        &mut self.cache_samples,
                        &self.player_cache,
                        &mut self.world_clips,
                        self.cache_limit,
                        block::settings().loop_resident,
                    ) {
                        let sink = playback.sink();
                        sink.set_volume(0.);
                        let pcm = Pcm {
                            clip,
                            index: 0,
                            looping: true,
                            pan: Pan::new(),
                        };
                        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                        proof::player_enqueue("sound/character/alice/swimloop.wav", &pcm, None, 0.24, None);
                        sink.append(pcm);
                        self.swim_bed = Some(sink);
                    }
                }
            }
        } else {
            self.swim_bed = None;
        }
    }
    fn retire_music(&mut self) {
        if let Some((sink, cue)) = self.music.take() {
            let fraction = if cue.fade > 0. {
                (self.fade_elapsed / cue.fade).min(1.)
            } else {
                1.
            };
            self.retiring.push(FadingMusic {
                sink,
                volume: cue.volume * fraction,
                elapsed: 0.,
                duration: cue.fade.max(0.25),
            });
            if self.retiring.len() > 2 {
                self.retiring.remove(0);
            }
        }
    }
    pub(crate) fn music_snapshot(&self) -> SavedMusic { self.director }
    pub(crate) fn restore_music(&mut self, assets: &mut Assets, saved: SavedMusic) {
        self.director = saved.restore();
        if let Err(e) = self.play_pair(assets, self.director.pair(), false) {
            eprintln!("Saved music unavailable: {e:#}");
        }
    }
    fn tick_director(&mut self, assets: &mut Assets, dt: f32) {
        let dt = if self.scene_presented { dt.clamp(0., 0.25) } else { 0. };
        let pair = self.director.advance(dt, self.mood_override);
        let eof = dt > 0. && self.music.as_ref().is_some_and(|(sink, cue)| !cue.looping && sink.empty());
        if let Err(e) = self.play_pair(assets, pair, eof) {
            eprintln!("Scene music unavailable: {e:#}");
        }
    }
    fn play_pair(&mut self, assets: &mut Assets, pair: Pair, eof: bool) -> Result<()> {
        let changed = self.applied_pair != Some(pair);
        if !changed && !eof { return Ok(()); }
        self.applied_pair = Some(pair);
        let requested = if changed { pair.current } else { pair.fallback };
        let Some((mood, cue)) = resolve_music(&self.cues, requested, pair.fallback) else {
            // Preserve silence for an explicit none pair, not for an unavailable action track.
            if pair.current == Mood::None && pair.fallback == Mood::None { self.retire_music(); }
            return Ok(());
        };
        if !changed && self.played_mood == Some(mood) { return Ok(()); }
        if self.music.as_ref().is_some_and(|(sink, old)| old.path == cue.path
            && old.looping == cue.looping && !sink.empty()
            && (self.played_mood == Some(mood) || !cue.restart))
        {
            self.played_mood = Some(mood);
            if let Some((_, playing)) = &mut self.music { *playing = cue; }
            return Ok(());
        }
        let name = mood.name();
        let Some(playback) = &self.playback else {
            return Ok(());
        };
        let bytes = assets.read(&cue.path)?;
        let sink = playback.sink();
        sink.set_music();
        sink.pause();
        sink.set_volume(0.);
        if cue.looping {
            sink.append(Decoder::new_looped(Cursor::new(bytes))?);
        } else {
            sink.append(Decoder::new(Cursor::new(bytes))?);
        }
        if cue.interrupt {
            self.music = None;
            self.retiring.clear();
        } else {
            self.retire_music();
        }
        self.played_mood = Some(mood);
        self.fade_elapsed = 0.;
        println!(
            "Music {name}: {} (loop={}, fade={}s)",
            cue.path, cue.looping, cue.fade
        );
        self.music = Some((sink, cue));
        Ok(())
    }
    pub fn stop_voice(&mut self) {
        self.dialogue.stop(dialogue::STORY_CHANNEL);
    }
    pub fn movie_position(&self, sink: &Sink) -> Duration {
        let queued = self.playback.as_ref().filter(|p| p._worker.is_some())
            .map_or(0, |p| p.mixer.metrics.queued_samples.load(Ordering::Relaxed));
        sink.get_pos().saturating_sub(Duration::from_secs_f64(queued as f64 / 88200.))
    }
    pub fn movie_sound(&self, assets: &mut Assets, path: &str) -> Result<Option<Sink>> {
        let Some(playback) = &self.playback else {
            return Ok(None);
        };
        let sink = playback.mixer.movie_sink();
        sink.pause();
        sink.set_volume(if self.settings.muted {
            0.
        } else {
            self.settings.effects
        });
        sink.append(movie_soundtrack(assets, path)?);
        Ok(Some(sink))
    }
    /// Menu cues use the existing output/mixer but continue while gameplay is paused.
    pub fn menu_sound(&self, bytes: Arc<[u8]>) -> Result<Option<Sink>> {
        let Some(playback) = &self.playback else {
            return Ok(None);
        };
        let sink = playback.sink();
        sink.set_volume(if self.settings.muted {
            0.
        } else {
            self.settings.effects
        });
        sink.append(Decoder::new(Cursor::new(bytes))?);
        Ok(Some(sink))
    }
    pub(crate) fn install_story_voices(&mut self, story: &mut crate::story::Story, map: &str) {
        #[cfg(feature = "vita_renderer")]
        if let Some(cache) = story.prefetched_voices.take().filter(|_| self.playback.is_some()) {
            self.story_voices = cache.install(map);
        }
        #[cfg(not(feature = "vita_renderer"))]
        let _ = (story, map);
    }

    pub(crate) fn reload_story_voices(&mut self, assets: &mut Assets, map: &str) {
        #[cfg(feature = "vita_renderer")]
        if crate::render::vita_renderer::config().audio_voice_prefetch && self.playback.is_some() {
            let _timing = crate::startup::Phase::new("rollback_story_load");
            let mut story = crate::story::Story::load_with_voices(assets, map, true);
            self.install_story_voices(&mut story, map);
        }
        #[cfg(not(feature = "vita_renderer"))]
        let _ = (assets, map);
    }

    /// Story lines use channel 9: a new line stops the previous one, while
    /// voices on other channels keep their slots.
    pub fn speak_from(&mut self, assets: &mut Assets, path: &str, seconds: f32) {
        self.speak_on(dialogue::STORY_CHANNEL, assets, path, seconds);
    }
    /// EXE `0x4698b0`: four dialogue records, first free wins; a fifth live
    /// voice is rejected. The story subtitle clock is separate and keeps going.
    pub(crate) fn speak_on(&mut self, channel: u8, assets: &mut Assets, path: &str, seconds: f32) {
        let Some(slot) = self.dialogue.first_free(channel) else { return; };
        let Some(playback) = &self.playback else { return; };
        let started = crate::spike_log::on().then(std::time::Instant::now);
        let offset = Duration::from_secs_f32(seconds.max(0.));
        let cached = self.story_voices.get(path);
        let decoder = if cached.is_none() {
            match assets.read(path).and_then(|b| Ok(Decoder::new(Cursor::new(b))?)) {
                Ok(decoder) => Some(decoder),
                Err(e) => {
                    eprintln!("Dialogue voice unavailable: {e:#}");
                    return;
                }
            }
        } else {
            None
        };
        let sink = playback.sink();
        sink.set_volume(if self.settings.muted { 0. } else { self.settings.effects });
        if let Some(clip) = cached {
            sink.append(clip.clone().skip_duration(offset));
        } else if let Some(decoder) = decoder {
            sink.append(decoder.skip_duration(offset));
        }
        self.dialogue.set(slot, channel, sink);
        if let Some(started) = started {
            crate::spike_log::voice(path, cached.is_some(), started.elapsed());
        }
        println!("Dialogue voice: {path}");
    }
    fn play_effect(&mut self, index: usize) {
        if let Some(path) = EFFECTS.get(index) {
            self.world_effect(path);
        }
    }
    fn play_clip(&mut self, clip: Clip, request: &Request) -> bool {
        let Some(playback) = &self.playback else {
            return false;
        };
        let reaction = request
            .origin
            .is_none()
            .then(|| reaction::kind(&request.path))
            .flatten();
        if let Some(kind) = reaction {
            if !self
                .reaction_gate
                .accept(kind, clip.samples.len() as f32 / clip.rate as f32)
            {
                return false;
            }
            // Drop/stop the prior reaction before adding its replacement to the
            // mixer; ordinary combat effects remain free to overlap.
            self.reaction = None;
        } else if self.effects.len() >= 32 {
            self.effects.remove(0);
        }
        let sink = playback.sink();
        sink.set_volume(0.); // update applies mute/pause/spatial gain before the first audible sample.
        let pan = Pan::new();
        let acoustics = acoustics::Controls::new();
        acoustics.set(0., self.submerged, self.room);
        let pcm = Pcm { clip, index: 0, looping: false, pan: pan.clone() };
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        {
            proof::named_enqueue(&request.path, &pcm, request.origin, request.volume, None);
            proof::player_enqueue(&request.path, &pcm, request.origin, request.volume, None);
        }
        sink.append_effect(pcm, acoustics.clone());
        let effect = Effect {
            sink,
            pan,
            acoustics,
            origin: request.origin,
            volume: request.volume,
            distance: request.distance,
            obstruction: 0.,
        };
        if reaction.is_some() {
            self.reaction = Some(effect);
        } else {
            self.effects.push(effect);
        }
        true
    }
    pub fn finish(&mut self) -> Result<()> {
        if let Some(cache) = &mut self.static_cache { cache.reset(); }
        self.stop_voice();
        self.music = None;
        self.retiring.clear();
        self.swim_bed = None;
        self.loops.clear();
        self.emitters.clear();
        self.effects.clear();
        self.reaction = None;
        self.playback = None;
        let count = self.monitor.count.load(Ordering::Relaxed);
        let peak = f32::from_bits(self.monitor.peak.load(Ordering::Relaxed));
        println!("Audio output: {} stereo frames mixed, peak {:.4}; {} footsteps, {} jumps, {} landings",count/2,peak,self.steps,self.jumps,self.landings);
        if let Some(path) = &self.capture {
            let samples = self.monitor.samples.lock().unwrap();
            ensure!(
                !samples.is_empty(),
                "No audio output was available to capture"
            );
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let mut writer = hound::WavWriter::create(
                path,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: 44100,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )?;
            for s in samples.iter() {
                writer.write_sample((s * 32767.) as i16)?;
            }
            writer.finalize()?;
            println!(
                "App audio capture: {} ({:.2}s)",
                path.display(),
                samples.len() as f32 / 88200.
            );
        }
        Ok(())
    }
}
fn set_paused(sink: &Sink, paused: bool) {
    if paused {
        sink.pause()
    } else {
        sink.play()
    }
}
fn random(state: &mut u32) -> f32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    (*state >> 8) as f32 / 16777216.
}
fn stereo_pan(delta: Vec3, yaw: f32) -> (f32, f32) {
    let distance = delta.length();
    let pan = if distance > 0.001 {
        (delta.dot(vec3(yaw.sin(), -yaw.cos(), 0.)) / distance).clamp(-1., 1.)
    } else {
        0.
    };
    (
        (0.5 * (1. - pan)).sqrt(),
        (0.5 * (1. + pan)).sqrt(),
    )
}

pub fn check(assets: &mut Assets) -> Result<()> {
    regression::check(assets)?;
    world::check(assets)?;
    let mut refs = BTreeSet::new();
    let mut speakers = 0;
    let mut tracks = 0;
    for name in assets.maps() {
        let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        let spec =
            level_spec(assets, &name, &map).with_context(|| format!("Audio metadata in {name}"))?;
        for m in spec.music.into_values() {
            ensure!(assets.contains(&m.path), "Missing track {}", m.path);
            refs.insert(m.path);
            tracks += 1;
        }
        for s in spec.speakers {
            refs.insert(s.path);
            speakers += 1;
        }
    }
    refs.extend(EFFECTS.map(String::from));
    refs.extend(
        events::Model::load(assets, "models/alice.tik")?
            .paths()
            .map(String::from),
    );
    refs.extend(EXTRA_EFFECTS.iter().map(|s| s.to_string()));
    refs.extend(crate::beyond::SOUNDS.map(String::from));
    refs.extend(WORLD_EFFECTS.iter().chain(PICKUP_EFFECTS).map(|s| s.to_string()));
    refs.extend(crate::dice::SOUNDS.map(String::from));
    refs.extend(crate::ladybug::SOUNDS.map(String::from));
    let mut missing = Vec::new();
    let mut decoded = 0;
    for path in refs {
        if !assets.contains(&path) {
            missing.push(path);
            continue;
        }
        let d = Decoder::new(Cursor::new(assets.read(&path)?)).with_context(|| path.clone())?;
        let rate = d.sample_rate() as usize;
        let channels = d.channels() as usize;
        let limit = rate * channels * 600;
        let mut count = 0;
        let mut peak = 0f32;
        for sample in d.convert_samples::<f32>().take(limit + 1) {
            ensure!(sample.is_finite(), "Invalid sample in {path}");
            count += 1;
            peak = peak.max(sample.abs());
        }
        ensure!(
            count > 0 && count <= limit && peak > 0.,
            "Empty, silent or oversized audio: {path}"
        );
        decoded += 1;
    }
    for path in &missing {
        println!("Missing original sound reference: {path}");
    }
    println!("Audio check: {tracks} level music cues, {speakers} ambient emitters, {decoded} unique referenced files fully decoded, {} missing original references",missing.len());
    Ok(())
}

/// Short audio-only output test: no window, microphone, or system audio capture.
pub fn test_output(assets: &mut Assets, name: &str) -> Result<()> {
    let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
    let mut audio = Audio::new(false, Some(PathBuf::from("private/audio-output-check.wav")));
    ensure!(
        audio.playback.is_some(),
        "This session has no usable audio output device"
    );
    audio.settings = Settings::default(); // Does not save/alter the user's preferences.
    audio.load(assets, name, &map, false);
    audio.scene_presented();
    let (eye, yaw) = map.spawn();
    let world = World::from_bsp(&map)?;
    let model = events::Model::load(assets, "models/alice.tik")?;
    let mut marks = Vec::<(&str, usize)>::new();
    for tick in 0..440 {
        let mark = match tick {
            0 => Some("level"),
            20 => Some("movement"),
            56 => Some("combat"),
            80 => Some("mute"),
            100 => Some("resume"),
            120 => Some("pause"),
            140 => Some("dialogue"),
            160 => Some("crossfade"),
            200 => Some("underwater"),
            240 => Some("climb-death"),
            280 => Some("alternate-music"),
            320 => Some("normal-music"),
            360 => Some("loud-combat"),
            400 => Some("release"),
            _ => None,
        };
        if let Some(label) = mark {
            let frame = audio.monitor.count.load(Ordering::Relaxed) as usize / 2;
            marks.push((label, frame));
            println!("Audio probe {label} at frame {frame}");
        }
        if tick == 60 {
            audio.world_effect("sound/world/mover/bookcase_fall_2.wav");
        }
        if tick == 56 {
            audio.world_effect("sound/world/mover/bookcase_fall_1.wav");
            audio.world_effect("sound/world/mover/roll_1.wav");
            for (i, path) in [
                "sound/weapon/knife/knife_swing1.wav",
                "sound/weapon/cards/cards_hit_flesh1.wav",
                "sound/weapon/mallet/mallet_hit_flesh1.wav",
                "sound/character/boojum/attack.wav",
                "sound/character/duchess/attack_1.wav",
            ]
            .into_iter()
            .enumerate()
            {
                audio.world_effect_at(
                    path,
                    eye + vec3(0., if i % 2 == 0 { -100. } else { 100. }, 0.),
                );
            }
        }
        if tick == 100 {
            audio.loops(
                assets,
                vec![LoopCue {
                    id: 1000,
                    clock: None,
                    path: "sound/world/machine/mine_lift1.wav",
                    origin: eye,
                }],
            );
        }
        if tick == 140 {
            audio.loops(assets, Vec::new());
            audio.speak_from(assets, "sound/character/cheshire_cat/vo/cat001.wav", 0.);
        }
        if tick == 200 {
            audio.water(0.05, 0, 3, 100.);
            audio.player_state(assets, 100., true, true, false);
            audio.loops(
                assets,
                vec![LoopCue {
                    id: 0,
                    clock: None,
                    path: "sound/weapon/mallet/mallet_ball_loop.wav",
                    origin: eye + Vec3::Y * 100.,
                }],
            );
        }
        if tick == 220 {
            audio.player_state(assets, 80., true, true, false);
        }
        if tick == 240 {
            audio.water(0.05, 3, 0, 0.);
            audio.player_state(assets, 80., false, false, false);
            audio.loops(assets, Vec::new());
            for cue in model.between(
                "climb_48",
                events::Span {
                    start: 0.,
                    end: 2.,
                    duration: 2.,
                    frame_time: 0.05,
                    looping: false,
                    entered: true,
                },
            ) {
                audio.animation(cue);
            }
        }
        if tick == 260 {
            for cue in model.between(
                "death_faint",
                events::Span {
                    start: 0.,
                    end: 0.1,
                    duration: 2.,
                    frame_time: 0.05,
                    looping: false,
                    entered: true,
                },
            ) {
                audio.animation(cue);
            }
        }
        if tick == 280 {
            audio.cues = music_cues(std::str::from_utf8(
                &assets.read("sound/music/funhouse.mus")?,
            )?)?;
            audio.play_pair(assets, Pair::SUSPENSE, false)?;
            ensure!(
                !audio.retiring.is_empty(),
                "No outgoing track during crossfade"
            );
        }
        if tick == 320 {
            audio.play_pair(assets, Pair::default(), false)?;
        }
        if (360..380).contains(&tick) && tick % 4 == 0 {
            for _ in 0..12 {
                audio.world_effect("sound/weapon/mallet/mallet_hit_world1.wav");
            }
        }

        if (20..40).contains(&tick) && tick % 9 == 8 {
            audio.movement(Some(footstep::Step { foot: tick as u32 & 1, surface: None }), false, false);
        }
        if tick == 40 {
            audio.movement(None, true, false);
        }
        if tick == 52 {
            audio.movement(None, false, true);
        }
        if tick == 80 || tick == 100 {
            audio.settings.muted = tick == 80;
            println!(
                "Output test mute={} at frame {}",
                audio.settings.muted,
                audio.monitor.count.load(Ordering::Relaxed) / 2
            );
        }
        if tick == 120 || tick == 140 {
            println!(
                "Output test pause={} at frame {}",
                tick == 120,
                audio.monitor.count.load(Ordering::Relaxed) / 2
            );
        }
        if tick == 160 && name == "skool1" {
            let next = Bsp::parse(&assets.read("maps/skool2.bsp")?)?;
            audio.load(assets, "skool2", &next, false);
            audio.scene_presented();
        }
        audio.prepare(assets, &world, eye, (200..240).contains(&tick), 0.05);
        audio.update(0.05, eye, yaw, (120..140).contains(&tick), false);
        std::thread::sleep(Duration::from_millis(50));
    }
    marks.push((
        "end",
        audio.monitor.count.load(Ordering::Relaxed) as usize / 2,
    ));
    audio.finish()?;
    let samples = audio.monitor.samples.lock().unwrap();
    let mut report = Vec::new();
    for pair in marks.windows(2) {
        let start = (pair[0].1 + 11025).min(samples.len() / 2);
        let end = pair[1].1.saturating_sub(2205).min(samples.len() / 2);
        ensure!(end > start, "Empty capture interval {}", pair[0].0);
        let slice = &samples[start * 2..end * 2];
        let rms = (slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32).sqrt();
        let peak = slice.iter().fold(0f32, |p, s| p.max(s.abs()));
        let silent = matches!(pair[0].0, "mute" | "pause");
        ensure!(
            if silent {
                peak < 0.00001
            } else {
                rms > 0.00001
            },
            "Unexpected output in {}: rms={rms} peak={peak}",
            pair[0].0
        );
        ensure!(peak < 0.99, "Clipped mix in {}", pair[0].0);
        report.push(serde_json::json!({"phase": pair[0].0, "start_frame": start, "end_frame": end, "rms": rms, "peak": peak}));
    }
    std::fs::write(
        "private/gameplay-audio-mixing.json",
        serde_json::to_string_pretty(&report)?,
    )?;
    ensure!(
        audio.missing.is_empty(),
        "Some gameplay requests were silent: {:?}",
        audio.missing
    );
    ensure!(
        audio.resolved >= 70,
        "Too few combat/animation events resolved: {}",
        audio.resolved
    );
    println!(
        "Gameplay audio: {} sound requests resolved; {} measured playback intervals passed",
        audio.resolved,
        report.len()
    );
    ensure!(
        audio.steps == 2 && audio.jumps == 1 && audio.landings == 1,
        "Movement sound events did not fire"
    );
    ensure!(
        audio.monitor.count.load(Ordering::Relaxed) > 88200
            && audio.monitor.peak.load(Ordering::Relaxed) > 0,
        "No audible samples consumed by output device"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Exercise production level sinks/mixer with the Vita-sized callback, without
    /// a hardware device. Wall-clock scheduling and Vita CPU cost remain unmodeled.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA and an idle timing host"]
    fn loading_callback_model() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        use std::time::Instant;
        let root = std::path::PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets = Assets::open(&root)?;
        let map = Bsp::parse(&assets.read("maps/gvillage.bsp")?)?;
        for phase in ["new-game", "load-save", "chapters-village"] {
            let mut audio = Audio::new(true, None);
            let (mixer, source) = output::mixer();
            audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
            let mut monitor = Monitor { source, data: audio.monitor.clone(),
                block: Vec::with_capacity(1024), record: false };
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let gate = stop.clone();
            let worker = std::thread::spawn(move || {
                let mut durations = Vec::new();
                while !gate.load(Ordering::Relaxed) {
                    let start = Instant::now();
                    for _ in 0..1024 {
                        let sample = monitor.next().unwrap();
                        std::hint::black_box(if sample.is_finite() { (sample.clamp(-1., 1.) * 32768.) as i16 } else { 0 });
                    }
                    durations.push(start.elapsed().as_secs_f64() * 1000.);
                    std::thread::sleep(Duration::from_micros(11610));
                }
                durations
            });
            audio.load(&mut assets, "gvillage", &map, false);
            audio.update(0.1, Vec3::ZERO, 0., false, false);
            assert!(!audio.scene_presented);
            assert!(audio.music.as_ref().unwrap().0.is_paused());
            assert!(audio.emitters.iter().all(|e| e.sink.is_paused()));
            // Capture at least a second of the paused loading mixer after setup.
            std::thread::sleep(Duration::from_millis(1100));
            stop.store(true, Ordering::Relaxed);
            let mut times = worker.join().unwrap();
            times.sort_by(f64::total_cmp);
            let n = times.len();
            let max = times[n-1];
            println!("AUDIO_LOAD_MODEL phase={phase} samples={n} p50_ms={:.6} p95_ms={:.6} max_ms={max:.6} budget_ms=11.610 console_estimate=false",
                times[n/2], times[(n-1)*95/100]);
            assert!(max < 11.610, "host loading callback exceeded the Vita-sized block");
            audio.scene_presented();
            audio.update(0.1, Vec3::ZERO, 0., false, false);
            assert!(!audio.music.as_ref().unwrap().0.is_paused());
        }
        Ok(())
    }
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA and an idle timing host"]
    fn realtime_village_model() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        use std::time::Instant;
        let root=std::path::PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets=Assets::open(&root)?;
        let map=Bsp::parse(&assets.read("maps/gvillage.bsp")?)?;
        let world=World::from_bsp(&map)?;
        let mut audio=Audio::new(true,None);
        let (mixer,source)=output::mixer();
        let metrics=mixer.metrics.clone();
        let monitor=Monitor{source,data:audio.monitor.clone(),block:Vec::with_capacity(1024),record:false};
        let (producer,mut callback)=output::buffered(monitor,metrics.clone())?;
        audio.playback=Some(Playback{_stream:None,mixer,_worker:Some(producer)});
        let stop=Arc::new(std::sync::atomic::AtomicBool::new(false));let end=stop.clone();
        let phase=Arc::new(AtomicU32::new(0));let label=phase.clone();
        let reader=std::thread::spawn(move||{
            let block=Duration::from_secs_f64(512./44100.);
            let mut deadline=Instant::now();let mut rows=Vec::new();
            while !end.load(Ordering::Acquire) {
                let phase=label.load(Ordering::Acquire);let start=Instant::now();
                for _ in 0..1024 {let sample=callback.next().unwrap();std::hint::black_box(if sample.is_finite(){(sample.clamp(-1.,1.)*32768.) as i16}else{0});}
                rows.push((phase,start.elapsed().as_secs_f64()*1000.));
                deadline+=block;if let Some(wait)=deadline.checked_duration_since(Instant::now()){std::thread::sleep(wait);}
            }
            rows
        });
        audio.load(&mut assets,"gvillage",&map, false);
        assert_eq!(audio.emitters.len(),20);
        std::thread::sleep(Duration::from_millis(1100));
        audio.scene_presented();let eye=vec3(-4144.,6120.,280.);
        let mut frame_times=Vec::new();
        for (id,paused) in [(1,false),(2,true),(3,false)] {
            phase.store(id,Ordering::Release);
            for frame in 0..90 {
                let start=Instant::now();
                audio.prepare(&mut assets,&world,eye,false,1./30.);
                audio.update_clocks(1./30.,1./30.,eye,0.,paused,false);
                if !paused && frame%15==0 {audio.movement(None,false,false);}
                frame_times.push(start.elapsed().as_secs_f64()*1000.);
                std::thread::sleep(Duration::from_secs_f64(1./30.));
            }
        }
        stop.store(true,Ordering::Release);let rows=reader.join().unwrap();
        for (id,name) in [(0,"loading"),(1,"resume"),(2,"pause"),(3,"resume-again")] {
            let mut times:Vec<_>=rows.iter().filter(|(phase,_)|*phase==id).map(|(_,ms)|*ms).collect();
            times.sort_by(f64::total_cmp);let n=times.len();assert!(n>=80);
            println!("AUDIO_REALTIME_MODEL phase={name} n={n} callback_p50_ms={:.6} callback_p95_ms={:.6} callback_max_ms={:.6} game_audio_lock_attempts=0 game_audio_lock_wait_max_us=0",times[n/2],times[(n-1)*95/100],times[n-1]);
            assert!(times[n-1]<11.610);
        }
        frame_times.sort_by(f64::total_cmp);
        println!("AUDIO_REALTIME_MODEL game_audio_update_p50_ms={:.6} game_audio_update_p95_ms={:.6} game_audio_update_max_ms={:.6} emitters=20 player_effect_cache=22",frame_times[frame_times.len()/2],frame_times[(frame_times.len()-1)*95/100],frame_times[frame_times.len()-1]);
        audio.finish()?;
        Ok(())
    }
    /// Identical village emitter set, listener, cadence and deterministic player
    /// footsteps for A/B; no device scheduling or game simulation is involved.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA and an idle timing host"]
    fn mix_profile() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        use std::time::Instant;
        let root=PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets=Assets::open(&root)?;
        let map=Bsp::parse(&assets.read("maps/gvillage.bsp")?)?;
        let world=World::from_bsp(&map)?;
        let mut audio=Audio::new(true,None);
        let (mixer,source)=output::mixer();
        audio.playback=Some(Playback{_stream:None,mixer,_worker:None});
        let mut monitor=Monitor{source,data:audio.monitor.clone(),block:Vec::with_capacity(1024),record:false};
        audio.load(&mut assets,"gvillage",&map, false);
        assert_eq!(audio.emitters.len(),20);
        audio.scene_presented();
        let eye=vec3(-4144.,6120.,280.);
        let mut times=Vec::new();
        let mut stages:[Vec<f64>;7]=std::array::from_fn(|_|Vec::new());
        for block in 0..1800 {
            if block%3==0 {
                audio.prepare(&mut assets,&world,eye,false,512.*3./44100.);
                audio.update(512.*3./44100.,eye,0.,false,false);
                if block%45==0 {audio.movement(None,false,false);}
            }
            let start=Instant::now();
            for _ in 0..1024 { std::hint::black_box(monitor.next()); }
            if block>=90 {let total=start.elapsed().as_secs_f64()*1000.;times.push(total);let mut costs=block::costs();costs[5]=(total-costs.iter().sum::<f64>()).max(0.);for (dst,v) in stages.iter_mut().zip(costs){dst.push(v);}}
        }
        times.sort_by(f64::total_cmp);let n=times.len();
        println!("MIX_PROFILE n={n} p50_ms={:.6} p95_ms={:.6} max_ms={:.6} emitters=20 simulated_seconds={:.3}",times[n/2],times[(n-1)*95/100],times[n-1],1800.*512./44100.);
        for (name,values) in block::STAGES.iter().zip(stages.iter_mut()){values.sort_by(f64::total_cmp);let n=values.len();println!("MIX_EXCLUSIVE stage={name} p50_ms={:.6} p95_ms={:.6} max_ms={:.6}",values[n/2],values[(n-1)*95/100],values[n-1]);}
        // Differential, batched source stages: same village clips, no per-sample clocks.
        for stage in 0..3 {
            let mut sum=0.;
            for e in &audio.emitters {
                let pcm=Pcm{clip:e.clip.clone(),index:0,looping:true,pan:e.pan.clone()};
                let mut source:Box<dyn Source<Item=f32>>=match stage {
                    0=>Box::new(pcm),
                    1=>Box::new(acoustics::Filter::new(pcm,e.acoustics.clone())),
                    _=>Box::new(rodio::source::UniformSourceIterator::new(acoustics::Filter::new(pcm,e.acoustics.clone()),2,44100))
                };
                let start=Instant::now();
                for _ in 0..1024*200 {std::hint::black_box(source.next());}
                sum+=start.elapsed().as_secs_f64()*1000./200.;
            }
            println!("MIX_STAGE cumulative_stage={stage} all_emitters_ms={sum:.6}");
        }
        Ok(())
    }
    /// Level preload against the 24 MiB cache for every map in the archives,
    /// under the audio config named by LOOKING_GLASS_TEST_AUDIO_CONFIG.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA"]
    fn all_maps_preload_budget() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let root = PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets = Assets::open(&root)?;
        let mut maps = assets.maps();
        maps.sort();
        let config = block::settings();
        let mut overflow = 0;
        for name in &maps {
            let map = match assets.read(&format!("maps/{name}.bsp")).and_then(|b| Bsp::parse(&b)) {
                Ok(map) => map,
                Err(e) => {
                    println!("AUDIO_PRELOAD map={name} skipped=\"{e:#}\"");
                    continue;
                }
            };
            let mut audio = Audio::new(true, None);
            let (mixer, _source) = output::mixer();
            audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
            audio.load(&mut assets, name, &map, false);
            for &path in PICKUP_EFFECTS {
                ensure!(audio.world_clips.contains_key(path), "pickup cue was not preloaded: {name} {path}");
                audio.queue(path, Some(Vec3::ZERO), 1.);
            }
            let samples_before = audio.cache_samples;
            // Exercise the real runtime request path with all pickup cues; any
            // missing preload would grow the cache/read+decode here.
            audio.prepare(&mut assets, &World::fixture(&[]), Vec3::ZERO, false, 0.016);
            ensure!(audio.cache_samples == samples_before, "pickup runtime decode on {name}");
            let speech = audio.emitters.iter().filter(|e| speech(&e.spec.path)).count();
            println!("AUDIO_PRELOAD map={name} preresample={} prefetch={} prefetch_clips={} prefetch_bytes={} cache_bytes={} cap_bytes={} limit_rejects={} unavailable_status=\"{}\" emitters={} speech_emitters={speech}",
                config.preresample, config.cue_prefetch, audio.prefetch_clips, audio.prefetch_bytes,
                audio.cache_samples * 4, CACHE_SAMPLES * 4, audio.limit_rejects, audio.status, audio.emitters.len());
            overflow += audio.limit_rejects;
        }
        println!("AUDIO_PRELOAD_SUMMARY maps={} limit_rejects={overflow}", maps.len());
        ensure!(overflow == 0, "level preload exceeded the audio cache");
        Ok(())
    }
    /// Wall time of one level's audio load (default hedge3, LOOKING_GLASS_TEST_MAP), minimum and
    /// median of seven loads, under the config named by LOOKING_GLASS_TEST_AUDIO_CONFIG. Run once
    /// with `wav_direct_decode` off and once on to compare the decode share of the load.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA and an idle timing host"]
    fn level_load_time() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let root = PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let name = std::env::var("LOOKING_GLASS_TEST_MAP").unwrap_or_else(|_| "hedge3".into());
        let mut assets = Assets::open(&root)?;
        let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        let mut times = Vec::new();
        for _ in 0..7 {
            let mut audio = Audio::new(true, None);
            let (mixer, _source) = output::mixer();
            audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
            let started = std::time::Instant::now();
            audio.load(&mut assets, &name, &map, false);
            times.push(started.elapsed().as_secs_f64() * 1000.);
        }
        times.sort_by(f64::total_cmp);
        println!("LEVEL_LOAD map={name} wav_direct={} min_ms={:.1} median_ms={:.1} max_ms={:.1}",
            block::settings().wav_direct, times[0], times[3], times[6]);
        Ok(())
    }
    /// A reissued looping cue (the measured cards_loop1 pattern: 33 new loop
    /// voices over one fight) mixes to the same samples whether each voice decodes
    /// again or clones the resident samples. The real mixer is pulled per frame.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA"]
    fn loop_reissue_mixed_samples_are_exact() -> Result<()> {
        use sha2::{Digest, Sha256};
        let root = PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets = Assets::open(&root)?;
        let path = "sound/weapon/cards/cards_loop1.wav";
        let (control, mut mixer) = output::mixer();
        let frame = |mixer: &mut output::Mixer| {
            let mut hash = Sha256::new();
            for _ in 0..1470 {
                let value = mixer.next().expect("mixer is endless");
                hash.update(value.to_bits().to_le_bytes());
            }
            format!("{:x}", hash.finalize())
        };
        let play = |clip: Clip, sink: &Sink| {
            sink.set_volume(0.);
            sink.append(Pcm { clip, index: 0, looping: true, pan: Pan::new() });
        };
        let mut script = |assets: &mut Assets, retain: bool| {
            let mut cache_samples = 0usize;
            let mut world = BTreeMap::new();
            let mut hashes = Vec::new();
            for _ in 0..33 {
                let clip = looping_clip(assets, path, &mut cache_samples, &PlayerCache::default(), &mut world, CACHE_SAMPLES, retain)
                    .expect("cards_loop1 decodes");
                let sink = control.sink();
                play(clip, &sink);
                hashes.push(frame(&mut mixer));
                // The sink stops its voice when the next reissue replaces it.
            }
            (hashes, cache_samples, world.len())
        };
        let (off, off_samples, off_clips) = script(&mut assets, false);
        let (on, on_samples, on_clips) = script(&mut assets, true);
        ensure!(off_clips == 0 && off_samples == 0, "control retained a loop clip");
        ensure!(on_clips == 1 && on_samples > 0, "residency did not retain one clip");
        ensure!(off == on, "reissued-loop mixed samples differ with residency on");
        let fresh = decode_clip(assets.read(path)?)?;
        ensure!(on_samples == fresh.samples.len(), "resident size differs from a fresh decode");
        Ok(())
    }
    /// Both clip candidates keep decoded samples byte-identical and bound memory.
    /// Run with LOOKING_GLASS_TEST_DATA; it decodes hatter2's real cues.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA"]
    fn clip_residency_and_level_prefetch_are_sample_exact() -> Result<()> {
        let root = PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets = Assets::open(&root)?;
        let map = Bsp::parse(&assets.read("maps/hatter2.bsp")?)?;

        // The loop clip: the first decode is played even with residency off, only
        // retention differs. With residency on one decode enters the cache and the
        // second loop reuses the same allocation without growing the cache.
        let path = "sound/weapon/cards/cards_loop1.wav";
        let mut off_map = BTreeMap::new();
        let mut off_samples = 0usize;
        let player = PlayerCache::default();
        let first = looping_clip(&mut assets, path, &mut off_samples, &player, &mut off_map, CACHE_SAMPLES, false).unwrap();
        let second = looping_clip(&mut assets, path, &mut off_samples, &player, &mut off_map, CACHE_SAMPLES, false).unwrap();
        ensure!(off_map.is_empty() && off_samples == 0, "off must not retain");
        ensure!(first.samples[..] == second.samples[..] && first.rate == second.rate,
            "loop playback samples differ between decodes");
        let mut on_map = BTreeMap::new();
        let mut on_samples = 0usize;
        let retained = looping_clip(&mut assets, path, &mut on_samples, &player, &mut on_map, CACHE_SAMPLES, true).unwrap();
        let reused = looping_clip(&mut assets, path, &mut on_samples, &player, &mut on_map, CACHE_SAMPLES, true).unwrap();
        ensure!(on_samples == retained.samples.len() && on_map.len() == 1,
            "residency did not retain exactly one clip");
        ensure!(std::sync::Arc::ptr_eq(&retained.samples, &reused.samples),
            "the second loop decoded again instead of reusing resident samples");
        ensure!(retained.samples[..] == first.samples[..] && retained.rate == first.rate,
            "resident loop samples differ from the control decode");

        // Prefetch: a zero limit keeps the control path; the real limit adds the
        // level's code cues and Hatter animation cues, bounded, without changing
        // any decoded sample. The extra cues stay off, so this is the RC19 set.
        let mut none = BTreeMap::new();
        let mut none_samples = 0usize;
        ensure!(prefetch_level_clips(&mut assets, "hatter2", &map, &player, &mut none, &mut none_samples, 0, false, &mut NamedPrefetch::default())
            == (0, 0), "an empty limit prefetched clips");
        let mut cache = BTreeMap::new();
        let mut cache_samples = 0usize;
        let (clips, bytes) = prefetch_level_clips(
            &mut assets, "hatter2", &map, &player, &mut cache, &mut cache_samples, PREFETCH_BYTES, false, &mut NamedPrefetch::default());
        ensure!(clips > 0 && bytes <= PREFETCH_BYTES, "prefetch exceeded its byte budget");
        ensure!(cache_samples * 4 == bytes, "prefetch accounting differs from its byte sum");
        for path in ["sound/ambience/special/clock_gong_2.wav",
                     "sound/character/mad_hatter/attack_bitchslap.wav",
                     "sound/character/mad_hatter/walk_cane.wav",
                     "sound/character/alice/pain1.wav"] {
            let resident = cache.get(path).and_then(Clone::clone).expect(path);
            let decoded = decode_clip(assets.read(path)?)?;
            ensure!(resident.samples[..] == decoded.samples[..] && resident.rate == decoded.rate,
                "prefetched samples differ from a fresh decode: {path}");
        }
        Ok(())
    }
    #[test]
    fn combat_preload_lists_the_sounds_of_the_placed_enemy_kinds() {
        let map = |models: &[(&str, &str)]| {
            let mut map = crate::levels::synthetic::map();
            map.entities = models.iter().map(|(class, model)| BTreeMap::from([
                ("classname".to_string(), class.to_string()), ("model".to_string(), model.to_string())])).collect();
            map
        };
        assert!(combat_preload(&map(&[])).is_empty());
        assert!(combat_preload(&map(&[("Characters_BillTheLizard", "c_bill.tik")])).is_empty());
        let mushrooms = combat_preload(&map(&[("Enemies_EvilMushroom", "c_evilmushroom.tik")]));
        assert_eq!(mushrooms, COMBAT_EFFECTS);
        // The potears2 cast: Ants, corporals, Ladybugs, roses, mushrooms and Bill.
        let potears2 = combat_preload(&map(&[("Enemies_Army-Ant", "c_armyant.tik"), ("Enemies_Army-Ant-Corporal", "models/c_armyantcorp.tik"),
            ("Enemies_Ladybug", "C_Ladybug.tik"), ("Enemies_BloodRose", "c_bloodrose.tik"), ("Characters_BillTheLizard", "c_bill.tik")]));
        assert_eq!(potears2.len(), 7 + 7 + crate::ladybug::SOUNDS.len() + COMBAT_EFFECTS.len());
        // Every sound the console loaded during the a2-04 fight is in the list.
        for path in ["sound/character/army_ant/gunshot2.wav", "sound/character/army_ant/pain2.wav", "sound/weapon/knife/knife_hit_flesh1.wav",
            "sound/character/army_ant/pain3.wav", "sound/character/army_ant/death1.wav", "sound/character/alice/pain1.wav",
            "sound/character/army_ant/pain1.wav", "sound/character/alice/pain_strong1.wav", "sound/character/army_ant/death2.wav",
            "sound/character/army_ant/death3.wav", "sound/character/ladybug/attack_bomb.wav", "sound/character/ladybug/acorn_explode.wav"] {
            assert!(potears2.contains(&path), "{path}");
        }
        // The Ant tables are the ones the Ant plays: pain then death by variant, then its attack.
        assert_eq!(crate::ant::sounds(false)[5], "sound/character/army_ant/death3.wav");
        assert_eq!(crate::ant::sounds(true)[6], "sound/character/army_ant_corp/grenade.wav");
        assert!(!block::settings().combat_preload, "off by default");
    }
    // `audio_level_cues_extra` leaves the RC19 cue list untouched; the measured list
    // names only the kept maps' first-use clips, in measured order, and every other
    // recorded map (sub-10 ms first-use cost, or no cache headroom) stays runtime.
    #[test]
    fn level_cues_stay_rc19_and_measured_cues_list_only_the_kept_maps() {
        const MAPS: &[&str] = &["garden3", "gvillage", "tower1", "tower2", "tower3", "keep",
                                "centipede1", "centipede2", "hatter1", "hatter2", "potears1",
                                "skool2", "wchess1"];
        // The RC19 cue list, byte for byte — only hatter2 names code cues.
        for map in MAPS {
            let rc19 = match *map {
                "hatter2" => vec![
                    "sound/ambience/special/clock_gong_2.wav",
                    "sound/character/mad_hatter/death_malfunction.wav",
                ],
                _ => Vec::new(),
            };
            assert_eq!(level_cues(map), rc19, "{map} changed its RC19 cue list");
        }
        // The kept maps: every clip cost at least 10 ms on its measured first use
        // and the map's device-measured cache peak plus the extras stays 4 MiB
        // under the 24 MiB cap. The lists fix the measured first-use order.
        assert_eq!(measured_level_cues("garden3"), [
            "sound/ambience/special/marble1.wav",
            "sound/ambience/special/quake1.wav",
        ]);
        assert_eq!(measured_level_cues("gvillage"), [
            "sound/world/mover/roll_2.wav",
            "sound/character/alice/pain_knockdown.wav",
            "sound/world/mover/roll_1.wav",
            "sound/character/cheshire_cat/appear.wav",
        ]);
        assert_eq!(measured_level_cues("tower1"), [
            "sound/character/cheshire_cat/appear.wav",
            "sound/character/cheshire_cat/disappear.wav",
        ]);
        assert_eq!(measured_level_cues("tower2"), [
            "sound/character/cheshire_cat/appear.wav",
            "sound/character/cheshire_cat/disappear.wav",
        ]);
        assert_eq!(measured_level_cues("tower3"), [
            "sound/character/cheshire_cat/appear.wav",
            "sound/ambience/special/fork_hit.wav",
            "sound/character/cheshire_cat/disappear.wav",
        ]);
        assert_eq!(measured_level_cues("keep"),
            ["sound/ambience/special/lift_end.wav"]);
        // wchess1 keeps only quit_c (36.59 ms); its spike (7.66 ms) and knife
        // click (4.90 ms) stay on the runtime path.
        assert_eq!(measured_level_cues("wchess1"), ["sound/ui/quit_c.wav"]);
        for map in ["garden3", "gvillage", "tower1", "tower2", "tower3", "keep", "wchess1"] {
            let cues = measured_level_cues(map);
            assert!(!cues.is_empty(), "{map} lost its measured clips");
            for path in cues {
                assert!(path.starts_with("sound/") && path.ends_with(".wav")
                    && path.chars().all(|c| !c.is_ascii_uppercase()), "{path}");
            }
            assert!(cues.iter().collect::<BTreeSet<_>>().len() == cues.len(),
                "{map} lists a clip twice");
        }
        // The dropped maps: every recorded first-use clip cost under 10 ms
        // (hatter1 also has no cache headroom: peak 22,267,252 + 4,352).
        for map in ["skool2", "centipede1", "centipede2", "hatter1", "hatter2", "potears1"] {
            assert!(measured_level_cues(map).is_empty(), "{map} kept a sub-10 ms clip");
        }
        assert!(measured_level_cues("hedge3").is_empty() && measured_level_cues("jlair2").is_empty()
            && measured_level_cues("funhouse").is_empty(),
            "a map without budget headroom or the jabberwock loop gained clips");
        assert!(!block::settings().level_cues_extra, "off by default");
    }
    // RC19 device cue-prefetch bytes per map ([lg/audio-prefetch], rc18/allmaps logs).
    const DEVICE_PREFETCH_BYTES: &[(&str, usize)] = &[
        ("garden3", 1586420), ("gvillage", 4071236), ("tower1", 1897560),
        ("tower2", 1500120), ("tower3", 374788), ("keep", 6110604),
        ("centipede1", 6275996), ("centipede2", 5627784), ("hatter1", 6286548),
        ("hatter2", 6265468), ("potears1", 6273740), ("skool2", 6147624),
        ("wchess1", 6070940),
    ];
    // The recorded first-use clips of the RC18/RC19 device logs, kept and dropped
    // ones alike (map, clips in measured first-use order): the workload every
    // recorded map pays for when the prefetch key is off.
    const RECORDED_FIRST_USE_CLIPS: &[(&str, &[&str])] = &[
        ("garden3", &["sound/ambience/special/marble1.wav",
                      "sound/ambience/special/quake1.wav"]),
        ("gvillage", &["sound/world/mover/roll_2.wav",
                       "sound/character/alice/pain_knockdown.wav",
                       "sound/world/mover/roll_1.wav",
                       "sound/character/cheshire_cat/appear.wav"]),
        ("tower1", &["sound/character/cheshire_cat/appear.wav",
                     "sound/character/cheshire_cat/disappear.wav"]),
        ("tower2", &["sound/character/cheshire_cat/appear.wav",
                     "sound/character/cheshire_cat/disappear.wav"]),
        ("tower3", &["sound/character/cheshire_cat/appear.wav",
                     "sound/ambience/special/fork_hit.wav",
                     "sound/character/cheshire_cat/disappear.wav"]),
        ("keep", &["sound/ambience/special/lift_end.wav"]),
        ("wchess1", &["sound/ui/quit_c.wav",
                      "sound/world/mover/spike.wav",
                      "sound/character/alice/idle_knife_click1.wav"]),
        ("skool2", &["sound/character/alice/idle_knife_click1.wav",
                     "sound/character/alice/idle_knife_click2.wav"]),
        ("centipede1", &["sound/character/alice/idle_knife_click1.wav"]),
        ("centipede2", &["sound/character/alice/pain4.wav"]),
        ("hatter1", &["sound/character/alice/idle_knife_click1.wav"]),
        ("hatter2", &["sound/character/alice/idle_knife_click1.wav"]),
        ("potears1", &["sound/character/alice/idle_knife_click1.wav"]),
    ];
    /// On the real maps: the control prefetch reproduces each map's device-measured
    /// RC19 cue bytes, the key-on run adds exactly the kept measured clips on top of
    /// an unchanged legacy prefetched path set with byte-identical samples, and under
    /// a deliberately tight cue budget or cache cap the extras yield first — the
    /// legacy prefetched path set never changes. Run with LOOKING_GLASS_TEST_DATA;
    /// it decodes the real maps.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA"]
    fn level_cues_extra_yields_under_tight_budget_and_cache_cap() -> Result<()> {
        let root = PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets = Assets::open(&root)?;
        // The authored preload of `load_inner`, so the cue prefetch starts from the
        // same resident clips as on the load path and skips them without byte cost.
        let preloaded = |assets: &mut Assets, name: &str, map: &Bsp| -> Result<(BTreeMap<String, Option<Clip>>, usize)> {
            let spec = level_spec(assets, name, map)?;
            let mut cache: BTreeMap<String, Option<Clip>> = BTreeMap::new();
            let mut cache_samples = 0usize;
            let mut alice_sounds = events::Model::load(assets, "models/alice.tik")?;
            crate::character::retain_motion_sounds(&mut alice_sounds);
            let combat = if block::settings().combat_preload { combat_preload(map) } else { Vec::new() };
            for path in PICKUP_EFFECTS.iter().copied()
                .chain(spec.speakers.iter().map(|s| s.path.as_str()))
                .chain(EFFECTS)
                .chain(alice_sounds.paths())
                .chain(map.entities.iter().filter_map(|e| e.get("sound_move").map(String::as_str)))
                .chain(combat.iter().copied())
            {
                if cache.contains_key(path) {
                    continue;
                }
                let result = assets.read(path).and_then(decode_clip).and_then(|clip| {
                    ensure!(cache_samples + clip.samples.len() <= CACHE_SAMPLES,
                        "Level audio cache limit reached");
                    cache_samples += clip.samples.len();
                    Ok(clip)
                });
                cache.insert(path.into(), result.ok());
            }
            Ok((cache, cache_samples))
        };
        for map in RECORDED_FIRST_USE_CLIPS.iter().map(|(map, _)| *map) {
            let bsp = Bsp::parse(&assets.read(&format!("maps/{map}.bsp"))?)?;
            let kept = measured_level_cues(map);
            let (base, base_samples) = preloaded(&mut assets, map, &bsp)?;
            // Control: the key-off prefetch equals the device-measured RC19 bytes.
            let (mut off, mut off_samples) = (base.clone(), base_samples);
            let player = PlayerCache::default();
            let (off_clips, off_bytes) = prefetch_level_clips(
                &mut assets, map, &bsp, &player, &mut off, &mut off_samples, PREFETCH_BYTES, false, &mut NamedPrefetch::default());
            ensure!(off_bytes == DEVICE_PREFETCH_BYTES.iter().find(|(m, _)| *m == map)
                    .map(|(_, bytes)| *bytes).unwrap_or_default(),
                "{map}: control prefetch {off_bytes} differs from the device measurement");
            let off_set: BTreeSet<&str> = off.keys().map(String::as_str).collect();
            // Key on at the real budget: exactly the kept clips are added, the
            // legacy set is unchanged and every prefetched sample is a fresh decode.
            let (mut on, mut on_samples) = (base.clone(), base_samples);
            let (on_clips, on_bytes) = prefetch_level_clips(
                &mut assets, map, &bsp, &player, &mut on, &mut on_samples, PREFETCH_BYTES, true, &mut NamedPrefetch::default());
            let mut kept_bytes = 0usize;
            for path in kept {
                let resident = on.get(*path).and_then(Clone::clone).expect(*path);
                ensure!(off.get(*path).is_none(), "{map}: {path} was prefetched with the key off");
                let decoded = decode_clip(assets.read(path)?)?;
                ensure!(resident.samples[..] == decoded.samples[..]
                    && resident.rate == decoded.rate,
                    "{map}: prefetched samples differ from a fresh decode: {path}");
                kept_bytes += decoded.samples.len() * std::mem::size_of::<f32>();
            }
            let on_set: BTreeSet<&str> = on.keys().map(String::as_str).collect();
            let kept_set: BTreeSet<&str> = kept.iter().copied().collect();
            let gained: BTreeSet<&str> = on_set.difference(&off_set).copied().collect();
            ensure!(on_clips == off_clips + kept.len() && on_bytes == off_bytes + kept_bytes,
                "{map}: the kept clips were not all prefetched on top of the control \
                 (on {on_clips}/{on_bytes} vs off {off_clips}/{off_bytes} + {kept_bytes})");
            ensure!(gained == kept_set && off_set.difference(&on_set).next().is_none(),
                "{map}: the key-on prefetched path set is not the control set plus the kept clips");
            // Tight cue budget, exactly the control bytes: nothing is left for the
            // extras, so the prefetched set stays the key-off one.
            let (mut tight, mut tight_samples) = (base.clone(), base_samples);
            let (tight_clips, tight_bytes) = prefetch_level_clips(
                &mut assets, map, &bsp, &player, &mut tight, &mut tight_samples, off_bytes, true, &mut NamedPrefetch::default());
            let tight_set: BTreeSet<&str> = tight.keys().map(String::as_str).collect();
            ensure!(tight_clips == off_clips && tight_bytes == off_bytes && tight_set == off_set,
                "{map}: a tight budget changed the legacy prefetched set ({tight_bytes} vs {off_bytes})");
            // A deliberately tight cache cap: the legacy pass exactly fills the
            // remaining cache, so every extra yields and the prefetched set stays
            // the key-off one; one clip's worth of room admits only the first kept
            // clip, in measured order.
            let legacy_samples = off_samples - base_samples;
            let (mut cap, mut cap_samples) = (base.clone(), CACHE_SAMPLES - legacy_samples);
            let (cap_clips, cap_bytes) = prefetch_level_clips(
                &mut assets, map, &bsp, &player, &mut cap, &mut cap_samples, PREFETCH_BYTES, true, &mut NamedPrefetch::default());
            let cap_set: BTreeSet<&str> = cap.keys().map(String::as_str).collect();
            ensure!(cap_clips == off_clips && cap_bytes == off_bytes && cap_set == off_set
                && cap_samples == CACHE_SAMPLES,
                "{map}: a saturated cache changed the legacy prefetched set");
            if let Some(first) = kept.first() {
                let first_samples = decode_clip(assets.read(first)?)?.samples.len();
                let (mut one, mut one_samples) =
                    (base, CACHE_SAMPLES - legacy_samples - first_samples);
                let (one_clips, one_bytes) = prefetch_level_clips(
                    &mut assets, map, &bsp, &player, &mut one, &mut one_samples, PREFETCH_BYTES, true, &mut NamedPrefetch::default());
                let one_set: BTreeSet<&str> = one.keys().map(String::as_str).collect();
                let expected: BTreeSet<&str> =
                    off_set.union(&BTreeSet::from([*first])).copied().collect();
                ensure!(one_clips == off_clips + 1
                    && one_bytes == off_bytes + first_samples * std::mem::size_of::<f32>()
                    && one_set == expected,
                    "{map}: one clip of cache room admitted more than the first kept clip");
            }
        }
        Ok(())
    }
    /// Through the configured load path — LOOKING_GLASS_TEST_AUDIO_CONFIG names the
    /// config file, `block::settings` reads it inside `Audio::load` — with the real
    /// game data: the key-off and key-on legacy prefetched path sets are equal on
    /// every recorded map (the key-on set is the key-off one plus exactly the kept
    /// measured clips, inside the budget the legacy pass left), the recorded
    /// first-use workload produces the same transient (non-resident) decode count
    /// in both arms, and a saturated cache counts one transient decode. The parent
    /// runs two children of this same test, one config each, and compares their
    /// rows. Run with LOOKING_GLASS_TEST_DATA.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA"]
    fn level_cues_extra_load_path_keeps_the_legacy_prefetch_set() -> Result<()> {
        // Child arm: the parent hands the config over exactly as the device does.
        if std::env::var_os("LOOKING_GLASS_TEST_AUDIO_ARM").is_some() {
            #[cfg(feature = "native_timing")]
            let _music_serial = output::native_music_test_guard();
            let root = PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
            let mut assets = Assets::open(&root)?;
            for (map, recorded) in RECORDED_FIRST_USE_CLIPS.iter().copied() {
                let bsp = match assets.read(&format!("maps/{map}.bsp"))
                    .and_then(|bytes| Bsp::parse(&bytes)) {
                    Ok(bsp) => bsp,
                    Err(error) => {
                        println!("AUDIO_ARM_SKIP map={map} error=\"{error:#}\"");
                        continue;
                    }
                };
                let mut audio = Audio::new(true, None);
                let (mixer, _source) = output::mixer();
                audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
                audio.load(&mut assets, map, &bsp, false);
                println!("AUDIO_ARM_PREFETCH map={map} clips={} bytes={} cache_bytes={} transient={}",
                    audio.prefetch_clips, audio.prefetch_bytes,
                    audio.cache_samples * std::mem::size_of::<f32>(), audio.transient_decodes);
                for path in audio.world_clips.keys() {
                    println!("AUDIO_ARM_RESIDENT phase=load map={map} path={path}");
                }
                for path in measured_level_cues(map) {
                    let bytes = decode_clip(assets.read(*path)?)?.samples.len()
                        * std::mem::size_of::<f32>();
                    println!("AUDIO_ARM_EXTRA map={map} path={path} bytes={bytes}");
                }
                // The recorded first-use workload: every clip the device logs show
                // this map reading on first use, kept and dropped ones alike.
                for path in recorded {
                    audio.queue(path, Some(Vec3::ZERO), 1.);
                }
                audio.prepare(&mut assets, &World::fixture(&[]), Vec3::ZERO, false, 0.016);
                println!("AUDIO_ARM_WORKLOAD map={map} transient={} cache_bytes={}",
                    audio.transient_decodes, audio.cache_samples * std::mem::size_of::<f32>());
                for path in audio.world_clips.keys() {
                    println!("AUDIO_ARM_RESIDENT phase=played map={map} path={path}");
                }
                // Counter sanity at a saturated cache: one non-resident request is
                // exactly one more transient decode and never becomes resident.
                let forced = RECORDED_FIRST_USE_CLIPS.iter()
                    .flat_map(|(_, clips)| clips.iter()).copied()
                    .find(|path| !audio.world_clips.contains_key(*path))
                    .unwrap_or_else(|| panic!("{map}: every recorded clip is resident"));
                audio.cache_samples = CACHE_SAMPLES;
                audio.queue(forced, Some(Vec3::ZERO), 1.);
                audio.prepare(&mut assets, &World::fixture(&[]), Vec3::ZERO, false, 0.016);
                ensure!(audio.transient_decodes >= 1 && !audio.world_clips.contains_key(forced),
                    "{map}: a saturated cache did not count the transient decode of {forced}");
                println!("AUDIO_ARM_FORCED map={map} path={forced} transient={}",
                    audio.transient_decodes);
            }
            return Ok(());
        }
        // Parent: the shipped release-play config reaches the load path verbatim in
        // the off arm; the on arm adds exactly the new key to the same config.
        let root = PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("configs/PL-rc19-release-play.json");
        let base: serde_json::Value = serde_json::from_slice(&std::fs::read(&shipped)?)?;
        ensure!(base.get("audio_cue_prefetch") == Some(&serde_json::json!(true))
            && base.get("audio_level_cues_extra").is_none(),
            "the shipped release-play config changed its audio prefetch keys");
        let mut extra = base.clone();
        extra["audio_level_cues_extra"] = serde_json::json!(true);
        let work = std::env::temp_dir().join("looking-glass-audio-arm-configs");
        std::fs::create_dir_all(&work)?;
        let configs = [
            (work.join("pl-rc19-play-off.json"), base),
            (work.join("pl-rc19-play-extra.json"), extra),
        ];
        for (path, config) in &configs {
            std::fs::write(path, serde_json::to_vec(config)?)?;
        }
        let arm = |config: &std::path::Path| -> Result<Vec<String>> {
            let mut command = std::process::Command::new(std::env::current_exe()?);
            command.args(["--exact",
                "audio::tests::level_cues_extra_load_path_keeps_the_legacy_prefetch_set",
                "--ignored", "--nocapture", "--test-threads=1"]);
            command.env_clear();
            for key in ["HOME", "USER", "TMPDIR"] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
            command.envs([
                ("PATH", std::ffi::OsStr::new("/usr/bin:/bin")),
                ("LANG", std::ffi::OsStr::new("C")),
                ("LOOKING_GLASS_TEST_DATA", root.as_os_str()),
                ("LOOKING_GLASS_TEST_AUDIO_CONFIG", config.as_os_str()),
                ("LOOKING_GLASS_TEST_AUDIO_ARM", std::ffi::OsStr::new("load-path")),
            ]);
            let output = command.output()?;
            ensure!(output.status.success(), "the load-path child under {:?} failed:\n{}",
                config, String::from_utf8_lossy(&output.stderr));
            Ok(String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect())
        };
        let arms = [arm(&configs[0].0)?, arm(&configs[1].0)?];
        #[derive(Default)]
        struct Arm {
            prefetch: BTreeMap<String, [usize; 4]>,
            extras: BTreeMap<String, Vec<(String, usize)>>,
            resident: BTreeMap<(&'static str, String), BTreeSet<String>>,
            workload: BTreeMap<String, [usize; 2]>,
            forced: BTreeMap<String, (String, usize)>,
        }
        fn arm_rows(rows: &[String]) -> Result<Arm> {
            let mut arm = Arm::default();
            for row in rows {
                let Some((kind, rest)) = row.split_once(' ') else { continue };
                let fields: BTreeMap<&str, &str> = rest.split_whitespace()
                    .filter_map(|token| token.split_once('=')).collect();
                let Some(map) = fields.get("map").copied() else { continue };
                let map = map.to_owned();
                match kind {
                    "AUDIO_ARM_PREFETCH" => {
                        arm.prefetch.insert(map, [
                            fields["clips"].parse()?, fields["bytes"].parse()?,
                            fields["cache_bytes"].parse()?, fields["transient"].parse()?]);
                    }
                    "AUDIO_ARM_EXTRA" => {
                        arm.extras.entry(map).or_default()
                            .push((fields["path"].to_owned(), fields["bytes"].parse()?));
                    }
                    "AUDIO_ARM_RESIDENT" => {
                        arm.resident.entry((
                            if fields["phase"] == "load" { "load" } else { "played" }, map))
                            .or_default().insert(fields["path"].to_owned());
                    }
                    "AUDIO_ARM_WORKLOAD" => {
                        arm.workload.insert(map, [
                            fields["transient"].parse()?, fields["cache_bytes"].parse()?]);
                    }
                    "AUDIO_ARM_FORCED" => {
                        arm.forced.insert(map,
                            (fields["path"].to_owned(), fields["transient"].parse()?));
                    }
                    _ => continue,
                };
            }
            Ok(arm)
        }
        let [off, on] = [&arm_rows(&arms[0])?, &arm_rows(&arms[1])?];
        for (map, _) in RECORDED_FIRST_USE_CLIPS.iter().copied() {
            let kept = measured_level_cues(map);
            let (off_prefetch, on_prefetch) = (off.prefetch.get(map), on.prefetch.get(map));
            ensure!(off_prefetch.is_some() && on_prefetch.is_some(), "{map}: a child skipped the map");
            let [off_clips, off_bytes, off_cache, _] = *off_prefetch.unwrap();
            let [on_clips, on_bytes, on_cache, _] = *on_prefetch.unwrap();
            // The key-off arm reproduces the device measurement through the load path.
            ensure!(off_bytes == DEVICE_PREFETCH_BYTES.iter().find(|(m, _)| *m == map)
                    .map(|(_, bytes)| *bytes).unwrap_or_default(),
                "{map}: key-off prefetch {off_bytes} differs from the device measurement");
            // The key-on prefetch is the key-off one plus exactly the kept clips.
            let extras = on.extras.get(map).map(std::clone::Clone::clone).unwrap_or_default();
            ensure!(extras.iter().map(|(path, _)| path.as_str()).eq(kept.iter().copied()),
                "{map}: the kept clip list differs between the code and the rows");
            let extra_bytes: usize = extras.iter().map(|(_, bytes)| *bytes).sum();
            ensure!(on_clips == off_clips + kept.len() && on_bytes == off_bytes + extra_bytes,
                "{map}: the key-on prefetch is not the key-off one plus the kept clips \
                 (on {on_clips}/{on_bytes} vs off {off_clips}/{off_bytes} + {extra_bytes})");
            ensure!(on_cache == off_cache + extra_bytes,
                "{map}: the load-time cache grew by more than the kept clips");
            // The resident path set at load: no clip lost, exactly the kept gained.
            let empty = BTreeSet::new();
            let off_load = off.resident.get(&("load", map.to_string())).unwrap_or(&empty);
            let on_load = on.resident.get(&("load", map.to_string())).unwrap_or(&empty);
            ensure!(off_load.iter().all(|path| on_load.contains(path)),
                "{map}: the key-on load lost a resident clip");
            ensure!(on_load.iter().filter(|path| !off_load.contains(*path))
                    .all(|path| kept.contains(&path.as_str()))
                && on_load.len() == off_load.len() + kept.len(),
                "{map}: the key-on load gained more than the kept clips");
            // The recorded workload: the same transient decode count and the same
            // final cache in both arms; the key only moved where the kept clips
            // were decoded (load-time prefetch instead of first-use runtime).
            let [off_transient, off_workload_cache] = *off.workload.get(map).unwrap();
            let [on_transient, on_workload_cache] = *on.workload.get(map).unwrap();
            ensure!(on_transient == off_transient,
                "{map}: the key changed the transient decode count ({on_transient} vs {off_transient})");
            ensure!(on_workload_cache == off_workload_cache,
                "{map}: the key changed the recorded workload's final cache \
                 ({on_workload_cache} vs {off_workload_cache})");
            if !kept.is_empty() {
                ensure!(on_workload_cache <= CACHE_SAMPLES * 4 - 4 * 1024 * 1024,
                    "{map}: the key-on workload cache leaves under 4 MiB of the cap");
            }
            // The forced row proves the counter counts transient decodes.
            ensure!(off.forced.get(map).is_some() && on.forced.get(map).is_some(),
                "{map}: a child missed the forced row");
            let (_, off_forced) = off.forced.get(map).unwrap();
            let (_, on_forced) = on.forced.get(map).unwrap();
            ensure!(*off_forced == off_transient + 1 && *on_forced == on_transient + 1,
                "{map}: a saturated cache did not count one transient decode");
        }
        Ok(())
    }
    #[test]
    fn owned_controller_loop_ranges_override_only_the_authored_call() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        for (model, path, volume, minimum, declarations) in [
            ("prj_kingball", "sound/character/chess_piece/king/king_ball_loop.wav", 0.6, 64., 1),
            ("prj_kingballseek", "sound/character/chess_piece/king/king_ball_loop.wav", 0.6, 64., 1),
            ("prj_queen1_blaster1", "sound/weapon/mallet/mallet_ball_loop.wav", 0.3, 512., 3),
        ] {
            let source = assets.read(&format!("models/{model}.tik"))?;
            let rows = crate::materials::lines(std::str::from_utf8(&source)?);
            let cue = LoopCue { clock: Some(0.), id: 0, path, origin: Vec3::ZERO };
            let authored = authored_loop_mix(&cue).unwrap();
            assert_eq!(authored, (volume, spatial::Range::from_min(minimum)));
            let authored_rows = rows.iter().filter(|row| row.get(1).is_some_and(|s| s == "loopsound"));
            assert_eq!(authored_rows.clone().count(), declarations);
            for row in authored_rows {
                assert_eq!(row[2], path);
                assert_eq!(row[3].parse::<f32>()?, volume);
                assert_eq!(row[4].parse::<f32>()?, minimum);
            }
            if model == "prj_queen1_blaster1" {
                assert!(authored_loop_mix(&LoopCue { clock: None, ..cue }).is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn speaker_speech_is_never_ranked_as_ambience() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        assert!(speech("sound/character/queen/q2_idle.wav"));
        assert!(!speech("sound/ambience/background/bubbles1.wav"));
        assert!(!speech("sound/world/machine/steamloop1.wav"));
        let spec = |path: &str| Speaker { path: path.into(), origin: Vec3::ZERO, volume: 1., radius: 256., random: true, delay: (1., 2.), chance: 1. };
        let mut audio = Audio::new(true, None);
        let (mixer, _source) = output::mixer();
        audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
        let clip = Clip { samples: vec![0.1; 64].into(), rate: 22050 };
        audio.add_speakers(vec![spec("sound/character/queen/q2_idle.wav"), spec("sound/ambience/special/thermals.wav")], &BTreeMap::from([
            ("sound/character/queen/q2_idle.wav".to_string(), Some(clip.clone())),
            ("sound/ambience/special/thermals.wav".to_string(), Some(clip)),
        ]));
        let ambient: Vec<_> = audio.emitters.iter().map(|e| e.sink.is_ambient()).collect();
        assert_eq!(ambient, [false, true]);
    }
    #[test]
    fn level_music_stays_paused_until_presentation_even_if_update_runs() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let mut audio = Audio::new(true, None);
        let (sink, _queue) = Sink::new_idle();
        sink.pause();
        audio.music = Some((sink, Music { path: "fixture.mp3".into(), volume: 1., fade: 0., looping: true, restart: false, interrupt: false }));
        audio.scene_presented = false;
        audio.update(0.1, Vec3::ZERO, 0., false, false);
        assert!(audio.music.as_ref().unwrap().0.is_paused());
        assert_eq!(audio.fade_elapsed, 0.);
        audio.scene_presented();
        audio.update(0.1, Vec3::ZERO, 0., false, false);
        assert!(!audio.music.as_ref().unwrap().0.is_paused());
        assert_eq!(audio.fade_elapsed, 0.1);
    }
    #[test]
    fn watch_keeps_pcm_playing_but_defers_random_speaker_events() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let mut audio = Audio::new(true, None);
        let (sink, _output) = Sink::new_idle();
        sink.append(rodio::buffer::SamplesBuffer::new(
            1,
            22050,
            vec![0.2f32; 22050],
        ));
        audio.emitters.push(Emitter {
            range: spatial::Range::from_min(500.),
            spec: Speaker {
                path: "fixture.wav".into(),
                origin: Vec3::ZERO,
                volume: 1.,
                radius: 500.,
                random: true,
                delay: (1., 1.),
                chance: 1.,
            },
            clip: Clip {
                samples: vec![0.2; 22050].into(),
                rate: 22050,
            },
            pan: Pan::new(),
            sink,
            remaining: 0.1,
            acoustics: acoustics::Controls::new(),
            obstruction: 0.,
        });
        audio.update_clocks(0.2, 0., Vec3::ZERO, 0., false, false);
        assert_eq!(audio.emitters[0].remaining, 0.1);
        assert!(!audio.emitters[0].sink.is_paused());
        audio.update_clocks(0.2, 0.05, Vec3::ZERO, 0., false, false);
        assert!((audio.emitters[0].remaining - 0.05).abs() < 1e-6);
        audio.update_clocks(0.2, 0.2, Vec3::ZERO, 0., true, false);
        assert!((audio.emitters[0].remaining - 0.05).abs() < 1e-6);
        assert!(audio.emitters[0].sink.is_paused());
        audio.update_clocks(0.2, 0.1, Vec3::ZERO, 0., false, false);
        assert_eq!(audio.emitters[0].remaining, 1.);
    }
    #[test]
    fn alternate_music_preserves_authored_loop_and_fade_settings() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let cues = music_cues("path sound/music/final\nnormal queen.mp3\n!normal loop\n!normal fadetime 1\nsuspense finale.mp3\n!suspense volume .7\n!suspense fadetime 2")?;
        assert!(cues["normal"].looping);
        assert!(!cues["suspense"].looping);
        assert_eq!(cues["suspense"].fade, 2.);
        assert_eq!(cues["suspense"].volume, 0.7);
        Ok(())
    }
    #[test]
    fn outgoing_music_obeys_crossfade_pause_mute_and_cleanup() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let mut audio = Audio::new(true, None);
        audio.settings = Settings::default();
        let (sink, _queue) = Sink::new_idle();
        sink.append(rodio::buffer::SamplesBuffer::new(
            1,
            22050,
            vec![0.2f32; 22050],
        ));
        audio.music = Some((
            sink,
            Music {
                restart: false,
                interrupt: false,
                path: String::new(),
                volume: 1.,
                fade: 1.,
                looping: true,
            },
        ));
        audio.fade_elapsed = 1.;
        audio.retire_music();
        audio.update(0.25, Vec3::ZERO, 0., false, false);
        assert!((audio.retiring[0].sink.volume() - 0.375).abs() < 0.001);
        audio.update(0.25, Vec3::ZERO, 0., true, false);
        assert_eq!(audio.retiring[0].elapsed, 0.25);
        assert!(audio.retiring[0].sink.is_paused());
        audio.settings.muted = true;
        audio.update(0.25, Vec3::ZERO, 0., false, false);
        assert_eq!(audio.retiring[0].sink.volume(), 0.);
        audio.update(0.25, Vec3::ZERO, 0., false, false);
        audio.update(0.25, Vec3::ZERO, 0., false, false);
        assert!(audio.retiring.is_empty());
    }
    #[test]
    fn dialogue_pauses_independently_and_leaves_music_gain_to_the_director() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let mut audio = Audio::new(true, None);
        audio.settings = Settings::default();
        let (voice, _voice_output) = Sink::new_idle();
        voice.append(rodio::buffer::SamplesBuffer::new(
            1,
            22050,
            vec![0.25f32; 22050],
        ));
        let (music, _music_output) = Sink::new_idle();
        music.append(rodio::buffer::SamplesBuffer::new(
            1,
            22050,
            vec![0.25f32; 22050],
        ));
        audio.dialogue.set(0, dialogue::STORY_CHANNEL, voice);
        audio.music = Some((
            music,
            Music {
                restart: false,
                interrupt: false,
                path: String::new(),
                volume: 1.,
                fade: 0.,
                looping: false,
            },
        ));
        audio.update(0.05, Vec3::ZERO, 0., false, true);
        assert!(audio.dialogue.story().unwrap().is_paused());
        assert!(!audio.music.as_ref().unwrap().0.is_paused());
        assert!((audio.music.as_ref().unwrap().0.volume() - 0.5).abs() < 0.001);
        audio.settings.muted = true;
        audio.update(0.05, Vec3::ZERO, 0., false, false);
        assert!(!audio.dialogue.story().unwrap().is_paused());
        assert_eq!(audio.dialogue.story().unwrap().volume(), 0.);
        audio.settings.muted = false;
        audio.update(0.05, Vec3::ZERO, 0., true, false);
        assert!(audio.dialogue.story().unwrap().is_paused());
        assert!(audio.music.as_ref().unwrap().0.is_paused());
        audio.stop_voice();
        audio.update(0.05, Vec3::ZERO, 0., false, false);
        assert!(audio.dialogue.story().is_none());
        assert!((audio.music.as_ref().unwrap().0.volume() - 0.5).abs() < 0.001);
    }
    #[test]
    fn parses_music_and_paths_with_spaces() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let m = music_spec("path sound/music\r\nnormal song.mp3\n!normal loop\n!normal volume .8\n!normal fadetime 5")?.unwrap();
        assert_eq!(m.path, "sound/music/song.mp3");
        assert!(m.looping);
        assert_eq!(m.volume, 0.8);
        let s = sound_specs("spawn TriggerSpeaker origin \"1 2 3\" spawnflags 1 sound \"sound/a b.wav\" // trailing\nspawn TriggerSpeaker origin \"0 0 0\" sound off.wav")?;
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].path, "sound/a b.wav");
        assert!(sound_specs("spawn RandomSpeaker origin \"NaN 0 0\" sound a.wav").is_err());
        assert!(words("\"unterminated").is_err());
        Ok(())
    }
    #[test]
    fn migrated_speaker_reuses_sound_manager_but_keeps_distinct_sources() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let make = |x| {
            sound_specs(&format!(
                "spawn TriggerSpeaker origin \"{x} 0 0\" spawnflags 1 sound sound/ambient.wav"
            ))
            .map(|mut s| s.remove(0))
        };
        let mut speakers = vec![make(0)?];
        add_map_speaker(&mut speakers, make(113)?, true);
        assert_eq!(speakers.len(), 1);
        add_map_speaker(&mut speakers, make(113)?, false);
        assert_eq!(speakers.len(), 2);
        add_map_speaker(&mut speakers, make(600)?, true);
        assert_eq!(speakers.len(), 3);
        add_map_speaker(&mut speakers, make(600)?, true);
        assert_eq!(speakers.len(), 3);
        Ok(())
    }
    #[test]
    fn settings_reject_nan_and_clamp() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let s = Settings::parse("music=NaN\neffects=4\nmuted=true");
        assert_eq!(s.music, 0.5);
        assert_eq!(s.effects, 1.);
        assert!(s.muted);
    }
    #[test]
    fn empty_speaker_reference_does_not_shift_key_value_pairs() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        assert_eq!(words("sound \"\" next 1")?, vec!["sound", "", "next", "1"]);
        assert!(sound_specs(
            "spawn TriggerSpeaker origin \"0 0 0\" spawnflags 1 sound \"\" _addtosoundmanager 0"
        )?
        .is_empty());
        Ok(())
    }
    #[test]
    fn sink_controls_silence_and_resume_without_resetting() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let (sink, mut output) = Sink::new_idle();
        sink.append(Pcm {
            clip: Clip {
                samples: Arc::from([0.25; 64]),
                rate: 22050,
            },
            index: 0,
            looping: true,
            pan: Pan::new(),
        });
        assert!(output.by_ref().take(4000).any(|s| s > 0.));
        sink.pause();
        output.by_ref().take(2000).for_each(drop);
        let paused = sink.get_pos();
        assert!(output.by_ref().take(4000).all(|s| s == 0.));
        assert_eq!(sink.get_pos(), paused);
        sink.set_volume(0.);
        sink.play();
        output.by_ref().take(2000).for_each(drop);
        assert!(output.by_ref().take(4000).all(|s| s == 0.));
        assert!(sink.get_pos() > paused);
        sink.set_volume(1.);
        output.by_ref().take(2000).for_each(drop);
        assert!(output.by_ref().take(4000).all(|s| s > 0.));
    }
    #[test]
    fn stock_toggled_and_triggered_speakers_bind_with_authored_ranges() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&assets.read("maps/pandemonium.bsp")?)?;
        let spec = level_spec(&mut assets, "pandemonium", &map)?;
        let counts = spec.toggled.iter().map(|(k, v)| (k.as_str(), v.len())).collect::<Vec<_>>();
        assert_eq!(counts, [("minecar", 6), ("t138", 1), ("t139", 1)]);
        assert!(spec.toggled.values().flatten().all(|s| s.radius == 10000.
            && s.path == "sound/world/machine/mine_lift3.wav" && !s.random));
        assert!(!spec.speakers.iter().any(|s| s.path.ends_with("mine_lift3.wav")),
            "start-off speakers must not join the always-on emitters");
        let mut audio = Audio::new(true, None);
        audio.sound_defaults = spatial::Defaults::parse(&String::from_utf8_lossy(&assets.read("global/sound0.txt")?))?;
        let mut interned = BTreeSet::new();
        audio.toggled = spec.toggled.iter().map(|(target, speakers)| (target.clone(), speakers.iter().map(|s| ToggledSpeaker {
            path: intern(&mut interned, &s.path), origin: s.origin, volume: s.volume, range: audio.speaker_range(s),
        }).collect())).collect();
        let mut loops = Vec::new();
        audio.toggled_loops(&[], &mut loops);
        assert!(loops.is_empty() && audio.toggled_mix.is_empty());
        audio.toggled_loops(&["minecar"], &mut loops);
        assert_eq!(loops.len(), 6);
        assert!(loops.iter().all(|c| c.clock.is_none() && c.id >= TOGGLED_LOOP_ID));
        assert!(audio.toggled_mix.values().all(|&(v, r)| v == 1. && r == spatial::Range::from_min(10000.)));
        let ids = loops.iter().map(|c| c.id).collect::<Vec<_>>();
        loops.clear();
        audio.toggled_loops(&["minecar"], &mut loops);
        assert_eq!(loops.iter().map(|c| c.id).collect::<Vec<_>>(), ids, "stable loop ids across frames");
        assert!(std::ptr::eq(intern(&mut interned, "sound/world/machine/mine_lift3.wav"), loops[0].path));
        assert_eq!(interned.len(), 1);

        let map = Bsp::parse(&assets.read("maps/fortress2.bsp")?)?;
        let spec = level_spec(&mut assets, "fortress2", &map)?;
        for target in GET_SMART_SPEAKERS {
            assert_eq!(spec.triggered.get(target).map(Vec::len), Some(1), "{target}");
        }
        // An entity without min_dist takes the sound record's 160.
        let bare = Speaker { path: "sound/x.wav".into(), origin: Vec3::ZERO, volume: 1., radius: 0., random: false, delay: (5., 15.), chance: 1. };
        assert_eq!(audio.speaker_range(&bare), spatial::Range::from_min(160.));
        Ok(())
    }
    #[test]
    fn panning_rotates_and_falls_off_with_distance() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let (l, r) = stereo_pan(vec3(0., -10., 0.), 0.);
        assert_eq!(l, 0.);
        assert_eq!(r, 1.);
        let range = spatial::Range::from_min(100.);
        assert_eq!(range.gain(10.), 1.);
        let (l, r) = stereo_pan(vec3(0., -10., 0.), std::f32::consts::PI);
        assert!(l > 0.99 && r < 0.01);
        assert_eq!(range.gain(500.), 0.2);
        assert_eq!(range.gain(1e6), 1. / 64.);
    }
    #[test]
    fn pcm_loops_and_preserves_stereo_pairing() {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let pan = Pan::new();
        pan.set(1., 0.5);
        let clip = Clip {
            samples: Arc::from([0.25, 0.5]),
            rate: 22050,
        };
        let mut p = Pcm {
            clip,
            index: 0,
            looping: true,
            pan,
        };
        assert_eq!(
            p.by_ref().take(6).collect::<Vec<_>>(),
            vec![0.25, 0.125, 0.5, 0.25, 0.25, 0.125]
        );
        p.looping = false;
        assert_eq!(p.count(), 2);
    }
    #[test]
    fn wav_decode_and_bounded_monitor() -> Result<()> {
        #[cfg(feature="native_timing")]
        let _music_serial=output::native_music_test_guard();
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut w = hound::WavWriter::new(
                &mut bytes,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: 22050,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )?;
            for s in [8192i16, -16384] {
                w.write_sample(s)?;
            }
            w.finalize()?;
        }
        let clip = decode_clip(bytes.into_inner())?;
        assert_eq!(clip.samples.len(), 2);
        assert!((clip.samples[0] - 0.25).abs() < 0.001);
        assert!(decode_clip(vec![0; 44]).is_err());
        let data = Arc::new(MonitorData::default());
        {
            let src = rodio::buffer::SamplesBuffer::new(2, 44100, vec![2f32, -2., 0.25]);
            let mut m = Monitor {
                source: src,
                data: data.clone(),
                block: Vec::new(),
                record: true,
            };
            assert_eq!(
                m.by_ref().take(4).collect::<Vec<_>>(),
                vec![acoustics::limit(2.), acoustics::limit(-2.), 0.25, 0.]
            );
        }
        assert_eq!(data.count.load(Ordering::Relaxed), 4);
        assert_eq!(data.samples.lock().unwrap().len(), 4);
        Ok(())
    }
}

#[cfg(all(test, feature = "native_timing"))]
#[path = "audio/binding_tests.rs"]
mod binding_tests;

#[cfg(test)]
mod offmain_tests;
