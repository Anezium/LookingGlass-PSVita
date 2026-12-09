//! Startup-only, opt-in visual simulation compromises. Defaults preserve sim8.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{path::{Path, PathBuf}, sync::OnceLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PuffCollide {
    #[default]
    All,
    Moving,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub puff_cap: usize,
    pub puff_collide: PuffCollide,
    pub puff_sweep_every: u32,
    pub anim_cull: bool,
    pub anim_far_distance: Option<f32>,
    pub anim_far_every: u32,
    pub mover_far_every: u32,
    /// v1.3 pilot: Card Guard think, sight and pain/attack timers run on 50 ms server frames
    /// while their movement stays at 120 Hz. Omitted when off so S22 configs, logs and
    /// replay headers keep their exact bytes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ai_server_clock: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            puff_cap: 4096,
            puff_collide: PuffCollide::All,
            puff_sweep_every: 1,
            anim_cull: false,
            anim_far_distance: None,
            anim_far_every: 1,
            mover_far_every: 1,
            ai_server_clock: false,
        }
    }
}
impl Config {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        // Serde also accepts a struct as a sequence; configuration must be an object.
        ensure!(serde_json::from_slice::<serde_json::Value>(bytes)?.is_object(),
            "vita_sim configuration must be a JSON object");
        let config: Self = serde_json::from_slice(bytes)?;
        ensure!(config.puff_cap <= 4096, "puff_cap must be between 0 and 4096");
        for (name, value) in [
            ("puff_sweep_every", config.puff_sweep_every),
            ("anim_far_every", config.anim_far_every),
            ("mover_far_every", config.mover_far_every),
        ] {
            ensure!((1..=120).contains(&value), "{name} must be between 1 and 120");
        }
        ensure!(config.anim_far_distance.is_none_or(|d| d.is_finite() && d >= 0.),
            "anim_far_distance must be null or a finite nonnegative distance");
        Ok(config)
    }
    fn read(path: &Path) -> Result<Self> {
        Self::read_with_missing(path, crate::config_input::MissingFile::for_platform())
    }
    fn read_with_missing(path: &Path, missing: crate::config_input::MissingFile) -> Result<Self> {
        match crate::config_input::read(path, missing, include_bytes!("../configs/vita-sim/vita-sim-release.json"))
            .with_context(|| format!("Cannot read {}", path.display()))?
        {
            Some(bytes) => {
                if matches!(bytes, std::borrow::Cow::Borrowed(_)) {
                    eprintln!("[lg/vita-sim] missing config {}; source=compiled-release", path.display());
                }
                Self::parse(&bytes).with_context(|| format!("Invalid {}", path.display()))
            }
            None => Ok(Self::default()),
        }
    }
}
static CONFIG: OnceLock<Config> = OnceLock::new();
pub fn effective() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}
pub fn path(save_dir: &Path) -> PathBuf {
    #[cfg(target_os = "vita")]
    { let _ = save_dir; PathBuf::from("ux0:data/alice/private/vita_sim.json") }
    #[cfg(not(target_os = "vita"))]
    { save_dir.parent().unwrap_or(Path::new("private")).join("vita_sim.json") }
}
pub fn initialize(save_dir: &Path) {
    CONFIG.get_or_init(|| {
        let config = Config::read(&path(save_dir)).unwrap_or_else(|error| {
            eprintln!("[lg/vita-sim] error {error:#}; using full defaults");
            Config::default()
        });
        println!("[lg/vita-sim] config {}", serde_json::to_string(&config).expect("finite config"));
        config
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_fallback_sim_missing_only_and_read_only() {
        use crate::config_input::{MissingFile, TestDir};
        let dir = TestDir::new("sim");
        let missing = dir.0.join("absent-parent/vita_sim.json");
        let release = include_bytes!("../configs/vita-sim/vita-sim-release.json");
        assert_eq!(Config::read_with_missing(&missing, MissingFile::CompiledRelease).unwrap(), Config::parse(release).unwrap());
        assert_eq!(Config::read_with_missing(&missing, MissingFile::OriginalDefaults).unwrap(), Config::default());
        #[cfg(not(target_os = "vita"))]
        assert_eq!(Config::read(&missing).unwrap(), Config::default());
        assert!(!missing.parent().unwrap().exists());
        let supplied = dir.0.join("supplied.json");
        for bytes in [b"{}".as_slice(), br#"{"puff_cap":256,"puff_collide":"moving"}"#, release] {
            std::fs::write(&supplied, bytes).unwrap();
            for policy in [MissingFile::OriginalDefaults, MissingFile::CompiledRelease] {
                assert_eq!(Config::read_with_missing(&supplied, policy).unwrap(), Config::parse(bytes).unwrap());
                assert_eq!(std::fs::read(&supplied).unwrap(), bytes);
            }
        }
        for bytes in [b"{".as_slice(), br#"{"unknown_release_key":true}"#, br#"{"puff_cap":4097}"#] {
            std::fs::write(&supplied, bytes).unwrap();
            for policy in [MissingFile::OriginalDefaults, MissingFile::CompiledRelease] {
                assert!(Config::read_with_missing(&supplied, policy).is_err());
                assert_eq!(Config::read_with_missing(&supplied, policy).unwrap_or_default(), Config::default());
                assert_eq!(std::fs::read(&supplied).unwrap(), bytes);
            }
        }
        for policy in [MissingFile::OriginalDefaults, MissingFile::CompiledRelease] {
            assert!(Config::read_with_missing(&dir.0, policy).is_err());
        }
    }
    #[test]
    fn release_fallback_sim_is_complete_and_exact_owner_input() {
        use sha2::{Digest, Sha256};
        let bytes = include_bytes!("../configs/vita-sim/vita-sim-release.json");
        assert_eq!(format!("{:x}", Sha256::digest(bytes)), "fa64b0c5b79c52d8e028f7fc9d0d3dd2eec57b7641dfc8f76b34212bdcb3334b");
        assert_eq!(bytes, include_bytes!("../configs/vita-sim/vita-sim-all.json"));
        let raw: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let defaults = serde_json::to_value(Config::default()).unwrap();
        assert_eq!(raw.as_object().unwrap().keys().collect::<Vec<_>>(), defaults.as_object().unwrap().keys().collect::<Vec<_>>());
        assert_eq!(Config::parse(bytes).unwrap(), Config {
            puff_cap: 128, puff_collide: PuffCollide::None, puff_sweep_every: 4,
            anim_cull: true, anim_far_distance: Some(800.), anim_far_every: 4, mover_far_every: 4,
            ai_server_clock: false,
        });
    }
    #[test]
    fn strict_config_defaults_and_partial_override() {
        assert_eq!(Config::parse(b"{}").unwrap(), Config::default());
        let c = Config::parse(br#"{"puff_cap":128}"#).unwrap();
        assert_eq!(c, Config { puff_cap: 128, ..Config::default() });
        assert_eq!(Config::parse(&serde_json::to_vec(&c).unwrap()).unwrap(), c);
    }
    #[test]
    fn ai_server_clock_is_opt_in_and_absent_from_key_off_bytes() {
        let off = serde_json::to_string(&Config::default()).unwrap();
        assert!(!off.contains("ai_server_clock"));
        let on = Config::parse(br#"{"ai_server_clock":true}"#).unwrap();
        assert_eq!(on, Config { ai_server_clock: true, ..Config::default() });
        assert!(serde_json::to_string(&on).unwrap().contains(r#""ai_server_clock":true"#));
        assert_eq!(Config::parse(&serde_json::to_vec(&on).unwrap()).unwrap(), on);
        assert!(Config::parse(br#"{"ai_server_clock":1}"#).is_err());
        let release = Config::parse(include_bytes!("../configs/vita-sim/vita-sim-release.json")).unwrap();
        assert!(!release.ai_server_clock);
    }
    #[test]
    fn invalid_config_rejects_whole_document() {
        for s in [r#"{"unknown":true}"#, r#"{"puff_cap":4097}"#,
            r#"{"puff_cap":-1}"#, r#"{"puff_cap":1.5}"#, r#"{"puff_collide":"fast"}"#,
            r#"{"puff_sweep_every":0}"#, r#"{"anim_far_every":121}"#,
            r#"{"mover_far_every":0}"#, r#"{"anim_far_distance":-1}"#,
            r#"{"anim_far_distance":1e100}"#, r#"{"anim_cull":1}"#,
            r#"{"puff_cap":128,"puff_cap":256}"#, "[]", "null", "{", "{}{}"] {
            assert!(Config::parse(s.as_bytes()).is_err(), "{s}");
        }
    }
    #[test]
    fn file_errors_and_missing_file_use_full_defaults() {
        let dir = std::env::temp_dir().join(format!("lg-sim9-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("vita_sim.json");
        assert_eq!(Config::read(&file).unwrap(), Config::default());
        std::fs::write(&file, br#"{"puff_cap":128,"typo":2}"#).unwrap();
        assert_eq!(Config::read(&file).unwrap_or_default(), Config::default());
        assert!(Config::read(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn packaged_presets_pass_the_same_strict_parser() {
        for bytes in [
            include_bytes!("../configs/vita-sim/vita-sim-defaults.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-puff-cap.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-puff-collide.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-puff-collide-none.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-puff-sweep-every.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-anim-cull.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-anim-far-distance.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-anim-far-every.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-mover-far-every.json").as_slice(),
            include_bytes!("../configs/vita-sim/vita-sim-all.json").as_slice(),
        ] { Config::parse(bytes).unwrap(); }
    }
    #[test]
    fn host_config_is_next_to_save_folder() {
        assert_eq!(path(Path::new("private/saves")), PathBuf::from("private/vita_sim.json"));
        assert_eq!(path(Path::new("/tmp/game/private/saves")), PathBuf::from("/tmp/game/private/vita_sim.json"));
    }
}
