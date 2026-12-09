//! The front-end soundtrack. Retail switches the soundtrack to `sound/music/intro.mus` whenever
//! the client is not in an active game (`alice.exe` `0x40b337`, `0x40b38b`, `0x44d83f`: start
//! `intro` unless the connection state is 8, `CA_ACTIVE`). The soundtrack only changes when its
//! name changes, so moving between menu pages never restarts it.
//!
//! The track has its own slot, outside the level music, the director and `retiring`: the menu
//! loop pauses level audio every frame (`update(.., paused = true, ..)`), and this track must keep
//! playing through it. `alice.mp3` is a Deflate member of `pak2.pk3` (8,947,840 bytes inflated).
//! [`open_track`] streams it through a bounded member reader (about 96 KiB of buffers plus the
//! inflater state) instead of holding the inflated file, so the title screen and the post-game
//! credits (which run on top of a resident qlair) pay about 0.14 MiB rather than 8.53 MiB.
//! [`FrontEnd::stop`] drops the sink and waits up to a deadline for the mixer to release the
//! decoder, its reader and the pack descriptor. Callers stop the track before level loads and films.
use super::{sink::Sink, Music};
use crate::assets::{Assets, MemberStream};
use anyhow::{Context, Result};
use rodio::{Decoder, Source};
use std::{
    io::{self, Read, Seek, SeekFrom},
    num::{NonZeroU16, NonZeroU32},
    sync::{atomic::{AtomicBool, Ordering::Relaxed}, Arc, Weak},
    time::{Duration, Instant},
};

pub(super) const SOUNDTRACK: &str = "sound/music/intro.mus";
/// The mood `0x429600` loads; intro.mus defines only `normal`.
pub(super) const MOOD: &str = "normal";
/// Upper bound on the wait for the mixer to drop a stopped track. The mixer polls its sink
/// controls once per block and the music decoder thread drops a closed stream within one pass,
/// so the release normally takes a few milliseconds.
pub(super) const RELEASE_WAIT: Duration = Duration::from_millis(500);
const RETRY_DELAY: Duration = Duration::from_secs(1);

/// Shared by the decoder wrapper and playback owner. The owner keeps only a weak reference
/// so it can also tell when the decoder and reader have been dropped.
pub(super) struct TrackLifetime {
    failed: Option<Arc<AtomicBool>>,
}
impl TrackLifetime {
    fn failed(&self) -> bool {
        self.failed.as_ref().is_some_and(|flag| flag.load(Relaxed))
    }
}

pub(super) struct Held<S> {
    inner: S,
    channels: NonZeroU16,
    sample_rate: NonZeroU32,
    // Drop the decoder and its reader before the token.
    token: Arc<TrackLifetime>,
}
impl<S: Source> Held<S>
where
    S::Item: rodio::Sample,
{
    #[cfg(test)]
    pub(super) fn new(inner: S) -> (Self, Weak<TrackLifetime>) {
        Self::with_status(inner, None).unwrap()
    }
    fn with_status(inner: S, failed: Option<Arc<AtomicBool>>) -> Result<(Self, Weak<TrackLifetime>)> {
        // A looped decoder can discard its format when it cannot rewind after an error.
        // The legacy mixer still queries the format once more when it sees end of input.
        let channels = NonZeroU16::new(inner.channels()).context("Track has no audio channels")?;
        let sample_rate = NonZeroU32::new(inner.sample_rate()).context("Track has no sample rate")?;
        let token = Arc::new(TrackLifetime { failed });
        let weak = Arc::downgrade(&token);
        Ok((Self { inner, channels, sample_rate, token }, weak))
    }
}
impl<S: Iterator> Iterator for Held<S> {
    type Item = S::Item;
    fn next(&mut self) -> Option<S::Item> {
        if self.token.failed() {
            return None;
        }
        let sample = self.inner.next();
        // Rodio may treat an I/O error as EOF or substitute a silent sample. Neither
        // is a clean loop wrap. Suppress the result of the call that saw the error.
        if self.token.failed() { None } else { sample }
    }
}
impl<S: Source> Source for Held<S>
where
    S::Item: rodio::Sample,
{
    fn current_frame_len(&self) -> Option<usize> {
        self.inner.current_frame_len()
    }
    fn channels(&self) -> u16 {
        self.channels.get()
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate.get()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
}

/// Rodio's WAV probe unconditionally restores its bookmark, even after a read error.
/// A member seek is only a logical cursor change. Acknowledge that one restore if the
/// member is poisoned, without clearing the error or allowing any more bytes to be read.
/// Other seeks, including the MP3 decoder's loop rewind, still see the terminal error.
struct DecoderInput {
    stream: MemberStream,
    bookmark: Option<u64>,
}

impl Read for DecoderInput {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.stream.read(output)
    }
}

impl Seek for DecoderInput {
    fn stream_position(&mut self) -> io::Result<u64> {
        let pos = self.stream.stream_position()?;
        self.bookmark = Some(pos);
        Ok(pos)
    }

    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let bookmark = self.bookmark.take();
        match (self.stream.seek(from), from) {
            (Err(_), SeekFrom::Start(pos)) if bookmark == Some(pos) => Ok(pos),
            (result, _) => result,
        }
    }
}

/// The soundtrack's decoder, ready for a music sink.
pub(super) struct Opened {
    pub cue: Music,
    pub source: Box<dyn Source<Item = i16> + Send>,
    pub held: Weak<TrackLifetime>,
    pub failed: Arc<AtomicBool>,
    /// Inflated length of the track.
    pub size: u64,
    /// What the reader holds instead of the inflated file.
    pub buffers: usize,
    pub codec: crate::assets::Codec,
    #[cfg(test)]
    pub stats: Arc<crate::assets::StreamStats>,
}

/// Opens the `.mus` row's track as a streamed decoder. Nothing here holds the inflated MP3.
pub(super) fn open_track(assets: &mut Assets) -> Result<Opened> {
    let text = assets.read(SOUNDTRACK)?;
    let cues = super::music_cues(&String::from_utf8_lossy(&text))?;
    let cue = cues.get(MOOD).context("intro.mus has no normal mood")?.clone();
    let stream = assets.open_member_stream(&cue.path)?;
    let (size, buffers, codec) = (stream.size(), stream.buffer_bytes(), stream.codec());
    #[cfg(test)]
    let stats = stream.stats();
    let failed = stream.error_status();
    let input = DecoderInput { stream, bookmark: None };
    let (source, held): (Box<dyn Source<Item = i16> + Send>, _) = if cue.looping {
        let decoder = Decoder::new_looped(input).with_context(|| format!("Decoding {}", cue.path))?;
        let (source, held) = Held::with_status(decoder, Some(failed.clone()))?;
        (Box::new(source), held)
    } else {
        let decoder = Decoder::new(input).with_context(|| format!("Decoding {}", cue.path))?;
        let (source, held) = Held::with_status(decoder, Some(failed.clone()))?;
        (Box::new(source), held)
    };
    anyhow::ensure!(!failed.load(Relaxed), "Stream failed while decoding {}", cue.path);
    Ok(Opened {
        cue, source, held, failed, size, buffers, codec,
        #[cfg(test)]
        stats,
    })
}

struct Track {
    sink: Sink,
    volume: f32,
    fade: f32,
    started: Instant,
    held: Weak<TrackLifetime>,
}

/// What [`FrontEnd::stop`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stopped {
    /// The decoder and its buffer were dropped before `stop` returned.
    pub released: bool,
    pub waited: Duration,
}

/// The requested cue is always SOUNDTRACK / MOOD. Keep its failure flag even after the
/// mixer drops the source, so a failed stream is distinguishable from ordinary EOF.
#[derive(Default)]
enum Request {
    #[default]
    Stopped,
    RetryAt(Instant),
    Started(Arc<AtomicBool>),
}

#[derive(Default)]
pub(super) struct FrontEnd {
    request: Request,
    track: Option<Track>,
    /// The handle of a stopped track whose release timed out. The mixer may still hold its
    /// decoder and buffer, so the next [`FrontEnd::stop`] waits on it again and no new track
    /// starts until it is gone.
    unreleased: Option<Weak<TrackLifetime>>,
    /// Tracks started since creation; only a start that found no live track counts.
    pub(super) starts: u32,
}
impl FrontEnd {
    pub(super) fn request(&mut self, now: Instant) {
        if matches!(self.request, Request::Stopped) {
            self.request = Request::RetryAt(now);
        }
    }

    pub(super) fn retry_due(&mut self, now: Instant) -> bool {
        match &self.request {
            Request::Started(failed) if failed.load(Relaxed) => {
                self.request = Request::RetryAt(now + RETRY_DELAY);
            }
            Request::RetryAt(deadline) if now >= *deadline => {
                return !self.playing() && !self.release_pending();
            }
            _ => {}
        }
        false
    }

    pub(super) fn attempted(&mut self, status: Option<Arc<AtomicBool>>, now: Instant) {
        self.request = match status {
            Some(failed) => Request::Started(failed),
            None => Request::RetryAt(now + RETRY_DELAY),
        };
    }

    pub(super) fn playing(&self) -> bool {
        self.track.as_ref().and_then(|track| track.held.upgrade()).is_some_and(|life| !life.failed())
    }
    /// A stopped or failed track whose decoder is still held by the mixer or worker.
    pub(super) fn release_pending(&self) -> bool {
        self.unreleased.as_ref().is_some_and(|held| held.strong_count() > 0)
            || self.track.as_ref().and_then(|track| track.held.upgrade()).is_some_and(|life| life.failed())
    }
    /// Starts `sink` as the front-end track unless one is already live. The cue is the `.mus`
    /// row: its `volume` (0.6) and `fadetime` (5 s) apply; the music setting is the caller's.
    /// A start while an earlier buffer is still resident is refused, so two copies never coexist.
    pub(super) fn start(&mut self, sink: Sink, cue: &Music, held: Weak<TrackLifetime>, now: Instant) -> bool {
        if self.playing() || self.release_pending() {
            return false;
        }
        self.unreleased = None;
        sink.set_volume(0.);
        sink.play();
        self.track = Some(Track { sink, volume: cue.volume, fade: cue.fade, started: now, held });
        self.starts += 1;
        true
    }
    /// The cue gain at `now`: `volume × fade-in`, before the music setting and mute.
    pub(super) fn gain(&self, now: Instant) -> Option<f32> {
        self.track.as_ref().filter(|_| self.playing())
            .map(|t| t.volume * fade_in(t.fade, now.saturating_duration_since(t.started)))
    }
    /// Applies `scale × gain` and keeps the track playing whatever the menu's pause state.
    pub(super) fn update(&self, scale: f32, now: Instant) {
        if let (Some(track), Some(gain)) = (&self.track, self.gain(now)) {
            track.sink.set_volume(scale * gain);
            track.sink.play();
        }
    }
    /// Interrupt semantics: no fade and no retirement. The sink is stopped and dropped at once,
    /// then this waits up to `wait` for the mixer to drop the decoder and its buffer. When the
    /// wait times out, `released` is false and stays false on subsequent calls until the mixer
    /// or music worker drains and drops the decoder. `None` when there is no track or pending release.
    pub(super) fn stop(&mut self, wait: Duration) -> Option<Stopped> {
        self.request = Request::Stopped;
        let held = match self.track.take() {
            Some(Track { sink, held, .. }) => {
                sink.stop();
                drop(sink);
                held
            }
            None => self.unreleased.take()?,
        };
        let start = Instant::now();
        while held.strong_count() > 0 && start.elapsed() < wait {
            std::thread::sleep(Duration::from_millis(1));
        }
        let released = held.strong_count() == 0;
        if !released {
            self.unreleased = Some(held);
        }
        Some(Stopped { released, waited: start.elapsed() })
    }
}

fn fade_in(fade: f32, elapsed: Duration) -> f32 {
    if fade > 0. {
        (elapsed.as_secs_f32() / fade).min(1.)
    } else {
        1.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn intro_cue() -> Music {
        super::super::music_cues(
            "path sound/music/final\nnormal alice.mp3\n!normal loop\n!normal fadetime 5\n!normal volume .6\n",
        )
        .unwrap()
        .remove(MOOD)
        .unwrap()
    }

    /// A stand-in for the mixer: pulls the sink's output on its own thread, as the device
    /// callback does, until told to stop.
    fn mixer(mut output: super::super::sink::Output) -> (Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let run = Arc::new(AtomicBool::new(true));
        let flag = run.clone();
        let worker = std::thread::spawn(move || {
            while flag.load(Ordering::Relaxed) {
                for _ in 0..64 {
                    std::hint::black_box(output.next());
                }
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        (run, worker)
    }

    fn looped_track() -> (Held<rodio::source::Repeat<rodio::buffer::SamplesBuffer<f32>>>, Weak<TrackLifetime>) {
        Held::new(rodio::buffer::SamplesBuffer::new(2, 44100, vec![0.1f32; 4096]).repeat_infinite())
    }

    #[test]
    fn intro_cue_is_the_retail_row() {
        let cue = intro_cue();
        assert_eq!(cue.path, "sound/music/final/alice.mp3");
        assert!(cue.looping && !cue.restart && !cue.interrupt);
        assert!((cue.volume - 0.6).abs() < 1e-6);
        assert!((cue.fade - 5.).abs() < 1e-6);
    }

    #[test]
    fn fade_in_reaches_the_cue_volume_after_five_seconds() {
        let cue = intro_cue();
        let mut front = FrontEnd::default();
        let (sink, _output) = Sink::new_idle();
        let (_source, held) = looped_track();
        let t0 = Instant::now();
        assert!(front.start(sink, &cue, held, t0));
        assert_eq!(front.gain(t0), Some(0.));
        let half = front.gain(t0 + Duration::from_millis(2500)).unwrap();
        assert!((half - 0.3).abs() < 1e-3, "{half}");
        assert!((front.gain(t0 + Duration::from_secs(5)).unwrap() - 0.6).abs() < 1e-6);
        assert!((front.gain(t0 + Duration::from_secs(60)).unwrap() - 0.6).abs() < 1e-6);
    }

    #[test]
    fn a_second_start_never_restarts_the_live_track() {
        let cue = intro_cue();
        let mut front = FrontEnd::default();
        let (sink, _output) = Sink::new_idle();
        let (_source, held) = looped_track();
        let t0 = Instant::now();
        assert!(front.start(sink, &cue, held, t0));
        // Main, Settings, Load/Save, Quit and Credits: every page change asks again.
        for _ in 0..5 {
            let (again, _o) = Sink::new_idle();
            let (_s, h) = looped_track();
            assert!(!front.start(again, &cue, h, t0 + Duration::from_secs(3)));
        }
        assert_eq!(front.starts, 1);
        // The fade keeps its original clock: no restart from silence.
        assert!((front.gain(t0 + Duration::from_secs(5)).unwrap() - 0.6).abs() < 1e-6);
    }

    #[test]
    fn stop_drops_the_sink_and_waits_until_the_mixer_frees_the_buffer() {
        let cue = intro_cue();
        let mut front = FrontEnd::default();
        let (sink, output) = Sink::new_idle();
        let (source, held) = looped_track();
        let probe = held.clone();
        sink.append(source);
        let (run, worker) = mixer(output);
        assert!(front.start(sink, &cue, held, Instant::now()));
        // The mixer owns the decoder now; the track holds only a weak handle to it.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(probe.strong_count(), 1);
        let stopped = front.stop(RELEASE_WAIT).expect("a live track");
        // The buffer is gone by the time `stop` returns, before any load can begin.
        assert!(stopped.released, "{stopped:?}");
        assert_eq!(probe.strong_count(), 0);
        assert!(!front.playing());
        assert_eq!(front.stop(RELEASE_WAIT), None, "a second stop has nothing to do");
        run.store(false, Ordering::Relaxed);
        worker.join().unwrap();
    }

    /// An `Audio` with no device, holding a live front-end track that a stand-in mixer plays.
    fn audio_with_track() -> (super::super::Audio, Weak<TrackLifetime>, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let mut audio = super::super::Audio::new(true, None);
        let (sink, output) = Sink::new_idle();
        let (source, held) = looped_track();
        let probe = held.clone();
        sink.append(source);
        let (run, worker) = mixer(output);
        assert!(audio.frontend.start(sink, &intro_cue(), held, Instant::now()));
        std::thread::sleep(Duration::from_millis(20));
        (audio, probe, run, worker)
    }
    fn menu_frame(audio: &mut super::super::Audio) {
        audio.update(0., macroquad::prelude::Vec3::ZERO, 0., true, true);
    }

    #[test]
    fn the_level_load_boundary_frees_the_track_before_returning() {
        let (mut audio, probe, run, worker) = audio_with_track();
        menu_frame(&mut audio);
        assert!(audio.frontend.playing() && probe.strong_count() == 1);
        // `release_level` opens every level build (`Audio::load`, `release_scene`).
        audio.release_level();
        assert_eq!(probe.strong_count(), 0, "the track and its reader are gone before the loader runs");
        assert!(!audio.frontend.playing() && audio.retiring.is_empty() && audio.music.is_none());
        run.store(false, Ordering::Relaxed);
        worker.join().unwrap();
    }

    #[test]
    fn a_film_or_menu_exit_stops_with_interrupt_semantics() {
        let (mut audio, probe, run, worker) = audio_with_track();
        audio.stop_frontend_music();
        assert_eq!(probe.strong_count(), 0);
        assert!(audio.retiring.is_empty(), "nothing fades: the track is not retired");
        run.store(false, Ordering::Relaxed);
        worker.join().unwrap();
    }

    #[test]
    fn menu_frames_keep_one_track_and_the_pause_menu_starts_none() {
        let (mut audio, probe, run, worker) = audio_with_track();
        // Front-end page changes: menu frames with level audio paused, no new start, no stop.
        for _ in 0..10 {
            menu_frame(&mut audio);
        }
        assert_eq!(audio.frontend.starts, 1);
        assert!(audio.frontend.playing() && probe.strong_count() == 1);
        run.store(false, Ordering::Relaxed);
        worker.join().unwrap();
        // The in-game pause menu: frames with nothing that starts the track.
        let mut paused = super::super::Audio::new(true, None);
        for _ in 0..10 {
            menu_frame(&mut paused);
        }
        assert!(!paused.frontend.playing());
        assert_eq!(paused.frontend.starts, 0);
        // Without an output device a start request does nothing either.
        let base = std::env::var_os("ALICE_BASE_DIR");
        if let Some(mut assets) = base.and_then(|b| crate::assets::Assets::open(std::path::Path::new(&b)).ok()) {
            paused.start_frontend_music(&mut assets);
            assert!(!paused.frontend.playing());
            // The stock soundtrack is the retail row.
            let text = assets.read(SOUNDTRACK).unwrap();
            let cues = super::super::music_cues(&String::from_utf8_lossy(&text)).unwrap();
            assert_eq!(cues[MOOD].path, intro_cue().path);
            assert!((cues[MOOD].volume - 0.6).abs() < 1e-6 && (cues[MOOD].fade - 5.).abs() < 1e-6 && cues[MOOD].looping);
            assert_eq!(assets.read(&cues[MOOD].path).unwrap().len(), 8_947_840);
        }
    }

    #[test]
    fn stop_reports_a_buffer_the_mixer_still_holds() {
        let cue = intro_cue();
        let mut front = FrontEnd::default();
        let (sink, output) = Sink::new_idle();
        let (source, held) = looped_track();
        sink.append(source);
        assert!(front.start(sink, &cue, held, Instant::now()));
        // No mixer thread: the queued source cannot be dropped, so the wait times out and says so.
        let stopped = front.stop(Duration::from_millis(5)).unwrap();
        assert!(!stopped.released);
        drop(output);
    }

    #[test]
    fn a_timed_out_release_is_kept_and_waited_on_again() {
        let cue = intro_cue();
        let mut front = FrontEnd::default();
        let (sink, output) = Sink::new_idle();
        let (source, held) = looped_track();
        let probe = held.clone();
        sink.append(source);
        assert!(front.start(sink, &cue, held, Instant::now()));
        // The mixer is stalled: the first stop times out with the buffer still resident.
        let first = front.stop(Duration::from_millis(5)).unwrap();
        assert!(!first.released && !front.playing() && front.release_pending());
        assert_eq!(probe.strong_count(), 1);
        // A second stop while the mixer is still stalled keeps reporting it.
        assert!(!front.stop(Duration::from_millis(5)).unwrap().released);
        // No second copy starts while the first buffer is resident.
        let (again, _o) = Sink::new_idle();
        let (_s, h) = looped_track();
        assert!(!front.start(again, &cue, h, Instant::now()));
        assert_eq!(front.starts, 1);
        // The mixer runs again: the follow-up stop sees the buffer go.
        let (run, worker) = mixer(output);
        let later = front.stop(RELEASE_WAIT).expect("the pending release");
        assert!(later.released, "{later:?}");
        assert_eq!(probe.strong_count(), 0);
        assert!(!front.release_pending());
        assert_eq!(front.stop(RELEASE_WAIT), None, "nothing left to wait for");
        run.store(false, Ordering::Relaxed);
        worker.join().unwrap();
    }

    #[test]
    fn release_level_waits_again_on_a_buffer_an_earlier_stop_left_behind() {
        let mut audio = super::super::Audio::new(true, None);
        let (sink, output) = Sink::new_idle();
        let (source, held) = looped_track();
        let probe = held.clone();
        sink.append(source);
        assert!(audio.frontend.start(sink, &intro_cue(), held, Instant::now()));
        // A menu exit with the mixer stalled: the 500 ms wait ends with the buffer resident.
        audio.stop_frontend_music();
        assert!(audio.frontend.release_pending() && probe.strong_count() == 1);
        // The mixer resumes before the level build; the load boundary waits for the release.
        let (run, worker) = mixer(output);
        audio.release_level();
        assert_eq!(probe.strong_count(), 0, "the track and its reader are gone before the loader runs");
        assert!(!audio.frontend.release_pending());
        run.store(false, Ordering::Relaxed);
        worker.join().unwrap();
    }

    fn wav_track() -> Vec<u8> {
        let mut wav = std::io::Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(&mut wav, hound::WavSpec {
            channels: 2, sample_rate: 44_100, bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        }).unwrap();
        // A nonzero prefix and body kept distinct so an unexpected wrap is observable.
        for n in 0..100_000 {
            writer.write_sample(if n < 512 { 16_384i16 } else { -16_384i16 }).unwrap();
        }
        writer.finalize().unwrap();
        wav.into_inner()
    }

    fn mp3_track() -> Vec<u8> {
        // MPEG-1 Layer III, 128 kb/s, 44.1 kHz stereo. Zero side information and
        // coefficients encode silence. Repeat past the member's 64 KiB input buffer.
        let mut frame = [0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        frame.repeat(400)
    }

    fn track_pack(label: &str, bytes: &[u8], method: zip::CompressionMethod)
        -> (crate::config_input::TestDir, std::path::PathBuf)
    {
        use std::io::Write;

        let dir = crate::config_input::TestDir::new(label);
        let pack = dir.0.join("pak2.pk3");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&pack).unwrap());
        let options = zip::write::FileOptions::default().compression_method(method);
        writer.start_file(SOUNDTRACK, options).unwrap();
        writer.write_all(b"path sound/music/final\nnormal alice.mp3\n!normal loop\n").unwrap();
        // The soundtrack parser expects .mp3, but the decoder probes the contents.
        writer.start_file(&intro_cue().path, options).unwrap();
        writer.write_all(bytes).unwrap();
        writer.finish().unwrap();
        (dir, pack)
    }

    #[test]
    fn open_track_returns_errors_on_the_first_mp3_and_wav_payload_reads() {
        for (label, bytes) in [("mp3", mp3_track()), ("wav", wav_track())] {
            let (dir, pack) = track_pack(label, &bytes, zip::CompressionMethod::Stored);
            let mut assets = Assets::open_with(&dir.0, false).unwrap();
            let plan = crate::assets::Suspender::install(&pack);
            plan.suspend_reads_after_next_read();

            let error = open_track(&mut assets).err().expect("the payload read must fail");
            assert!(error.to_string().contains("Decoding"), "{label}: {error:#}");
            assert_eq!(plan.count(), 1);
            // The local header read succeeded. Not one payload read did.
            assert_eq!(plan.successful_reads(), 1);
        }
    }

    #[test]
    fn open_track_returns_an_error_on_the_first_inflate_failure() {
        use std::io::Write;

        let (dir, pack) = track_pack("bad-deflate", &mp3_track(), zip::CompressionMethod::Deflated);
        let data_start = zip::ZipArchive::new(std::fs::File::open(&pack).unwrap())
            .unwrap().by_name(&intro_cue().path).unwrap().data_start();
        let mut file = std::fs::OpenOptions::new().write(true).open(&pack).unwrap();
        file.seek(SeekFrom::Start(data_start)).unwrap();
        file.write_all(&[0x07]).unwrap(); // Reserved Deflate block type at the first header.
        drop(file);

        let mut assets = Assets::open_with(&dir.0, false).unwrap();
        let error = open_track(&mut assets).err().expect("the first inflate must fail");
        assert!(error.to_string().contains("Decoding"), "{error:#}");
    }

    #[test]
    fn legacy_music_sink_drops_an_mp3_after_terminal_read_failure() {
        let (dir, pack) = track_pack("legacy-lost-mp3", &mp3_track(), zip::CompressionMethod::Stored);
        let mut assets = Assets::open_with(&dir.0, true).unwrap();
        let plan = crate::assets::Suspender::install(&pack);
        let opened = open_track(&mut assets).unwrap();
        assert_eq!((opened.source.channels(), opened.source.sample_rate()), (2, 44_100));
        let stats = opened.stats.clone();
        let held = opened.held.clone();
        let (sink, mut output) = Sink::new_idle();
        sink.set_music();
        let mut settings = super::super::block::settings();
        settings.mix = false;
        settings.music_thread = false;
        sink.append_with_settings(opened.source, settings);
        for _ in 0..512 {
            assert_eq!(output.next(), Some(0.));
        }
        assert!(!sink.empty(), "real MP3 frames are playing");
        assert!(!opened.failed.load(Ordering::SeqCst));

        plan.suspend();
        plan.set_unavailable(true);
        for _ in 0..1_000_000 {
            assert_eq!(output.next(), Some(0.));
            if sink.empty() {
                break;
            }
        }
        assert!(opened.failed.load(Ordering::SeqCst));
        assert!(sink.empty() && held.strong_count() == 0);
        assert_eq!(stats.restarts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn menu_updates_pace_soundtrack_recovery_without_another_start_request() {
        use super::super::{output, Audio, Playback};
        use macroquad::prelude::Vec3;

        let (dir, pack) = track_pack("menu-lost-mp3", &mp3_track(), zip::CompressionMethod::Stored);
        let mut assets = Assets::open_with(&dir.0, true).unwrap();
        let plan = crate::assets::Suspender::install(&pack);
        let mut audio = Audio::new(true, None);
        let (mixer, mut output) = output::mixer_for_test(false);
        audio.playback = Some(Playback { _stream: None, mixer, _worker: None });
        let menu_update = |audio: &mut Audio, assets: &mut Assets| {
            crate::menu::update_menu_audio(audio, assets, 1. / 60., Vec3::ZERO, 0., false, true);
        };
        let retry_at = |audio: &Audio| match audio.frontend.request {
            Request::RetryAt(deadline) => deadline,
            _ => panic!("expected a scheduled retry"),
        };
        audio.start_frontend_music(&mut assets);
        assert!(audio.frontend.playing());

        plan.suspend();
        plan.set_unavailable(true);
        for _ in 0..1_000_000 {
            output.next();
            if !audio.frontend.playing() && !audio.frontend.release_pending() {
                break;
            }
        }
        assert!(!audio.frontend.playing() && !audio.frontend.release_pending());
        let detected = Instant::now();
        menu_update(&mut audio, &mut assets);
        let deadline = retry_at(&audio);
        assert!(deadline >= detected + RETRY_DELAY);
        for _ in 0..20 {
            menu_update(&mut audio, &mut assets);
            assert_eq!(retry_at(&audio), deadline, "no attempt before the deadline");
        }

        // Expire the deadline without making the test sleep. Media is still gone.
        audio.frontend.request = Request::RetryAt(Instant::now());
        let attempt = Instant::now();
        menu_update(&mut audio, &mut assets);
        let deadline = retry_at(&audio);
        assert!(deadline >= attempt + RETRY_DELAY);
        assert_eq!(audio.frontend.starts, 1);

        plan.set_unavailable(false);
        for _ in 0..20 {
            menu_update(&mut audio, &mut assets);
            assert_eq!(retry_at(&audio), deadline, "no attempt even if the media is back early");
        }
        audio.frontend.request = Request::RetryAt(Instant::now());
        menu_update(&mut audio, &mut assets);
        assert!(audio.frontend.playing());
        assert_eq!(audio.frontend.starts, 2);
    }

    #[test]
    fn looped_track_stops_on_failed_reopen_and_restarts_with_returned_media() {
        let (dir, pack) = track_pack("frontend-lost-media", &wav_track(), zip::CompressionMethod::Stored);
        let mut assets = Assets::open_with(&dir.0, true).unwrap();
        let plan = crate::assets::Suspender::install(&pack);
        let mut front = FrontEnd::default();
        let start = Instant::now();
        let opened = open_track(&mut assets).unwrap();
        let stats = opened.stats.clone();
        let (sink, mut output) = Sink::new_idle();
        sink.append(opened.source);
        assert!(front.start(sink, &opened.cue, opened.held, start));
        front.update(1., start);
        for _ in 0..512 {
            assert_eq!(output.next(), Some(0.5));
        }

        plan.suspend();
        plan.set_unavailable(true);
        for _ in 0..50_000 {
            let sample = output.next();
            if !front.playing() {
                assert_eq!(sample, Some(0.));
                break;
            }
            assert_eq!(sample, Some(-0.5), "the looped source replayed or replaced part of the track");
        }
        assert!(!front.playing() && !front.release_pending());
        assert_eq!(stats.reopens.load(Ordering::SeqCst), 0);
        assert_eq!(stats.restarts.load(Ordering::SeqCst), 0, "no wrap after a failed reopen");

        plan.set_unavailable(false);
        for _ in 0..512 {
            assert_eq!(output.next(), Some(0.), "the old decoder must stay stopped");
        }
        let recovered = open_track(&mut assets).unwrap();
        let (sink, mut output) = Sink::new_idle();
        sink.append(recovered.source);
        assert!(front.start(sink, &recovered.cue, recovered.held, start));
        front.update(1., start);
        assert!(front.playing());
        assert_eq!(front.starts, 2);
        assert_eq!(output.next(), Some(0.5));
    }

    /// The retail soundtrack through the member stream against the same file held in memory:
    /// `(streamed, resident, stats)`. `None` where the host has no retail data.
    /// With `suspends`, the mount arms ENODEV recovery and the stream's own descriptor is
    /// subject to simulated suspends; the mount's descriptor is not.
    #[allow(clippy::type_complexity)]
    fn retail_decoders(label: &str, suspends: bool) -> Option<(
        rodio::decoder::LoopedDecoder<crate::assets::MemberStream>,
        rodio::decoder::LoopedDecoder<std::io::Cursor<Vec<u8>>>,
        Arc<crate::assets::StreamStats>,
        Option<crate::assets::Suspender>,
        crate::config_input::TestDir,
    )> {
        let (dir, pack, mut assets) = crate::assets::retail_pak2(label, suspends)?;
        let path = intro_cue().path;
        let bytes = assets.read(&path).unwrap();
        assert_eq!(bytes.len(), 8_947_840);
        let plan = suspends.then(|| crate::assets::Suspender::install(&pack));
        let stream = assets.open_member_stream(&path).unwrap();
        let stats = stream.stats();
        let streamed = Decoder::new_looped(stream).unwrap();
        let resident = Decoder::new_looped(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!((streamed.channels(), streamed.sample_rate()), (resident.channels(), resident.sample_rate()));
        Some((streamed, resident, stats, plan, dir))
    }

    /// Walks both decoders in step through the whole track, across the loop wrap and two
    /// seconds into the second pass. `every` runs before each sample. Returns the sample index
    /// of the wrap.
    fn compare_through_the_wrap(
        streamed: &mut impl Iterator<Item = i16>,
        resident: &mut impl Iterator<Item = i16>,
        stats: &crate::assets::StreamStats,
        mut every: impl FnMut(usize),
    ) -> usize {
        use std::sync::atomic::Ordering::SeqCst;
        let two_seconds = 2 * 44_100 * 2;
        let mut head = Vec::with_capacity(two_seconds);
        let mut wrap = None;
        for n in 0.. {
            every(n);
            let (a, b) = (streamed.next(), resident.next());
            assert!(a.is_some(), "the streamed decoder stopped at sample {n}");
            assert!(a == b, "sample {n}: streamed {a:?} resident {b:?}");
            let a = a.unwrap();
            if head.len() < two_seconds {
                head.push(a);
            }
            if wrap.is_none() && stats.restarts.load(SeqCst) == 1 {
                wrap = Some(n);
            }
            if let Some(w) = wrap {
                // The second pass starts again on the first samples of the track.
                if n - w < two_seconds {
                    assert_eq!(a, head[n - w], "sample {} of the second pass", n - w);
                } else {
                    break;
                }
            }
            assert!(n < 60_000_000, "no loop wrap after {n} samples");
        }
        wrap.unwrap()
    }

    #[test]
    fn retail_alice_mp3_decodes_through_the_stream_across_the_loop_wrap() {
        use std::sync::atomic::Ordering::SeqCst;
        let Some((mut streamed, mut resident, stats, _, _dir)) =
            retail_decoders("frontend-alice-loop", false) else { return };
        let wrap = compare_through_the_wrap(&mut streamed, &mut resident, &stats, |_| ());
        // Start, middle and end of the track all matched sample for sample: about 4.6 minutes
        // of 44.1 kHz stereo before the wrap.
        assert!(wrap > 20_000_000, "{wrap}");
        eprintln!("[test] alice.mp3 wrap_sample={wrap} stats={stats:?}");
        // The decoder's own seeks: the WAV probe step back (history) and the wrap's
        // `Start(0)`. Nothing else rewinds, and nothing is inflated just to be thrown away.
        assert_eq!(stats.restarts.load(SeqCst), 1);
        assert_eq!(stats.skipped.load(SeqCst), 0);
        assert_eq!(stats.reopens.load(SeqCst), 0);
    }

    #[test]
    fn retail_alice_mp3_survives_suspends_with_identical_pcm() {
        use std::sync::atomic::Ordering::SeqCst;
        let Some((mut streamed, mut resident, stats, plan, _dir)) =
            retail_decoders("frontend-alice-suspend", true) else { return };
        let plan = plan.unwrap();
        // Each suspend leaves the open descriptor stale, as a PS-button suspend does on the
        // Vita. One every 1.5 M samples (about 17 s of audio), and one just before the wrap.
        let wrap = compare_through_the_wrap(&mut streamed, &mut resident, &stats, |n| {
            if n > 0 && n % 1_500_000 == 0 {
                plan.suspend();
            }
        });
        let suspends = plan.count();
        eprintln!("[test] alice.mp3 suspends={suspends} wrap_sample={wrap} stats={stats:?}");
        assert!(suspends >= 13, "{suspends}");
        // Every suspend was followed by a file read, which reopened and continued.
        assert_eq!(stats.reopens.load(SeqCst), suspends);
        assert_eq!((stats.restarts.load(SeqCst), stats.skipped.load(SeqCst)), (1, 0));
    }

    #[test]
    fn stop_closes_the_streamed_retail_track_and_its_buffers_stay_bounded() {
        let Some((_dir, _pack, mut assets)) = crate::assets::retail_pak2("frontend-alice-stop", false) else { return };
        let opened = open_track(&mut assets).unwrap();
        assert_eq!(opened.size, 8_947_840);
        assert_eq!(opened.codec, crate::assets::Codec::Deflated);
        // 64 KiB input + 32 KiB history + the 57-byte local header, against 8.53 MiB.
        assert_eq!(opened.buffers, 64 * 1024 + 32 * 1024 + 30 + "sound/music/final/alice.mp3".len());
        let stats = opened.stats;
        let probe = opened.held.clone();
        let mut front = FrontEnd::default();
        let (sink, output) = Sink::new_idle();
        sink.set_music();
        // Exercise the shipped route even on hosts where the default profile disables it.
        let mut settings = super::super::block::settings();
        settings.mix = true;
        settings.music_thread = true;
        sink.append_with_settings(opened.source, settings);
        let (run, worker) = mixer(output);
        assert!(front.start(sink, &opened.cue, opened.held, Instant::now()));
        // Let the stand-in mixer decode real audio for a while.
        let started = Instant::now();
        while stats.file_reads.load(std::sync::atomic::Ordering::SeqCst) < 2 && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stats.file_reads.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        assert_eq!(probe.strong_count(), 1);
        let stopped = front.stop(RELEASE_WAIT).expect("a live track");
        assert!(stopped.released, "{stopped:?}");
        // The decoder, the member stream and its descriptor are gone: only this test's handle
        // on the counters is left.
        assert_eq!(probe.strong_count(), 0);
        assert_eq!(Arc::strong_count(&stats), 1);
        run.store(false, std::sync::atomic::Ordering::Relaxed);
        worker.join().unwrap();
    }
}
