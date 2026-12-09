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
use std::path::{Path, PathBuf};

/// A file the fixture depends on, pinned by content.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PinnedFile {
    pub path: String,
    pub sha256: String,
}

impl PinnedFile {
    /// Read relative to the manifest folder and refuse any byte change.
    pub(crate) fn read(&self, base: &Path) -> Result<Vec<u8>> {
        ensure!(!self.path.is_empty() && !self.path.contains(".."), "pinned path must stay inside the fixture folder");
        let bytes = std::fs::read(base.join(&self.path)).with_context(|| format!("read {}", self.path))?;
        let got = sha256_hex(&bytes);
        ensure!(got == self.sha256, "{} changed: sha256 {got}, pinned {}", self.path, self.sha256);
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

/// `--bench-fixture <manifest.json>`: run one fixture and write `private/bench/<name>.json`.
pub(crate) fn run_cli(manifest: &Path) -> Result<()> {
    let (out, digest) = run_to(manifest, Path::new("private/bench"))?;
    println!("[lg/bench-fixture] report={} digest={digest}", out.display());
    Ok(())
}

/// Run one fixture and write its report into `out_dir`. Returns the report path and digest.
pub(crate) fn run_to(manifest: &Path, out_dir: &Path) -> Result<(PathBuf, String)> {
    let raw = std::fs::read(manifest).with_context(|| format!("read {}", manifest.display()))?;
    let base = manifest.parent().unwrap_or(Path::new("."));
    let (name, report) = match serde_json::from_slice::<Manifest>(&raw).context("bench manifest")? {
        Manifest::SceneAnchored(m) => {
            let track = tier1::PoseTrack::decode(&m.pose_track.read(base)?)?;
            m.snapshot.read(base)?;
            let player = tier1::Player::new(&m, &track)?;
            (m.name.clone(), serde_json::to_value(player.play_headless())?)
        }
        Manifest::LiveSim(m) => {
            let report = tier2::run(&m, &mut tier2::WallClock::default())?;
            (m.name.clone(), serde_json::to_value(report)?)
        }
    };
    ensure!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') && !name.is_empty(),
        "fixture name must be [A-Za-z0-9_-]+");
    std::fs::create_dir_all(out_dir)?;
    let out = out_dir.join(format!("{name}.json"));
    std::fs::write(&out, serde_json::to_vec_pretty(&report)?)?;
    let digest = report.get("digest").and_then(|d| d.as_str()).unwrap_or_default().to_string();
    Ok((out, digest))
}
