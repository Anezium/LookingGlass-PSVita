//! The laboratory shares a fixed PCM budget between story dialogue and effects.
//! Only loading changes. Every clip still has its ordinary fallback at play time.
use super::{BTreeMap, Clip, LevelWeapons, NamedCues, NamedPrefetch, PICKUP_EFFECTS};

pub(super) const STORY_ROOM: usize = 1280 * 1024;
pub(super) const CUE_LIMIT: usize = super::PREFETCH_BYTES - 1792 * 1024;
const EXTRA: &[&str] = &[
    "sound/character/phantasmagoria/alert1.wav",
    "sound/character/phantasmagoria/fly.wav",
    "sound/character/nightmare_spider/web_spinning_start.wav",
    "sound/character/nightmare_spider/web_spinning_middle.wav",
    "sound/character/nightmare_spider/pain_strong.wav",
    "sound/character/nightmare_spider/pain_shakeoff.wav",
    "sound/character/nightmare_spider/death_stagger.wav",
    "sound/ui/controls_c.wav",
];

pub(super) fn active(name: &str) -> bool {
    if name != "hatter1" { return false; }
    #[cfg(feature = "vita_renderer")]
    {
        let c = crate::render::vita_renderer::config();
        c.audio_lab_prefetch && c.audio_voice_prefetch && c.audio_cue_prefetch && c.audio_named_prefetch
    }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}

/// The four sizes of Meta-Essence can share their pickup and idle samples.
/// Keep paths and playback cursors distinct, including on replacement assets.
pub(super) fn reuse_pickup(
    cache: &BTreeMap<String, Option<Clip>>,
    path: &str,
    clip: &mut Clip,
) -> bool {
    if !PICKUP_EFFECTS.contains(&path) { return false; }
    for &other in PICKUP_EFFECTS {
        let Some(Some(old)) = cache.get(other) else { continue };
        if old.rate == clip.rate && old.samples.len() == clip.samples.len()
            && old.samples.iter().zip(clip.samples.iter()).all(|(a, b)| a.to_bits() == b.to_bits())
        {
            clip.samples = old.samples.clone();
            return true;
        }
    }
    false
}

pub(super) fn select(named: &mut NamedPrefetch, kit: LevelWeapons) {
    named.laboratory = true;
    if kit.jacks {
        named.cues[3] = NamedCues { paths: super::JACKS_COMBAT, limit: 378_580 };
    }
    named.cues[super::LAB_EFFECTS] = NamedCues { paths: EXTRA, limit: 937_084 };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[cfg(feature = "vita_renderer")]
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA and stock audio assets"]
    fn laboratory_and_arena_use_the_shared_level_budget_on_transition() -> anyhow::Result<()> {
        use super::super::{Assets, Audio, Bsp, CACHE_SAMPLES, GEAR_COMBAT_CUES, GEAR_CUES,
            ICEWAND_CUES, JACKS_COMBAT, Playback, RUNTIME_RESERVE, decode_clip, output};
        let root = std::path::PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?);
        let mut assets = Assets::open(&root)?;
        crate::render::vita_renderer::with_config(|c| {
            c.audio_lab_prefetch = true;
            c.audio_gear_prefetch = true;
            c.audio_voice_prefetch = true;
            c.audio_cue_prefetch = true;
            c.audio_named_prefetch = true;
            c.audio_level_cues_extra = true;
            c.audio_player_prefetch = true;
            c.voice_wav_cap_1_25 = true;
            c.wav_direct_decode = true;
            c.load_audio_summary_only = true;
        }, || {
            let kit = LevelWeapons { knife: true, jacks: true, icewand: true };
            let mut audio = Audio::new(true, None);
            let (mixer, _source) = output::mixer();
            audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
            // Return to the lab to also exercise the retained global player cache.
            for name in ["hatter1", "hatter2", "hatter1"] {
                let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
                audio.load_for_inventory(&mut assets, name, &map, kit);
                audio.reload_story_voices(&mut assets, name);
                let mut expected = JACKS_COMBAT.to_vec();
                if name == "hatter1" {
                    assert_eq!(audio.cache_limit, CACHE_SAMPLES - STORY_ROOM / 4);
                    assert_eq!(audio.story_voices.len(), 21);
                    assert!(audio.story_voices.keys().any(|k| k.ends_with("/gry002.wav")));
                    expected.extend_from_slice(EXTRA);
                } else {
                    assert_eq!(audio.cache_limit, CACHE_SAMPLES);
                    assert!(!audio.story_voices.keys().any(|k| k.ends_with("/gry002.wav")));
                    expected.extend_from_slice(GEAR_COMBAT_CUES);
                    expected.extend_from_slice(GEAR_CUES);
                    expected.extend_from_slice(ICEWAND_CUES);
                }
                assert!(audio.cache_samples + RUNTIME_RESERVE <= audio.cache_limit);
                for path in expected {
                    let actual = audio.world_clips.get(path).or_else(|| audio.player_cache.get(path))
                        .unwrap_or_else(|| panic!("{name} did not preload {path}"));
                    let stock = decode_clip(assets.read(path)?)?;
                    assert_eq!(stock.rate, actual.rate, "{path}");
                    assert_eq!(stock.samples.len(), actual.samples.len(), "{path}");
                    assert!(stock.samples.iter().zip(actual.samples.iter())
                        .all(|(x, y)| x.to_bits() == y.to_bits()), "{path}");
                }
            }
            Ok(())
        })
    }

    #[test]
    fn only_complete_matching_pickups_share_storage() {
        let a = Clip { samples: Arc::from([0., 0.125]), rate: 22_050 };
        let cache = BTreeMap::from([(PICKUP_EFFECTS[0].to_owned(), Some(a.clone()))]);
        let mut b = Clip { samples: Arc::from([0., 0.125]), rate: 22_050 };
        assert!(!Arc::ptr_eq(&a.samples, &b.samples));
        assert!(!reuse_pickup(&cache, EXTRA[0], &mut b));
        b.rate = 44_100;
        assert!(!reuse_pickup(&cache, PICKUP_EFFECTS[2], &mut b));
        b.rate = a.rate;
        b.samples = Arc::from([-0., 0.125]);
        assert!(!reuse_pickup(&cache, PICKUP_EFFECTS[2], &mut b));
        b.samples = Arc::from([0.]);
        assert!(!reuse_pickup(&cache, PICKUP_EFFECTS[2], &mut b));
        b.samples = Arc::from([0., 0.125]);
        assert!(reuse_pickup(&cache, PICKUP_EFFECTS[2], &mut b));
        assert!(Arc::ptr_eq(&a.samples, &b.samples));
    }

    #[test]
    fn conditional_impact_and_runtime_headroom_survive_a_tight_budget() {
        let mut named = NamedPrefetch::default();
        select(&mut named, LevelWeapons::default());
        assert!(named.cues[3].paths.is_empty());
        let mut cache = BTreeMap::new();
        let mut charged = super::super::CACHE_SAMPLES - super::super::RUNTIME_RESERVE - 937_084 / 4 + 1;
        named.finish("hatter1", &Default::default(), &mut cache, &mut charged, |_| {
            panic!("insufficient room for the group")
        });
        assert!(cache.is_empty());
        let mut named = NamedPrefetch::default();
        select(&mut named, LevelWeapons { jacks: true, ..Default::default() });
        assert_eq!(named.cues[3].paths, super::super::JACKS_COMBAT);
    }
}
