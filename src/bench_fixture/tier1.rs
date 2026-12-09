//! Tier 1: scene-anchored render/gather fixture inputs.
//!
//! Viewer hook (next step, not wired here): after the pinned snapshot restores, hold the
//! simulation (no `step_a_in_place`/encounter advance), set `bench_camera` from
//! [`Player::frame`] each presented frame, and replace each NPC's sampled clip pose with the
//! track's [`ActorPose`] before body publication (`npc.rs` `draw_pose_with_overrides`). Gather,
//! skin workers, submit and GPU then run live on identical inputs every build.
use super::{PinnedFile, Sha256};
use anyhow::{bail, ensure, Context, Result};
use macroquad::prelude::*;
use sha2::Digest;

pub(crate) const VERSION: u32 = 1;
const MAGIC: &[u8; 4] = b"LGPO";
const MAX_FRAMES: usize = 1 << 16;
const MAX_SLOTS: usize = 1024;
const MAX_STRINGS: usize = 4096;
const MAX_STRING: usize = 255;
const NO_CLIP: u32 = u32::MAX;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub version: u32,
    pub name: String,
    pub map: String,
    #[serde(default)]
    pub entry: Option<String>,
    /// Isolated save restored before frame 0.
    pub snapshot: PinnedFile,
    pub pose_track: PinnedFile,
    pub frames: u32,
    /// Fixed presentation step. Wall time never advances the fixture.
    pub frame_seconds: f32,
    pub camera: CameraSpline,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CameraKey {
    pub t: f32,
    pub eye: [f32; 3],
    pub target: [f32; 3],
}

/// Uniform Catmull-Rom through eye and look-target keys. Endpoints repeat, so the path passes
/// through every key and holds the end keys outside the keyed range.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CameraSpline {
    pub keys: Vec<CameraKey>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CameraPose {
    pub eye: Vec3,
    pub target: Vec3,
}

impl CameraSpline {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!((2..=4096).contains(&self.keys.len()), "camera spline needs 2..=4096 keys");
        for pair in self.keys.windows(2) {
            ensure!(pair[1].t > pair[0].t, "camera key times must increase");
        }
        for k in &self.keys {
            let eye = Vec3::from(k.eye);
            let target = Vec3::from(k.target);
            ensure!(k.t.is_finite() && eye.is_finite() && target.is_finite(), "camera key must be finite");
            ensure!(eye.distance_squared(target) > 1e-4, "camera eye and target must differ");
        }
        Ok(())
    }

    pub(crate) fn sample(&self, t: f32) -> CameraPose {
        let keys = &self.keys;
        let last = keys.len() - 1;
        let t = t.clamp(keys[0].t, keys[last].t);
        let i = keys.partition_point(|k| k.t <= t).saturating_sub(1).min(last - 1);
        let u = (t - keys[i].t) / (keys[i + 1].t - keys[i].t);
        let at = |j: isize| keys[j.clamp(0, last as isize) as usize];
        let (a, b, c, d) = (at(i as isize - 1), at(i as isize), at(i as isize + 1), at(i as isize + 2));
        let curve = |p0: [f32; 3], p1: [f32; 3], p2: [f32; 3], p3: [f32; 3]| {
            let (p0, p1, p2, p3) = (Vec3::from(p0), Vec3::from(p1), Vec3::from(p2), Vec3::from(p3));
            let (u2, u3) = (u * u, u * u * u);
            0.5 * (2. * p1 + (p2 - p0) * u + (2. * p0 - 5. * p1 + 4. * p2 - p3) * u2
                + (3. * p1 - p0 - 3. * p2 + p3) * u3)
        };
        CameraPose { eye: curve(a.eye, b.eye, c.eye, d.eye), target: curve(a.target, b.target, c.target, d.target) }
    }
}

pub(crate) const VISIBLE: u32 = 1;
pub(crate) const FULLBRIGHT: u32 = 2;
pub(crate) const DEAD: u32 = 4;
const FLAGS: u32 = VISIBLE | FULLBRIGHT | DEAD;

/// One actor's recorded pose for one frame: placement plus clip sample (and optional blend).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ActorPose {
    pub slot: u32,
    pub origin: Vec3,
    pub yaw: f32,
    pub scale: f32,
    pub clip: u32,
    pub time: f32,
    pub blend_clip: u32,
    pub blend_time: f32,
    pub blend: f32,
    pub flags: u32,
}

impl ActorPose {
    #[cfg_attr(not(test), allow(dead_code))] // For the pending viewer hook.
    pub(crate) fn blend_clip(&self) -> Option<u32> {
        (self.blend_clip != NO_CLIP).then_some(self.blend_clip)
    }
}

/// Recorded actor poses for every fixture frame. Strings hold model and clip names.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PoseTrack {
    pub strings: Vec<String>,
    /// Model string per slot. A slot is one actor for the whole track.
    pub slots: Vec<u32>,
    pub frames: Vec<Vec<ActorPose>>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let end = self.at.checked_add(n).filter(|end| *end <= self.bytes.len()).context("pose track truncated")?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32> {
        let v = f32::from_bits(self.u32()?);
        ensure!(v.is_finite(), "pose track value must be finite");
        Ok(v)
    }
}

impl PoseTrack {
    #[cfg_attr(not(test), allow(dead_code))] // Recording side of the pending viewer hook; tests drive it today.
    /// Little-endian `LGPO` v1 with a trailing SHA-256 of all preceding bytes.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        for n in [VERSION, self.frames.len() as u32, self.slots.len() as u32, self.strings.len() as u32] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        for s in &self.strings {
            out.push(s.len() as u8);
            out.extend_from_slice(s.as_bytes());
        }
        for slot in &self.slots {
            out.extend_from_slice(&slot.to_le_bytes());
        }
        for frame in &self.frames {
            out.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            for p in frame {
                let words = [p.slot, p.origin.x.to_bits(), p.origin.y.to_bits(), p.origin.z.to_bits(),
                    p.yaw.to_bits(), p.scale.to_bits(), p.clip, p.time.to_bits(), p.blend_clip,
                    p.blend_time.to_bits(), p.blend.to_bits(), p.flags];
                for w in words {
                    out.extend_from_slice(&w.to_le_bytes());
                }
            }
        }
        let digest = Sha256::digest(&out);
        out.extend_from_slice(&digest);
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() >= 4 + 16 + 32, "pose track too short");
        let (body, digest) = bytes.split_at(bytes.len() - 32);
        ensure!(Sha256::digest(body).as_slice() == digest, "pose track checksum mismatch");
        let mut r = Reader { bytes: body, at: 0 };
        ensure!(r.take(4)? == MAGIC, "not a pose track");
        let version = r.u32()?;
        ensure!(version == VERSION, "pose track version {version}, expected {VERSION}");
        let (frames, slots, strings) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
        ensure!(frames <= MAX_FRAMES && slots <= MAX_SLOTS && strings <= MAX_STRINGS, "pose track too large");
        let mut track = PoseTrack::default();
        for _ in 0..strings {
            let n = r.take(1)?[0] as usize;
            track.strings.push(String::from_utf8(r.take(n)?.to_vec()).context("pose track string")?);
        }
        for _ in 0..slots {
            let model = r.u32()?;
            ensure!((model as usize) < strings, "slot model out of range");
            track.slots.push(model);
        }
        for _ in 0..frames {
            let n = r.u32()? as usize;
            ensure!(n <= slots, "frame lists more actors than slots");
            let mut frame = Vec::with_capacity(n);
            for _ in 0..n {
                let slot = r.u32()?;
                let origin = vec3(r.f32()?, r.f32()?, r.f32()?);
                let (yaw, scale, clip, time) = (r.f32()?, r.f32()?, r.u32()?, r.f32()?);
                let (blend_clip, blend_time, blend, flags) = (r.u32()?, r.f32()?, r.f32()?, r.u32()?);
                frame.push(ActorPose { slot, origin, yaw, scale, clip, time, blend_clip, blend_time, blend, flags });
            }
            track.frames.push(frame);
        }
        if r.at != body.len() {
            bail!("pose track has trailing bytes");
        }
        track.validate()?;
        Ok(track)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(self.frames.len() <= MAX_FRAMES && self.slots.len() <= MAX_SLOTS
            && self.strings.len() <= MAX_STRINGS, "pose track too large");
        ensure!(self.strings.iter().all(|s| !s.is_empty() && s.len() <= MAX_STRING), "pose track string length");
        let names = self.strings.len() as u32;
        ensure!(self.slots.iter().all(|m| *m < names), "slot model out of range");
        for frame in &self.frames {
            ensure!(frame.windows(2).all(|w| w[0].slot < w[1].slot), "frame slots must be unique and ordered");
            for p in frame {
                ensure!((p.slot as usize) < self.slots.len(), "pose slot out of range");
                ensure!(p.clip < names && (p.blend_clip == NO_CLIP || p.blend_clip < names), "pose clip out of range");
                ensure!(p.origin.is_finite() && p.yaw.is_finite() && p.time.is_finite() && p.blend_time.is_finite(),
                    "pose must be finite");
                ensure!(p.scale > 0. && p.scale <= 16. && (0. ..=1.).contains(&p.blend) && p.time >= 0.
                    && p.blend_time >= 0., "pose scale, time or blend out of range");
                ensure!(p.flags & !FLAGS == 0, "unknown pose flags");
            }
        }
        Ok(())
    }
}

/// Builds a track from live frames. One slot per actor identity, interned names.
#[cfg_attr(not(test), allow(dead_code))] // Recording side of the pending viewer hook; tests drive it today.
#[derive(Default)]
pub(crate) struct Recorder {
    track: PoseTrack,
    names: std::collections::BTreeMap<String, u32>,
    actors: std::collections::BTreeMap<u64, u32>,
}

/// One live actor as the recorder sees it.
#[cfg_attr(not(test), allow(dead_code))] // Recording side of the pending viewer hook; tests drive it today.
pub(crate) struct LivePose<'a> {
    pub actor: u64,
    pub model: &'a str,
    pub origin: Vec3,
    pub yaw: f32,
    pub scale: f32,
    pub clip: &'a str,
    pub time: f32,
    pub blend: Option<(&'a str, f32, f32)>,
    pub flags: u32,
}

#[cfg_attr(not(test), allow(dead_code))]
impl Recorder {
    fn intern(&mut self, name: &str) -> Result<u32> {
        ensure!(!name.is_empty() && name.len() <= MAX_STRING, "recorded name length");
        if let Some(id) = self.names.get(name) {
            return Ok(*id);
        }
        ensure!(self.track.strings.len() < MAX_STRINGS, "too many recorded names");
        let id = self.track.strings.len() as u32;
        self.track.strings.push(name.into());
        self.names.insert(name.into(), id);
        Ok(id)
    }

    pub(crate) fn frame<'a>(&mut self, actors: impl IntoIterator<Item = LivePose<'a>>) -> Result<()> {
        ensure!(self.track.frames.len() < MAX_FRAMES, "too many recorded frames");
        let mut frame = Vec::new();
        for a in actors {
            let model = self.intern(a.model)?;
            let slot = match self.actors.get(&a.actor) {
                Some(slot) => {
                    ensure!(self.track.slots[*slot as usize] == model, "actor {} changed model", a.actor);
                    *slot
                }
                None => {
                    ensure!(self.track.slots.len() < MAX_SLOTS, "too many recorded actors");
                    let slot = self.track.slots.len() as u32;
                    self.track.slots.push(model);
                    self.actors.insert(a.actor, slot);
                    slot
                }
            };
            let clip = self.intern(a.clip)?;
            let (blend_clip, blend_time, blend) = match a.blend {
                Some((name, time, weight)) => (self.intern(name)?, time, weight),
                None => (NO_CLIP, 0., 0.),
            };
            frame.push(ActorPose { slot, origin: a.origin, yaw: a.yaw, scale: a.scale, clip, time: a.time,
                blend_clip, blend_time, blend, flags: a.flags });
        }
        frame.sort_by_key(|p| p.slot);
        self.track.frames.push(frame);
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<PoseTrack> {
        self.track.validate()?;
        Ok(self.track)
    }
}

/// Inputs for one presented fixture frame.
#[cfg_attr(not(test), allow(dead_code))] // `index` and `seconds` feed the viewer hook.
pub(crate) struct Frame<'a> {
    pub index: u32,
    pub seconds: f32,
    pub camera: CameraPose,
    pub poses: &'a [ActorPose],
}

/// Frame-indexed playback: frame `n` is the same on every run, rate and build.
pub(crate) struct Player<'a> {
    manifest: &'a Manifest,
    track: &'a PoseTrack,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub(crate) struct HeadlessReport {
    pub tier: &'static str,
    pub name: String,
    pub map: String,
    pub frames: u32,
    pub actors: usize,
    pub poses: usize,
    pub sim: &'static str,
    pub viewer_hook: &'static str,
    /// SHA-256 over every frame's camera and pose bits: equal-work identity of the inputs.
    pub digest: String,
}

impl<'a> Player<'a> {
    pub(crate) fn new(manifest: &'a Manifest, track: &'a PoseTrack) -> Result<Self> {
        ensure!(manifest.version == VERSION, "tier 1 manifest version {}", manifest.version);
        ensure!(!manifest.map.is_empty() && manifest.map.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "invalid map name");
        ensure!(manifest.frame_seconds.is_finite() && (0.001..=0.1).contains(&manifest.frame_seconds),
            "frame_seconds must be within 1..=100 ms");
        ensure!(manifest.frames as usize == track.frames.len() && manifest.frames > 0,
            "manifest frames {} but track has {}", manifest.frames, track.frames.len());
        manifest.camera.validate()?;
        track.validate()?;
        Ok(Self { manifest, track })
    }

    pub(crate) fn frame(&self, index: u32) -> Frame<'a> {
        let seconds = index as f32 * self.manifest.frame_seconds;
        let t0 = self.manifest.camera.keys[0].t;
        Frame { index, seconds, camera: self.manifest.camera.sample(t0 + seconds),
            poses: &self.track.frames[index as usize] }
    }

    /// Simulation never runs inside a tier 1 fixture.
    pub(crate) const fn simulation_enabled(&self) -> bool {
        false
    }

    pub(crate) fn digest(&self) -> String {
        let mut h = Sha256::new();
        for n in 0..self.manifest.frames {
            let f = self.frame(n);
            for v in [f.camera.eye, f.camera.target] {
                for c in v.to_array() {
                    h.update(c.to_bits().to_le_bytes());
                }
            }
            h.update((f.poses.len() as u32).to_le_bytes());
            for p in f.poses {
                for w in [p.slot, p.origin.x.to_bits(), p.origin.y.to_bits(), p.origin.z.to_bits(), p.yaw.to_bits(),
                    p.scale.to_bits(), p.clip, p.time.to_bits(), p.blend_clip, p.blend_time.to_bits(),
                    p.blend.to_bits(), p.flags] {
                    h.update(w.to_le_bytes());
                }
            }
        }
        format!("{:x}", h.finalize())
    }

    pub(crate) fn play_headless(&self) -> HeadlessReport {
        assert!(!self.simulation_enabled());
        HeadlessReport {
            tier: "scene_anchored",
            name: self.manifest.name.clone(),
            map: self.manifest.map.clone(),
            frames: self.manifest.frames,
            actors: self.track.slots.len(),
            poses: self.track.frames.iter().map(Vec::len).sum(),
            sim: "disabled",
            viewer_hook: "pending: inputs validated and played headless only",
            digest: self.digest(),
        }
    }
}
