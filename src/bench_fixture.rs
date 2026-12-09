//! Decoupled performance fixtures (v1.3 bench tiers 1 and 2). Host-verified, no input tapes.
//!
//! * Tier 1, scene-anchored render/gather: a pinned save snapshot, a time-parameterized
//!   camera spline and a recorded per-frame actor pose track. Simulation does not run; the
//!   fixture supplies the camera and every actor pose for frame `n`, so gather, skinning and
//!   submit measure equal work across builds whatever gameplay merges change.
//! * Tier 2, seeded live-sim combat: a versioned arena snapshot, a fixed seed and a
//!   goal-scripted bot fight live Card Guards at the fixed 120 Hz step. It reports the sim
//!   subclocks (`encounters`, `movers`, `collision`, `nav`, `body_queries`) and a determinism
//!   digest of every step.
//!
//! `--bench-fixture <manifest.json>` runs either tier headless and writes
//! `private/bench/<name>.json`. Tier 1 there validates and plays the inputs; the viewer hook
//! that consumes them (camera through `bench_camera`, poses at NPC publication) is the next
//! step and is described in `tier1`.
pub(crate) mod tier1;
pub(crate) mod tier2;
#[cfg(test)]
mod tests;

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>> {
    ensure!(fs::metadata(path)?.is_file(), "fixture input must be a regular file");
    let source = File::open(path)?;
    let meta = source.metadata()?;
    ensure!(meta.is_file(), "fixture input must be a regular file");
    ensure!(meta.len() <= max as u64, "fixture input exceeds {max} bytes");
    let mut bytes = Vec::with_capacity(meta.len() as usize + 1);
    source.take(max as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "fixture input exceeds {max} bytes");
    Ok(bytes)
}

fn reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix)
            .is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")))
}

fn validate_name(name: &str) -> Result<()> {
    ensure!((1..=64).contains(&name.len()) && !reserved_name(name)
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "fixture name must be a non-reserved [A-Za-z0-9_-] filename (1..=64 characters)");
    Ok(())
}

pub(super) fn digest_text(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn hash_bytes(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

/// A file the fixture depends on, pinned by content.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PinnedFile {
    pub path: String,
    pub sha256: String,
}

impl PinnedFile {
    fn relative_path(&self) -> Result<PathBuf> {
        let mut path = PathBuf::new();
        // Treat both separators as separators on every platform, including Linux.
        for part in self.path.split(['/', '\\']) {
            ensure!(!part.is_empty() && !matches!(part, "." | "..")
                && !part.contains([':', '\0']) && !part.ends_with(['.', ' '])
                && !reserved_name(part), "pinned path must contain only relative normal components");
            path.push(part);
        }
        Ok(path)
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.path.len() <= 1024 && digest_text(&self.sha256), "invalid fixture file pin");
        self.relative_path()?;
        Ok(())
    }

    /// Check confinement and type before opening or hashing any dependency.
    fn read(&self, base: &Path, max: usize) -> Result<Vec<u8>> {
        self.validate()?;
        let root = base.canonicalize().context("resolve fixture folder")?;
        ensure!(root.is_dir(), "fixture root is not a directory");
        let target = root.join(self.relative_path()?).canonicalize()
            .with_context(|| format!("resolve pinned file {}", self.path))?;
        ensure!(target != root && target.starts_with(&root), "pinned file is outside the fixture folder");
        ensure!(target.is_file(), "pinned input must be a regular file");
        let bytes = read_bounded(&target, max).with_context(|| format!("read {}", self.path))?;
        ensure!(sha256_hex(&bytes) == self.sha256, "pinned file {} changed", self.path);
        Ok(bytes)
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(serde::Deserialize)]
#[serde(tag = "tier", rename_all = "snake_case")]
enum Manifest {
    SceneAnchored(tier1::Manifest),
    LiveSim(tier2::Manifest),
}

/// Asset-independent mode. It is exclusive and is picked before renderer or retail startup.
pub(crate) fn cli_manifest(args: impl IntoIterator<Item = OsString>) -> Result<Option<PathBuf>> {
    let args: Vec<_> = args.into_iter().collect();
    if !args.iter().any(|arg| arg == "--bench-fixture") {
        return Ok(None);
    }
    let [flag, path] = args.as_slice() else {
        anyhow::bail!("usage: --bench-fixture <manifest.json> (standalone mode)");
    };
    ensure!(flag == "--bench-fixture" && !path.is_empty() && !path.to_string_lossy().starts_with('-'),
        "--bench-fixture requires a manifest path, not another option");
    Ok(Some(path.into()))
}

pub(crate) fn run_cli(manifest: &Path) -> Result<()> {
    let root = if cfg!(target_os = "vita") { "ux0:data/alice/private/bench" } else { "private/bench" };
    let (out, digest) = run_to(manifest, Path::new(root))?;
    println!("[lg/bench-fixture] report={} digest={digest}", out.display());
    Ok(())
}

/// Publish only a fully written report. Keep a prior report intact on any failure.
fn publish(out: &Path, bytes: &[u8]) -> Result<()> {
    let name = out.file_name().context("missing report filename")?.to_string_lossy();
    let dir = out.parent().context("missing report directory")?;
    fs::create_dir_all(dir)?;
    for attempt in 0..64 {
        let tmp = dir.join(format!(".{name}.{}.{attempt}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(mut file) => {
                let result = file.write_all(bytes).and_then(|_| file.sync_all());
                drop(file);
                let result = result.and_then(|_| fs::rename(&tmp, out));
                if result.is_err() {
                    let _ = fs::remove_file(&tmp);
                }
                return Ok(result?);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("could not allocate a temporary bench report")
}

/// Run one fixture and write its report into `out_dir`. Returns the report path and digest.
pub(crate) fn run_to(manifest: &Path, out_dir: &Path) -> Result<(PathBuf, String)> {
    let raw = read_bounded(manifest, MAX_MANIFEST_BYTES)
        .with_context(|| format!("read {}", manifest.display()))?;
    let base = manifest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let manifest = serde_json::from_slice::<Manifest>(&raw).context("bench manifest")?;
    drop(raw);
    let (name, report) = match manifest {
        Manifest::SceneAnchored(m) => {
            m.validate()?;
            m.snapshot.read(base, MAX_SNAPSHOT_BYTES)?;
            let track = tier1::PoseTrack::decode(&m.pose_track.read(base, tier1::MAX_TRACK_BYTES)?)?;
            let player = tier1::Player::from_validated(&m, &track)?;
            (m.name.clone(), serde_json::to_value(player.play_headless())?)
        }
        Manifest::LiveSim(m) => {
            let report = tier2::run(&m, &mut tier2::WallClock::default())?;
            (m.name.clone(), serde_json::to_value(report)?)
        }
    };
    let out = out_dir.join(format!("{name}.json"));
    publish(&out, &serde_json::to_vec_pretty(&report)?)?;
    let digest = report.get("digest").and_then(|d| d.as_str()).context("report missing digest")?.to_string();
    Ok((out, digest))
}
