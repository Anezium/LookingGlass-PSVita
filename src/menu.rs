//! Original archive menu art/layouts, with a small, explicit Rust action router.
//! URC commands are data only: no original console/script commands are executed.
use crate::{
    assets::{Assets, PackLanguage},
    audio, bsp,
    powerups::Difficulty,
    preferences::{LanguageChoice, Preferences, BINDINGS, GAMMA_MAX, GAMMA_MIN, SIZES},
    save::{MenuKeys, Slot, Store},
    texture,
    ui::{Canvas, Ui},
};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use std::collections::BTreeMap;
mod save_screen;
mod chapters;
#[cfg(test)]
pub(crate) use chapters::update_chapter_audio;
mod credits;
mod fx;
mod thunder;
pub use chapters::ChapterChoice;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Main,
    Settings,
    Video,
    Audio,
    Game,
    Controls,
    LoadSave,
    NewGame,
    Quit,
    Credits,
    ConfirmNew(Difficulty),
    ConfirmLoad(Slot),
    ConfirmSave(Slot),
    /// The original delete confirmation (`save_delete`), drawn over the save screen.
    ConfirmDelete(Slot),
}
impl Page {
    fn parent(self) -> Option<Self> {
        match self {
            Self::Main => None,
            Self::Video | Self::Audio | Self::Game | Self::Controls => Some(Self::Settings),
            Self::Credits => Some(Self::Quit),
            Self::ConfirmNew(_) => Some(Self::NewGame),
            Self::ConfirmLoad(_) | Self::ConfirmSave(_) | Self::ConfirmDelete(_) => {
                Some(Self::LoadSave)
            }
            _ => Some(Self::Main),
        }
    }
    fn layout(self) -> &'static str {
        match self {
            Self::Settings | Self::Video | Self::Audio | Self::Game | Self::Controls => "controls",
            Self::LoadSave | Self::ConfirmLoad(_) | Self::ConfirmSave(_) | Self::ConfirmDelete(_) => {
                "loadsave"
            }
            Self::NewGame | Self::ConfirmNew(_) => "newgame",
            Self::Quit => "quit",
            Self::Credits => "credits",
            _ => "main",
        }
    }
    fn settings(self) -> bool {
        matches!(
            self,
            Self::Video | Self::Audio | Self::Game | Self::Controls
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Resume,
    /// "Safe footing": the in-game recover the desktop binds to R (`viewer.rs` `recover`).
    Recover,
    Chapters,
    Save(Slot),
    Load(Slot),
    NewGame(Difficulty),
    Quit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Click {
    Page(Page),
    Back,
    Action(Action),
    Row(usize),
    Apply,
    Cancel,
    Reset,
    CreditScroll(i32),
    ControlsPage(i32),
    Device,
    Slot(usize),
    SaveSelection,
    LoadSelection,
    /// Prev/Next on the save screen (`save_pages`).
    SavePage(i32),
    /// The Delete button (`save_delete`): opens the confirmation.
    DeleteSelection,
    /// DeleteYES in the confirmation.
    DeleteConfirmed,
    /// The shown credits logo (EA_Glow or Rogue_Glow): swap logos and jump to that section.
    CreditLogo,
}
/// A button's `hoversound` and `clicksound` from its urc, lowercase paths, empty when absent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ButtonSound {
    hover: String,
    click: String,
}
struct Button {
    rect: Rect,
    text: String,
    art: String,
    hover: String,
    click: Click,
    sound: ButtonSound,
}
// Cross produces Enter and a pointer event in the Vita backend. Suppress both
// edges of that pointer event so it cannot steal the D-pad's selection.
pub(crate) fn pointer_input_allowed(vita: bool, enter_down: bool, enter_released: bool) -> bool {
    !vita || !(enter_down || enter_released)
}
fn activation_index(pointer: bool, pressed: bool, hit: Option<usize>, confirm: bool, selected: usize) -> Option<usize> {
    if pointer && pressed { hit } else if confirm { Some(selected) } else { None }
}
fn step_focus(selected: usize, count: usize, down: bool) -> usize {
    (selected + if down { 1 } else { count - 1 }) % count
}

impl Button {
    fn text(rect: Rect, text: impl Into<String>, click: Click) -> Self {
        Self {
            rect,
            text: text.into(),
            art: "ui/buttons/apply".into(),
            hover: "ui/buttons/apply_hover".into(),
            click,
            sound: ButtonSound::default(),
        }
    }
}

#[derive(Clone, Debug)]
struct Widget {
    kind: String,
    fields: BTreeMap<String, Vec<String>>,
    rect: Rect,
}
impl Widget {
    fn value(&self, name: &str) -> &str {
        self.fields
            .get(name)
            .and_then(|v| v.first())
            .map_or("", String::as_str)
    }
    fn art(&self) -> &str {
        self.fields
            .get("staticshader")
            .and_then(|v| v.get(1))
            .map_or_else(|| self.value("shader"), String::as_str)
    }
    fn button(&self, click: Click) -> Button {
        Button {
            rect: self.rect,
            text: self.value("title").into(),
            art: self.art().into(),
            hover: self.value("hovershader").into(),
            click,
            sound: ButtonSound {
                hover: self.value("hoversound").to_ascii_lowercase(),
                click: self.value("clicksound").to_ascii_lowercase(),
            },
        }
    }
}
/// The Vita preset leaves "Safe footing" unbound (every button is taken), so the in-game main
/// page offers it while a level runs. It sits under the stock buttons, clear of the hint line.
fn recover_button(vita: bool, in_level: bool) -> Option<Button> {
    (vita && in_level).then(|| Button::text(Rect::new(28., 400., 160., 35.), "Safe footing", Click::Action(Action::Recover)))
}
fn layout(source: &str) -> Result<Vec<Widget>> {
    ensure!(source.len() < 256 * 1024, "Menu definition too large");
    let mut widgets = Vec::new();
    let mut current: Option<Widget> = None;
    let mut resource = false;
    for line in source.lines() {
        let tokens = bsp::tokens(line)?;
        let Some(key) = tokens.first() else {
            continue;
        };
        if key == "resource" {
            resource = true;
            continue;
        }
        if resource {
            current = Some(Widget {
                kind: key.clone(),
                fields: BTreeMap::new(),
                rect: Rect::default(),
            });
            resource = false;
        } else if key == "}" {
            if let Some(mut w) = current.take() {
                let r = w
                    .fields
                    .get("rect")
                    .context("Menu widget has no rectangle")?;
                ensure!(r.len() == 4, "Invalid menu rectangle");
                let v = r
                    .iter()
                    .map(|n| n.parse::<f32>())
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                ensure!(
                    v.iter().all(|n| n.is_finite() && n.abs() <= 4096.) && v[2] >= 0. && v[3] >= 0.,
                    "Invalid menu bounds"
                );
                w.rect = Rect::new(v[0], v[1], v[2], v[3]);
                widgets.push(w);
            }
        } else if key != "{" {
            if let Some(w) = &mut current {
                w.fields
                    .insert(key.to_ascii_lowercase(), tokens[1..].to_vec());
            }
        }
    }
    ensure!(
        current.is_none() && !resource && !widgets.is_empty(),
        "Incomplete menu layout"
    );
    Ok(widgets)
}

/// Every distinct `hoversound` and `clicksound` path a button of `widgets` declares.
fn button_sounds<'a>(widgets: impl Iterator<Item = &'a Widget>) -> std::collections::BTreeSet<String> {
    widgets
        .filter(|w| w.kind == "Button")
        .flat_map(|w| [w.value("hoversound"), w.value("clicksound")])
        .filter(|path| !path.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The `hoversound` to play when the selection moved from `previous` to `selected` this frame.
/// A page that just opened keeps its default selection, so it plays nothing.
fn hover_sound(buttons: &[Button], previous: usize, selected: usize) -> Option<&str> {
    (selected != previous)
        .then(|| buttons.get(selected))
        .flatten()
        .map(|b| b.sound.hover.as_str())
        .filter(|path| !path.is_empty())
}

/// Whether the front-end soundtrack belongs on screen. Retail plays `intro.mus` whenever the
/// client is out of an active game: the front end, and the menus after the ending (`qlair.scr`
/// `forcemenu main; forcemenu credits`). The pause menu inside a level never plays it.
pub fn frontend_music_wanted(frontend: bool, post_game: bool) -> bool {
    frontend || post_game && crate::audio::post_game_music_enabled()
}

pub(crate) fn update_menu_audio(
    audio: &mut audio::Audio, assets: &mut Assets, dt: f32, listener: Vec3, yaw: f32, in_game: bool, focused: bool,
) {
    if in_game && focused {
        audio.update_pause_menu(assets, dt, listener, yaw);
    } else {
        if !in_game {
            audio.update_frontend_music(assets);
        }
        audio.update(0., listener, yaw, true, true);
    }
}

/// Menu art keeps its authored colours; additive stages draw with their own blend (fx.rs).
/// `menu_mirror_deferred`: the Settings mirror puppet waits for the first Settings page.
fn menu_mirror_deferred() -> bool {
    #[cfg(feature = "vita_renderer")]
    { crate::render::vita_renderer::config().menu_mirror_deferred }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}

/// The Settings mirror: Alice in her idle pose, attachments hidden.
#[inline(never)]
#[cold]
fn load_mirror(assets: &mut Assets, specs: &BTreeMap<String, texture::MaterialSpec>) -> Result<crate::npc::Puppet> {
    // Host proof only: `LOOKING_GLASS_MIRROR_FAIL=1` makes the deferred load fail.
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    if std::env::var_os("LOOKING_GLASS_MIRROR_FAIL").is_some() {
        anyhow::bail!("LOOKING_GLASS_MIRROR_FAIL");
    }
    // Host proof only: `LOOKING_GLASS_MIRROR_DELAY_MS=<ms>` stretches the load to a Vita-like
    // length, so scripted keys can land while the menu is blocked.
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    if let Some(ms) = std::env::var("LOOKING_GLASS_MIRROR_DELAY_MS").ok().and_then(|v| v.parse().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    let mut mirror = crate::npc::Puppet::load(assets, "alice", &["idle_stand_rocktoes"], specs)?;
    mirror.show_attachments(false);
    Ok(mirror)
}

/// What the menu does about the deferred mirror puppet before drawing a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MirrorStep {
    Nothing,
    /// A Settings-family page needs the puppet that is not there yet: show this frame with a
    /// loading cue, then load before the next one.
    Cue,
    /// The cue frame has been presented: load before drawing.
    Load,
}

/// The deferred mirror puppet's progress in one menu.
#[derive(Default)]
struct MirrorState {
    /// The deferred load failed; the mirror stays empty for this menu instead of retrying.
    failed: bool,
    /// The loading cue was presented for the page now waiting on the puppet.
    cue_shown: bool,
    /// The frame after a load: input sampled while the load blocked is dropped.
    drain: bool,
    /// Completed load attempts, successful or not.
    loads: u32,
    /// Frames whose input was dropped after a load.
    drained: u32,
    /// The last drawn frame showed the puppet in the mirror.
    drawn: bool,
    /// The last drawn frame showed the loading cue.
    cue_drawn: bool,
    /// Menu frames since the menu was built, for the host probe.
    frame: u64,
}
impl MirrorState {
    /// True once, on the first frame after a load: that frame's pad, key and touch edges were
    /// sampled while the menu was blocked and must not act on the page now shown.
    fn take_drain(&mut self) -> bool {
        std::mem::take(&mut self.drain)
    }
}

/// The deferred puppet loads only when a Settings-family page (the direct Audio entry included)
/// is entered: never while a menu that looks ready for input is waiting for a press.
fn mirror_step(waiting: bool, cue_shown: bool, page: Page) -> MirrorStep {
    if !waiting || page.layout() != "controls" {
        MirrorStep::Nothing
    } else if cue_shown {
        MirrorStep::Load
    } else {
        MirrorStep::Cue
    }
}

fn load_texture(assets: &mut Assets, path: &str) -> Result<Texture2D> {
    let im = texture::decode(assets, path)?;
    let tex = crate::texture::upload_rgba8(im.width, im.height, &im.pixels);
    tex.set_filter(FilterMode::Linear);
    Ok(tex)
}

/// Thunder on the Settings mirror (thunder.rs). Its three WAVs stay resident with the menu
/// (about 350 KB). It plays by default. On Vita, `menu_thunder: false` disables it.
fn menu_thunder_enabled() -> bool {
    #[cfg(all(feature = "vita_renderer", target_os = "vita"))]
    { crate::render::vita_renderer::config().menu_thunder }
    #[cfg(not(all(feature = "vita_renderer", target_os = "vita")))]
    { true }
}

// Extra touch rows fit above the stock Game footer on the Vita screen.
fn gamma_available() -> bool {
    #[cfg(feature = "vita_renderer")]
    { crate::render::vita_renderer::gamma_available() }
    #[cfg(not(feature = "vita_renderer"))]
    { false }
}

// Settings > Video action IDs. They stay fixed when rows are hidden, so the adjust,
// slider and drag handlers keep routing Brightness to gamma.
const VIDEO_RESOLUTION: usize = 0;
const VIDEO_DISPLAY_MODE: usize = 1;
const VIDEO_BRIGHTNESS: usize = 2;
/// Brightness row y with the PC rows hidden: the stock `Brightness` label in controls.urc.
const VIDEO_BRIGHTNESS_FIRST_Y: f32 = 188.;

/// What Settings > Video shows. `hide_pc` drops Window Resolution and Display Mode,
/// which the Vita backend ignores; `gamma` adds the Brightness slider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VideoPolicy {
    hide_pc: bool,
    gamma: bool,
}
impl VideoPolicy {
    fn current() -> Self {
        Self { hide_pc: hide_pc_video_options(), gamma: gamma_available() }
    }
}

/// `hide_pc_video_options` acts on the Vita only. Host probe builds can opt into the
/// Vita policy with `LOOKING_GLASS_PROBE_VITA_VIDEO` to capture the menu.
fn hide_pc_video_options() -> bool {
    #[cfg(all(feature = "vita_renderer", target_os = "vita"))]
    { crate::render::vita_renderer::config().hide_pc_video_options }
    #[cfg(all(feature = "vita_renderer", feature = "sim_maps_probe", not(target_os = "vita")))]
    {
        std::env::var_os("LOOKING_GLASS_PROBE_VITA_VIDEO").is_some()
            && crate::render::vita_renderer::config().hide_pc_video_options
    }
    #[cfg(not(any(
        all(feature = "vita_renderer", target_os = "vita"),
        all(feature = "vita_renderer", feature = "sim_maps_probe", not(target_os = "vita"))
    )))]
    { false }
}

/// Video rows as (action ID, text, y). Key off keeps the historical rows and positions.
fn video_rows(policy: VideoPolicy, draft: &Preferences, brightness: &str) -> Vec<(usize, String, f32)> {
    let mut rows = Vec::new();
    if !policy.hide_pc {
        let (w, h) = SIZES[draft.resolution];
        rows.push((VIDEO_RESOLUTION, format!("{w} x {h}"), 112.));
        let mode = if draft.fullscreen { "Fullscreen" } else { "Windowed" };
        rows.push((VIDEO_DISPLAY_MODE, mode.into(), 210.));
    }
    if policy.gamma {
        let y = if policy.hide_pc { VIDEO_BRIGHTNESS_FIRST_Y } else { 252. };
        rows.push((VIDEO_BRIGHTNESS, format!("{brightness}  {:.1}", draft.gamma), y));
    }
    rows
}

/// Settings > Video buttons in focus order. With every row hidden, one Back button
/// takes the Cancel position so the page still has a way out.
fn video_buttons(policy: VideoPolicy, draft: &Preferences, brightness: &str) -> Vec<Button> {
    let mut buttons = video_rows(policy, draft, brightness)
        .into_iter()
        .map(|(id, text, y)| Button {
            rect: Rect::new(65., y, 226., if video_slider(draft, id).is_some() { 40. } else { 26. }),
            text,
            art: String::new(),
            hover: String::new(),
            click: Click::Row(id),
            sound: ButtonSound::default(),
        })
        .collect::<Vec<_>>();
    if buttons.is_empty() {
        buttons.push(Button::text(Rect::new(200., 400., 100., 35.), "Back", Click::Back));
    } else {
        buttons.push(Button::text(Rect::new(50., 400., 100., 35.), "Apply", Click::Apply));
        buttons.push(Button::text(Rect::new(200., 400., 100., 35.), "Cancel", Click::Cancel));
    }
    buttons
}

/// Left/Right or Cross on a Video row, by action ID.
fn adjust_video(draft: &mut Preferences, id: usize, delta: f32) {
    match id {
        VIDEO_RESOLUTION => {
            draft.resolution = (draft.resolution as i32 + if delta < 0. { -1 } else { 1 })
                .rem_euclid(SIZES.len() as i32) as usize
        }
        VIDEO_DISPLAY_MODE => draft.fullscreen = !draft.fullscreen,
        VIDEO_BRIGHTNESS => {
            let tenths = (draft.gamma * 10.).round() + delta;
            draft.gamma = (tenths / 10.).clamp(GAMMA_MIN, GAMMA_MAX);
        }
        _ => (),
    }
}
fn video_slider(draft: &Preferences, id: usize) -> Option<f32> {
    (id == VIDEO_BRIGHTNESS).then(|| (draft.gamma - GAMMA_MIN) / (GAMMA_MAX - GAMMA_MIN))
}
/// Touch drag on a Video slider; `v` is already clamped to 0..=1.
fn drag_video(draft: &mut Preferences, id: usize, v: f32) {
    if id == VIDEO_BRIGHTNESS {
        draft.gamma = ((GAMMA_MIN + v * (GAMMA_MAX - GAMMA_MIN)) * 10.).round() / 10.;
    }
}
/// Apply calls `Preferences::display` only when a display field changed.
fn display_changed(committed: &Preferences, draft: &Preferences) -> bool {
    committed.resolution != draft.resolution || committed.fullscreen != draft.fullscreen
}

fn finish_preferences(
    click: Click,
    committed: &mut Preferences,
    draft: &mut Preferences,
    save: impl FnOnce(&Preferences) -> Result<()>,
) -> Result<()> {
    match click {
        Click::Apply => {
            save(draft)?;
            committed.clone_from(draft);
        }
        Click::Cancel => draft.clone_from(committed),
        _ => unreachable!("only Apply and Cancel finish a settings draft"),
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum GameRow {
    Look, InvertLook, Camera, AlwaysRun, Subtitles, SubtitleStyle, Touch, InvertTouch, Deadzone, Language, FrameLimit, PromptDisplay,
    ControlStyle, HudTimers,
}
use GameRow::*;

fn game_header_art() -> Rect {
    Rect::new(82., 10., 192., 48.)
}

// Inside the printed border of the controls.urc parchment, in the 640×480
// reference canvas. The torn edge and the Apply/Cancel footer are not part of it.
const GAME_PARCHMENT: Rect = Rect::new(60., 68., 237., 303.);

fn game_rows(vita: bool) -> &'static [GameRow] {
    if vita {
        &[
            Look, InvertLook, Camera, AlwaysRun, Subtitles, SubtitleStyle, Touch, InvertTouch,
            Deadzone, Language, FrameLimit, PromptDisplay, ControlStyle, HudTimers,
        ]
    } else {
        &[
            Look, InvertLook, Camera, AlwaysRun, Subtitles, SubtitleStyle, Language, ControlStyle,
            HudTimers,
        ]
    }
}

fn adjust_game(draft: &mut Preferences, vita: bool, row: usize, delta: f32, available: &[PackLanguage], startup_cap_30: bool) {
    let row = game_rows(vita)[row];
    if matches!(row, FrameLimit) && draft.vita_cap_30.is_none() {
        draft.vita_cap_30 = Some(startup_cap_30);
    }
    row.adjust(draft, vita, delta, available);
}

fn camera_distance_range(draft: &Preferences) -> (f32, f32) {
    draft.controls.camera_distance_range()
}

impl GameRow {
    fn label(self, vita: bool, draft: &Preferences, language: &LanguageChoice, cap_30: bool) -> String {
        match self {
            Look if vita => "Stick Sensitivity",
            InvertLook if vita => "Invert Look",
            Look => "Sensitivity",
            InvertLook => "Invert Mouse",
            Camera => "Camera Distance",
            ControlStyle => return format!("Controls: {}", draft.controls.label()),
            AlwaysRun => "Always Run",
            Subtitles => "Subtitles",
            SubtitleStyle => return format!("Subtitle Font: {}", draft.subtitle_font.label()),
            Touch => "Touch Sensitivity",
            InvertTouch => "Invert Touch",
            Deadzone => "Stick Deadzone",
            Language => return format!("Language: {}", language.label()),
            PromptDisplay => return format!("Button Prompts: {}", draft.prompt_icons.label()),
            FrameLimit => if cap_30 { "Frame Limit: 30 FPS" } else { "Frame Limit: Off" },
            HudTimers => "HUD Timers",
        }.into()
    }

    fn toggle(self, draft: &Preferences, vita: bool) -> Option<bool> {
        match self {
            InvertLook if vita => Some(draft.invert_pad),
            InvertLook | InvertTouch => Some(draft.invert_mouse),
            AlwaysRun => Some(draft.always_run),
            Subtitles => Some(draft.subtitles),
            HudTimers => Some(draft.hud_timers),
            _ => None,
        }
    }

    fn slider(self, draft: &Preferences, vita: bool) -> Option<f32> {
        match self {
            Look if vita => Some((draft.pad_sensitivity - 0.2) / 2.8),
            Look | Touch => Some((draft.sensitivity - 0.2) / 2.8),
            Camera => {
                let (min, max) = camera_distance_range(draft);
                Some(((draft.camera_distance - min) / (max - min)).clamp(0., 1.))
            }
            Deadzone => Some((draft.pad_deadzone - 0.1) / 0.3),
            _ => None,
        }
    }

    fn drag(self, draft: &mut Preferences, vita: bool, v: f32) {
        match self {
            Look if vita => draft.pad_sensitivity = 0.2 + v * 2.8,
            Look | Touch => draft.sensitivity = 0.2 + v * 2.8,
            Camera => {
                let (min, max) = camera_distance_range(draft);
                draft.camera_distance = min + v * (max - min);
            }
            Deadzone => draft.pad_deadzone = 0.1 + v * 0.3,
            _ => (),
        }
    }

    fn adjust(self, draft: &mut Preferences, vita: bool, delta: f32, available: &[PackLanguage]) {
        match self {
            Look if vita => draft.pad_sensitivity = (draft.pad_sensitivity + delta * 0.1).clamp(0.2, 3.),
            Look | Touch => draft.sensitivity = (draft.sensitivity + delta * 0.1).clamp(0.2, 3.),
            Camera => {
                let (min, max) = camera_distance_range(draft);
                draft.camera_distance = (draft.camera_distance + delta * 10.).clamp(min, max);
            }
            Deadzone => draft.pad_deadzone = (draft.pad_deadzone + delta * 0.02).clamp(0.1, 0.4),
            InvertLook if vita => draft.invert_pad = !draft.invert_pad,
            InvertLook | InvertTouch => draft.invert_mouse = !draft.invert_mouse,
            AlwaysRun => draft.always_run = !draft.always_run,
            ControlStyle => {
                draft.controls = draft.controls.next();
                let (min, max) = camera_distance_range(draft);
                draft.camera_distance = draft.camera_distance.clamp(min, max);
            }
            Subtitles => draft.subtitles = !draft.subtitles,
            SubtitleStyle => draft.subtitle_font = draft.subtitle_font.next(),
            Language => draft.language = displayed_language(&draft.language, available).next(available, delta as i32),
            PromptDisplay => draft.prompt_icons = draft.prompt_icons.next(),
            FrameLimit => draft.vita_cap_30 = Some(!draft.vita_cap_30.unwrap_or(false)),
            HudTimers => draft.hud_timers = !draft.hud_timers,
        }
    }
}

fn settings_button(x: f32, label: &'static str, action: Click) -> Button {
    Button::text(Rect::new(x, 400., 100., 35.), label, action)
}

fn displayed_language<'a>(choice: &'a LanguageChoice, available: &[PackLanguage]) -> &'a LanguageChoice {
    if choice.installed(available) { choice } else { &LanguageChoice::English }
}

fn game_buttons(vita: bool, draft: &Preferences, available: &[PackLanguage], startup_cap_30: bool) -> Vec<Button> {
    let language = displayed_language(&draft.language, available);
    // Vita's inline controls fit at a uniform 21-unit pitch. Desktop keeps
    // the taller stacked slider rows with the same gap between each pair.
    let gap = if vita { 1. } else { 2. };
    let mut y = 0.;
    let mut buttons = Vec::with_capacity(game_rows(vita).len() + 2);
    for (i, &row) in game_rows(vita).iter().enumerate() {
        let height = if vita {
            20.
        } else if row.slider(draft, vita).is_some() {
            45.
        } else {
            26.
        };
        buttons.push(Button {
            rect: Rect::new(65., y, 226., height),
            text: row.label(vita, draft, language, draft.vita_cap_30.unwrap_or(startup_cap_30)),
            art: String::new(),
            hover: String::new(),
            click: Click::Row(i),
            sound: ButtonSound::default(),
        });
        y += height + gap;
    }
    let top = GAME_PARCHMENT.y + (GAME_PARCHMENT.h - (y - gap)) * 0.5;
    for button in &mut buttons {
        button.rect.y += top;
    }
    buttons.push(settings_button(50., "Apply", Click::Apply));
    buttons.push(settings_button(200., "Cancel", Click::Cancel));
    buttons
}

fn controls_buttons(vita: bool, controller: bool, page: usize) -> Vec<Button> {
    let mut buttons = Vec::new();
    if !vita {
        buttons.push(Button {
            rect: Rect::new(65., 62., 226., 28.),
            text: if controller { "Controller" } else { "Keyboard / Mouse" }.into(),
            art: String::new(),
            hover: String::new(),
            click: Click::Device,
            sound: ButtonSound::default(),
        });
    }
    let start = page * 8;
    for (row, (label, _)) in BINDINGS.iter().enumerate().skip(start).take(8) {
        buttons.push(Button {
            rect: Rect::new(65., 96. + (row - start) as f32 * 26., 226., if vita { 25. } else { 26. }),
            text: (*label).into(),
            art: String::new(),
            hover: String::new(),
            click: Click::Row(row),
            sound: ButtonSound::default(),
        });
    }
    if !vita && controller && page == BINDINGS.len().div_ceil(8) {
        for (i, label) in ["Look Sensitivity", "Invert Look", "Stick Deadzone"].into_iter().enumerate() {
            buttons.push(Button {
                rect: Rect::new(65., 110. + i as f32 * 66., 226., 45.),
                text: label.into(),
                art: String::new(),
                hover: String::new(),
                click: Click::Row(BINDINGS.len() + i),
                sound: ButtonSound::default(),
            });
        }
    }
    for (x, label, delta) in [(50., "Previous", -1), (206., "Next", 1)] {
        buttons.push(Button::text(Rect::new(x, 311., 100., 32.), label, Click::ControlsPage(delta)));
    }
    buttons.push(Button::text(Rect::new(125., 352., 100., 32.), "Reset", Click::Reset));
    buttons.push(settings_button(50., "Apply", Click::Apply));
    buttons.push(settings_button(200., "Cancel", Click::Cancel));
    buttons
}

fn reset_controls(draft: &mut Preferences, vita: bool, controller: bool) {
    if vita {
        draft.apply_vita_preset();
    } else if controller {
        let defaults = Preferences::default();
        draft.pad_bindings = defaults.pad_bindings;
        draft.pad_sensitivity = defaults.pad_sensitivity;
        draft.pad_deadzone = defaults.pad_deadzone;
        draft.invert_pad = defaults.invert_pad;
    } else {
        draft.bindings = Preferences::default().bindings;
    }
}

fn settings_saved(startup_language: &LanguageChoice, saved: &LanguageChoice, frame_limit_changed: bool) -> &'static str {
    if frame_limit_changed { "Settings saved - restart to apply" }
    else if saved != startup_language { "Settings saved - restart for language" }
    else { "Settings saved" }
}

fn slider_bar(inline: bool, row: Rect) -> Rect {
    if inline { Rect::new(207., row.center().y - 5., 67., 8.) }
    else { Rect::new(88., row.y + 30., 200., 8.) }
}

fn slider_indicator(bar: Rect, value: f32) -> Rect {
    Rect::new(bar.x - 4. + value * bar.w, bar.y - 5., 12., 20.)
}

fn checkbox_art(inline: bool, row: Rect) -> Rect {
    Rect::new(260., if inline { row.center().y - 8. } else { row.y + 5. }, 16., 16.)
}

fn slider_pointer(inline: bool, row: Rect, pos: Vec2) -> Option<f32> {
    let bar = slider_bar(inline, row);
    let hit = if inline { pos.x >= bar.x - 8. } else { pos.y >= row.y + 26. };
    (row.contains(pos) && hit).then(|| (pos.x - bar.x) / bar.w)
}
/// The value a held pointer sets on the slider in `row` this frame. `held` is
/// `Input::pointer_held`: a contact the post-load drain blocked moves nothing until it is
/// released and pressed again.
fn slider_drag(pointer_input: bool, held: bool, inline: bool, row: Rect, pos: Vec2) -> Option<f32> {
    if pointer_input && held { slider_pointer(inline, row, pos) } else { None }
}
/// F12 saves a menu capture, except on the frame the post-load drain discards.
fn capture_requested(focused: bool, drained: bool, pressed: bool) -> bool {
    focused && !drained && pressed
}

pub struct Menu {
    pub page: Option<Page>,
    pub message: String,
    pub post_game: bool,
    pub frontend: bool,
    layouts: BTreeMap<String, Vec<Widget>>,
    /// Menu art by lowercase shader name: its `scripts/ui.shader` stages.
    arts: BTreeMap<String, Vec<fx::ArtStage>>,
    /// Stage images by lowercase path.
    textures: BTreeMap<String, Texture2D>,
    blends: fx::BlendMaterials,
    /// Button `hoversound`/`clicksound` files by lowercase path, read once.
    sounds: BTreeMap<String, std::sync::Arc<[u8]>>,
    ui: std::rc::Rc<Ui>,
    selected: usize,
    previous_pointer: Vec2,
    draft: Preferences,
    draft_audio: audio::Settings,
    binding: Option<usize>,
    save_labels: [String; 6],
    save_dates: [String; 6],
    save_usable: [bool; 6],
    save_previews: [Option<Texture2D>; 6],
    save_selected: usize,
    save_film: save_screen::Film,
    save_keys: MenuKeys,
    delete_enabled: bool,
    /// Save-screen page, 0-based; stays 0 without `save_pages`.
    save_page: usize,
    save_confirm_opened: Option<f64>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    probe: save_screen::Probe,
    vita: bool,
    startup_language: LanguageChoice,
    startup_cap_30: bool,
    available_languages: Vec<PackLanguage>,
    controls_pad: bool,
    controls_page: usize,
    using_pad: bool,
    credits: credits::Credits,
    /// Settings mirror thunder; `None` when it is off or the stock pieces are missing.
    thunder: Option<thunder::Thunder>,
    /// The Settings mirror puppet. Under `menu_mirror_deferred` it is `None` until a
    /// Settings-family page is first entered and loads it (`mirror_frame`).
    mirror: Option<crate::npc::Puppet>,
    mirror_state: MirrorState,
    mirror_target: RenderTarget,
    material: crate::character::SkinMaterial,
}
impl Menu {
    pub fn load(assets: &mut Assets) -> Result<Self> {
        // The menu build is a load boundary of its own: one cache window, cleared
        // when the menu is built, so no menu texture outlives it into the boot build.
        let _share = crate::texture::load_scope();
        let mut timing = crate::startup::Phase::new("menu_load");
        let specs = texture::read_materials(assets)?;
        timing.mark("materials");
        let mut layouts = BTreeMap::new();
        let mut credits = credits::Credits::default();
        for name in ["main", "controls", "loadsave", "newgame", "quit", "credits"] {
            let path = format!("ui/{name}.urc");
            if name == "credits" {
                // Credits never stop the menu from loading: a missing, localized or damaged
                // credits.urc gives a degraded scroller (empty at worst) and no logo button.
                let (source, widgets): (String, Vec<Widget>) = match assets.read(&path).map(|data| {
                    crate::story::decode_localized_text(&data, assets.text_encoding(&path)).into_owned()
                }) {
                    Ok(source) => match layout(&source) {
                        Ok(widgets) => (source, widgets),
                        Err(e) => {
                            eprintln!("[lg/menu] credits.urc layout unusable, credits left empty: {e:#}");
                            (String::new(), Vec::new())
                        }
                    },
                    Err(e) => {
                        eprintln!("[lg/menu] credits.urc unreadable, credits left empty: {e:#}");
                        (String::new(), Vec::new())
                    }
                };
                credits = credits::Credits::from_layout(&source, &widgets);
                layouts.insert(name.into(), widgets);
                continue;
            }
            let data = assets.read(&path)?;
            let source = crate::story::decode_localized_text(&data, assets.text_encoding(&path));
            let widgets = layout(&source)?;
            layouts.insert(name.into(), widgets);
        }
        for name in ["newgame", "loadgame", "settings", "quit", "backtogame"] {
            ensure!(
                layouts["main"]
                    .iter()
                    .any(|w| w.kind == "Button" && w.value("name") == name),
                "Missing original menu button: {name}"
            );
        }
        for name in [
            "BigSaveShot",
            "bigcover_left",
            "bigcover_right",
            "MapName",
            "DateTime",
            "PageNum",
            "PrevButton",
            "NextButton",
            "DeleteButton",
            "LoadingButton",
            "SaveButton",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain((1..=6).flat_map(|i| [format!("LoadSaveShot{i}"), format!("LoadButton{i}")]))
        {
            ensure!(
                layouts["loadsave"].iter().any(|w| w.value("name") == name),
                "Missing original save widget {name}"
            );
        }
        let save_keys = crate::save::menu_keys();
        if save_keys.delete {
            for name in ["DeleteConfirm", "DeleteYES", "DeleteNO"] {
                ensure!(
                    layouts["loadsave"].iter().any(|w| w.value("name") == name),
                    "Missing original save widget {name}"
                );
            }
        }
        timing.mark("layouts");
        let mut names = vec![
            "ui/control/head_2_video",
            "ui/control/head_2_audio",
            "ui/control/head_2_control",
            "ui/control/head_2_game",
            "ui/buttons/apply",
            "ui/buttons/apply_hover",
            "ui/control/hslider_bar",
            "ui/control/hslider_indicator",
            "ui/control/hslider_prev",
            "ui/control/hslider_next",
            "ui/control/hslider_prev_pressed",
            "ui/control/hslider_next_pressed",
            "ui/control/checkbox_checked",
            "ui/control/checkbox_unchecked",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        for w in layouts.values().flatten() {
            names.extend(
                [w.art(), w.value("hovershader")]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
        names.extend(credits.images.iter().map(|i| i.name.clone()));
        let mut arts = BTreeMap::new();
        for name in names {
            let key = name.to_ascii_lowercase();
            if arts.contains_key(&key) {
                continue;
            }
            let stages = fx::stages(specs.get(&key), |p| assets.contains(p), || {
                // A name without a usable shader stage: the first existing candidate, as before.
                let candidate = specs
                    .get(&key)
                    .and_then(|s| s.candidates.iter().find(|p| assets.contains(p)))
                    .cloned()
                    .unwrap_or_else(|| {
                        if assets.contains(&key) { key.clone() } else { format!("{key}.tga") }
                    });
                assets.contains(&candidate).then_some(candidate)
            });
            if !stages.is_empty() {
                arts.insert(key, stages);
            }
        }
        let mut textures = BTreeMap::new();
        for image in arts.values().flatten().flat_map(|stage| &stage.images) {
            if !textures.contains_key(image) {
                textures.insert(image.clone(), load_texture(assets, image)?);
            }
        }
        let blends = fx::BlendMaterials::load(arts.values().flatten())?;
        // Button sounds named by the loaded layouts: Main, New Game and Quit use loadsave_h and
        // loadsave_c, the save screen hover_3, click_4 and projector_long. Nothing else is wired.
        let mut sounds = BTreeMap::new();
        for path in button_sounds(layouts.values().flatten()) {
            if assets.contains(&path) {
                let bytes: std::sync::Arc<[u8]> = assets.read(&path)?.into();
                sounds.insert(path, bytes);
            }
        }
        // The mirror thunder needs the flickering mirror art, the label that draws it, and
        // all three cracks.
        let thunder = (menu_thunder_enabled()
            && layouts["controls"].iter().any(|w| w.kind == "Label" && w.art().eq_ignore_ascii_case(thunder::MIRROR))
            && arts.get(thunder::MIRROR).is_some_and(|stages| thunder::flicker(stages, 0.).is_some())
            && thunder::SOUNDS.iter().all(|path| assets.contains(path)))
        .then(thunder::Thunder::default);
        if thunder.is_some() {
            for path in thunder::SOUNDS {
                let bytes: std::sync::Arc<[u8]> = assets.read(path)?.into();
                sounds.insert(path.into(), bytes);
            }
        }
        let save_film = save_screen::Film::load(assets, &sounds)?;
        timing.mark("textures");
        let mirror = if menu_mirror_deferred() {
            eprintln!("[lg/menu] mirror_actor deferred to the first Settings page");
            None
        } else {
            Some(load_mirror(assets, &specs)?)
        };
        timing.mark("mirror_actor");
        let menu = Self {
            page: None,
            message: String::new(),
            post_game: false,
            frontend: false,
            layouts,
            arts,
            textures,
            blends,
            sounds,
            ui: Ui::load(assets)?,
            selected: 0,
            previous_pointer: Vec2::splat(-10000.),
            draft: Preferences::default(),
            draft_audio: audio::Settings::default(),
            binding: None,
            save_labels: Default::default(),
            save_dates: Default::default(),
            save_usable: [false; 6],
            save_previews: Default::default(),
            save_selected: 0,
            save_film,
            save_keys,
            delete_enabled: false,
            save_page: 0,
            save_confirm_opened: None,
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            probe: Default::default(),
            vita: Preferences::vita_emulation(),
            startup_language: LanguageChoice::Auto,
            startup_cap_30: false,
            available_languages: Vec::new(),
            controls_pad: false,
            controls_page: 0,
            using_pad: false,
            credits,
            thunder,
            mirror,
            mirror_state: MirrorState::default(),
            mirror_target: render_target_ex(
                384,
                480,
                RenderTargetParams {
                    depth: true,
                    ..Default::default()
                },
            ),
            material: crate::character::skin_material()?,
        };
        timing.mark("ui_save_film_target");
        Ok(menu)
    }
    pub fn set_languages(&mut self, startup: LanguageChoice, available: Vec<PackLanguage>) {
        self.startup_language = startup;
        self.available_languages = available;
    }
    pub fn set_startup_frame_limit(&mut self, capped: bool) {
        self.startup_cap_30 = capped;
    }
    pub fn open(&mut self, page: Page, preferences: &Preferences, audio: audio::Settings) {
        self.page = Some(page);
        self.selected = 0;
        self.binding = None;
        self.draft = preferences.clone();
        self.draft_audio = audio;
        self.previous_pointer = Vec2::from(mouse_position());
        self.message.clear();
        if page == Page::LoadSave {
            self.selected = self.save_selected;
            self.save_film.open(self.save_selected, get_time());
        }
        self.save_confirm_opened = self.save_film.open_confirmation(
            page, self.save_page, self.save_keys, get_time(),
        );
        if let Page::ConfirmDelete(_) = page {
            // No is the safe default for a destructive choice.
            self.selected = 1;
        }
        if page == Page::Credits {
            self.credits.open();
        }
    }
    pub fn close(&mut self) {
        self.page = None;
        self.save_page = 0;
        self.save_film.stop();
    }
    fn button_named(&self, layout: &str, name: &str, click: Click) -> Button {
        self.layouts[layout]
            .iter()
            .find(|w| w.kind == "Button" && w.value("name") == name)
            .expect("validated original menu button")
            .button(click)
    }
    fn buttons(&self, page: Page) -> Vec<Button> {
        let back = || Button {
            rect: Rect::new(0., 456., 80., 24.),
            text: String::new(),
            art: "ui/back_button".into(),
            hover: "ui/back_button_hover".into(),
            click: Click::Back,
            sound: ButtonSound::default(),
        };
        match page {
            Page::Main => {
                let mut buttons = vec![
                    self.button_named("main", "newgame", Click::Page(Page::NewGame)),
                    self.button_named("main", "loadgame", Click::Page(Page::LoadSave)),
                    self.button_named("main", "settings", Click::Page(Page::Settings)),
                    self.button_named("main", "quit", Click::Page(Page::Quit)),
                    self.button_named("main", "backtogame", Click::Action(Action::Resume)),
                ];
                if self.post_game || self.frontend {
                    buttons.pop();
                }
                buttons.extend(recover_button(self.vita, !self.post_game && !self.frontend));
                buttons
            }
            Page::Settings => {
                let mut buttons = vec![back()];
                let pages = [Page::Video, Page::Audio, Page::Controls, Page::Game];
                for (w, page) in self.layouts["controls"]
                    .iter()
                    .filter(|w| {
                        w.kind == "Button"
                            && w.value("groupid") == "group_main"
                            && w.value("stuffcommand").contains("activategroup")
                    })
                    .zip(pages)
                {
                    buttons.push(w.button(Click::Page(page)));
                }
                buttons
            }
            Page::NewGame => {
                let mut buttons = self.layouts["newgame"]
                    .iter()
                    .filter(|w| {
                        w.kind == "Button" && w.value("stuffcommand").contains("seta skill")
                    })
                    .zip(Difficulty::ALL)
                    .map(|(w, d)| w.button(if self.frontend {
                        Click::Action(Action::NewGame(d))
                    } else {
                        Click::Page(Page::ConfirmNew(d))
                    }))
                    .collect::<Vec<_>>();
                buttons.push(back());
                buttons
            }
            Page::Quit => self.layouts["quit"]
                .iter()
                .filter(|w| w.kind == "Button")
                .zip([
                    Click::Action(Action::Quit),
                    Click::Back,
                    Click::Page(Page::Credits),
                    Click::Back,
                ])
                .map(|(w, c)| w.button(c))
                .collect(),
            Page::ConfirmDelete(_) => vec![
                self.button_named("loadsave", "DeleteYES", Click::DeleteConfirmed),
                self.button_named("loadsave", "DeleteNO", Click::Back),
            ],
            Page::ConfirmNew(_) | Page::ConfirmLoad(_) | Page::ConfirmSave(_) => {
                let action = match page {
                    Page::ConfirmNew(d) => Action::NewGame(d),
                    Page::ConfirmLoad(s) => Action::Load(s),
                    Page::ConfirmSave(s) => Action::Save(s),
                    _ => unreachable!(),
                };
                vec![
                    Button::text(
                        Rect::new(205., 264., 100., 35.),
                        "Yes",
                        Click::Action(action),
                    ),
                    Button::text(Rect::new(335., 264., 100., 35.), "No", Click::Back),
                ]
            }
            Page::LoadSave => {
                let mut buttons = (0..6)
                    .map(|i| Button {
                        rect: self.slot_rect(i),
                        text: String::new(),
                        art: String::new(),
                        hover: String::new(),
                        click: Click::Slot(i),
                        sound: ButtonSound::default(),
                    })
                    .collect::<Vec<_>>();
                buttons.push(self.button_named("loadsave", "LoadingButton", Click::LoadSelection));
                if !self.frontend {
                    buttons.push(self.button_named("loadsave", "SaveButton", Click::SaveSelection));
                }
                if self.save_keys.pages {
                    buttons.push(self.button_named("loadsave", "PrevButton", Click::SavePage(-1)));
                    buttons.push(self.button_named("loadsave", "NextButton", Click::SavePage(1)));
                }
                if self.delete_enabled {
                    buttons.push(self.button_named("loadsave", "DeleteButton", Click::DeleteSelection));
                }
                buttons.push(back());
                buttons
            }
            Page::Controls => controls_buttons(self.vita, self.controls_pad, self.controls_page),
            Page::Game => game_buttons(self.vita, &self.draft, &self.available_languages, self.startup_cap_30),
            Page::Credits => [
                Some(back()),
                // credits.urc shows Rogue_Glow and hides EA_Glow on open; each swaps for the other.
                // A credits.urc without both logo buttons gets no logo button at all.
                credits::logos_present(&self.layouts["credits"]).then(|| self.button_named(
                    "credits",
                    if self.credits.rogue { "Rogue_Glow" } else { "EA_Glow" },
                    Click::CreditLogo,
                )),
                Some(Button::text(Rect::new(320., 410., 100., 35.), "Previous", Click::CreditScroll(-1))),
                Some(Button::text(Rect::new(430., 410., 100., 35.), "Next", Click::CreditScroll(1))),
            ]
            .into_iter()
            .flatten()
            .collect(),
            Page::Video => {
                let label = self.layouts["controls"]
                    .iter()
                    .find(|widget| widget.value("name") == "Brightness")
                    .map(|widget| widget.value("title"))
                    .filter(|title| !title.is_empty())
                    .unwrap_or("Brightness");
                video_buttons(VideoPolicy::current(), &self.draft, label)
            }
            _ => {
                let rows: Vec<(String, f32)> = match page {
                    Page::Audio => vec![
                        ("Music Volume".into(), 168.),
                        ("Effects Volume".into(), 208.),
                        ("Mute".into(), 298.),
                    ],
                    _ => Vec::new(),
                };
                let mut buttons = rows
                    .into_iter()
                    .enumerate()
                    .map(|(i, (text, y))| Button {
                        rect: Rect::new(
                            65.,
                            y,
                            226.,
                            if self.slider(page, i).is_some() {
                                40.
                            } else {
                                26.
                            },
                        ),
                        text,
                        art: String::new(),
                        hover: String::new(),
                        click: Click::Row(i),
                        sound: ButtonSound::default(),
                    })
                    .collect::<Vec<_>>();
                buttons.push(Button::text(
                    Rect::new(50., 400., 100., 35.),
                    "Apply",
                    Click::Apply,
                ));
                buttons.push(Button::text(
                    Rect::new(200., 400., 100., 35.),
                    "Cancel",
                    Click::Cancel,
                ));
                buttons
            }
        }
    }
    fn adjust(&mut self, page: Page, row: usize, delta: f32) {
        match (page, row) {
            (Page::Video, row) => adjust_video(&mut self.draft, row, delta),
            (Page::Audio, 0) => {
                self.draft_audio.music = (self.draft_audio.music + delta * 0.05).clamp(0., 1.)
            }
            (Page::Audio, 1) => {
                self.draft_audio.effects = (self.draft_audio.effects + delta * 0.05).clamp(0., 1.)
            }
            (Page::Audio, 2) => self.draft_audio.muted = !self.draft_audio.muted,
            (Page::Game, i) => {
                adjust_game(&mut self.draft, self.vita, i, delta, &self.available_languages, self.startup_cap_30);
            }
            (Page::Controls, row) if row < BINDINGS.len() => self.binding = Some(row),
            (Page::Controls, row) if row == BINDINGS.len() => {
                self.draft.pad_sensitivity =
                    (self.draft.pad_sensitivity + delta * 0.1).clamp(0.2, 3.)
            }
            (Page::Controls, row) if row == BINDINGS.len() + 1 => {
                self.draft.invert_pad = !self.draft.invert_pad
            }
            (Page::Controls, _) => {
                self.draft.pad_deadzone = (self.draft.pad_deadzone + delta * 0.02).clamp(0.1, 0.4)
            }
            _ => (),
        }
    }
    fn toggle(&self, page: Page, row: usize) -> Option<bool> {
        match (page, row) {
            (Page::Audio, 2) => Some(self.draft_audio.muted),
            (Page::Game, i) => game_rows(self.vita)[i].toggle(&self.draft, self.vita),
            (Page::Controls, row) if row == BINDINGS.len() + 1 => Some(self.draft.invert_pad),
            _ => None,
        }
    }
    /// Original main artwork behind loading and chapter selection.
    pub fn backdrop(&mut self) {
        self.draw(Page::Main, &[]);
    }
    fn slider(&self, page: Page, row: usize) -> Option<f32> {
        match (page, row) {
            (Page::Video, row) => video_slider(&self.draft, row),
            (Page::Audio, 0) => Some(self.draft_audio.music),
            (Page::Audio, 1) => Some(self.draft_audio.effects),
            (Page::Game, i) => game_rows(self.vita)[i].slider(&self.draft, self.vita),
            (Page::Controls, row) if row == BINDINGS.len() => {
                Some((self.draft.pad_sensitivity - 0.2) / 2.8)
            }
            (Page::Controls, row) if row == BINDINGS.len() + 2 => {
                Some((self.draft.pad_deadzone - 0.1) / 0.3)
            }
            _ => None,
        }
    }
    fn drag_slider(&mut self, page: Page, row: usize, value: f32) {
        let v = value.clamp(0., 1.);
        match (page, row) {
            (Page::Video, row) => drag_video(&mut self.draft, row, v),
            (Page::Audio, 0) => self.draft_audio.music = v,
            (Page::Audio, 1) => self.draft_audio.effects = v,
            (Page::Game, i) => game_rows(self.vita)[i].drag(&mut self.draft, self.vita, v),
            (Page::Controls, row) if row == BINDINGS.len() => {
                self.draft.pad_sensitivity = 0.2 + v * 2.8
            }
            (Page::Controls, row) if row == BINDINGS.len() + 2 => {
                self.draft.pad_deadzone = 0.1 + v * 0.3
            }
            _ => (),
        }
    }
    fn save_preview(&self, canvas: Canvas, index: usize, rect: Rect) {
        let r = canvas.rect(rect);
        if let Some(texture) = &self.save_previews[index] {
            // Crop to the frame without stretching a widescreen game view.
            let size = vec2(texture.width(), texture.height());
            let scale = (r.w / size.x).max(r.h / size.y);
            let source_size = r.size() / scale;
            let source = (size - source_size) * 0.5;
            draw_texture_ex(
                texture,
                r.x,
                r.y,
                WHITE,
                DrawTextureParams {
                    dest_size: Some(r.size()),
                    source: Some(Rect::new(source.x, source.y, source_size.x, source_size.y)),
                    ..Default::default()
                },
            );
        } else {
            draw_rectangle(r.x, r.y, r.w, r.h, BLACK);
            self.ui.font.draw(
                canvas,
                if self.save_usable[index] {
                    "No preview"
                } else {
                    &self.save_labels[index]
                },
                rect,
                17.,
                crate::ui::PAPER_TEXT,
            );
        }
    }
    /// The slot the save screen has selected, on its current page.
    fn selected_slot(&self) -> Slot {
        Slot::on_page(self.save_page, self.save_selected)
    }
    fn refresh_saves(&mut self, store: &Store) {
        for (index, slot) in (0..6).map(|i| (i, Slot::on_page(self.save_page, i))) {
            let loaded = store.read(slot);
            self.save_usable[index] = loaded.is_ok();
            self.save_previews[index] = loaded
                .as_ref()
                .ok()
                .and_then(|s| s.preview.as_ref())
                .and_then(|p| p.texture());
            self.save_dates[index] = loaded
                .as_ref()
                .map(|s| {
                    format!(
                        "{}{}",
                        save_screen::timestamp(s.saved_at),
                        if s.backup { " (backup)" } else { "" }
                    )
                })
                .unwrap_or_else(|_| slot.title().into_owned());
            self.save_labels[index] = loaded
                .map(|s| {
                    format!(
                        "{}{}",
                        s.game
                            .level()
                            .map_or("Unknown", |l| crate::campaign::level_title(&l.map)),
                        if s.backup { " (backup)" } else { "" }
                    )
                })
                .unwrap_or_else(|_| {
                    if store.exists(slot) {
                        "Unreadable save"
                    } else {
                        "Empty slot"
                    }
                    .into()
                });
        }
    }
    pub async fn check_save_previews(&mut self, store: &Store) -> Result<()> {
        self.refresh_saves(store);
        ensure!(
            self.save_previews[0].is_some() && self.save_previews[1].is_some(),
            "Saved previews missing from menu"
        );
        ensure!(
            self.save_previews[2].is_none() && self.save_previews[3].is_none(),
            "Legacy/damaged image did not fall back"
        );
        // Exercise the exact thumbnail drawing function with persisted images,
        // independently of shutters/layout art which could hide a missing image.
        for index in [0, 1] {
            clear_background(Color::new(0., 1., 0., 1.));
            self.save_preview(Canvas::new(screen_width(), screen_height()), index, Rect::new(0., 0., 640., 480.));
            let image = get_screen_data();
            let covered = image.bytes.chunks_exact(4).filter(|p| p[0] != 0 || p[1] != 255 || p[2] != 0).count();
            ensure!(covered > image.width as usize * image.height as usize / 2, "Stored thumbnail was not drawn by the menu");
            next_frame().await;
        }
        for index in [0, 1, 2] {
            self.save_selected = index;
            self.selected = index;
            self.save_film.open(index, get_time() - 1.);
            let buttons = self.buttons(Page::LoadSave);
            self.draw(Page::LoadSave, &buttons);
            crate::viewer::save_capture(std::path::Path::new(&format!(
                "private/save-preview-menu-{index}.png"
            )))?;
            next_frame().await;
        }
        self.save_selected = 1;
        self.selected = 1;
        self.save_film.open(0, get_time() - 1.);
        self.save_film.select(1, get_time() - 0.23);
        self.draw(Page::LoadSave, &self.buttons(Page::LoadSave));
        crate::viewer::save_capture(std::path::Path::new("private/save-menu-shutters.png"))?;
        next_frame().await;
        self.save_film.open(1, get_time() - 1.);
        let confirm = Page::ConfirmSave(Slot::Two);
        self.draw(confirm, &self.buttons(confirm));
        crate::viewer::save_capture(std::path::Path::new("private/save-menu-confirm.png"))?;
        next_frame().await;
        Ok(())
    }
    /// One frame of the Settings mirror thunder: a crack when the mirror flash is above half
    /// brightness and the 5 s cooldown is spent (thunder.rs). Only the Settings pages show the
    /// mirror.
    fn thunder_frame(&mut self, page: Page, audio: &mut audio::Audio) {
        let Some(thunder) = &mut self.thunder else { return };
        if page.layout() != "controls" {
            thunder.leave();
            return;
        }
        let now = get_time();
        let crack = self
            .arts
            .get(thunder::MIRROR)
            .and_then(|stages| thunder::flicker(stages, now as f32))
            .and_then(|level| thunder.tick(now, level));
        if let Some(path) = crack {
            self.play_sound(audio, path);
        }
    }
    /// A urc button sound, if the button names one and the file was read.
    fn play_sound(&self, audio: &mut audio::Audio, path: &str) {
        if let Some(bytes) = self.sounds.get(path) {
            audio.menu_cue(bytes.clone());
        }
    }
    fn controls_page(&mut self, delta: i32) {
        let count = BINDINGS.len().div_ceil(8) + usize::from(self.controls_pad);
        self.controls_page = (self.controls_page as i32 + delta).rem_euclid(count as i32) as usize;
        self.selected = 0;
    }
    fn back(&mut self, page: Page, prefs: &Preferences, audio: audio::Settings) -> Option<Action> {
        if self.post_game || self.frontend {
            if page == Page::Main {
                return None;
            }
            if page == Page::Credits {
                self.open(Page::Main, prefs, audio);
                return None;
            }
        }
        if let Some(parent) = page.parent() {
            self.open(parent, prefs, audio);
            None
        } else {
            self.close();
            Some(Action::Resume)
        }
    }
    /// The deferred mirror puppet, before this frame is drawn: a Settings-family page that
    /// needs it presents one frame with a loading cue, and the puppet loads before the next.
    /// Returns true when this frame should carry the cue.
    fn mirror_frame(&mut self, page: Page, assets: &mut Assets) -> bool {
        let state = &mut self.mirror_state;
        if page.layout() != "controls" {
            state.cue_shown = false;
        }
        let waiting = self.mirror.is_none() && !state.failed && menu_mirror_deferred();
        match mirror_step(waiting, state.cue_shown, page) {
            MirrorStep::Nothing => false,
            MirrorStep::Cue => {
                state.cue_shown = true;
                true
            }
            MirrorStep::Load => {
                self.load_deferred_mirror(assets);
                false
            }
        }
    }
    /// The menu build's own phase and texture scope are long closed, so the deferred load gets
    /// its own: the timing line prices it, and its reads use the load-time read window.
    #[inline(never)]
    #[cold]
    fn load_deferred_mirror(&mut self, assets: &mut Assets) {
        let _share = crate::texture::load_scope();
        let mut timing = crate::startup::Phase::new("menu_mirror_load");
        let loaded = texture::read_materials(assets).and_then(|specs| load_mirror(assets, &specs));
        timing.mark("mirror_actor");
        drop(timing);
        self.mirror_state.loads += 1;
        // The menu sampled no input while it was blocked here; the next frame drops what it
        // finds instead of applying it to the page that frame shows.
        self.mirror_state.drain = true;
        match loaded {
            Ok(mirror) => {
                eprintln!("[lg/menu] mirror_actor loaded");
                self.mirror = Some(mirror);
            }
            // At boot this failure stopped the menu build. Here a level may be running, so the
            // mirror stays empty and the pages and their thunder keep working.
            Err(error) => {
                eprintln!("[lg/menu] mirror_actor failed: {error:#}");
                self.mirror_state.failed = true;
            }
        }
    }
    /// The loading cue over the empty mirror, for the one frame presented before a deferred load.
    #[inline(never)]
    #[cold]
    fn draw_mirror_cue(&self) {
        let canvas = Canvas::new(screen_width(), screen_height());
        let mirror = Rect::new(356., 105., 231., 289.);
        self.ui.font.draw(canvas, "Loading...", Rect::new(mirror.x, mirror.center().y - 12., mirror.w, 24.), 20.,
            Color::new(0.85, 0.85, 0.85, 1.));
    }
    fn draw_mirror(&mut self) {
        let eye = vec3(125., 0., 38.);
        set_camera(&Camera3D {
            position: eye,
            target: vec3(0., 0., 33.),
            up: Vec3::Z,
            fovy: 40f32.to_radians(),
            z_near: 1.,
            render_target: Some(self.mirror_target.clone()),
            aspect: Some(384. / 480.),
            ..Default::default()
        });
        clear_background(Color::new(0., 0., 0., 0.));
        self.material
            .atmosphere(&crate::environment::Atmosphere::default(), eye);
        self.material.bind();
        self.mirror_state.drawn = self.mirror.is_some();
        if let Some(mirror) = &mut self.mirror { mirror.draw_filtered(
            "idle_stand_rocktoes",
            get_time() as f32,
            true,
            crate::skeletal::Transform {
                translation: Vec3::ZERO,
                rotation: Quat::from_rotation_z(-0.2),
            },
            1.,
            false,
            &["material15", "material16", "material17"],
        ); }
        gl_use_default_material();
        set_default_camera();
    }
    /// Desktop display titles, resolution preset caption and help text for Settings > Video.
    fn draw_pc_video_text(&self, canvas: Canvas, ink: Color, gamma: bool) {
        for (title, y) in [("Window Resolution", 80.), ("Display Mode", 178.)] {
            self.ui
                .font
                .draw(canvas, title, Rect::new(65., y, 226., 26.), 24., ink);
        }
        let preset = match SIZES[self.draft.resolution] {
            (1920, 1080) => "Full HD / 1080p",
            (2560, 1440) => "QHD / 1440p (2K)",
            (3840, 2160) => "Ultra HD / 4K",
            _ => "",
        };
        self.ui
            .font
            .draw(canvas, preset, Rect::new(65., 141., 226., 21.), 18., ink);
        if !gamma {
            for (text, y) in [
                ("Fullscreen fits your desktop.", 257.),
                ("Windowed uses the size above.", 281.),
            ] {
                self.ui
                    .font
                    .draw(canvas, text, Rect::new(65., y, 226., 21.), 17., ink);
            }
        }
    }
    fn draw(&mut self, page: Page, buttons: &[Button]) {
        let canvas = Canvas::new(screen_width(), screen_height());
        if page.layout() == "controls" {
            self.draw_mirror();
        }
        clear_background(BLACK);
        if page.layout() == "loadsave" {
            self.draw_save_underlay(canvas, get_time());
        }
        for widget in &self.layouts[page.layout()] {
            if widget.kind == "Alice3D" {
                let r = canvas.rect(Rect::new(356., 105., 231., 289.));
                draw_texture_ex(
                    &self.mirror_target.texture,
                    r.x,
                    r.y,
                    WHITE,
                    DrawTextureParams {
                        dest_size: Some(r.size()),
                        flip_y: true,
                        ..Default::default()
                    },
                );
            }
            if widget.kind == "AutoScroll" && page == Page::Credits {
                // In widget order, so the mouse art drawn after it overlaps the text as in retail.
                self.draw_credits(canvas);
            }
            if widget.kind != "Label" {
                continue;
            }
            if page.layout() == "loadsave"
                && (widget.value("name").starts_with("LoadSaveShot")
                    || [
                        "BigSaveShot",
                        "sepia1",
                        "bigcover_black",
                        "bigcover_left",
                        "bigcover_right",
                    ]
                    .contains(&widget.value("name")))
            {
                continue;
            }
            // DiskFull is activated only on its error path; MsgBackground only behind the
            // delete confirmation (`draw_delete_confirm`).
            if ["DiskFull", "MsgBackground"].contains(&widget.value("name")) {
                continue;
            }
            let group = widget.value("groupid");
            if !(group.is_empty() || page == Page::Settings && group == "group_main") {
                continue;
            }
            // Flicker, pulse and scroll come from the art's ui.shader stages (fx.rs). The Settings
            // mirror's reflect_lightning flickers here; its thunder follows the same flicker
            // (`thunder_frame`, thunder.rs).
            self.art(canvas, widget.art(), widget.rect, 1.);
        }
        if page == Page::Video {
            let ink = Color::from_hex(0x330b0b);
            self.art(
                canvas,
                "ui/control/head_2_video",
                Rect::new(48., 319., 256., 64.),
                1.,
            );
            let policy = VideoPolicy::current();
            if !policy.hide_pc {
                self.draw_pc_video_text(canvas, ink, policy.gamma);
            }
        }
        if matches!(page, Page::Audio | Page::Game) {
            let name = match page {
                Page::Audio => "audio",
                Page::Game => "game",
                _ => "control",
            };
            self.art(
                canvas,
                &format!("ui/control/head_2_{name}"),
                if page == Page::Game { game_header_art() } else { Rect::new(48., 319., 256., 64.) },
                1.,
            );
        }
        if page == Page::Controls && self.vita {
            self.ui.font.draw(canvas, "PS Vita Controls", Rect::new(65., 70., 226., 25.), 25., crate::ui::INK);
        }
        if page == Page::Settings {
            if let Some(b) = buttons.get(self.selected) {
                let art = match b.click {
                    Click::Page(Page::Video) => "video",
                    Click::Page(Page::Audio) => "audio",
                    Click::Page(Page::Game) => "game",
                    _ => "control",
                };
                self.art(
                    canvas,
                    &format!("ui/control/head_2_{art}"),
                    Rect::new(48., 319., 256., 64.),
                    1.,
                );
            }
        }
        if page.layout() == "loadsave" {
            self.draw_save_details(canvas, page, buttons);
        }
        if let Page::ConfirmDelete(_) = page {
            self.draw_delete_confirm(canvas, get_time());
        }
        if matches!(
            page,
            Page::ConfirmNew(_) | Page::ConfirmLoad(_) | Page::ConfirmSave(_)
        ) {
            let r = canvas.rect(Rect::new(100., 165., 440., 153.));
            self.ui.panel(r);
            let title = match page {
                Page::ConfirmNew(d) => format!("Start a new {} game?", d.name()),
                Page::ConfirmLoad(_) => "Replace this session with the saved game?".into(),
                Page::ConfirmSave(s) => format!("Replace {} with this game?", s.title()),
                _ => unreachable!(),
            };
            self.ui.font.draw(
                canvas,
                &title,
                Rect::new(112., 182., 416., 36.),
                24.,
                crate::ui::INK,
            );
            self.ui.font.draw(
                canvas,
                if matches!(page, Page::ConfirmNew(_)) {
                    "Your current game will be saved automatically."
                } else {
                    "Choose No to return."
                },
                Rect::new(114., 222., 412., 25.),
                18.,
                crate::ui::INK,
            );
        }
        let hint = self.ui.prompt(self.draft.show_prompt_icons(self.vita));
        let inline_game = page == Page::Game && self.vita;
        for (i, b) in buttons.iter().enumerate() {
            let selected = i == self.selected;
            self.art(
                canvas,
                if selected && !b.hover.is_empty() {
                    &b.hover
                } else {
                    &b.art
                },
                b.rect,
                1.,
            );
            let dark = Color::from_hex(if selected { 0x831c12 } else { 0x330b0b });
            if !b.text.is_empty() {
                let r = if page == Page::Video && matches!(b.click, Click::Row(_)) {
                    for (name, x) in [("prev", b.rect.x), ("next", b.rect.right() - 18.)] {
                        self.art(
                            canvas,
                            &format!(
                                "ui/control/hslider_{name}{}",
                                if selected { "_pressed" } else { "" }
                            ),
                            Rect::new(x, b.rect.y + 5., 16., 16.),
                            1.,
                        );
                    }
                    Rect::new(b.rect.x + 24., b.rect.y, b.rect.w - 48., 26.)
                } else if matches!(b.click, Click::Row(_)) {
                    Rect::new(b.rect.x, b.rect.y, b.rect.w, if inline_game { b.rect.h } else { 26. })
                } else if b.art == "ui/buttons/apply" {
                    Rect::new(b.rect.x + 24., b.rect.y, b.rect.w - 30., b.rect.h)
                } else {
                    b.rect
                };
                if let Click::Row(row) = b.click {
                    if page == Page::Controls && row < BINDINGS.len() {
                        self.ui.font.draw_left(
                            canvas,
                            BINDINGS[row].0,
                            Rect::new(r.x, r.y, r.w - 80., r.h),
                            20.,
                            dark,
                        );
                        hint.draw(
                            canvas,
                            if self.controls_pad {
                                &self.draft.pad_bindings[row]
                            } else if Preferences::vita_emulation() {
                                crate::input::vita_label(&self.draft.bindings[row])
                            } else {
                                &self.draft.bindings[row]
                            },
                            Rect::new(r.right() - 78., r.y, 78., r.h),
                            19.,
                            dark,
                        );
                    } else if page != Page::Video {
                        let width = if self.toggle(page, row).is_some() {
                            r.w - 38.
                        } else if inline_game && self.slider(page, row).is_some() {
                            129.
                        } else {
                            r.w
                        };
                        self.ui.font.draw_left(
                            canvas,
                            &b.text,
                            Rect::new(r.x, r.y, width, r.h),
                            if inline_game { 22. } else { 24. },
                            dark,
                        );
                    } else {
                        self.ui.font.draw(canvas, &b.text, r, 24., dark);
                    }
                } else {
                    self.ui.font.draw(canvas, &b.text, r, 24., dark);
                }
            }
            if let Click::Row(row) = b.click {
                if let Some(value) = self.toggle(page, row) {
                    self.art(
                        canvas,
                        if value {
                            "ui/control/checkbox_checked"
                        } else {
                            "ui/control/checkbox_unchecked"
                        },
                        checkbox_art(inline_game, b.rect),
                        1.,
                    );
                }
                if let Some(value) = self.slider(page, row) {
                    let bar = slider_bar(inline_game, b.rect);
                    self.art(
                        canvas,
                        "ui/control/hslider_bar",
                        bar,
                        1.,
                    );
                    self.art(
                        canvas,
                        "ui/control/hslider_indicator",
                        slider_indicator(bar, value),
                        1.,
                    );
                }
            }
        }
        if page == Page::Settings && !self.vita {
            self.ui.font.draw(
                canvas,
                "1 Video   2 Audio   3 Controls   4 Game",
                Rect::new(85., 441., 455., 24.),
                20.,
                WHITE,
            );
        }
        if page.settings() || (page == Page::Settings && self.vita) {
            hint.draw(
                canvas,
                if self.vita {
                    if self.binding.is_some() { "Press a Vita button   Start cancels" }
                    else { "D-pad: browse / adjust   Cross: select   Circle: back" }
                } else if self.binding.is_some() {
                    if self.controls_pad {
                        "Press a button   Start / Esc cancel   Delete clear"
                    } else {
                        "Press a key, mouse button or wheel   Esc cancels"
                    }
                } else if self.using_pad {
                    "D-pad / stick: browse   A: select   B: back"
                } else {
                    "Arrows adjust   Enter select   Esc cancel"
                },
                Rect::new(80., 442., 478., 24.),
                19.,
                WHITE,
            );
            if page == Page::Controls {
                self.ui.font.draw(
                    canvas,
                    &format!(
                        "{} / {}",
                        self.controls_page + 1,
                        BINDINGS.len().div_ceil(8) + usize::from(self.controls_pad)
                    ),
                    Rect::new(155., 312., 45., 20.),
                    18.,
                    BLACK,
                );
            }
        }
        if self.vita && page.layout() == "loadsave" {
            hint.draw(
                canvas,
                if page == Page::LoadSave {
                    "D-pad: browse   Cross: select   Circle: back"
                } else {
                    "D-pad: choose   Cross: confirm   Circle: back"
                },
                Rect::new(100., 453., 515., 24.),
                18.,
                WHITE,
            );
        }
        if page == Page::Main && !buttons.is_empty() {
            hint.draw(
                canvas,
                if self.vita {
                    if self.frontend || self.post_game { "Select: chapters" }
                    else { "Select: chapters   Start / Circle: back to game" }
                } else if self.frontend || self.post_game {
                    "Tab: chapters"
                } else if self.using_pad {
                    "Tab: chapters   Start / B: back to game"
                } else {
                    "Tab: chapters   Esc: back to game"
                },
                Rect::new(285., 451., 345., 25.),
                18.,
                WHITE,
            );
        }
        if !self.message.is_empty() {
            let r = canvas.rect(Rect::new(86., 10., 470., 48.));
            self.ui.panel(r);
            self.ui.font.draw(
                canvas,
                &self.message,
                Rect::new(102., 14., 438., 40.),
                22.,
                crate::ui::INK,
            );
        }
    }
    /// The world loop does not advance while this modal loop is running.
    pub async fn run(
        &mut self,
        prefs: &mut Preferences,
        audio: &mut audio::Audio,
        assets: &mut Assets,
        store: &Store,
        deletion_allowed: bool,
        listener: Vec3,
        yaw: f32,
        input: &mut crate::input::Input,
    ) -> Action {
        show_mouse(false);
        self.delete_enabled = self.save_keys.delete && deletion_allowed && store.accepts_writes();
        self.refresh_saves(store);
        loop {
            let page = self.page.unwrap_or(Page::Main);
            let mut action = None;
            let focused = crate::look::window_focused();
            input.update(prefs, focused);
            self.mirror_state.frame += 1;
            // After the deferred mirror load: edges sampled while the menu was blocked are
            // dropped, and keys still held stay blocked until released.
            let drained = self.mirror_state.take_drain();
            if drained {
                input.suppress();
                self.mirror_state.drained += 1;
            }
            self.using_pad = input.desktop_pad();
            self.save_film.update_audio(audio.settings, focused);
            let buttons = self.buttons(page);
            self.selected = self.selected.min(buttons.len().saturating_sub(1));
            let previous_selected = self.selected;
            if !frontend_music_wanted(self.frontend, self.post_game) {
                // The pause menu inside a level never carries the front-end track.
                audio.stop_frontend_music();
            }
            update_menu_audio(audio, assets, get_frame_time(), listener, yaw, !self.frontend && !self.post_game, focused);
            if page == Page::Credits {
                self.credits.tick(get_time());
            }
            self.thunder_frame(page, audio);
            let canvas = Canvas::new(screen_width(), screen_height());
            let mouse = Vec2::from(mouse_position());
            // Vita Cross emits both Enter and a left click. Keep Cross as an
            // jump/resume button in gameplay, but let menu confirmation use
            // the D-pad-selected widget rather than the virtual cursor's hit.
            // Ignore its release-position event too; touch alone stays usable.
            let pointer_input = pointer_input_allowed(
                Preferences::vita_emulation(), is_key_down(KeyCode::Enter), is_key_released(KeyCode::Enter),
            );
            let hit = buttons
                .iter()
                .position(|b| b.rect.contains(canvas.pointer(mouse)));
            if focused && !drained {
                if let Some(row) = self.binding {
                    if is_key_pressed(KeyCode::Escape) || input.pad_pressed("Start") {
                        self.binding = None;
                        self.message.clear();
                    } else if let Some(name) = if self.controls_pad {
                        if is_key_pressed(KeyCode::Delete) {
                            Some("None".into())
                        } else {
                            input.capture_pad().map(str::to_owned)
                        }
                    } else {
                        crate::input::capture_binding()
                    } {
                        if self.draft.bind(row, &name, self.controls_pad) {
                            self.binding = None;
                            self.message.clear();
                            input.suppress();
                        } else {
                            self.message = "That control is reserved. Choose another.".into();
                        }
                    }
                } else {
                    if pointer_input && mouse.distance_squared(self.previous_pointer) > 1. {
                        if let Some(i) = hit {
                            self.selected = i;
                        }
                    }
                    if let Some(i) = hit {
                        if let Click::Row(row) = buttons[i].click {
                            let p = canvas.pointer(mouse);
                            let inline = page == Page::Game && self.vita;
                            if let Some(value) = slider_drag(pointer_input, input.pointer_held(), inline, buttons[i].rect, p)
                                .filter(|_| self.slider(page, row).is_some())
                            {
                                self.drag_slider(page, row, value);
                            }
                        }
                    }
                    if input.ui(KeyCode::Down) {
                        self.selected = step_focus(self.selected, buttons.len(), true);
                    }
                    if input.ui(KeyCode::Up) {
                        self.selected = step_focus(self.selected, buttons.len(), false);
                    }
                    if matches!(page, Page::ConfirmDelete(_)) {
                        if input.ui(KeyCode::Left) {
                            self.selected = 0;
                        } else if input.ui(KeyCode::Right) {
                            self.selected = 1;
                        }
                    }
                    let activated = activation_index(pointer_input,
                        is_mouse_button_pressed(MouseButton::Left), hit,
                        input.ui(KeyCode::Enter), self.selected);
                    let click = if page == Page::Main && input.ui(KeyCode::Tab) {
                        Some(Click::Action(Action::Chapters))
                    } else if input.ui(KeyCode::Escape) {
                        Some(Click::Back)
                    } else if page == Page::Quit && is_key_pressed(KeyCode::Y) {
                        Some(Click::Action(Action::Quit))
                    } else if page == Page::Quit && is_key_pressed(KeyCode::N) {
                        Some(Click::Back)
                    } else if page == Page::Settings && is_key_pressed(KeyCode::Key1) {
                        Some(Click::Page(Page::Video))
                    } else if page == Page::Settings && is_key_pressed(KeyCode::Key2) {
                        Some(Click::Page(Page::Audio))
                    } else if page == Page::Settings && is_key_pressed(KeyCode::Key3) {
                        Some(Click::Page(Page::Controls))
                    } else if page == Page::Settings && is_key_pressed(KeyCode::Key4) {
                        Some(Click::Page(Page::Game))
                    } else if let Some(i) = activated {
                        Some(buttons[i].click)
                    } else if page == Page::Controls
                        && (input.pad_pressed("LB")
                            || is_key_pressed(KeyCode::PageUp)
                            || mouse_wheel().1 > 0.)
                    {
                        Some(Click::ControlsPage(-1))
                    } else if page == Page::Controls
                        && (input.pad_pressed("RB")
                            || is_key_pressed(KeyCode::PageDown)
                            || mouse_wheel().1 < 0.)
                    {
                        Some(Click::ControlsPage(1))
                    } else {
                        None
                    };
                    let left = input.ui(KeyCode::Left);
                    if left || input.ui(KeyCode::Right) {
                        if let Click::Row(row) = buttons[self.selected].click {
                            self.adjust(page, row, if left { -1. } else { 1. });
                        }
                    }
                    // urc `hoversound`: only when the selection moves onto a button that has one,
                    // never for the default selection of a page that just opened.
                    if let Some(path) = hover_sound(&buttons, previous_selected, self.selected) {
                        self.play_sound(audio, path);
                    }
                    if let Some(click) = click.filter(|&click| {
                        save_screen::confirmation_accepts(self.save_confirm_opened, click, get_time())
                    }) {
                        // urc `clicksound` of the activated button. Back, the confirmation
                        // pages and keyboard shortcuts have none, as in retail.
                        if let Some(b) = activated.and_then(|i| buttons.get(i)).filter(|b| b.click == click) {
                            self.play_sound(audio, &b.sound.click);
                        }
                        match click {
                            Click::Back | Click::Cancel => {
                                if click == Click::Cancel {
                                    finish_preferences(click, prefs, &mut self.draft, |_| Ok(())).expect("cancel does not write settings");
                                }
                                action = self.back(page, prefs, audio.settings);
                            }
                            Click::Page(p) => {
                                if p == Page::LoadSave && self.save_page != 0 {
                                    self.save_page = 0;
                                    self.refresh_saves(store);
                                }
                                self.open(p, prefs, audio.settings);
                            }
                            Click::Action(a) => {
                                if a == Action::Chapters {
                                    // Keep the main menu underneath the modal chapter chooser.
                                } else if matches!(a, Action::Save(_) | Action::Load(_)) {
                                    self.open(Page::LoadSave, prefs, audio.settings);
                                } else {
                                    self.close();
                                }
                                action = Some(a);
                            }
                            Click::Row(row) => {
                                if !(pointer_input && is_mouse_button_pressed(MouseButton::Left)
                                    && self.slider(page, row).is_some()
                                    && slider_pointer(page == Page::Game && self.vita,
                                        buttons[hit.unwrap_or(self.selected)].rect, canvas.pointer(mouse)).is_some())
                                {
                                    let previous = page == Page::Video
                                        && pointer_input
                                        && is_mouse_button_pressed(MouseButton::Left)
                                        && hit.is_some_and(|i| {
                                            canvas.pointer(mouse).x < buttons[i].rect.x + 24.
                                        });
                                    self.adjust(page, row, if previous { -1. } else { 1. });
                                }
                            }
                            Click::Reset => reset_controls(&mut self.draft, self.vita, self.controls_pad),
                            Click::ControlsPage(delta) => self.controls_page(delta),
                            Click::Device if !self.vita => {
                                self.controls_pad = !self.controls_pad;
                                self.controls_page = 0;
                                self.selected = 0;
                            }
                            Click::Device => (),
                            Click::Slot(i) => {
                                self.save_selected = i;
                                self.save_film.select(i, get_time());
                                self.save_film.sound(audio);
                                self.message.clear();
                            }
                            Click::LoadSelection => {
                                if self.save_usable[self.save_selected] {
                                    let slot = self.selected_slot();
                                    if self.frontend {
                                        action = Some(Action::Load(slot));
                                    } else {
                                        self.open(Page::ConfirmLoad(slot), prefs, audio.settings);
                                    }
                                } else {
                                    self.message =
                                        if self.frontend { "This slot has no usable save." } else { "This slot has no usable save. Choose Save to create one." }
                                            .into();
                                }
                            }
                            Click::SaveSelection => {
                                if self.post_game {
                                    self.message =
                                        "Campaign complete. Load a checkpoint or start a new game."
                                            .into();
                                    continue;
                                }
                                let slot = self.selected_slot();
                                if slot == Slot::Auto {
                                    self.message = "Choose a manual slot or the quick save.".into();
                                } else if store.exists(slot) {
                                    self.open(Page::ConfirmSave(slot), prefs, audio.settings);
                                } else {
                                    action = Some(Action::Save(slot));
                                }
                            }
                            Click::SavePage(delta) => {
                                let next = save_screen::turn_page(
                                    self.save_page,
                                    delta,
                                    self.save_keys.pages,
                                );
                                if next != self.save_page {
                                    // loadsave.urc: shutters close and the page turns. The
                                    // projector is Prev/Next's `clicksound`, played above.
                                    self.save_page = next;
                                    self.refresh_saves(store);
                                    self.save_film.open(self.save_selected, get_time());
                                    self.message.clear();
                                }
                            }
                            Click::DeleteSelection if self.delete_enabled => {
                                let slot = self.selected_slot();
                                match save_screen::delete_request(slot, store.exists(slot)) {
                                    Ok(()) => {
                                        self.open(Page::ConfirmDelete(slot), prefs, audio.settings);
                                        if !self.save_usable[self.save_selected] {
                                            self.message = format!("Unreadable save in {}", slot.title());
                                        }
                                    }
                                    Err(message) => self.message = message.into(),
                                }
                            }
                            Click::DeleteConfirmed if self.delete_enabled => {
                                if let Page::ConfirmDelete(slot) = page {
                                    let result = store.delete(slot);
                                    self.refresh_saves(store);
                                    self.open(Page::LoadSave, prefs, audio.settings);
                                    self.message = match result {
                                        Ok(()) => format!("{} deleted", slot.title()),
                                        Err(e) => format!("Delete failed: {e:#}"),
                                    };
                                }
                            }
                            Click::DeleteSelection | Click::DeleteConfirmed => (),
                            Click::CreditScroll(delta) => self.credits.page(delta),
                            Click::CreditLogo => {
                                self.credits.logo();
                                // The other logo takes the button's place in the list.
                                self.selected = 1;
                            }
                            Click::Apply => {
                                let display_changed = display_changed(prefs, &self.draft);
                                let draft_audio = self.draft_audio;
                                match finish_preferences(click, prefs, &mut self.draft, |draft| {
                                    draft.save().and_then(|_| draft_audio.save())
                                }) {
                                    Ok(()) => {
                                        audio.settings = self.draft_audio;
                                        if display_changed {
                                            prefs.display();
                                        }
                                        #[cfg(feature = "vita_renderer")]
                                        crate::render::vita_renderer::prepare_gamma(prefs.gamma);
                                        self.open(Page::Settings, prefs, audio.settings);
                                        let restart_cap = self.vita && prefs.vita_cap_30.is_some_and(|cap| cap != self.startup_cap_30);
                                        self.message = settings_saved(&self.startup_language, &prefs.language, restart_cap).into();
                                    }
                                    Err(e) => {
                                        self.message = format!("Could not save settings: {e}")
                                    }
                                }
                            }
                        }
                    }
                }
            }
            self.previous_pointer = mouse;
            if is_quit_requested() {
                self.close();
                action = Some(Action::Quit);
            }
            // Consume the activating click/key before handing control back to gameplay.
            if let Some(action) = action {
                // Leaving the menus for a level, a film or the desktop: the front-end track and
                // its buffer go now, before the caller starts any load. The chapter chooser is
                // still the front end and keeps it.
                if action != Action::Chapters {
                    audio.stop_frontend_music();
                }
                input.suppress();
                show_mouse(true);
                next_frame().await;
                return action;
            }
            let page = self.page.unwrap_or(Page::Main);
            let buttons = self.buttons(page);
            self.selected = self.selected.min(buttons.len().saturating_sub(1));
            let cue = self.mirror_frame(page, assets);
            self.mirror_state.drawn = false;
            self.draw(page, &buttons);
            self.mirror_state.cue_drawn = cue;
            if cue {
                self.draw_mirror_cue();
            }
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            self.probe_menu(page);
            if focused {
                self.ui.cursor();
            }
            if capture_requested(focused, drained, is_key_pressed(KeyCode::F12)) {
                let path = std::path::PathBuf::from(format!(
                    "private/screenshots/menu-{}.png",
                    (get_time() * 1000.) as u64
                ));
                if let Err(e) = crate::viewer::save_capture(&path) {
                    self.message = format!("Capture failed: {e}");
                }
            }
            next_frame().await;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    // S83 finding 1: F3 opens Audio, a touch lands on Music Volume (108, 200) while the first
    // puppet load runs and stays put. Frame 3 is the drained frame: it sees the touch start and
    // discards it. Frames 4 and 5 see the same contact still held and no new press: the volume
    // stays 0.50. Touch ends on frame 6. A fresh touch on frame 7 drags as usual.
    #[test]
    fn a_touch_held_through_the_mirror_load_moves_no_slider_until_a_fresh_press() {
        use crate::replay::input::Frame;
        let row = Rect::new(80., 168., 220., 40.);
        let at = (108., 200.);
        let touch = |down: bool, pressed: bool, released: bool| Frame {
            mouse_down: down as u8, mouse_pressed: pressed as u8, mouse_released: released as u8,
            mouse: at, ..Frame::default()
        };
        // (frame, sample, drained frame)
        let frames = [
            (3, touch(true, true, false), true),
            (4, touch(true, false, false), false),
            (5, touch(true, false, false), false),
            (6, touch(false, false, true), false),
            (7, touch(true, true, false), false),
            (8, touch(true, false, false), false),
        ];
        let mut input = crate::input::Input::default();
        let mut music = 0.5_f32;
        let mut seen = Vec::new();
        for (frame, sample, drained) in frames {
            let held_by_backend = sample.mouse_button(MouseButton::Left, false);
            input.test_sample(sample);
            if drained {
                input.suppress_captured();
            } else if let Some(value) = slider_drag(true, input.test_pointer_held(), false, row, Vec2::from(at)) {
                music = value.clamp(0., 1.);
            }
            seen.push((frame, held_by_backend, music));
        }
        assert_eq!(&seen[..4], &[(3, true, 0.5), (4, true, 0.5), (5, true, 0.5), (6, false, 0.5)],
            "the contact from the load moves nothing: {seen:?}");
        assert!((seen[4].2 - 0.1).abs() < 1e-6 && seen[5].2 == seen[4].2, "a fresh press drags: {seen:?}");
    }
    // S83 finding 3: the F12 capture is user input too, and the drained frame drops it.
    #[test]
    fn the_drained_frame_takes_no_menu_capture() {
        assert!(capture_requested(true, false, true));
        assert!(!capture_requested(true, true, true), "drained frame");
        assert!(!capture_requested(false, false, true), "unfocused");
        assert!(!capture_requested(true, false, false));
    }
    // The deferred mirror loads only on a Settings-family page, the direct Audio entry
    // included: one frame with the loading cue, then the load. No other page loads it, however
    // long it idles. The frame after the load drops its input once.
    #[test]
    fn the_deferred_mirror_loads_only_on_a_settings_page_after_one_cue_frame() {
        use MirrorStep::*;
        for page in [Page::Main, Page::Settings, Page::Audio] {
            assert_eq!(mirror_step(false, false, page), Nothing, "loaded, failed or eager");
        }
        for page in [Page::Settings, Page::Video, Page::Audio, Page::Game, Page::Controls] {
            assert_eq!(mirror_step(true, false, page), Cue, "{page:?}");
            assert_eq!(mirror_step(true, true, page), Load, "{page:?}");
            assert_eq!(page.layout(), "controls", "{page:?} draws the mirror");
        }
        for page in [Page::Main, Page::LoadSave, Page::NewGame, Page::Quit, Page::Credits] {
            assert_eq!(mirror_step(true, false, page), Nothing, "{page:?}");
            assert_eq!(mirror_step(true, true, page), Nothing, "{page:?}");
            assert_ne!(page.layout(), "controls", "{page:?}");
        }
        let mut state = MirrorState::default();
        assert!(!state.take_drain(), "no load, nothing to drop");
        state.drain = true;
        assert!(state.take_drain(), "the frame after a load drops its input");
        assert!(!state.take_drain(), "only that one frame");
    }
    #[test]
    fn safe_footing_is_offered_on_the_vita_while_a_level_runs() -> Result<()> {
        assert!(recover_button(false, true).is_none(), "desktop keeps R");
        assert!(recover_button(true, false).is_none(), "front end and post game have no level");
        let button = recover_button(true, true).unwrap();
        assert_eq!(button.click, Click::Action(Action::Recover));
        assert!(button.rect.x >= 0. && button.rect.right() <= 640. && button.rect.bottom() <= 450.,
            "clear of the hint line at y 451");
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let main = layout(&String::from_utf8_lossy(&assets.read("ui/main.urc")?))?;
        let stock = main.iter().filter(|w| w.kind == "Button").collect::<Vec<_>>();
        assert_eq!(stock.len(), 5);
        for w in stock {
            assert!(!w.rect.overlaps(&button.rect), "{}", w.value("name"));
        }
        Ok(())
    }
    #[test]
    fn vita_settings_navigation_and_touch_use_disjoint_rows() {
        let draft = Preferences::default();
        let game = game_buttons(true, &draft, &[], false);
        let controls = controls_buttons(true, false, 0);
        assert_eq!(controls[0].click, Click::Row(0));
        assert_eq!(game_buttons(false, &draft, &[], false)[0].text, "Sensitivity");
        assert_eq!(game[0].text, "Stick Sensitivity");
        assert_eq!(game[6].text, "Touch Sensitivity");
        assert_eq!(game[7].text, "Invert Touch");
        assert_eq!(game[8].text, "Stick Deadzone");
        assert_eq!(game[9].text, "Language: Auto");
        assert_eq!(game[10].text, "Frame Limit: Off");
        assert_eq!(game[11].text, "Button Prompts: Icons");
        assert!(!game_buttons(false, &draft, &[], false).iter().any(|b| b.text.starts_with("Frame Limit")));
        let check_layout = |buttons: &[Button]| {
            for (i, button) in buttons.iter().enumerate() {
                assert_ne!(button.click, Click::Device);
                assert!(button.rect.x >= 0. && button.rect.right() <= 640. && button.rect.bottom() <= 435.);
                assert!(!buttons[..i].iter().any(|b| b.rect.overlaps(&button.rect)), "{}", button.text);
                let hit = buttons.iter().position(|b| b.rect.contains(button.rect.center()));
                assert_eq!(activation_index(true, true, hit, false, 0), Some(i));
                assert_eq!(activation_index(false, true, Some(0), true, i), Some(i));
            }
        };
        check_layout(&game);
        check_layout(&game_buttons(false, &draft, &[], false));
        for page in 0..BINDINGS.len().div_ceil(8) {
            let buttons = controls_buttons(true, false, page);
            check_layout(&buttons);
            assert_eq!(buttons[0].click, Click::Row(page * 8));
            assert!(buttons.iter().any(|b| b.click == Click::Reset));
            assert!(buttons.iter().any(|b| b.click == Click::ControlsPage(-1)));
            assert!(buttons.iter().any(|b| b.click == Click::ControlsPage(1)));
        }
        for (i, row) in game_rows(true).iter().enumerate() {
            if row.slider(&draft, true).is_none() { continue; }
            let rect = game[i].rect;
            let bar = slider_bar(true, rect);
            let end = slider_indicator(bar, 1.);
            assert!(rect.contains(vec2(bar.x, bar.y)));
            assert!(end.right() <= rect.right() && end.bottom() <= rect.bottom());
            assert_eq!(slider_pointer(true, rect, vec2(bar.right(), bar.center().y)), Some(1.));
            assert_eq!(slider_pointer(true, rect, rect.center()), None);
        }
    }

    #[test]
    fn game_layout_keeps_all_rows_and_widgets_inside_the_parchment() {
        let draft = Preferences::default();
        for (vita, width, height, count, gap) in [
            (false, 1920., 1080., 9, 2.),
            (true, 960., 544., 14, 1.),
        ] {
            let canvas = Canvas::new(width, height);
            let parchment = canvas.rect(GAME_PARCHMENT);
            let inside = |outer: Rect, inner: Rect| {
                outer.x <= inner.x && outer.y <= inner.y
                    && inner.right() <= outer.right() && inner.bottom() <= outer.bottom()
            };
            let buttons = game_buttons(vita, &draft, &[], false);
            let (rows, footer) = buttons.split_at(count);
            assert_eq!(rows.len(), game_rows(vita).len());
            assert_eq!(rows[0].text, if vita { "Stick Sensitivity" } else { "Sensitivity" });
            assert_eq!(rows[count - 2].text, "Controls: Modern");
            assert_eq!(rows[count - 1].text, "HUD Timers");
            assert_eq!(footer.len(), 2);
            assert_eq!((footer[0].click, footer[0].rect), (Click::Apply, Rect::new(50., 400., 100., 35.)));
            assert_eq!((footer[1].click, footer[1].rect), (Click::Cancel, Rect::new(200., 400., 100., 35.)));
            let top = rows[0].rect.y - GAME_PARCHMENT.y;
            let bottom = GAME_PARCHMENT.bottom() - rows[count - 1].rect.bottom();
            assert!(top > 0. && top == bottom, "Vita={vita}: margins {top}, {bottom}");
            for pair in rows.windows(2) {
                assert_eq!(pair[1].rect.y - pair[0].rect.bottom(), gap, "Vita={vita}");
            }

            for (i, (button, row)) in rows.iter().zip(game_rows(vita)).enumerate() {
                assert_eq!(button.click, Click::Row(i));
                let check = |part, rect| {
                    assert!(inside(parchment, canvas.rect(rect)),
                        "Vita={vita}: {} {part} leaves the parchment: {rect:?}", button.text);
                    assert!(!buttons.iter().enumerate().any(|(j, b)| j != i && b.rect.overlaps(&rect)),
                        "Vita={vita}: {} {part} overlaps another hitbox", button.text);
                };
                check("hitbox", button.rect);
                if vita {
                    assert_eq!(button.rect.h, 20., "{}", button.text);
                }
                if row.toggle(&draft, vita).is_some() {
                    check("checkbox", checkbox_art(vita, button.rect));
                }
                if row.slider(&draft, vita).is_some() {
                    let bar = slider_bar(vita, button.rect);
                    check("bar", bar);
                    // Both endpoints bound the indicator's full sweep.
                    check("minimum indicator", slider_indicator(bar, 0.));
                    check("maximum indicator", slider_indicator(bar, 1.));
                }
            }

            let rects: Vec<_> = std::iter::once(("Game header artwork", game_header_art()))
                .chain(buttons.iter().map(|b| (b.text.as_str(), b.rect))).collect();
            for (i, (name, rect)) in rects.iter().enumerate() {
                assert!(inside(Rect::new(0., 0., 640., 480.), *rect));
                for (other_name, other) in &rects[..i] {
                    assert!(!other.overlaps(rect), "Vita={vita}: {name} overlaps {other_name}");
                }
            }
        }
    }

    #[test]
    fn switching_control_modes_normalizes_the_distance_before_adjusting() {
        use crate::preferences::ControlMode;
        let mut draft = Preferences { camera_distance: 220., ..Preferences::default() };
        ControlStyle.adjust(&mut draft, false, 1., &[]);
        assert_eq!(draft.controls, ControlMode::Original);
        assert_eq!(draft.camera_distance, 192.);
        assert_eq!(Camera.slider(&draft, false), Some(1.));
        Camera.adjust(&mut draft, false, -1., &[]);
        assert_eq!(draft.camera_distance, 182.);
        assert!(Camera.slider(&draft, false).unwrap() < 1.);

        Camera.drag(&mut draft, false, 0.);
        assert_eq!(draft.camera_distance, 76.);
        ControlStyle.adjust(&mut draft, false, 1., &[]);
        assert_eq!(draft.controls, ControlMode::Modern);
        assert_eq!(draft.camera_distance, 80.);
        assert_eq!(draft.controls.camera_distance(draft.camera_distance), 80.);
        assert_eq!(Camera.slider(&draft, false), Some(0.));
    }

    #[test]
    fn button_prompt_style_is_vita_only_and_updates_the_settings_draft() {
        let mut draft = Preferences::default();
        assert!(!game_buttons(false, &draft, &[], false).iter().any(|b| b.text.starts_with("Button Prompts")));
        let index = game_rows(true).iter().position(|row| matches!(row, PromptDisplay)).unwrap();
        let row = game_rows(true)[index];
        for (direction, expected) in [(1., "Text"), (-1., "Icons")] {
            row.adjust(&mut draft, true, direction, &[]);
            assert_eq!(game_buttons(true, &draft, &[], false)[index].text, format!("Button Prompts: {expected}"));
        }
    }

    #[test]
    fn game_controls_choice_cycles_in_both_layouts() {
        for vita in [false, true] {
            let mut draft = Preferences::default();
            let index = game_rows(vita).iter().position(|row| matches!(row, ControlStyle)).unwrap();
            assert_eq!(game_buttons(vita, &draft, &[], false)[index].text, "Controls: Modern");
            ControlStyle.adjust(&mut draft, vita, 1., &[]);
            assert_eq!(game_buttons(vita, &draft, &[], false)[index].text, "Controls: Original");
            Camera.drag(&mut draft, vita, 0.);
            assert_eq!(draft.camera_distance, 76.);
            Camera.adjust(&mut draft, vita, 50., &[]);
            assert_eq!(draft.camera_distance, 192.);
            ControlStyle.adjust(&mut draft, vita, -1., &[]);
            assert_eq!(draft.controls, crate::preferences::ControlMode::Modern);
            Camera.drag(&mut draft, vita, 1.);
            assert_eq!(draft.camera_distance, 220.);
        }
    }

    #[test]
    fn game_controls_and_hud_timers_confirm_click_apply_and_cancel_independently() {
        use crate::preferences::ControlMode::{Modern, Original};
        for vita in [false, true] {
            let mut committed = Preferences::default();
            let mut draft = committed.clone();
            let buttons = game_buttons(vita, &draft, &[], false);
            let mut selected = buttons.iter().position(|b| b.text.starts_with("Controls:")).unwrap() - 1;
            let at_start = selected;
            selected = step_focus(selected, buttons.len(), true);
            assert_eq!(buttons[selected].text, "Controls: Modern");
            let controls = selected;
            selected = step_focus(selected, buttons.len(), true);
            assert_eq!(buttons[selected].text, "HUD Timers");
            let timers = selected;
            selected = step_focus(selected, buttons.len(), true);
            assert_eq!(buttons[selected].click, Click::Apply);
            let apply = selected;
            let cancel = step_focus(apply, buttons.len(), true);
            assert_eq!(buttons[cancel].click, Click::Cancel);
            for expected in [timers, controls, at_start] {
                selected = step_focus(selected, buttons.len(), false);
                assert_eq!(selected, expected);
            }

            let activate_row = |index: usize, via_pointer: bool, draft: &mut Preferences| {
                let hit = buttons.iter().position(|button| button.rect.contains(buttons[index].rect.center()));
                let selected = if via_pointer { at_start } else { index };
                let activated = activation_index(via_pointer, via_pointer, hit, !via_pointer, selected).unwrap();
                let Click::Row(row) = buttons[activated].click else { panic!("expected a Game row") };
                adjust_game(draft, vita, row, 1., &[], false);
            };
            for (action, pointer) in [(apply, false), (cancel, true)] {
                let before = draft.clone();
                let mut expected = before.clone();
                expected.controls = if action == apply { Original } else { Modern };
                activate_row(controls, pointer, &mut draft);
                assert_eq!(draft, expected);
                expected.hud_timers = !expected.hud_timers;
                activate_row(timers, !pointer, &mut draft);
                assert_eq!(draft, expected);
                assert_eq!(committed, before, "editing only changes the draft");
                finish_preferences(buttons[action].click, &mut committed, &mut draft, |saved| {
                    assert_eq!(action, apply, "Cancel must not persist");
                    let bytes = serde_json::to_vec_pretty(saved)?;
                    assert_eq!(serde_json::from_slice::<Preferences>(&bytes)?, expected);
                    let json: serde_json::Value = serde_json::from_slice(&bytes)?;
                    assert_eq!(json["controls"], "Original");
                    assert_eq!(json["hud_timers"], false);
                    Ok(())
                }).unwrap();
                assert_eq!(committed.controls, Original);
                assert!(!committed.hud_timers);
                assert_eq!(draft, committed, "Cancel restores both applied values");
            }
        }
    }

    #[test]
    fn game_subtitle_font_follows_subtitles_and_cycles_in_both_layouts() {
        for vita in [false, true] {
            let mut draft = Preferences::default();
            let index = game_rows(vita).iter().position(|row| matches!(row, SubtitleStyle)).unwrap();
            let row = game_rows(vita)[index];
            let buttons = game_buttons(vita, &draft, &[], false);
            assert_eq!(buttons[index - 1].text, "Subtitles");
            assert_eq!(buttons[index].text, "Subtitle Font: Original");
            assert_eq!(buttons[index].click, Click::Row(index));
            for (direction, expected) in [(1., "Subtitle Font: Clean"), (-1., "Subtitle Font: Original")] {
                row.adjust(&mut draft, vita, direction, &[]);
                assert_eq!(game_buttons(vita, &draft, &[], false)[index].text, expected);
                assert!(draft.subtitles);
            }
        }
    }

    #[test]
    fn vita_settings_reset_adjustments_and_language_apply() {
        let mut draft = Preferences { always_run: true, ..Preferences::default() };
        draft.bindings[4] = "None".into();
        reset_controls(&mut draft, true, false);
        assert_eq!(crate::input::vita_label(&draft.bindings[4]), "Cross");
        assert_eq!(crate::input::vita_label(&draft.bindings[5]), "Square");
        assert!(draft.always_run);
        Deadzone.adjust(&mut draft, true, 1., &[]);
        assert!((draft.pad_deadzone - 0.26).abs() < 1e-6);
        Deadzone.drag(&mut draft, true, 0.);
        assert_eq!(draft.pad_deadzone, 0.1);
        Touch.drag(&mut draft, true, 1.);
        assert_eq!(draft.sensitivity, 3.);
        assert_eq!(draft.pad_sensitivity, 1.);
        InvertTouch.adjust(&mut draft, true, 1., &[]);
        assert!(draft.invert_mouse && !draft.invert_pad);
        let installed = [PackLanguage::French, PackLanguage::Spanish];
        for (dir, choice) in [(1., LanguageChoice::English), (1., LanguageChoice::French),
                              (1., LanguageChoice::Spanish), (-1., LanguageChoice::French)] {
            Language.adjust(&mut draft, true, dir, &installed);
            assert_eq!(draft.language, choice);
        }
        assert_eq!(settings_saved(&LanguageChoice::Auto, &draft.language, false), "Settings saved - restart for language");
        assert_eq!(settings_saved(&LanguageChoice::French, &draft.language, false), "Settings saved");
        assert_eq!(game_buttons(true, &draft, &[], false)[9].text, "Language: English");
        assert_eq!(draft.language, LanguageChoice::French);
        draft.language = LanguageChoice::Auto;
        for choice in [LanguageChoice::English, LanguageChoice::Auto] {
            Language.adjust(&mut draft, true, 1., &[]);
            assert_eq!(draft.language, choice);
        }
    }
    #[test]
    fn game_language_cycles_custom_packs_and_keeps_a_missing_preference() {
        let mut draft = Preferences::default();
        let available: Vec<PackLanguage> = serde_json::from_value(serde_json::json!([
            "french",
            {"custom": "custom_pack.pk3"},
            {"custom": "czech.pk3"},
            {"custom": "pak5_dutch2.pk3"},
            {"custom": "pak5_italiano.pk3"},
        ])).unwrap();
        for expected in ["English", "French", "Custom Pack", "Czech", "Dutch", "Italian", "Auto"] {
            Language.adjust(&mut draft, true, 1., &available);
            assert_eq!(game_buttons(true, &draft, &available, false)[9].text, format!("Language: {expected}"));
        }
        Language.adjust(&mut draft, false, -1., &available);
        assert_eq!(game_buttons(false, &draft, &available, false)[6].text, "Language: Italian");
        assert_eq!(settings_saved(&LanguageChoice::Auto, &draft.language, false), "Settings saved - restart for language");
        assert_eq!(game_buttons(false, &draft, &available[..4], false)[6].text, "Language: English");
        assert_eq!(draft.language.label(), "Italian");
    }

    #[test]
    fn vita_frame_limit_row_cycles_and_requests_restart() {
        let mut draft = Preferences::default();
        assert_eq!(game_buttons(true, &draft, &[], true)[10].text, "Frame Limit: 30 FPS");
        FrameLimit.adjust(&mut draft, true, 1., &[]);
        assert_eq!(draft.vita_cap_30, Some(true));
        assert_eq!(game_buttons(true, &draft, &[], false)[10].text, "Frame Limit: 30 FPS");
        assert_eq!(settings_saved(&draft.language, &draft.language, true), "Settings saved - restart to apply");
        FrameLimit.adjust(&mut draft, true, -1., &[]);
        assert_eq!(draft.vita_cap_30, Some(false));
        assert_eq!(game_buttons(true, &draft, &[], true)[10].text, "Frame Limit: Off");
    }

    const OFF: VideoPolicy = VideoPolicy { hide_pc: false, gamma: false };
    const OFF_GAMMA: VideoPolicy = VideoPolicy { hide_pc: false, gamma: true };
    const ON: VideoPolicy = VideoPolicy { hide_pc: true, gamma: false };
    const ON_GAMMA: VideoPolicy = VideoPolicy { hide_pc: true, gamma: true };
    fn video(policy: VideoPolicy, draft: &Preferences) -> Vec<(String, Rect, String)> {
        video_buttons(policy, draft, "Brightness")
            .into_iter()
            .map(|b| {
                let click = match b.click {
                    Click::Row(id) => format!("row{id}"),
                    Click::Apply => "apply".into(),
                    Click::Cancel => "cancel".into(),
                    Click::Back => "back".into(),
                    _ => "other".into(),
                };
                (click, b.rect, b.text)
            })
            .collect()
    }
    /// One menu-loop input on a Video page, as `Menu::run` routes it.
    enum Key { Up, Down, Left, Right, Cross, Drag(f32) }
    fn press(policy: VideoPolicy, draft: &mut Preferences, selected: &mut usize, key: Key) -> Option<&'static str> {
        let buttons = video_buttons(policy, draft, "Brightness");
        let n = buttons.len();
        match (key, buttons[*selected].click) {
            (Key::Down, _) => *selected = (*selected + 1) % n,
            (Key::Up, _) => *selected = (*selected + n - 1) % n,
            (Key::Left, Click::Row(id)) => adjust_video(draft, id, -1.),
            (Key::Right | Key::Cross, Click::Row(id)) => adjust_video(draft, id, 1.),
            (Key::Drag(v), Click::Row(id)) if video_slider(draft, id).is_some() => drag_video(draft, id, v.clamp(0., 1.)),
            (Key::Cross, Click::Apply) => return Some("apply"),
            (Key::Cross, Click::Cancel) => return Some("cancel"),
            (Key::Cross, Click::Back) => return Some("back"),
            _ => (),
        }
        None
    }
    #[test]
    fn video_key_off_keeps_the_historical_rows_ids_and_rects() {
        let draft = Preferences::default();
        let (w, h) = SIZES[draft.resolution];
        let off = video(OFF, &draft);
        assert_eq!(off, vec![
            ("row0".into(), Rect::new(65., 112., 226., 26.), format!("{w} x {h}")),
            ("row1".into(), Rect::new(65., 210., 226., 26.), "Windowed".into()),
            ("apply".into(), Rect::new(50., 400., 100., 35.), "Apply".into()),
            ("cancel".into(), Rect::new(200., 400., 100., 35.), "Cancel".into()),
        ]);
        let gamma = video(OFF_GAMMA, &draft);
        assert_eq!(gamma.len(), 5);
        assert_eq!(gamma[..2], off[..2]);
        assert_eq!(gamma[2], ("row2".into(), Rect::new(65., 252., 226., 40.), "Brightness  1.0".into()));
        assert_eq!(gamma[3..], off[2..]);
        // The policy read on a host build, probe override absent: always the historical menu.
        assert!(!VideoPolicy::current().hide_pc);
    }
    #[test]
    fn video_key_on_shows_brightness_first_or_back_only() {
        let mut draft = Preferences::default();
        draft.resolution = 5;
        draft.fullscreen = true;
        let on = video(ON_GAMMA, &draft);
        assert_eq!(on, vec![
            ("row2".into(), Rect::new(65., 188., 226., 40.), "Brightness  1.0".into()),
            ("apply".into(), Rect::new(50., 400., 100., 35.), "Apply".into()),
            ("cancel".into(), Rect::new(200., 400., 100., 35.), "Cancel".into()),
        ]);
        // About 73 px up at 960 x 544 (the 640 x 480 canvas fits 544 px tall).
        let canvas = Canvas::new(960., 544.);
        let moved = canvas.rect(Rect::new(65., 252., 226., 40.)).y - canvas.rect(on[0].1).y;
        assert!((moved - 64. * 544. / 480.).abs() < 0.01, "{moved}");
        // The slider and its drag band sit inside the row, above the footer art.
        assert!(on[0].1.y + 30. + 8. <= on[0].1.bottom() && on[0].1.bottom() <= 319.);
        let back = video(ON, &draft);
        assert_eq!(back, vec![("back".into(), Rect::new(200., 400., 100., 35.), "Back".into())]);
        for policy in [ON, ON_GAMMA] {
            let rows = video(policy, &draft);
            assert!(!rows.iter().any(|(c, _, _)| c == "row0" || c == "row1"), "no removed-row hit target");
            assert!(rows.iter().all(|(_, r, _)| r.x >= 0. && r.y >= 0. && r.right() <= 640. && r.bottom() <= 480.));
            for (i, a) in rows.iter().enumerate() {
                for b in &rows[i + 1..] {
                    assert!(!a.1.overlaps(&b.1), "{a:?} overlaps {b:?}");
                }
            }
        }
        for policy in [OFF, OFF_GAMMA, ON, ON_GAMMA] {
            for (_, r, _) in video(policy, &draft) {
                assert!(r.w > 0. && r.h > 0.);
            }
        }
    }
    #[test]
    fn video_brightness_keeps_its_handler_with_the_pc_rows_hidden() {
        let committed = Preferences { resolution: 5, fullscreen: true, ..Preferences::default() };
        let mut draft = committed.clone();
        let mut selected = 0;
        // Focus starts on Brightness; Down cycles Brightness, Apply, Cancel.
        for (key, expect) in [(Key::Down, 1), (Key::Down, 2), (Key::Down, 0), (Key::Up, 2), (Key::Up, 1), (Key::Up, 0)] {
            press(ON_GAMMA, &mut draft, &mut selected, key);
            assert_eq!(selected, expect);
        }
        for _ in 0..8 { press(ON_GAMMA, &mut draft, &mut selected, Key::Right); }
        assert_eq!(draft.gamma, 1.5);
        for _ in 0..12 { press(ON_GAMMA, &mut draft, &mut selected, Key::Left); }
        assert_eq!(draft.gamma, 0.5);
        for (step, gamma) in [(Key::Cross, 0.6), (Key::Right, 0.7), (Key::Left, 0.6)] {
            press(ON_GAMMA, &mut draft, &mut selected, step);
            assert!((draft.gamma - gamma).abs() < 1e-6, "{}", draft.gamma);
        }
        for (v, gamma) in [(0., 0.5), (0.5, 1.0), (1., 1.5), (-3., 0.5), (0.27, 0.8), (7., 1.5)] {
            press(ON_GAMMA, &mut draft, &mut selected, Key::Drag(v));
            assert!((draft.gamma - gamma).abs() < 1e-6, "{v} -> {}", draft.gamma);
        }
        assert_eq!(video_slider(&draft, VIDEO_BRIGHTNESS), Some(1.));
        assert_eq!(video(ON_GAMMA, &draft)[0].2, "Brightness  1.5");
        // Resolution and mode are unreachable: Apply saves them unchanged and skips display().
        assert_eq!((draft.resolution, draft.fullscreen), (committed.resolution, committed.fullscreen));
        assert!(!display_changed(&committed, &draft));
        assert_eq!(Preferences { gamma: committed.gamma, ..draft.clone() }, committed);
        press(ON_GAMMA, &mut draft, &mut selected, Key::Down);
        assert_eq!(press(ON_GAMMA, &mut draft, &mut selected, Key::Cross), Some("apply"));
        press(ON_GAMMA, &mut draft, &mut selected, Key::Down);
        assert_eq!(press(ON_GAMMA, &mut draft, &mut selected, Key::Cross), Some("cancel"));
        // With gamma unavailable the page is Back only: every key leaves the draft alone.
        let mut back = committed.clone();
        let mut selected = 0;
        for key in [Key::Left, Key::Right, Key::Drag(0.), Key::Down, Key::Up] {
            assert_eq!(press(ON, &mut back, &mut selected, key), None);
            assert_eq!(selected, 0);
        }
        assert_eq!(press(ON, &mut back, &mut selected, Key::Cross), Some("back"));
        assert_eq!(back, committed);
        assert!(!display_changed(&committed, &back));
    }
    #[test]
    fn video_key_off_still_edits_resolution_mode_and_brightness() {
        let mut draft = Preferences::default();
        let mut selected = 0;
        let start = draft.resolution;
        press(OFF_GAMMA, &mut draft, &mut selected, Key::Left);
        assert_eq!(draft.resolution, (start + SIZES.len() - 1) % SIZES.len());
        for _ in 0..SIZES.len() { press(OFF_GAMMA, &mut draft, &mut selected, Key::Right); }
        assert_eq!(draft.resolution, (start + SIZES.len() - 1) % SIZES.len());
        press(OFF_GAMMA, &mut draft, &mut selected, Key::Down);
        press(OFF_GAMMA, &mut draft, &mut selected, Key::Cross);
        assert!(draft.fullscreen);
        press(OFF_GAMMA, &mut draft, &mut selected, Key::Down);
        press(OFF_GAMMA, &mut draft, &mut selected, Key::Right);
        assert!((draft.gamma - 1.1).abs() < 1e-6);
        assert!(display_changed(&Preferences::default(), &draft));
        // A drag on a row without a slider does nothing.
        let before = draft.clone();
        selected = 0;
        press(OFF_GAMMA, &mut draft, &mut selected, Key::Drag(0.));
        assert_eq!(draft.resolution, before.resolution);
        assert_eq!(draft.gamma, before.gamma);
        for (_, id) in [(0, VIDEO_RESOLUTION), (1, VIDEO_DISPLAY_MODE)] {
            assert_eq!(video_slider(&draft, id), None);
        }
    }
    #[test]
    fn vita_cross_confirms_selection_despite_duplicate_pointer_edges() {
        // Main Load/Save, Autosave, Load, Quit/Yes, and pause Resume indices.
        // A stale virtual cursor over another button must never change the action.
        for selected in [1, Slot::ALL.iter().position(|s| *s == Slot::Auto).unwrap(), 6, 0, 4] {
            let pointer = pointer_input_allowed(true, true, false);
            assert_eq!(activation_index(pointer, true, Some(2), true, selected), Some(selected));
            let pointer = pointer_input_allowed(true, false, true);
            assert!(!pointer);
            assert_eq!(activation_index(pointer, false, Some(2), false, selected), None);
        }
        // A touch without Cross still activates its own hit region.
        assert_eq!(activation_index(pointer_input_allowed(true, false, false), true, Some(2), false, 0), Some(2));
        assert_eq!(activation_index(true, true, None, false, 0), None);
        // Desktop keeps its existing pointer-first behavior, even with Enter held.
        assert_eq!(activation_index(pointer_input_allowed(false, true, false), true, Some(2), true, 0), Some(2));
    }
    fn stock_layout(name: &str) -> Option<Vec<Widget>> {
        let base = std::env::var_os("ALICE_BASE_DIR")?;
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).ok()?;
        Some(layout(&String::from_utf8_lossy(&assets.read(&format!("ui/{name}.urc")).ok()?)).unwrap())
    }
    fn sound_of(widgets: &[Widget], pick: impl Fn(&Widget) -> bool) -> Vec<(String, String)> {
        widgets
            .iter()
            .filter(|w| w.kind == "Button" && pick(w))
            .map(|w| w.button(Click::Back).sound)
            .map(|s| (s.hover, s.click))
            .collect()
    }
    const H: &str = "sound/ui/loadsave_h.wav";
    const C: &str = "sound/ui/loadsave_c.wav";
    #[test]
    fn stock_urc_button_sounds_match_retail() {
        let Some(main) = stock_layout("main") else { return };
        let pair = |h: &str, c: &str| (h.to_owned(), c.to_owned());
        let named = |w: &[Widget], n: &str| sound_of(w, |b| b.value("name") == n);
        for name in ["newgame", "loadgame", "settings", "quit"] {
            assert_eq!(named(&main, name), vec![pair(H, C)], "{name}");
        }
        assert_eq!(named(&main, "backtogame"), vec![pair("", "")]);
        let newgame = stock_layout("newgame").unwrap();
        for name in ["easy", "medium", "hard", "nightmare"] {
            assert_eq!(named(&newgame, name), vec![pair(H, C)], "{name}");
        }
        // Yes, No and Credits on Quit; the back buttons everywhere stay silent.
        let quit = stock_layout("quit").unwrap();
        assert_eq!(sound_of(&quit, |_| true), vec![pair(H, C), pair(H, C), pair(H, C), pair("", "")]);
        for widgets in [&newgame, &quit] {
            assert_eq!(sound_of(widgets, |b| b.value("shader") == "ui/back_button"), vec![pair("", "")]);
        }
        // Save screen (1g): hover_3 only on Load, Save, Delete, Prev and Next; click_4 only on Load,
        // Save and Delete; Prev and Next turn the page with the projector; the confirmation is silent.
        let save = stock_layout("loadsave").unwrap();
        for name in ["LoadingButton", "SaveButton", "DeleteButton"] {
            assert_eq!(named(&save, name), vec![pair("sound/ui/hover_3.wav", "sound/ui/click_4.wav")], "{name}");
        }
        for name in ["PrevButton", "NextButton"] {
            assert_eq!(named(&save, name), vec![pair("sound/ui/hover_3.wav", "sound/ui/projector_long.wav")]);
        }
        for name in ["DeleteYES", "DeleteNO"] {
            assert_eq!(named(&save, name), vec![pair("", "")], "{name}");
        }
        for i in 1..=6 {
            assert_eq!(named(&save, &format!("LoadButton{i}")), vec![pair("", "sound/ui/projector_long.wav")]);
        }
        for silent in ["controls", "credits"] {
            let widgets = stock_layout(silent).unwrap();
            assert!(button_sounds(widgets.iter()).is_empty(), "{silent}");
        }
        // Exactly the five files retail plays in these menus. The unused ones stay unwired.
        let all = ["main", "controls", "loadsave", "newgame", "quit", "credits"]
            .map(|n| stock_layout(n).unwrap());
        let wired = button_sounds(all.iter().flatten());
        assert_eq!(
            wired.iter().map(String::as_str).collect::<Vec<_>>(),
            ["sound/ui/click_4.wav", "sound/ui/hover_3.wav", "sound/ui/loadsave_c.wav",
             "sound/ui/loadsave_h.wav", "sound/ui/projector_long.wav"]
        );
        for unused in ["hover_1", "hover_2", "hover_4", "hover_5", "click_1", "click_2", "click_3",
                       "whoosh_", "projector_on", "projector_off", "projector_loop"] {
            assert!(!wired.iter().any(|p| p.contains(unused)), "{unused}");
        }
    }
    #[test]
    fn hover_sounds_play_on_moves_onto_a_sounding_button_only() {
        let mut sounding = Button::text(Rect::new(0., 0., 1., 1.), "New Game", Click::Back);
        sounding.sound.hover = H.into();
        let silent = Button::text(Rect::new(0., 0., 1., 1.), "Back", Click::Back);
        let buttons = [sounding, silent];
        assert_eq!(hover_sound(&buttons, 0, 0), None, "a page that just opened plays nothing");
        assert_eq!(hover_sound(&buttons, 1, 0), Some(H));
        assert_eq!(hover_sound(&buttons, 0, 1), None, "the back button has no hover sound");
        assert_eq!(hover_sound(&buttons, 0, 7), None);
    }
    #[test]
    fn front_end_music_follows_the_front_end_never_the_pause_menu() {
        // Main, New Game, Load/Save, Settings and its tabs, Quit and Credits all share one rule,
        // which never looks at the page: moving between them keeps the track.
        assert!(frontend_music_wanted(true, false));
        assert!(!frontend_music_wanted(false, false), "the pause menu inside a level");
        assert_eq!(frontend_music_wanted(false, true), crate::audio::post_game_music_enabled());
        #[cfg(not(target_os = "vita"))]
        assert!(frontend_music_wanted(false, true), "host builds play it under the post-game credits");
    }
    #[test]
    fn layouts_are_data_and_bounds_are_checked() {
        let w=layout("menu test\nresource\nButton\n{\nrect 12 16 80 24\ntitle \"Back to game\"\nstuffcommand \"quit\"\n}\n").unwrap();
        assert_eq!(w[0].rect, Rect::new(12., 16., 80., 24.));
        assert_eq!(w[0].value("title"), "Back to game");
        assert!(layout("resource\nLabel\n{\nrect NaN 0 1 2\n}\n").is_err());
        assert!(layout("resource\nLabel\n{\nrect 0 0 -1 2\n}\n").is_err());
        assert!(layout("resource\nLabel\n{").is_err());
    }
    #[test]
    fn letterboxing_preserves_original_hit_regions() {
        let c = Canvas::new(1200., 680.);
        let original = Rect::new(61., 159., 256., 64.);
        let screen = c.rect(original);
        assert!(original.contains(c.pointer(screen.center())));
        assert!(!original.contains(c.pointer(vec2(0., 0.))));
        assert!((c.rect(Rect::new(0., 0., 640., 480.)).w / 680. - 4. / 3.).abs() < 0.001);
    }
    #[test]
    fn escape_returns_through_menu_hierarchy_never_quits() {
        assert_eq!(Page::Audio.parent(), Some(Page::Settings));
        assert_eq!(Page::Settings.parent(), Some(Page::Main));
        assert_eq!(Page::Quit.parent(), Some(Page::Main));
        assert_eq!(Page::Main.parent(), None);
        assert_eq!(
            Page::ConfirmLoad(Slot::Quick).parent(),
            Some(Page::LoadSave)
        );
    }
}
