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
                    voice_paused,
                } => {
                    audio.prepare(assets, world, listener, submerged, dt);
                    audio.tick_director(assets, if paused { 0. } else { dt });
                    audio.update_clocks(dt, world_dt, listener, yaw, paused, voice_paused);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{output, Playback};
    use crate::collision::World;
    use std::io::{Cursor, Write};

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
        let mut archive = zip::ZipWriter::new(std::fs::File::create(root.join("test.pk3"))?);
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
