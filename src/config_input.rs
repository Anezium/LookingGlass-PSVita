//! Read-only selection for an absent private configuration file. Supplied bytes
//! and non-NotFound errors never depend on the missing-file policy.
use std::{borrow::Cow, io, path::Path};

pub(crate) const fn mirror_alice_default() -> bool {
    !cfg!(target_os = "vita")
}

#[cfg(feature = "vita_renderer")]
pub(crate) fn mirror_alice_is_default(value: &bool) -> bool {
    *value == mirror_alice_default()
}

#[cfg(feature = "vita_renderer")]
use crate::render::vita_renderer::config as runtime_settings;

pub(crate) fn hit_blood_spray() -> bool {
    runtime_settings().hit_blood_spray
}

pub(crate) fn weapon_scorch_marks() -> bool {
    runtime_settings().weapon_scorch_marks
}

pub(crate) fn blunderbuss_full_density() -> bool {
    runtime_settings().blunderbuss_full_density
}

pub(crate) fn earthquake() -> bool {
    runtime_settings().earthquake
}

// The build without the retained renderer accepts the shared renderer
// settings and ignores retained-only keys in the same file.
#[cfg(not(feature = "vita_renderer"))]
#[derive(serde::Deserialize)]
#[serde(default)]
pub(crate) struct LegacyRendererSettings {
    pub mirror_alice: bool,
    pub render_draw_timing: bool,
    pub hit_blood_spray: bool,
    pub weapon_scorch_marks: bool,
    pub earthquake: bool,
    pub blunderbuss_full_density: bool,
}

#[cfg(not(feature = "vita_renderer"))]
impl Default for LegacyRendererSettings {
    fn default() -> Self {
        Self {
            mirror_alice: mirror_alice_default(),
            render_draw_timing: false,
            hit_blood_spray: true,
            weapon_scorch_marks: true,
            earthquake: true,
            blunderbuss_full_density: !cfg!(target_os = "vita"),
        }
    }
}

#[cfg(not(feature = "vita_renderer"))]
pub(crate) fn runtime_settings() -> &'static LegacyRendererSettings {
    static SETTINGS: std::sync::OnceLock<LegacyRendererSettings> = std::sync::OnceLock::new();
    SETTINGS.get_or_init(|| {
        let path = if cfg!(target_os = "vita") {
            "ux0:data/alice/private/vita_renderer.json"
        } else {
            "private/vita_renderer.json"
        };
        match read(Path::new(path), MissingFile::OriginalDefaults, &[]) {
            Ok(Some(bytes)) => match serde_json::from_slice(&bytes) {
                Ok(settings) => settings,
                Err(error) => {
                    eprintln!("[lg/config] invalid renderer settings in {path}: {error}");
                    LegacyRendererSettings::default()
                }
            },
            Ok(None) => LegacyRendererSettings::default(),
            Err(error) => {
                eprintln!("[lg/config] cannot read renderer settings in {path}: {error}");
                LegacyRendererSettings::default()
            }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MissingFile {
    OriginalDefaults,
    CompiledRelease,
}

impl MissingFile {
    pub(crate) const fn for_platform() -> Self {
        #[cfg(target_os = "vita")]
        {
            Self::CompiledRelease
        }
        #[cfg(not(target_os = "vita"))]
        {
            Self::OriginalDefaults
        }
    }
}

pub(crate) fn read<'a>(
    path: &Path,
    missing: MissingFile,
    release: &'a [u8],
) -> io::Result<Option<Cow<'a, [u8]>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(Cow::Owned(bytes))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(match missing {
            MissingFile::OriginalDefaults => None,
            MissingFile::CompiledRelease => Some(Cow::Borrowed(release)),
        }),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub(crate) struct TestDir(pub(crate) std::path::PathBuf);
#[cfg(test)]
impl TestDir {
    pub(crate) fn new(label: &str) -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "lg-release-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[cfg(all(test, not(feature = "vita_renderer")))]
#[test]
fn legacy_renderer_accepts_mirror_flag_and_diagnostics() {
    let defaults: LegacyRendererSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(defaults.mirror_alice, mirror_alice_default());
    assert!(!defaults.render_draw_timing);
    let off: LegacyRendererSettings = serde_json::from_str(
        r#"{"mirror_alice":false,"render_draw_timing":true,"renderer":"legacy"}"#).unwrap();
    assert!(!off.mirror_alice);
    assert!(off.render_draw_timing);
    assert!(serde_json::from_str::<LegacyRendererSettings>(r#"{"mirror_alice":1}"#).is_err());
}

#[cfg(all(test, not(feature = "vita_renderer")))]
#[test]
fn legacy_renderer_can_choose_either_blunderbuss_density() {
    let settings = |json| serde_json::from_str::<LegacyRendererSettings>(json);
    assert_eq!(settings("{}").unwrap().blunderbuss_full_density, !cfg!(target_os = "vita"));
    assert!(!settings(r#"{"blunderbuss_full_density":false}"#).unwrap().blunderbuss_full_density);
    assert!(settings(r#"{"blunderbuss_full_density":true}"#).unwrap().blunderbuss_full_density);
    assert!(settings(r#"{"blunderbuss_full_density":0}"#).is_err());
}

#[cfg(all(test, not(feature = "vita_renderer")))]
#[test]
fn legacy_renderer_accepts_independent_combat_measurement_keys() {
    let effects = |c: LegacyRendererSettings| [c.hit_blood_spray, c.weapon_scorch_marks, c.earthquake];
    assert_eq!(effects(serde_json::from_str("{}").unwrap()), [true; 3]);
    for (index, key) in ["hit_blood_spray", "weapon_scorch_marks", "earthquake"].into_iter().enumerate() {
        let mut expected = [true; 3];
        expected[index] = false;
        let text = format!(r#"{{"{key}":false,"renderer":"legacy"}}"#);
        assert_eq!(effects(serde_json::from_str(&text).unwrap()), expected);
        let text = format!(r#"{{"{key}":null}}"#);
        assert!(serde_json::from_str::<LegacyRendererSettings>(&text).is_err());
    }
}
