//! Tier 1: scene-anchored render/gather fixture inputs.
//!
//! Viewer hook (next step, not wired here): after the pinned snapshot restores, hold the
//! simulation (no `step_a_in_place`/encounter advance), set `bench_camera` from
//! [`Player::frame`] each presented frame, and replace each NPC's sampled clip pose with the
//! track's [`ActorPose`] before body publication (`npc.rs` `draw_pose_with_overrides`). Gather,
//! skin workers, submit and GPU then run live on identical inputs every build. The recorder
//! adapter must source each occurrence in visit order, with stable actor IDs, the full
//! placement, pose overrides, resolved surface state and enabled attachment draws.
use super::{hash_bytes, PinnedFile, Sha256};
use anyhow::{bail, ensure, Context, Result};
use macroquad::prelude::*;
use sha2::Digest;

pub(crate) const VERSION: u32 = 3;
pub(super) const MAX_TRACK_BYTES: usize = 16 * 1024 * 1024;
// Raw track + decoded track fit within 40 MiB, before the viewer's live assets.
const MAX_DECODED_BYTES: usize = 24 * 1024 * 1024;
const MAX_POSES: usize = 100_000;
const MIN_POSE_BYTES: usize = 25 * 4;
const MAX_OCCURRENCES: usize = 4096;
const NO_OVERRIDE: u32 = u32::MAX;
const MAX_BONES: usize = 1024;
const MAX_SURFACES: usize = 512;
const MAX_ATTACHMENTS: usize = 128;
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

impl Manifest {
    pub(super) fn validate(&self) -> Result<()> {
        super::validate_name(&self.name)?;
        ensure!(self.version == VERSION, "tier 1 manifest version {}", self.version);
        let identifier = |value: &str| (1..=128).contains(&value.len())
            && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        ensure!(identifier(&self.map) && self.entry.as_deref().is_none_or(identifier), "invalid map or entry");
        ensure!((0.001..=0.1).contains(&self.frame_seconds), "frame_seconds must be within 1..=100 ms");
        ensure!((1..=MAX_FRAMES).contains(&(self.frames as usize)), "invalid tier 1 frame count");
        self.snapshot.validate()?;
        self.pose_track.validate()?;
        self.camera.validate()?;
        let t0 = self.camera.keys[0].t;
        for index in 0..self.frames {
            let at = t0 + index as f32 * self.frame_seconds;
            let pose = self.camera.sample(at);
            ensure!(at.is_finite() && pose.valid()
                && pose.eye.length_squared().is_finite() && pose.target.length_squared().is_finite(),
                "invalid camera sample at frame {index}");
        }
        Ok(())
    }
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

impl CameraPose {
    fn valid(self) -> bool {
        let distance = self.eye.distance_squared(self.target);
        self.eye.is_finite() && self.target.is_finite() && distance.is_finite() && distance > 1e-4
    }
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
            ensure!(k.t.is_finite() && (CameraPose { eye, target }).valid(), "invalid camera key");
        }
        for pair in self.keys.windows(2) {
            ensure!((pair[1].t - pair[0].t).is_finite(), "camera key interval overflow");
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
pub(crate) const GHOST: u32 = 8;
pub(crate) const FROZEN: u32 = 16;
pub(crate) const LATE_SKIN_OVERLAYS: u32 = 32;
pub(crate) const AFTERIMAGE_NORMALS: u32 = 64;
const FLAGS: u32 = VISIBLE | FULLBRIGHT | DEAD | GHOST | FROZEN | LATE_SKIN_OVERLAYS | AFTERIMAGE_NORMALS;

/// One actor's recorded pose for one frame: placement plus clip sample (and optional blend).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActorPose {
    pub slot: u32,
    pub origin: Vec3,
    pub rotation: Quat,
    pub scale: f32,
    pub clip: u32,
    pub time: f32,
    pub blend_clip: u32,
    pub blend_time: f32,
    pub blend: f32,
    pub flags: u32,
    pub render: RenderInputs,
}

/// Resolved actor inputs at publication. Surface and attachment labels index the
/// same dictionary as clips and models. Attachments are the enabled draws in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RenderInputs {
    pub mouth: f32,
    pub mouth_angle: Option<f32>,
    // If distinct from the clip sample time, use the publication time for blink.
    pub publication_time: Option<f32>,
    pub dissolve: f32,
    pub power: f32,
    pub bone_scales: Vec<f32>,
    pub bone_overrides: Vec<BoneOverride>,
    pub hidden_surfaces: Vec<u32>,
    // Resolved varying surface materials, including blink texture substitutions.
    pub materials: Vec<SurfaceMaterial>,
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BoneOverride {
    pub bone: u32,
    pub origin: Vec3,
    pub rotation: Quat,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SurfaceMaterial {
    pub surface: u32,
    pub material: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Attachment {
    pub tag: u32,
    pub model: u32,
    pub origin: Vec3,
    pub rotation: Quat,
    pub scale: f32,
    pub time: f32,
}

fn transform_words(origin: Vec3, rotation: Quat) -> [u32; 7] {
    [origin.x, origin.y, origin.z, rotation.x, rotation.y, rotation.z, rotation.w].map(f32::to_bits)
}

fn valid_transform(origin: Vec3, rotation: Quat) -> bool {
    let len = rotation.length_squared();
    origin.is_finite() && len.is_finite() && len > 0.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pub actor_id: u64,
    pub model: u32,
}

impl ActorPose {
    #[cfg_attr(not(test), allow(dead_code))] // For the pending viewer hook.
    pub(crate) fn blend_clip(&self) -> Option<u32> {
        (self.blend_clip != NO_CLIP).then_some(self.blend_clip)
    }

    fn write(&self, out: &mut impl FnMut(&[u8])) {
        let p = self;
        let r = &p.render;
        let mut word = |w: u32| out(&w.to_le_bytes());
        word(p.slot);
        transform_words(p.origin, p.rotation).into_iter().for_each(&mut word);
        for w in [p.scale.to_bits(), p.clip, p.time.to_bits(), p.blend_clip,
            p.blend_time.to_bits(), p.blend.to_bits(), p.flags, r.mouth.to_bits(),
            r.mouth_angle.map_or(NO_OVERRIDE, f32::to_bits), r.publication_time.map_or(NO_OVERRIDE, f32::to_bits),
            r.dissolve.to_bits(), r.power.to_bits(),
            r.bone_scales.len() as u32, r.bone_overrides.len() as u32, r.hidden_surfaces.len() as u32,
            r.materials.len() as u32, r.attachments.len() as u32] {
            word(w);
        }
        for scale in &r.bone_scales { word(scale.to_bits()); }
        for b in &r.bone_overrides {
            word(b.bone);
            transform_words(b.origin, b.rotation).into_iter().for_each(&mut word);
        }
        for &surface in &r.hidden_surfaces { word(surface); }
        for m in &r.materials {
            word(m.surface);
            word(m.material);
        }
        for a in &r.attachments {
            for w in [a.tag, a.model, a.scale.to_bits(), a.time.to_bits()] { word(w); }
            transform_words(a.origin, a.rotation).into_iter().for_each(&mut word);
        }
    }

    fn read(r: &mut Reader<'_>) -> Result<Self> {
        let slot = r.u32()?;
        let (origin, rotation) = r.transform()?;
        let (scale, clip, time) = (r.f32()?, r.u32()?, r.f32()?);
        let (blend_clip, blend_time, blend, flags) = (r.u32()?, r.f32()?, r.f32()?, r.u32()?);
        let mouth = r.f32()?;
        let mouth_angle = r.override_value()?;
        let publication_time = r.override_value()?;
        let (dissolve, power) = (r.f32()?, r.f32()?);
        let (scales, bones, hidden, materials, attachments) =
            (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
        ensure!(scales <= MAX_BONES && bones <= MAX_BONES && hidden <= MAX_SURFACES
            && materials <= MAX_SURFACES && attachments <= MAX_ATTACHMENTS, "too many pose render overrides");
        r.reserve(render_bytes(scales, bones, hidden, materials, attachments, true))?;
        let mut render = RenderInputs {
            mouth, mouth_angle, publication_time, dissolve, power,
            bone_scales: Vec::with_capacity(scales), bone_overrides: Vec::with_capacity(bones),
            hidden_surfaces: Vec::with_capacity(hidden), materials: Vec::with_capacity(materials),
            attachments: Vec::with_capacity(attachments),
        };
        for _ in 0..scales { render.bone_scales.push(r.f32()?); }
        for _ in 0..bones {
            let bone = r.u32()?;
            let (origin, rotation) = r.transform()?;
            render.bone_overrides.push(BoneOverride { bone, origin, rotation });
        }
        for _ in 0..hidden { render.hidden_surfaces.push(r.u32()?); }
        for _ in 0..materials {
            render.materials.push(SurfaceMaterial { surface: r.u32()?, material: r.u32()? });
        }
        for _ in 0..attachments {
            let (tag, model, scale, time) = (r.u32()?, r.u32()?, r.f32()?, r.f32()?);
            let (origin, rotation) = r.transform()?;
            render.attachments.push(Attachment { tag, model, scale, time, origin, rotation });
        }
        Ok(Self { slot, origin, rotation, scale, clip, time, blend_clip, blend_time, blend, flags, render })
    }
}

fn render_bytes(scales: usize, bones: usize, hidden: usize, materials: usize, attachments: usize, decoded: bool) -> usize {
    let (bone, material, attachment) = if decoded {
        (size_of::<BoneOverride>(), size_of::<SurfaceMaterial>(), size_of::<Attachment>())
    } else {
        (32, 8, 44)
    };
    (scales + hidden) * 4 + bones * bone + materials * material + attachments * attachment
}

/// Recorded actor poses for every fixture frame. Strings hold model and clip names.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PoseTrack {
    pub strings: Vec<String>,
    /// The index is the slot. Actor IDs are stable scene identities, not model IDs.
    pub slots: Vec<Binding>,
    pub frames: Vec<Vec<ActorPose>>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    decoded: usize,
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
    fn transform(&mut self) -> Result<(Vec3, Quat)> {
        let origin = vec3(self.f32()?, self.f32()?, self.f32()?);
        let rotation = Quat::from_xyzw(self.f32()?, self.f32()?, self.f32()?, self.f32()?);
        Ok((origin, rotation))
    }

    fn override_value(&mut self) -> Result<Option<f32>> {
        let w = self.u32()?;
        Ok((w != NO_OVERRIDE).then(|| f32::from_bits(w)))
    }

    fn reserve(&mut self, bytes: usize) -> Result<()> {
        self.decoded += bytes;
        ensure!(self.decoded <= MAX_DECODED_BYTES, "pose track decoded byte limit");
        Ok(())
    }
    fn f32(&mut self) -> Result<f32> {
        let v = f32::from_bits(self.u32()?);
        ensure!(v.is_finite(), "pose track value must be finite");
        Ok(v)
    }
}

impl PoseTrack {
    #[cfg_attr(not(test), allow(dead_code))] // Recording side of the pending viewer hook; tests drive it today.
    /// Little-endian LGPO v3 with a trailing SHA-256 of all preceding bytes.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.write(|part| bytes.extend_from_slice(part));
        let digest = Sha256::digest(&bytes);
        bytes.extend_from_slice(&digest);
        bytes
    }

    fn write(&self, mut out: impl FnMut(&[u8])) {
        out(MAGIC);
        for n in [VERSION, self.frames.len() as u32, self.slots.len() as u32, self.strings.len() as u32] {
            out(&n.to_le_bytes());
        }
        for s in &self.strings {
            out(&[s.len() as u8]);
            out(s.as_bytes());
        }
        for binding in &self.slots {
            out(&binding.actor_id.to_le_bytes());
            out(&binding.model.to_le_bytes());
        }
        for frame in &self.frames {
            out(&(frame.len() as u32).to_le_bytes());
            for pose in frame { pose.write(&mut out); }
        }
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!((4 + 16 + 32..=MAX_TRACK_BYTES).contains(&bytes.len()), "pose track byte length");
        let (body, digest) = bytes.split_at(bytes.len() - 32);
        ensure!(Sha256::digest(body).as_slice() == digest, "pose track checksum mismatch");
        let mut r = Reader { bytes: body, at: 0, decoded: 0 };
        ensure!(r.take(4)? == MAGIC, "not a pose track");
        let version = r.u32()?;
        ensure!(version == VERSION, "pose track version {version}, expected {VERSION}");
        let (frames, slots, strings) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
        ensure!(frames <= MAX_FRAMES && slots <= MAX_SLOTS && strings <= MAX_STRINGS, "pose track too large");
        r.reserve(frames * size_of::<Vec<ActorPose>>() + slots * size_of::<Binding>() + strings * size_of::<String>())?;
        let mut track = PoseTrack {
            strings: Vec::with_capacity(strings), slots: Vec::with_capacity(slots), frames: Vec::with_capacity(frames),
        };
        for _ in 0..strings {
            let n = r.take(1)?[0] as usize;
            r.reserve(n)?;
            track.strings.push(String::from_utf8(r.take(n)?.to_vec()).context("pose track string")?);
        }
        for _ in 0..slots {
            let actor_id = u64::from_le_bytes(r.take(8)?.try_into().unwrap());
            let model = r.u32()?;
            ensure!((model as usize) < strings, "slot model out of range");
            track.slots.push(Binding { actor_id, model });
        }
        let mut poses = 0;
        for _ in 0..frames {
            let n = r.u32()? as usize;
            ensure!(n <= MAX_OCCURRENCES, "too many frame occurrences");
            poses += n;
            ensure!(poses <= MAX_POSES, "pose track total pose limit");
            ensure!(n * MIN_POSE_BYTES <= body.len() - r.at, "pose track truncated");
            r.reserve(n * size_of::<ActorPose>())?;
            let mut frame = Vec::with_capacity(n);
            for _ in 0..n { frame.push(ActorPose::read(&mut r)?); }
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
        let mut ids = std::collections::BTreeSet::new();
        ensure!(self.slots.iter().all(|b| b.model < names && ids.insert(b.actor_id)), "invalid actor binding");
        let mut poses = 0;
        let mut decoded = self.frames.len() * size_of::<Vec<ActorPose>>()
            + self.slots.len() * size_of::<Binding>()
            + self.strings.iter().map(|s| size_of::<String>() + s.len()).sum::<usize>();
        let mut encoded = 4 + 16 + 32 + self.slots.len() * 12 + self.frames.len() * 4
            + self.strings.iter().map(|s| 1 + s.len()).sum::<usize>();
        for frame in &self.frames {
            ensure!(frame.len() <= MAX_OCCURRENCES, "too many frame occurrences");
            poses += frame.len();
            ensure!(poses <= MAX_POSES, "pose track total pose limit");
            decoded += frame.len() * size_of::<ActorPose>();
            encoded += frame.len() * MIN_POSE_BYTES;
            for p in frame {
                ensure!((p.slot as usize) < self.slots.len(), "pose slot out of range");
                ensure!(p.clip < names && (p.blend_clip == NO_CLIP || p.blend_clip < names), "pose clip out of range");
                ensure!(valid_transform(p.origin, p.rotation) && p.time.is_finite() && p.blend_time.is_finite(),
                    "pose must be finite");
                ensure!(p.scale > 0. && p.scale <= 16. && (0. ..=1.).contains(&p.blend) && p.time >= 0.
                    && p.blend_time >= 0., "pose scale, time or blend out of range");
                ensure!(p.flags & !FLAGS == 0, "unknown pose flags");
                let r = &p.render;
                ensure!(r.mouth.is_finite() && r.mouth_angle.is_none_or(f32::is_finite)
                    && r.publication_time.is_none_or(|t| t.is_finite() && t >= 0.)
                    && r.dissolve.is_finite() && r.power.is_finite()
                    && r.bone_scales.len() <= MAX_BONES && r.bone_overrides.len() <= MAX_BONES
                    && r.hidden_surfaces.len() <= MAX_SURFACES && r.materials.len() <= MAX_SURFACES
                    && r.attachments.len() <= MAX_ATTACHMENTS, "invalid pose render overrides");
                ensure!(r.bone_scales.iter().all(|s| s.is_finite())
                    && r.bone_overrides.iter().all(|b| (b.bone as usize) < MAX_BONES
                        && valid_transform(b.origin, b.rotation))
                    && r.hidden_surfaces.iter().all(|&id| id < names)
                    && r.materials.iter().all(|m| m.surface < names && m.material < names)
                    && r.attachments.iter().all(|a| a.tag < names && a.model < names && a.scale.is_finite()
                        && a.scale > 0. && a.time.is_finite() && a.time >= 0.
                        && valid_transform(a.origin, a.rotation)), "invalid pose render input");
                let bytes = |decoded| render_bytes(r.bone_scales.len(), r.bone_overrides.len(),
                    r.hidden_surfaces.len(), r.materials.len(), r.attachments.len(), decoded);
                decoded += bytes(true);
                encoded += bytes(false);
                ensure!(decoded <= MAX_DECODED_BYTES && encoded <= MAX_TRACK_BYTES, "pose track byte limit");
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
    poses: usize,
    pose_bytes: usize,
}

/// One live actor as the recorder sees it.
#[cfg_attr(not(test), allow(dead_code))] // Recording side of the pending viewer hook; tests drive it today.
pub(crate) struct LivePose<'a> {
    pub actor: u64,
    pub model: &'a str,
    pub origin: Vec3,
    pub rotation: Quat,
    pub scale: f32,
    pub clip: &'a str,
    pub time: f32,
    pub blend: Option<(&'a str, f32, f32)>,
    pub flags: u32,
    pub render: LiveRender<'a>,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Default)]
pub(crate) struct LiveRender<'a> {
    pub mouth: f32,
    pub mouth_angle: Option<f32>,
    pub publication_time: Option<f32>,
    pub dissolve: f32,
    pub power: f32,
    pub bone_scales: &'a [f32],
    pub bone_overrides: &'a [BoneOverride],
    pub hidden_surfaces: &'a [&'a str],
    pub materials: &'a [(&'a str, &'a str)],
    pub attachments: &'a [LiveAttachment<'a>],
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct LiveAttachment<'a> {
    pub tag: &'a str,
    pub model: &'a str,
    pub origin: Vec3,
    pub rotation: Quat,
    pub scale: f32,
    pub time: f32,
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
                    ensure!(self.track.slots[*slot as usize].model == model, "actor {} changed model", a.actor);
                    *slot
                }
                None => {
                    ensure!(self.track.slots.len() < MAX_SLOTS, "too many recorded actors");
                    let slot = self.track.slots.len() as u32;
                    self.track.slots.push(Binding { actor_id: a.actor, model });
                    self.actors.insert(a.actor, slot);
                    slot
                }
            };
            let clip = self.intern(a.clip)?;
            let (blend_clip, blend_time, blend) = match a.blend {
                Some((name, time, weight)) => (self.intern(name)?, time, weight),
                None => (NO_CLIP, 0., 0.),
            };
            let live = a.render;
            ensure!(frame.len() < MAX_OCCURRENCES && self.poses < MAX_POSES
                && live.bone_scales.len() <= MAX_BONES && live.bone_overrides.len() <= MAX_BONES
                && live.hidden_surfaces.len() <= MAX_SURFACES && live.materials.len() <= MAX_SURFACES
                && live.attachments.len() <= MAX_ATTACHMENTS, "pose recorder limit");
            self.poses += 1;
            self.pose_bytes += size_of::<ActorPose>() + render_bytes(live.bone_scales.len(),
                live.bone_overrides.len(), live.hidden_surfaces.len(), live.materials.len(), live.attachments.len(), true);
            ensure!(self.pose_bytes <= MAX_DECODED_BYTES, "pose recorder byte limit");
            let hidden_surfaces = live.hidden_surfaces.iter().map(|s| self.intern(s)).collect::<Result<Vec<_>>>()?;
            let materials = live.materials.iter().map(|&(surface, material)| {
                Ok(SurfaceMaterial { surface: self.intern(surface)?, material: self.intern(material)? })
            }).collect::<Result<Vec<_>>>()?;
            let attachments = live.attachments.iter().map(|a| {
                Ok(Attachment { tag: self.intern(a.tag)?, model: self.intern(a.model)?,
                    origin: a.origin, rotation: a.rotation, scale: a.scale, time: a.time })
            }).collect::<Result<Vec<_>>>()?;
            let render = RenderInputs { mouth: live.mouth, mouth_angle: live.mouth_angle,
                publication_time: live.publication_time, dissolve: live.dissolve, power: live.power,
                bone_scales: live.bone_scales.to_vec(),
                bone_overrides: live.bone_overrides.to_vec(), hidden_surfaces, materials, attachments };
            frame.push(ActorPose { slot, origin: a.origin, rotation: a.rotation, scale: a.scale, clip, time: a.time,
                blend_clip, blend_time, blend, flags: a.flags, render });
        }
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
    /// Versioned identity of the pinned scene, actor bindings, and sampled render inputs.
    pub digest: String,
}

impl<'a> Player<'a> {
    #[cfg(test)]
    pub(crate) fn new(manifest: &'a Manifest, track: &'a PoseTrack) -> Result<Self> {
        manifest.validate()?;
        track.validate()?;
        Self::from_validated(manifest, track)
    }

    pub(super) fn from_validated(manifest: &'a Manifest, track: &'a PoseTrack) -> Result<Self> {
        ensure!(manifest.frames as usize == track.frames.len(),
            "manifest frames {} but track has {}", manifest.frames, track.frames.len());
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
        h.update(b"lg-tier-1-digest-v3");
        for label in [&self.manifest.snapshot.sha256, &self.manifest.pose_track.sha256, &self.manifest.map] {
            hash_bytes(&mut h, label.as_bytes());
        }
        h.update([u8::from(self.manifest.entry.is_some())]);
        if let Some(entry) = &self.manifest.entry {
            hash_bytes(&mut h, entry.as_bytes());
        }
        h.update(self.manifest.frame_seconds.to_bits().to_le_bytes());
        self.track.write(|part| h.update(part));
        for n in 0..self.manifest.frames {
            let f = self.frame(n);
            for v in [f.camera.eye, f.camera.target] {
                for c in v.to_array() {
                    h.update(c.to_bits().to_le_bytes());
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_fixture_tier1_decoded_allocation_is_bounded_before_reserve() {
        let mut r = Reader { bytes: &[], at: 0, decoded: MAX_DECODED_BYTES - 4 };
        assert!(r.reserve(4).is_ok());
        assert!(r.reserve(1).is_err());
    }

    #[test]
    fn bench_fixture_tier1_bounded_frames_do_not_bypass_the_total_pose_limit() {
        let pose = ActorPose {
            slot: 0, origin: Vec3::ZERO, rotation: Quat::IDENTITY, scale: 1., clip: 0, time: 0.,
            blend_clip: NO_CLIP, blend_time: 0., blend: 0., flags: 0, render: RenderInputs::default(),
        };
        let frame = (0..1000).map(|slot| ActorPose { slot, ..pose.clone() }).collect::<Vec<_>>();
        let mut track = PoseTrack { strings: vec!["model".into()],
            slots: (0..1000).map(|actor_id| Binding { actor_id, model: 0 }).collect(),
            frames: vec![frame; MAX_POSES / 1000],
        };
        assert!(track.validate().is_ok());
        let mut overflow = pose;
        overflow.slot = 100;
        track.frames.push(vec![overflow]);
        let raw = track.encode();
        assert!(raw.len() <= MAX_TRACK_BYTES);
        assert!(PoseTrack::decode(&raw).unwrap_err().to_string().contains("total pose limit"));
    }
}
