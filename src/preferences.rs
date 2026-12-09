//! Runtime preferences, independent of campaign saves and original engine cvars.
use crate::assets::{PackFilename, PackLanguage};
use anyhow::{ensure, Result};
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(target_os = "vita")]
pub fn path(name: &str) -> PathBuf {
    PathBuf::from("ux0:data/alice/private").join(name)
}

#[cfg(not(target_os = "vita"))]
pub fn path(name: &str) -> PathBuf {
    std::env::var_os("LOOKING_GLASS_SETTINGS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("private"))
        .join(name)
}

pub const SIZES: [(u32, u32); 8] = [
    (800, 600),
    (1024, 768),
    (1200, 680),
    (1280, 720),
    (1600, 900),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
];
// Keep the first eight indices stable when migrating preferences from 0.31.
pub const BINDINGS: &[(&str, &str)] = &[
    ("Forward", "W"),
    ("Backward", "S"),
    ("Step left", "A"),
    ("Step right", "D"),
    ("Jump / climb", "Space"),
    ("Interact", "E"),
    ("Run / walk", "Shift"),
    ("Cheshire hint", "C"),
    ("Dive / descend", "Ctrl"),
    ("Primary attack", "Mouse 1"),
    ("Alternate attack", "Mouse 2"),
    ("Previous toy", "Wheel Up"),
    ("Next toy", "Wheel Down"),
    ("Change view", "V"),
    ("Inventory", "I"),
    ("Choose level", "Tab"),
    ("Help", "H"),
    ("Pause", "P"),
    ("Safe footing", "R"),
    ("Retry / skip scene", "Enter"),
    ("Quick save", "F5"),
    ("Quick load", "F9"),
    ("Restart level", "Home"),
    ("Mute sound", "M"),
    ("Look left", "Left"),
    ("Look right", "Right"),
    ("Look up", "Up"),
    ("Look down", "Down"),
    ("Vorpal Blade", "1"),
    ("Cards", "2"),
    ("Mallet", "3"),
    ("Jackbomb", "4"),
    ("Ice Wand", "5"),
    ("Jacks", "6"),
    ("Demon Dice", "7"),
    ("Eye Staff", "8"),
    ("Blunderbuss", "9"),
    ("Pocket Watch", "0"),
];
fn pad_defaults() -> Vec<String> {
    BINDINGS
        .iter()
        .map(|(_, key)| {
            match *key {
                "Space" => "A",
                "E" => "X",
                "Shift" => "L Stick",
                "C" => "D Up",
                "Ctrl" => "B",
                "Mouse 1" => "RT",
                "Mouse 2" => "LT",
                "Wheel Up" => "LB",
                "Wheel Down" => "RB",
                "V" => "R Stick",
                "I" => "Y",
                "Tab" => "Back",
                "H" => "D Down",
                "P" => "D Right",
                "R" => "D Left",
                _ => "None",
            }
            .to_owned()
        })
        .collect()
}

pub const GAMMA_MIN: f32 = 0.5;
pub const GAMMA_MAX: f32 = 1.5;

fn neutral_gamma(gamma: &f32) -> bool {
    *gamma == 1.
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageChoice {
    #[default]
    Auto,
    English,
    French,
    German,
    Spanish,
    Custom(PackFilename),
}

impl LanguageChoice {
    #[cfg(test)]
    pub const ALL: [Self; 5] = [Self::Auto, Self::English, Self::French, Self::German, Self::Spanish];

    pub fn label(&self) -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed(match self {
            Self::Auto => "Auto",
            Self::English => "English",
            Self::French => "French",
            Self::German => "German",
            Self::Spanish => "Spanish",
            Self::Custom(filename) => return PackLanguage::label_for_filename(filename),
        })
    }

    fn from_pack(pack: PackLanguage) -> Self {
        match pack {
            PackLanguage::French => Self::French,
            PackLanguage::German => Self::German,
            PackLanguage::Spanish => Self::Spanish,
            PackLanguage::Custom(filename) => Self::Custom(filename),
        }
    }

    fn position(&self, available: &[PackLanguage]) -> Option<usize> {
        let filename = match self {
            Self::Auto | Self::English => return None,
            Self::French => PackLanguage::FRENCH_FILE,
            Self::German => PackLanguage::GERMAN_FILE,
            Self::Spanish => PackLanguage::SPANISH_FILE,
            Self::Custom(filename) => filename.as_str(),
        };
        available.iter().position(|pack| pack.filename() == filename).or_else(|| {
            // Legacy preferences still find the official file if its casing was changed.
            if matches!(self, Self::Custom(_)) {
                return None;
            }
            available.iter().position(|pack| pack.filename().eq_ignore_ascii_case(filename))
        })
    }

    pub fn installed(&self, available: &[PackLanguage]) -> bool {
        matches!(self, Self::Auto | Self::English) || self.position(available).is_some()
    }

    pub fn next(&self, available: &[PackLanguage], direction: i32) -> Self {
        let index = if *self == Self::Auto {
            0
        } else {
            self.position(available).map_or(1, |i| i + 2)
        };
        match (index as i32 + direction.signum()).rem_euclid(available.len() as i32 + 2) as usize {
            0 => Self::Auto,
            1 => Self::English,
            i => Self::from_pack(available[i - 2].clone()),
        }
    }

    pub fn resolve(
        &self,
        override_pack: Option<PackLanguage>,
        available: &[PackLanguage],
        system_pack: impl FnOnce() -> Option<PackLanguage>,
    ) -> Option<PackLanguage> {
        match override_pack {
            Some(pack) => Self::from_pack(pack).position(available),
            None if *self == Self::Auto => Self::from_pack(system_pack()?).position(available),
            None => self.position(available),
        }
        .map(|i| available[i].clone())
    }
}

#[cfg(any(test, target_os = "vita"))]
fn vita_language(lang: i32) -> Option<PackLanguage> {
    // VitaSDK psp2/system_param.h: SCE_SYSTEM_PARAM_LANG_{FRENCH,SPANISH,GERMAN}.
    match lang {
        2 => Some(PackLanguage::French),
        3 => Some(PackLanguage::Spanish),
        4 => Some(PackLanguage::German),
        _ => None,
    }
}

pub fn system_language() -> Option<PackLanguage> {
    #[cfg(target_os = "vita")]
    {
        // psp2/apputil.h requires zeroed, 4-byte aligned 0x40/0x28 parameter structs.
        #[link(name = "SceAppUtil_stub", kind = "static", modifiers = "-bundle")]
        unsafe extern "C" {
            fn sceAppUtilInit(init: *mut [u32; 16], boot: *mut [u32; 10]) -> i32;
            fn sceAppUtilShutdown() -> i32;
            fn sceAppUtilSystemParamGetInt(param: u32, value: *mut i32) -> i32;
        }
        const SCE_SYSTEM_PARAM_ID_LANG: u32 = 1;
        let mut lang = 0;
        // Reuse an existing AppUtil session. Only shut down one we initialized.
        unsafe {
            if sceAppUtilSystemParamGetInt(SCE_SYSTEM_PARAM_ID_LANG, &mut lang) < 0 {
                let owned = sceAppUtilInit(&mut [0; 16], &mut [0; 10]) == 0;
                let status = sceAppUtilSystemParamGetInt(SCE_SYSTEM_PARAM_ID_LANG, &mut lang);
                if owned {
                    sceAppUtilShutdown();
                }
                if status < 0 {
                    return None;
                }
            }
        }
        vita_language(lang)
    }
    #[cfg(not(target_os = "vita"))]
    None
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleFont {
    #[default]
    Original,
    Clean,
}

impl SubtitleFont {
    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Clean => "Clean",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Original => Self::Clean,
            Self::Clean => Self::Original,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PromptIcons {
    Text,
    #[default]
    Icons,
}

impl PromptIcons {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Icons => "Icons",
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::Text => Self::Icons,
            Self::Icons => Self::Text,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMode {
    #[default]
    #[serde(alias = "modern")]
    Modern,
    #[serde(alias = "original")]
    Original,
}

impl ControlMode {
    fn is_modern(&self) -> bool { *self == Self::Modern }

    pub fn label(self) -> &'static str {
        match self { Self::Modern => "Modern", Self::Original => "Original" }
    }

    pub fn next(self) -> Self {
        match self { Self::Modern => Self::Original, Self::Original => Self::Modern }
    }

    /// The Camera Distance slider's range. Original uses the retail Game Options
    /// slider (pak0 ui/controls.urc:1029-1032).
    pub fn camera_distance_range(self) -> (f32, f32) {
        match self { Self::Modern => (80., 220.), Self::Original => (76., 192.) }
    }

    /// The follow distance a mode draws with. Original keeps a distance saved
    /// under Modern inside its own slider; Modern is unchanged.
    pub fn camera_distance(self, preferred: f32) -> f32 {
        match self {
            Self::Modern => preferred,
            Self::Original => {
                let (min, max) = self.camera_distance_range();
                preferred.clamp(min, max)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub resolution: usize,
    pub fullscreen: bool,
    #[serde(skip_serializing_if = "neutral_gamma")]
    pub gamma: f32,
    pub sensitivity: f32,
    pub invert_mouse: bool,
    pub camera_distance: f32,
    #[serde(skip_serializing_if = "ControlMode::is_modern")]
    pub controls: ControlMode,
    pub always_run: bool,
    pub subtitles: bool,
    pub subtitle_font: SubtitleFont,
    pub(crate) prompt_icons: PromptIcons,
    /// The port's Rage Box / Pocket Watch countdown text on the HUD. The 2011 release draws
    /// no such text; off matches it for side-by-side captures.
    #[serde(skip_serializing_if = "hud_timers_enabled")]
    pub hud_timers: bool,
    pub language: LanguageChoice,
    /// Unset keeps the built-in profile or an existing diagnostic override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vita_cap_30: Option<bool>,
    pub bindings: Vec<String>,
    pub pad_bindings: Vec<String>,
    pub pad_sensitivity: f32,
    pub pad_deadzone: f32,
    pub invert_pad: bool,
}
fn hud_timers_enabled(enabled: &bool) -> bool {
    *enabled
}

impl Default for Preferences {
    fn default() -> Self {
        let mut preferences = Self {
            resolution: 2,
            fullscreen: false,
            gamma: 1.,
            sensitivity: 1.,
            invert_mouse: false,
            camera_distance: crate::camera::DEFAULT_DISTANCE,
            controls: ControlMode::Modern,
            always_run: false,
            subtitles: true,
            subtitle_font: SubtitleFont::default(),
            prompt_icons: PromptIcons::default(),
            hud_timers: true,
            language: LanguageChoice::Auto,
            vita_cap_30: None,
            bindings: BINDINGS.iter().map(|(_, key)| (*key).to_owned()).collect(),
            pad_bindings: pad_defaults(),
            pad_sensitivity: 1.,
            pad_deadzone: 0.24,
            invert_pad: false,
        };
        if cfg!(target_os = "vita") { preferences.apply_vita_preset(); }
        preferences
    }
}
impl Preferences {
    pub(crate) fn show_prompt_icons(&self, handheld: bool) -> bool {
        handheld && self.prompt_icons == PromptIcons::Icons
    }

    /// Physical handheld keys emitted by the pinned miniquad Vita backend.
    /// Also available on the host for functional emulation of the same layout.
    pub fn apply_vita_preset(&mut self) {
        self.bindings = BINDINGS.iter().map(|(_, original)| match *original {
            "W" | "S" | "A" | "D" | "Tab" => *original,
            "Space" => "Enter", // Cross: jump, plus fixed menu confirm.
            "E" => "Space", // Square: use.
            "Enter" => "E", // Triangle: retry / skip.
            "Mouse 1" => "Ctrl",
            "Mouse 2" => "Shift",
            "Wheel Up" => "Left",
            "Wheel Down" => "Right",
            "Ctrl" => "Backspace",
            "C" => "Up",
            "I" => "Down",
            _ => "None",
        }.to_owned()).collect();
    }
    pub fn vita_emulation() -> bool {
        cfg!(target_os = "vita") || std::env::var_os("LOOKING_GLASS_VITA_CONTROLS").is_some()
    }
    fn validate(&self) -> Result<()> {
        ensure!(self.resolution < SIZES.len(), "Invalid display size");
        ensure!((GAMMA_MIN..=GAMMA_MAX).contains(&self.gamma), "Invalid brightness");
        ensure!(
            self.sensitivity.is_finite() && (0.2..=3.).contains(&self.sensitivity),
            "Invalid sensitivity"
        );
        ensure!(
            self.camera_distance.is_finite() && (0. ..=1024.).contains(&self.camera_distance),
            "Invalid camera distance"
        );
        ensure!(
            self.bindings.len() == BINDINGS.len() && self.pad_bindings.len() == BINDINGS.len(),
            "Invalid bindings length"
        );
        ensure!(
            self.pad_sensitivity.is_finite() && (0.2..=3.).contains(&self.pad_sensitivity),
            "Invalid controller sensitivity"
        );
        ensure!(
            self.pad_deadzone.is_finite() && (0.1..=0.4).contains(&self.pad_deadzone),
            "Invalid controller deadzone"
        );
        for (i, key) in self.bindings.iter().enumerate() {
            ensure!(
                crate::input::valid_binding(key)
                    && (key == "None" || !self.bindings[..i].contains(key)),
                "Invalid or duplicate key binding"
            );
        }
        for (i, key) in self.pad_bindings.iter().enumerate() {
            ensure!(
                key == "None"
                    || (crate::input::PAD_BUTTONS.iter().any(|(s, _)| s == key)
                        && !self.pad_bindings[..i].contains(key)),
                "Invalid or duplicate controller binding"
            );
        }
        Ok(())
    }
    pub fn load() -> Self {
        let mut preferences = std::fs::read(path("preferences.json"))
            .ok()
            .and_then(|b| Self::parse(&b).ok())
            .unwrap_or_default();
        // Migrate the untouched desktop defaults used by older Vita builds.
        // Explicit custom layouts survive both on Vita and under host emulation.
        let desktop_defaults: Vec<String> = BINDINGS.iter().map(|(_, key)| (*key).into()).collect();
        if Self::vita_emulation() && preferences.bindings == desktop_defaults {
            preferences.apply_vita_preset();
        }
        preferences
    }
    fn parse(b: &[u8]) -> Result<Self> {
        let mut p: Self = serde_json::from_slice(b)?;
        // Preserve every older user binding. New actions that collide start unbound.
        for (_, default) in BINDINGS.iter().skip(p.bindings.len()) {
            p.bindings.push(
                if p.bindings.iter().any(|key| key == default) {
                    "None"
                } else {
                    default
                }
                .to_string(),
            );
        }
        for default in pad_defaults().into_iter().skip(p.pad_bindings.len()) {
            p.pad_bindings.push(if p.pad_bindings.contains(&default) {
                "None".into()
            } else {
                default
            });
        }
        p.validate()?;
        Ok(p)
    }
    pub fn save(&self) -> Result<()> {
        self.validate()?;
        let path = path("preferences.json");
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
    pub fn display(&self) {
        set_fullscreen(self.fullscreen);
        if !self.fullscreen {
            let (w, h) = SIZES[self.resolution];
            // Menu resolutions are framebuffer pixels, independent of desktop DPI.
            // Fullscreen remains borderless at the desktop's native resolution.
            miniquad::window::set_window_size(w, h);
        }
    }
    pub fn bind(&mut self, row: usize, name: &str, pad: bool) -> bool {
        if row >= BINDINGS.len()
            || if pad {
                name != "None" && !crate::input::PAD_BUTTONS.iter().any(|(s, _)| *s == name)
            } else {
                !crate::input::valid_binding(name)
            }
        {
            return false;
        }
        let bindings = if pad {
            &mut self.pad_bindings
        } else {
            &mut self.bindings
        };
        if let Some(other) = bindings.iter().position(|k| k == name && name != "None") {
            bindings.swap(row, other);
        } else {
            bindings[row] = name.to_owned();
        }
        true
    }
    pub fn run(&self, shift: bool) -> bool {
        self.always_run != shift
    }
    pub fn controls_text(&self, text: &str) -> String {
        text.split(' ')
            .map(|word| {
                BINDINGS
                    .iter()
                    .position(|(_, key)| *key == word)
                    .map_or(word, |i| &self.bindings[i])
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handheld_preset_is_complete_unique_and_roundtrips() {
        let mut p = Preferences::default();
        p.apply_vita_preset();
        p.validate().unwrap();
        for (action, physical) in [("Mouse 1", "Ctrl"), ("Mouse 2", "Shift"),
            ("Wheel Up", "Left"), ("Wheel Down", "Right"), ("Space", "Enter"),
            ("E", "Space"), ("Ctrl", "Backspace"), ("Enter", "E"),
            ("C", "Up"), ("I", "Down"), ("Tab", "Tab")] {
            let row = BINDINGS.iter().position(|(_, key)| *key == action).unwrap();
            assert_eq!(p.bindings[row], physical);
        }
        assert!(!p.run(false));
        assert_eq!(Preferences::parse(&serde_json::to_vec(&p).unwrap()).unwrap(), p);
    }
    #[test]
    fn original_controls_are_persisted_without_rewriting_modern_preferences() {
        let old_json = br#"{"camera_distance":164,"always_run":true}"#;
        let mut prefs = Preferences::parse(old_json).unwrap();
        assert_eq!(prefs.controls, ControlMode::Modern);
        let old = serde_json::to_value(&prefs).unwrap();
        assert!(old.get("controls").is_none());
        prefs.controls = ControlMode::Original;
        let mut saved = serde_json::to_value(&prefs).unwrap();
        assert_eq!(saved["controls"], "Original");
        assert_eq!(Preferences::parse(&serde_json::to_vec(&saved).unwrap()).unwrap(), prefs);
        saved.as_object_mut().unwrap().remove("controls");
        assert_eq!(old, saved);
    }
    #[test]
    fn original_camera_distance_stays_inside_the_retail_slider() {
        assert_eq!(ControlMode::Modern.camera_distance(220.), 220.);
        assert_eq!(ControlMode::Modern.camera_distance(80.), 80.);
        assert_eq!(ControlMode::Original.camera_distance(220.), 192.);
        assert_eq!(ControlMode::Original.camera_distance(80.), 80.);
        assert_eq!(ControlMode::Original.camera_distance(50.), 76.);
    }

    #[test]
    fn handheld_walk_modifier_survives_reload_in_both_modes() {
        let row = BINDINGS.iter().position(|(_, key)| *key == "Shift").unwrap();
        for always_run in [false, true] {
            let mut p = Preferences::default();
            p.apply_vita_preset();
            p.always_run = always_run;
            p.bindings[row] = "H".into();
            let saved = Preferences::parse(&serde_json::to_vec(&p).unwrap()).unwrap();
            assert_eq!(saved.bindings[row], "H");
            assert_eq!(saved.run(true), !always_run);
        }
    }

    #[test]
    fn prompt_icons_default_for_old_files_and_both_choices_roundtrip() {
        let old = Preferences::parse(b"{}").unwrap();
        assert_eq!(old.prompt_icons, PromptIcons::Icons);
        assert!(old.show_prompt_icons(true));
        assert!(!old.show_prompt_icons(false));
        for (prompt_icons, value) in [(PromptIcons::Text, "text"), (PromptIcons::Icons, "icons")] {
            let prefs = Preferences { prompt_icons, ..Preferences::default() };
            let json = serde_json::to_value(&prefs).unwrap();
            assert_eq!(json["prompt_icons"], value);
            let restored = Preferences::parse(&serde_json::to_vec_pretty(&prefs).unwrap()).unwrap();
            assert_eq!(restored, prefs);
            assert_eq!(restored.show_prompt_icons(true), prompt_icons == PromptIcons::Icons);
            assert!(!restored.show_prompt_icons(false));
        }
    }

    #[test]
    fn hud_timers_default_on_for_old_files_and_both_choices_roundtrip() {
        let old = Preferences::parse(br#"{"always_run":true}"#).unwrap();
        assert!(old.hud_timers && old.always_run);
        for hud_timers in [false, true] {
            let p = Preferences { hud_timers, ..old.clone() };
            let saved = serde_json::to_vec_pretty(&p).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&saved).unwrap();
            if hud_timers {
                assert!(value.get("hud_timers").is_none());
            } else {
                assert_eq!(value["hud_timers"], false);
            }
            assert_eq!(Preferences::parse(&saved).unwrap(), p);
        }
        assert!(Preferences::parse(br#"{"hud_timers":true}"#).unwrap().hud_timers);
        assert!(Preferences::parse(br#"{"hud_timers":"off"}"#).is_err());
    }

    #[test]
    fn subtitle_font_roundtrips_and_old_preferences_keep_original() {
        let old = Preferences::parse(br#"{"subtitles":false,"always_run":true}"#).unwrap();
        assert_eq!(old.subtitle_font, SubtitleFont::Original);
        assert!(!old.subtitles && old.always_run);
        for (subtitle_font, name) in [(SubtitleFont::Original, "original"), (SubtitleFont::Clean, "clean")] {
            let mut p = Preferences { subtitle_font, ..old.clone() };
            p.apply_vita_preset();
            let value = serde_json::to_value(&p).unwrap();
            assert_eq!(value["subtitle_font"], name);
            assert_eq!(Preferences::parse(&serde_json::to_vec(&value).unwrap()).unwrap(), p);
        }
    }

    #[test]
    fn vita_frame_limit_preserves_old_preferences_and_roundtrips_both_choices() {
        let old = Preferences::parse(br#"{"always_run":true}"#).unwrap();
        assert_eq!(old.vita_cap_30, None);
        assert!(serde_json::to_value(&old).unwrap().get("vita_cap_30").is_none());
        for cap in [false, true] {
            let p = Preferences { vita_cap_30: Some(cap), ..old.clone() };
            assert_eq!(Preferences::parse(&serde_json::to_vec(&p).unwrap()).unwrap(), p);
        }
    }

    #[test]
    fn language_choice_is_backward_compatible_and_optional() {
        use PackLanguage::{French, German, Spanish};
        let old = Preferences::parse(br#"{"always_run":true}"#).unwrap();
        assert_eq!(old.language, LanguageChoice::Auto);
        assert!(old.always_run);
        for (choice, name) in LanguageChoice::ALL.into_iter().zip(["auto", "english", "french", "german", "spanish"]) {
            let p = Preferences::parse(format!(r#"{{"language":"{name}"}}"#).as_bytes()).unwrap();
            assert_eq!(p.language, choice);
            assert_eq!(serde_json::to_value(p).unwrap()["language"], name);
        }
        assert_eq!(LanguageChoice::Auto.resolve(None, &[French], || vita_language(2)), Some(French));
        assert_eq!(LanguageChoice::Auto.resolve(None, &[French], || vita_language(3)), None);
        assert_eq!(LanguageChoice::Auto.resolve(None, &[German], || vita_language(4)), Some(German));
        assert_eq!(LanguageChoice::Auto.resolve(None, &[Spanish], || vita_language(18)), None);
        assert_eq!(LanguageChoice::French.resolve(None, &[German], || panic!("not Auto")), None);
        assert_eq!(LanguageChoice::English.resolve(None, &[German], || panic!("not Auto")), None);
        #[cfg(feature = "vita_renderer")]
        {
            let config: crate::render::vita_renderer::Config = serde_json::from_str(r#"{"pack_language":"spanish"}"#).unwrap();
            assert_eq!(LanguageChoice::French.resolve(config.pack_language.clone(), &[French, Spanish], || panic!("override wins")), Some(Spanish));
            assert_eq!(LanguageChoice::French.resolve(config.pack_language, &[French], || panic!("override wins")), None);
        }
    }

    #[test]
    fn custom_language_preferences_round_trip_and_reject_unsafe_names() {
        let raw = serde_json::json!({"language": {"custom": "custom_pack.pk3"}});
        let prefs = Preferences::parse(&serde_json::to_vec(&raw).unwrap()).unwrap();
        let filename = "custom_pack.pk3".to_owned().try_into().unwrap();
        assert_eq!(prefs.language, LanguageChoice::Custom(filename));
        let value = serde_json::to_value(&prefs).unwrap();
        assert_eq!(value["language"], raw["language"]);
        assert_eq!(Preferences::parse(&serde_json::to_vec(&value).unwrap()).unwrap(), prefs);
        let pack: PackLanguage = serde_json::from_value(value["language"].clone()).unwrap();
        assert_eq!(prefs.language.resolve(None, &[pack.clone()], || panic!("not Auto")), Some(pack));
        assert_eq!(prefs.language.resolve(None, &[PackLanguage::French], || panic!("not Auto")), None);

        for unsafe_name in ["../secret.pk3", "loc/secret.pk3", "loc\\secret.pk3",
            "base..pk3", "D:secret.pk3", "null\0.pk3", "not-an-archive.txt"]
        {
            let language = serde_json::json!({"custom": unsafe_name});
            let raw = serde_json::json!({"language": language});
            assert!(Preferences::parse(&serde_json::to_vec(&raw).unwrap()).is_err(), "{unsafe_name:?}");
            assert!(serde_json::from_value::<PackLanguage>(language).is_err(), "{unsafe_name:?}");
        }

        let renamed = PackLanguage::Custom("BASE_F.PK3".to_owned().try_into().unwrap());
        assert_eq!(LanguageChoice::French.resolve(None, &[renamed.clone()], || None), Some(renamed));
    }
    #[test]
    fn preferences_roundtrip_and_reject_invalid_values() {
        let p = Preferences {
            sensitivity: 2.4,
            invert_mouse: true,
            fullscreen: true,
            gamma: 1.2,
            ..Default::default()
        };
        assert_eq!(
            Preferences::parse(&serde_json::to_vec(&p).unwrap()).unwrap(),
            p
        );
        assert!(Preferences::parse(br#"{"sensitivity":0}"#).is_err());
        assert!(Preferences::parse(br#"{"resolution":100}"#).is_err());
        assert!(Preferences::parse(br#"{"gamma":0.4}"#).is_err());
        assert!(Preferences::parse(br#"{"camera_distance":-1}"#).is_err());
        assert_eq!(Preferences::parse(b"{}").unwrap(), Preferences::default());
    }
    #[test]
    fn rebindings_swap_duplicates_and_preserve_reserved_menu_keys() {
        let mut p = Preferences::default();
        assert!(!p.bind(0, "Escape", false));
        assert!(!p.bind(0, "`", false));
        assert!(p.bind(0, "E", false));
        assert_eq!(p.bindings[0], "E");
        assert_eq!(p.bindings[5], "W");
        p.validate().unwrap();
        assert!(!p.run(false));
        p.always_run = true;
        assert!(p.run(false));
        assert!(!p.run(true));
    }
    #[test]
    fn old_controls_migrate_without_losing_custom_keys_or_other_settings() {
        let p = Preferences::parse(
            br#"{"resolution":5,"bindings":["H","S","A","D","Space","E","Shift","C"]}"#,
        )
        .unwrap();
        assert_eq!(p.resolution, 5);
        assert_eq!(p.bindings[0], "H");
        assert_eq!(p.bindings[16], "None");
        assert_eq!(p.bindings[9], "Mouse 1");
        assert_eq!(p.pad_bindings[9], "RT");
        p.validate().unwrap();
    }
    #[test]
    fn mouse_wheel_and_controller_rebinds_swap_and_roundtrip() {
        let mut p = Preferences::default();
        assert!(p.bind(4, "Mouse 2", false));
        assert_eq!(p.bindings[10], "Space");
        assert!(p.bind(5, "Wheel Up", false));
        assert_eq!(p.bindings[11], "E");
        assert!(p.bind(4, "X", true));
        assert_eq!(p.pad_bindings[5], "A");
        assert!(!p.bind(4, "Start", true));
        assert!(!p.bind(999, "A", true));
        assert!(p.bind(4, "None", true));
        assert_eq!(
            Preferences::parse(&serde_json::to_vec(&p).unwrap()).unwrap(),
            p
        );
    }
}
