//! Ordered simulation audio requests, applied by the audio owner.
use super::{events, world, AcousticWorld, Audio, LoopCue};
use crate::{assets::Assets, combat::Feedback, interaction::Interactions};
use macroquad::prelude::Vec3;
use std::borrow::Cow;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum VoiceRequest {
    Play { path: String, offset_seconds: f32 },
    Stop,
}

pub(crate) enum AudioOp {
    Movement {
        step: Option<super::footstep::Step>,
        jumped: bool,
        landed: bool,
    },
    Water {
        dt: f32,
        before: u8,
        now: u8,
        speed: f32,
    },
    Effect {
        path: Cow<'static, str>,
        origin: Option<Vec3>,
    },
    Animation(events::Cue),
    CombatScore(f32),
    MusicScene { override_mood: bool, volume_ramp: bool, get_smart: bool },
    Speaker(&'static str),
    Voice(VoiceRequest),
    World {
        clocks: Vec<world::Clock>,
        mood: Option<&'static str>,
        loops: Vec<LoopCue>,
        /// Targetnames of toggled map speakers that are currently on.
        speakers: Vec<&'static str>,
    },
    Player {
        sanity: f32,
        swimming: bool,
        underwater: bool,
        drowning: bool,
    },
    Listen {
        listener: Vec3,
        submerged: bool,
        dt: f32,
        world_dt: f32,
        yaw: f32,
        paused: bool,
        pause_menu_audio: bool,
        voice_paused: bool,
    },
}

#[derive(Default)]
pub(crate) struct AudioStep {
    pub frame: u64,
    pub ops: Vec<AudioOp>,
    /// Walk-fallback stride, advanced on the simulation side so the floor is
    /// only traced on the tick a footstep actually falls due.
    pub(crate) feet: super::footstep::Stride,
}

const _: fn() = || {
    fn check<T: Send>() {}
    check::<AudioStep>();
};

impl AudioStep {
    pub fn effect(&mut self, path: impl Into<Cow<'static, str>>, origin: Option<Vec3>) {
        self.ops.push(AudioOp::Effect {
            path: path.into(),
            origin,
        });
    }

    pub fn interaction_sound(&mut self, interactions: &Interactions, path: String) {
        if interactions.beyond.is_some() {
            if let Some(i) = crate::beyond::SOUNDS.iter().position(|&cue| cue == path) {
                self.ops.push(AudioOp::Speaker(super::GET_SMART_SPEAKERS[i]));
                return;
            }
        }
        self.effect(path, None);
    }

    pub fn feedback(&mut self, feedback: Feedback) {
        for (path, origin) in feedback.cue_sounds {
            self.effect(path, Some(origin));
        }
        for path in feedback.sounds {
            self.effect(path, None);
        }
        for (path, origin) in feedback.spatial_sounds {
            self.effect(path, Some(origin));
        }
    }

    /// fgame's Actor pain handler adds 1/4 of positive damage to the Player
    /// attacker. The receiver's outcome decides pain, not whether it made a
    /// sound; summon damage and blocked hits score nothing.
    pub fn alice_inflicted_pain(
        &mut self,
        contact: &crate::combat::Contact,
        outcome: &crate::combat::HitOutcome,
    ) {
        let score = outcome.music_score(contact);
        if score > 0. {
            self.ops.push(AudioOp::CombatScore(score));
        }
    }

    pub fn world(&mut self, interactions: &Interactions, mut loops: Vec<LoopCue>) {
        let clocks = world::collect(interactions, &mut loops);
        let mood = interactions.levels.iter().find_map(|s| s.ctl.music_mood());
        self.ops.push(AudioOp::MusicScene {
            override_mood: interactions.scripted(),
            volume_ramp: interactions.levels.iter().any(|slot| {
                slot.reg.id == "funhouse" && slot.ctl.scene_id().is_some_and(|scene| scene != "Cat_Jack_Dialog")
            }),
            get_smart: interactions.beyond.as_ref().is_some_and(|b| b.state.puzzle_started),
        });
        let mut speakers = Vec::new();
        if let Some(p) = &interactions.pandemonium {
            p.speakers_on(&mut speakers);
        }
        self.ops.push(AudioOp::World {
            clocks,
            mood,
            loops,
            speakers,
        });
    }

    pub fn apply_at_barrier(
        &mut self,
        _barrier: &'static str,
        audio: &mut Audio,
        assets: &mut Assets,
        world: &impl AcousticWorld,
    ) {
        if self.ops.is_empty() {
            return;
        }
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        if super::proof::enabled() {
            println!(
                "AUDIO_STEP_BARRIER frame={} barrier={_barrier} ops={}",
                self.frame,
                self.ops.len()
            );
        }
        self.apply(audio, assets, world);
    }

    pub fn apply(&mut self, audio: &mut Audio, assets: &mut Assets, world: &impl AcousticWorld) {
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        let _lazy_profile = crate::collision::lazy_profile::enter(crate::collision::lazy_profile::Lane::Audio);
        for op in self.ops.drain(..) {
            match op {
                AudioOp::Movement { step, jumped, landed } => {
                    audio.movement(step, jumped, landed);
                }
                AudioOp::Water {
                    dt,
                    before,
                    now,
                    speed,
                } => audio.water(dt, before, now, speed),
                AudioOp::Effect {
                    path,
                    origin: Some(origin),
                } => audio.world_effect_at(&path, origin),
                AudioOp::Effect { path, origin: None } => audio.world_effect(&path),
                AudioOp::Animation(cue) => audio.animation(cue),
                AudioOp::CombatScore(score) => audio.director.score(score),
                AudioOp::MusicScene { override_mood, volume_ramp, get_smart } => {
                    audio.mood_override = override_mood;
                    audio.director.scene(volume_ramp);
                    if get_smart { audio.director.get_smart(); }
                }
                AudioOp::Speaker(target) => audio.trigger_speaker(target),
                AudioOp::Voice(VoiceRequest::Play {
                    path,
                    offset_seconds,
                }) => {
                    audio.speak_from(assets, &path, offset_seconds);
                }
                AudioOp::Voice(VoiceRequest::Stop) => audio.stop_voice(),
                AudioOp::World {
                    clocks,
                    mood,
                    loops,
                    speakers,
                } => audio.world(assets, clocks, mood, loops, &speakers),
                AudioOp::Player {
                    sanity,
                    swimming,
                    underwater,
                    drowning,
                } => {
                    audio.player_state(assets, sanity, swimming, underwater, drowning);
                }
                AudioOp::Listen {
                    listener,
                    submerged,
                    dt,
                    world_dt,
                    yaw,
                    paused,
                    pause_menu_audio,
                    voice_paused,
                } => {
                    audio.prepare(assets, world, listener, submerged, dt);
                    if pause_menu_audio {
                        audio.update_pause_menu(assets, dt, listener, yaw);
                    } else {
                        audio.tick_director(assets, if paused { 0. } else { dt });
                        audio.update_clocks(dt, world_dt, listener, yaw, paused, voice_paused);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{director::{Mood, Pair}, frontend, output, Music, Playback};
    use crate::collision::World;
    use crate::{powerups::Difficulty, save::{Slot, Store}, viewer::pause_menu_preview_pending};
    use rodio::buffer::SamplesBuffer;
    use std::io::{Cursor, Write};

    const PCM_RATE: u32 = 44_100;
    const BLOCK_FRAMES: usize = output::SAMPLES / 2;
    const PREVIEW_BLOCKS: usize = 25; // ~290 ms after setting the frozen-frame controls.

    fn music_fixture(block_mix: bool) -> (Audio, output::Mixer, Music, Vec<f32>) {
        let mut audio = Audio::new(true, None);
        audio.settings = super::super::Settings { music: 1., effects: 1., muted: false };
        audio.scene_presented();
        let (mixer, source) = output::mixer_for_test(block_mix);
        audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
        let cue = Music {
            path: "offset-fixture".into(), volume: 1., fade: 0.,
            looping: false, restart: false, interrupt: false,
        };
        // Every frame is nonzero and unique, with no rounding in the source gain.
        let samples = (0..(3 * PREVIEW_BLOCKS + 32) * BLOCK_FRAMES)
            .flat_map(|i| {
                let offset = 0.125 + i as f32 / 262_144.;
                [offset, -offset]
            })
            .collect();
        (audio, source, cue, samples)
    }

    fn render_blocks(mixer: &mut output::Mixer, pcm: &mut Vec<f32>, blocks: usize) {
        pcm.extend(mixer.take(blocks * output::SAMPLES));
    }

    fn silent_frames(pcm: &[f32]) -> usize {
        let (mut current, mut longest) = (0, 0);
        for frame in pcm.chunks_exact(2) {
            current = if frame.iter().all(|sample| sample.abs() < 1e-6) {
                current + 1
            } else {
                0
            };
            longest = longest.max(current);
        }
        longest
    }

    fn assert_gapless_offsets(pcm: &[f32], source: &[f32]) {
        assert!(pcm.len() <= source.len(), "fixture ended before the sequence");
        let gap = silent_frames(pcm);
        assert!(gap <= PCM_RATE as usize / 50, "gap exceeds 20 ms: {gap} frames");
        if let Some(i) = pcm.iter().zip(source).position(|(actual, expected)| actual != expected) {
            panic!("source offset broke at mixed frame {}, channel {}", i / 2, i % 2);
        }
    }

    struct PauseFixture(std::path::PathBuf);
    impl PauseFixture {
        fn mount(name: &str, entries: &[(&str, &[u8])]) -> anyhow::Result<(Self, Assets)> {
            let root = std::env::temp_dir().join(format!("lg-pause-{name}-{}", std::process::id()));
            std::fs::create_dir(&root)?;
            let fixture = Self(root);
            // Non-retail PK3s contribute save identity but are not mounted.
            let mut pack = zip::ZipWriter::new(std::fs::File::create(fixture.0.join("pak0.pk3"))?);
            pack.start_file("fixture.txt", zip::write::FileOptions::default())?;
            for &(path, bytes) in entries {
                pack.start_file(path, zip::write::FileOptions::default())?;
                pack.write_all(bytes)?;
            }
            pack.finish()?;
            let assets = Assets::open(&fixture.0)?;
            Ok((fixture, assets))
        }
    }
    impl Drop for PauseFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn listen(audio: &mut Audio, assets: &mut Assets, paused: bool, pause_menu_audio: bool) {
        let mut step = AudioStep::default();
        step.ops.push(AudioOp::Listen {
            listener: Vec3::ZERO, submerged: false, yaw: 0.,
            dt: 1. / 30., world_dt: 1. / 30.,
            paused, pause_menu_audio, voice_paused: paused,
        });
        step.apply(audio, assets, &World::fixture(&[]));
    }

    fn pause_page(audio: &mut Audio, assets: &mut Assets) {
        crate::menu::update_menu_audio(audio, assets, 1. / 30., Vec3::ZERO, 0., true, true);
    }

    #[test]
    fn level_music_pcm_keeps_its_offsets_across_pause_preview_menu_and_resume() -> anyhow::Result<()> {
        let (fixture, mut assets) = PauseFixture::mount("preview", &[])?;
        let store = Store::new(fixture.0.join("saves"), "pause-fixture".into());
        let blocked = fixture.0.join("blocked-saves");
        std::fs::write(&blocked, b"not a directory")?;
        let blocked = Store::new(blocked, "pause-fixture".into());
        let game = crate::save::tests::jlair2_game();
        let preview = crate::save_preview::Preview::fixture(macroquad::prelude::WHITE);
        for block_mix in [false, true] {
            for (keep_opening, keep_new_game) in [(true, true), (false, true), (true, false)] {
                let (mut audio, mut mixer, cue, samples) = music_fixture(block_mix);
                let sink = audio.playback.as_ref().unwrap().sink();
                sink.append(SamplesBuffer::new(2, PCM_RATE, samples.clone()));
                audio.music = Some((sink, cue));
                let mut pcm = Vec::new();
                listen(&mut audio, &mut assets, false, false);
                render_blocks(&mut mixer, &mut pcm, 3);
                // The old viewer used the generic pause path for this thumbnail frame.
                let opening = pause_menu_preview_pending(true, None, None);
                listen(&mut audio, &mut assets, true, keep_opening && opening);
                render_blocks(&mut mixer, &mut pcm, PREVIEW_BLOCKS);
                // A modal pause page, the chapter chooser, then return to the pause page.
                pause_page(&mut audio, &mut assets);
                render_blocks(&mut mixer, &mut pcm, 3);
                crate::menu::update_chapter_audio(&mut audio, &mut assets, 1. / 30., false, false, true);
                render_blocks(&mut mixer, &mut pcm, 3);
                pause_page(&mut audio, &mut assets);
                render_blocks(&mut mixer, &mut pcm, 3);
                // Exercise a writable Save with a real thumbnail and a Load rejected before scene release.
                let saving = pause_menu_preview_pending(false, Some(Slot::One), None);
                listen(&mut audio, &mut assets, true, saving);
                render_blocks(&mut mixer, &mut pcm, PREVIEW_BLOCKS);
                store.write_with_preview(Slot::One, &game, Some(&preview))?;
                assert!(store.read(Slot::One)?.preview.is_some());
                pause_page(&mut audio, &mut assets);
                render_blocks(&mut mixer, &mut pcm, 3);
                assert!(store.read(Slot::Two).is_err());
                pause_page(&mut audio, &mut assets);
                render_blocks(&mut mixer, &mut pcm, 3);
                // A confirmed New Game takes a clean preview even if its required autosave fails.
                let replacing = pause_menu_preview_pending(false, None, Some(Difficulty::Normal));
                let new_game_start = pcm.len();
                listen(&mut audio, &mut assets, true, keep_new_game && replacing);
                render_blocks(&mut mixer, &mut pcm, PREVIEW_BLOCKS);
                assert!(blocked.write_with_preview(Slot::Auto, &game, Some(&preview)).is_err());
                pause_page(&mut audio, &mut assets);
                render_blocks(&mut mixer, &mut pcm, 3);
                if keep_opening && keep_new_game {
                    // The score must already be continuous on return to the menu, before Resume.
                    assert_gapless_offsets(&pcm, &samples);
                } else if keep_opening {
                    // Isolate the older New Game route: everything up to confirmation still matches.
                    assert_gapless_offsets(&pcm[..new_game_start], &samples);
                    assert!(silent_frames(&pcm[new_game_start..]) > PCM_RATE as usize / 4);
                }
                listen(&mut audio, &mut assets, false, false);
                render_blocks(&mut mixer, &mut pcm, 3);
                if keep_opening && keep_new_game {
                    assert_gapless_offsets(&pcm, &samples);
                } else if !keep_opening {
                    // Negative control: the same path loses ~290 ms and stops the source clock.
                    assert!(silent_frames(&pcm) > PCM_RATE as usize / 4);
                    let resumed_sample = (3 + PREVIEW_BLOCKS + 2) * output::SAMPLES;
                    assert_ne!(pcm[resumed_sample], samples[resumed_sample]);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn non_looping_music_reaches_fallback_during_pause_without_advancing_the_director() -> anyhow::Result<()> {
        const FALLBACK: &str = "sound/music/pause-fallback.wav";
        let mut wav = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(&mut wav, hound::WavSpec {
            channels: 2, sample_rate: PCM_RATE, bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        })?;
        for _ in 0..4 * BLOCK_FRAMES {
            writer.write_sample(16_384i16)?;
            writer.write_sample(-16_384i16)?;
        }
        writer.finalize()?;
        let (_fixture, mut assets) = PauseFixture::mount("eof", &[(FALLBACK, wav.get_ref())])?;
        for block_mix in [false, true] {
            for path in 0..3 {
                let (mut audio, mut mixer, cue, samples) = music_fixture(block_mix);
                let initial = &samples[..(2 * BLOCK_FRAMES - 16) * 2];
                let sink = audio.playback.as_ref().unwrap().sink();
                sink.append(SamplesBuffer::new(2, PCM_RATE, initial.to_vec()));
                audio.music = Some((sink, cue.clone()));
                let pair = Pair { current: Mood::Suspense, fallback: Mood::Normal };
                audio.director.configure(pair);
                audio.applied_pair = Some(pair);
                audio.played_mood = Some(Mood::Suspense);
                audio.cues.insert("suspense".into(), cue.clone());
                audio.cues.insert("normal".into(), Music { path: FALLBACK.into(), looping: true, ..cue });
                listen(&mut audio, &mut assets, false, false);
                let mut pcm = Vec::new();
                render_blocks(&mut mixer, &mut pcm, 1);

                // These would change mood and gain on any positive gameplay director tick.
                audio.director.score(50.);
                audio.director.scene(true);
                let paused_tick = |audio: &mut Audio, assets: &mut Assets| {
                    match path {
                        0 => pause_page(audio, assets),
                        1 => listen(audio, assets, true, true),
                        _ => crate::menu::update_chapter_audio(audio, assets, 1. / 30., false, false, true),
                    }
                };
                paused_tick(&mut audio, &mut assets);
                render_blocks(&mut mixer, &mut pcm, 1);
                assert!(audio.music.as_ref().unwrap().0.empty());
                assert_eq!(audio.played_mood, Some(Mood::Suspense));

                // Neither generic focus pause nor a front-end menu services level EOF.
                for (in_game, focused) in [(true, false), (false, true)] {
                    crate::menu::update_menu_audio(&mut audio, &mut assets, 1. / 30., Vec3::ZERO, 0., in_game, focused);
                    assert_eq!(audio.played_mood, Some(Mood::Suspense));
                }
                paused_tick(&mut audio, &mut assets);
                assert_eq!(audio.played_mood, Some(Mood::Normal));
                assert_eq!(audio.music.as_ref().unwrap().1.path, FALLBACK);
                render_blocks(&mut mixer, &mut pcm, 1);
                assert_eq!(&pcm[..initial.len()], initial);
                assert!(silent_frames(&pcm) <= PCM_RATE as usize / 50);
                assert!(pcm[2 * output::SAMPLES..].chunks_exact(2).all(|frame| frame == [0.5, -0.5]));

                assert_eq!(audio.director.pair(), pair);
                assert_eq!(audio.director.gain(), 1.);
                let mut director = audio.director;
                assert_eq!(director.advance(1. / 30., false), Pair::ACTION, "combat score must remain pending");
            }
        }
        Ok(())
    }

    #[test]
    fn title_music_pcm_keeps_its_offsets_across_menu_pages_and_chapters() -> anyhow::Result<()> {
        let (_fixture, mut assets) = PauseFixture::mount("title", &[])?;
        for block_mix in [false, true] {
            let (mut audio, mut mixer, cue, samples) = music_fixture(block_mix);
            let sink = audio.playback.as_ref().unwrap().sink();
            let (source, held) = frontend::Held::new(SamplesBuffer::new(2, PCM_RATE, samples.clone()));
            sink.append(source);
            audio.frontend.start(sink, &cue, held, std::time::Instant::now());
            let mut pcm = Vec::new();
            for focused in [true, true, false, true] {
                crate::menu::update_menu_audio(&mut audio, &mut assets, 0., Vec3::ZERO, 0., false, focused);
                render_blocks(&mut mixer, &mut pcm, 3);
            }
            assert_gapless_offsets(&pcm, &samples);
            assert_eq!(audio.frontend.starts, 1);
        }
        Ok(())
    }

    #[test]
    fn actor_pain_scores_the_player_attacker_not_aggregate_feedback() {
        use crate::combat::{Contact, DamageKind, Hit, HitOutcome, Inflictor};
        let hit = Hit { id: 2, kind: DamageKind::Knife, damage: 60., knockback: Vec3::ZERO };
        let pain = HitOutcome::debit(100., 40., None);
        let mut step = AudioStep::default();
        step.feedback(Feedback { damage: 100., ..Default::default() });
        let alice = |h| Contact::from_alice(h, Inflictor::Body);
        step.alice_inflicted_pain(&alice(Hit { kind: DamageKind::DemonFire, ..hit }), &pain);
        step.alice_inflicted_pain(&alice(Hit { damage: f32::NAN, ..hit }), &pain);
        // An audible shield block and a refused hit are not pain.
        step.alice_inflicted_pain(&alice(hit), &HitOutcome::blocked(Some("sound/block.wav")));
        step.alice_inflicted_pain(&alice(hit), &HitOutcome::default());
        assert!(step.ops.is_empty());
        // Silent accepted pain scores exactly like audible pain.
        step.alice_inflicted_pain(&alice(hit), &pain);
        step.alice_inflicted_pain(&alice(hit), &HitOutcome::debit(100., 40., Some("sound/pain.wav")));
        assert!(matches!(step.ops.as_slice(), [AudioOp::CombatScore(15.), AudioOp::CombatScore(15.)]));
    }

    #[test]
    fn owned_get_smart_binds_start_gain_and_trigger_only_bsp_notes() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let map = crate::bsp::Bsp::parse(&assets.read("maps/fortress2.bsp")?)?;
        let spec = crate::audio::level_spec(&mut assets, "fortress2", &map)?;
        let script = assets.read("maps/fortress2.scr")?;
        let script = std::str::from_utf8(&script)?;
        let commands = script.lines().map(|line| line.split("//").next().unwrap().trim());
        assert_eq!(commands.clone().filter(|l| l.starts_with("musicvolume(")).collect::<Vec<_>>(),
            ["musicvolume( .3, 2 );"]);
        assert!(!commands.clone().any(|l| l.starts_with("restoremusicvolume(")));
        let (mut interactions, mut world, mut player) = crate::beyond::cinema_check::setup(
            &mut assets, &map, crate::beyond::cinema::Beat::Demonstration,
        )?;
        let mut audio = Audio::new(true, None);
        let (mixer, _source) = output::mixer();
        audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
        audio.triggered = spec.triggered;
        let mut step = AudioStep::default();
        step.world(&interactions, Vec::new());
        step.apply(&mut audio, &mut assets, &world);
        audio.director.advance(1., true);
        assert_eq!(audio.director.gain(), 0.65);
        let mut story = crate::story::Story::load(&mut assets, "fortress2");
        assert!(interactions.skip_cinematic(&map, &mut world, &mut player, &mut story)?);
        step.world(&interactions, Vec::new());
        for path in crate::beyond::SOUNDS { step.interaction_sound(&interactions, path.into()); }
        step.apply(&mut audio, &mut assets, &world);
        audio.director.advance(1., false);
        assert!((audio.director.gain() - 0.3).abs() < 1e-6);
        assert_eq!(audio.pending.len(), 3);
        for (i, pending) in audio.pending.iter().enumerate() {
            let target = super::super::GET_SMART_SPEAKERS[i];
            assert!(commands.clone().any(|line| line == format!("trigger( \"${target}\" );")));
            assert_eq!(pending.path, crate::beyond::SOUNDS[i]);
            assert_eq!(pending.origin, Some(Vec3::new(2560., 896. - 64. * i as f32, 128.)));
            assert_eq!(pending.distance.min, 10000.);
        }
        audio.release_level();
        audio.trigger_speaker("gs_sound3a");
        assert!(audio.pending.is_empty());
        Ok(())
    }

    #[test]
    fn ordered_step_matches_direct_calls_at_admission_and_mix() -> anyhow::Result<()> {
        const CUE: &str = "sound/test/step.wav";
        const DT: f32 = 1. / 30.;

        let mut wav = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(
            &mut wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 44_100,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for sample in 0..4096 {
            writer.write_sample(((sample % 64) * 400 - 12_800) as i16)?;
        }
        writer.finalize()?;

        let root = std::env::temp_dir().join(format!("lg-audio-step-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let mut archive = zip::ZipWriter::new(std::fs::File::create(root.join("pak0.pk3"))?);
        archive.start_file(CUE, zip::write::FileOptions::default())?;
        archive.write_all(wav.get_ref())?;
        archive.finish()?;
        let mut assets = Assets::open(&root)?;

        let create = || {
            let mut audio = Audio::new(true, None);
            let (controls, mixer) = output::mixer();
            audio.playback = Some(Playback {
                _stream: None,
                mixer: controls,
                _worker: None,
            });
            audio.settings = Default::default();
            audio.scene_presented();
            (audio, mixer)
        };
        let (mut direct, mut direct_mix) = create();
        let (mut replay, mut replay_mix) = create();
        let world = World::fixture(&[]);
        let mut step = AudioStep::default();

        direct.speak_from(&mut assets, CUE, 0.);
        step.ops.push(AudioOp::Voice(VoiceRequest::Play {
            path: CUE.into(),
            offset_seconds: 0.,
        }));
        for i in 0..130 {
            // Repeated paths and origins exercise FIFO admission across a barrier.
            let origin = Vec3::Y * (i % 8) as f32;
            direct.world_effect_at(CUE, origin);
            step.effect(CUE, Some(origin));
            if i == 64 {
                step.apply_at_barrier("test-prefix", &mut replay, &mut assets, &world);
                assert!(step.ops.is_empty());
                assert_eq!(replay.pending.len(), 65);
            }
        }

        let loops = || {
            (0..33)
                .map(|id| LoopCue {
                    clock: Some(id as f32 / 31.),
                    id,
                    path: CUE,
                    origin: Vec3::X * id as f32,
                })
                .collect()
        };
        direct.world(&mut assets, Vec::new(), None, loops(), &[]);
        step.ops.push(AudioOp::World {
            clocks: Vec::new(),
            mood: None,
            loops: loops(),
            speakers: Vec::new(),
        });
        direct.stop_voice();
        step.ops.push(AudioOp::Voice(VoiceRequest::Stop));
        step.apply(&mut replay, &mut assets, &world);
        assert!(step.ops.is_empty());
        assert_eq!(replay.pending.len(), 128);
        assert_eq!(direct.pending.len(), replay.pending.len());
        for (a, b) in direct.pending.iter().zip(&replay.pending) {
            assert_eq!(
                (&a.path, a.origin, a.volume.to_bits()),
                (&b.path, b.origin, b.volume.to_bits())
            );
        }
        assert_eq!(replay.loops.len(), 32);
        assert!(direct.loops.keys().eq(replay.loops.keys()));
        assert!(replay.dialogue.story().is_none());

        for _ in 0..3 {
            direct.prepare(&mut assets, &world, Vec3::ZERO, false, DT);
            direct.update_clocks(DT, DT, Vec3::ZERO, 0., false, false);
            step.ops.push(AudioOp::Listen {
                listener: Vec3::ZERO,
                submerged: false,
                dt: DT,
                world_dt: DT,
                yaw: 0.,
                paused: false,
                pause_menu_audio: false,
                voice_paused: false,
            });
            step.apply(&mut replay, &mut assets, &world);
            assert_eq!(direct.resolved, replay.resolved);
            assert_eq!(direct.effects.len(), replay.effects.len());
            let mut audible = false;
            for _ in 0..2940 {
                let sample = direct_mix.next().unwrap();
                audible |= sample != 0.;
                assert_eq!(sample.to_bits(), replay_mix.next().unwrap().to_bits());
            }
            assert!(audible);
        }
        assert_eq!(replay.resolved, 128);
        assert!(step.ops.is_empty());

        drop(assets);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
