//! Versioned local saves. Only gameplay state is stored; assets and collision are rebuilt.
use crate::{
    assets::Assets, bsp::Bsp, character::Character, cheshire::Hints, collision::World,
    interaction::Interactions, inventory::Stats, movement::Player, npc::Npcs, recovery::Recovery,
    render::Scene, save_preview::{Preview, Readback}, story::Story,
};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

/// Format 12 is the only bump the campaign makes (DG-6, F2): it adds the registered
/// controllers' state (`interactions.levels`). Older executables then refuse such a file with a
/// version message instead of failing later on an event-signature mismatch.
const VERSION: u32 = 12;
/// The first format whose files may carry a non-empty `interactions.levels` map.
const LEVELS_SINCE: u32 = 12;
pub(crate) const LIMIT: u64 = 8 * 1024 * 1024;

/// The v1.2 save-screen keys of the runtime config (`save_delete`, `save_pages`). Both are off
/// unless the config turns them on; builds without the renderer config have them off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuKeys {
    pub delete: bool,
    pub pages: bool,
}
pub fn menu_keys() -> MenuKeys {
    #[cfg(feature = "vita_renderer")]
    {
        let c = crate::render::vita_renderer::config();
        MenuKeys {
            delete: c.save_delete,
            pages: c.save_pages,
        }
    }
    #[cfg(not(feature = "vita_renderer"))]
    MenuKeys::default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Quick,
    Auto,
    One,
    Two,
    Three,
    Four,
    /// A manual slot on a later save-screen page (`save_pages`): slot5 to slot[`Slot::LAST`].
    /// Same file format as every other slot; only the file name extends.
    Extra(u8),
}
impl Slot {
    pub const ALL: [Self; 6] = [
        Self::One,
        Self::Two,
        Self::Three,
        Self::Four,
        Self::Quick,
        Self::Auto,
    ];
    /// Save-screen pages with `save_pages`: the first is [`Slot::ALL`], each later page holds six
    /// manual slots, so slot5..slot28. The page number widget fits one digit.
    pub const PAGES: usize = 5;
    pub const LAST: u8 = 4 + 6 * (Self::PAGES as u8 - 1);
    /// The slot shown at `index` (0..6) of save-screen page `page` (0-based).
    pub fn on_page(page: usize, index: usize) -> Self {
        assert!(page < Self::PAGES && index < 6, "save page {page} index {index}");
        if page == 0 {
            Self::ALL[index]
        } else {
            Self::Extra((5 + 6 * (page - 1) + index) as u8)
        }
    }
    /// Every manual slot of the later pages, in page order.
    pub fn extra() -> impl Iterator<Item = Self> {
        (5..=Self::LAST).map(Self::Extra)
    }
    /// Only the original six names parse here (command line); later pages are menu-only.
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "quick" => Ok(Self::Quick),
            "auto" => Ok(Self::Auto),
            "slot1" => Ok(Self::One),
            "slot2" => Ok(Self::Two),
            "slot3" => Ok(Self::Three),
            "slot4" => Ok(Self::Four),
            _ => anyhow::bail!("Use quick, auto or slot1-slot4"),
        }
    }
    pub fn name(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Quick => "quick".into(),
            Self::Auto => "auto".into(),
            Self::One => "slot1".into(),
            Self::Two => "slot2".into(),
            Self::Three => "slot3".into(),
            Self::Four => "slot4".into(),
            Self::Extra(n) => format!("slot{n}").into(),
        }
    }
    pub fn title(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::One => "Slot 1".into(),
            Self::Two => "Slot 2".into(),
            Self::Three => "Slot 3".into(),
            Self::Four => "Slot 4".into(),
            Self::Quick => "Quick save".into(),
            Self::Auto => "Automatic save".into(),
            Self::Extra(n) => format!("Slot {n}").into(),
        }
    }
    /// Whether the save screen may delete this slot (`save_delete`). The automatic save belongs
    /// to progression (Continue, the checkpoint writer, the finale checkpoint): never deleted.
    pub fn deletable(self) -> bool {
        self != Self::Auto
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Campaign {
    pub levels: BTreeMap<String, Level>,
    pub completed: BTreeSet<String>,
}
/// The supported return visits have distinct setup and must never overwrite first visits.
/// Named first entrances and the default entrance share the same logical visit.
pub fn visit_key(map: &str, entry: Option<&str>) -> String {
    format!(
        "{map}${}",
        if entry.is_some() && entry == crate::campaign::return_entry(map) {
            "return"
        } else {
            "first"
        }
    )
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Level {
    pub map: String,
    pub entry: Option<String>,
    pub interactions: crate::interaction::Snapshot,
    pub npcs: crate::npc::Snapshot,
    pub story: crate::story::Snapshot,
    pub hints: crate::cheshire::Snapshot,
    pub environment_clock: f32,
    pub pickup_clock: f32,
}
impl Level {
    pub fn key(&self) -> String {
        visit_key(&self.map, self.entry.as_deref())
    }
    pub fn restore_logic(
        &self,
        assets: &mut Assets,
        map: &Bsp,
    ) -> Result<(Interactions, Story, Hints)> {
        self.restore_logic_with_voices(assets, map, false, None)
    }

    pub(crate) fn restore_logic_with_voices(
        &self,
        assets: &mut Assets,
        map: &Bsp,
        install_voices: bool,
        player: Option<&World>,
    ) -> Result<(Interactions, Story, Hints)> {
        validate_entry(map, self.entry.as_deref())?;
        let mut interactions = Interactions::load(map)?;
        interactions.set_entry_with_player(assets, map, &self.map, self.entry.as_deref(), player)?;
        interactions.restore(&self.interactions, map)?;
        let mut hints = Hints::load(assets, map, &self.map)?;
        hints.restore(&self.hints)?;
        hints.sync(&interactions);
        let mut story = Story::load_with_voices(assets, &self.map, install_voices);
        story.restore(&self.story, &hints)?;
        Ok((interactions, story, hints))
    }
}
pub fn validate_entry(map: &Bsp, entry: Option<&str>) -> Result<()> {
    if let Some(entry) = entry {
        ensure!(
            map.entities.iter().any(|e| e
                .get("classname")
                .is_some_and(|s| s == "info_player_start")
                && e.get("targetname").is_some_and(|s| s == entry)),
            "Saved entrance is missing from the level"
        );
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub struct View {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub third_person: bool,
    pub flying: bool,
    pub fullbright: bool,
    pub spawn_landing: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Game {
    pub current: String,
    pub campaign: Campaign,
    pub stats: Stats,
    pub player: Player,
    pub view: View,
    pub recovery: Recovery,
    pub character: crate::character::Snapshot,
}
impl Game {
    pub fn level(&self) -> Result<&Level> {
        self.campaign
            .levels
            .get(&self.current)
            .context("Saved current level is missing")
    }
    pub fn validate(&self) -> Result<()> {
        self.stats.validate_save()?;
        ensure!(
            self.campaign.levels.len() <= 72 && self.campaign.completed.len() <= 72,
            "Saved campaign is too large"
        );
        for (key, level) in &self.campaign.levels {
            if let Some(music) = &level.story.music { music.validate()?; }
            ensure!(
                *key == level.key()
                    && crate::interaction::destination(&level.map).is_some()
                    && level.environment_clock >= 0.
                    && level.pickup_clock >= 0.,
                "Invalid saved campaign visit"
            );
        }
        ensure!(
            self.campaign
                .completed
                .iter()
                .all(|k| self.campaign.levels.contains_key(k)),
            "Saved campaign completion lacks level state"
        );
        self.level()?;
        ensure!(
            self.player.feet.is_finite()
                && self.player.velocity.is_finite()
                && self.view.position.is_finite()
                && self.view.yaw.is_finite()
                && self.view.pitch.is_finite()
                && self.view.pitch.abs() <= 1.56,
            "Invalid saved player position/view"
        );
        self.player.validate_save()?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    version: u32,
    game_data: String,
    saved_at: u64,
    checksum: String,
    payload: serde_json::Value,
    // Cosmetic metadata shares the atomic file/backup but never invalidates
    // gameplay state when absent or malformed. Older readers ignore this field.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    preview: serde_json::Value,
}
pub struct Loaded {
    pub game: Game,
    pub saved_at: u64,
    pub backup: bool,
    pub preview: Option<crate::save_preview::Preview>,
}
pub struct Store {
    pub directory: PathBuf,
    fingerprint: String,
    /// A replay builds every save as usual but never writes it: the player's saves stay as they were.
    discard_writes: bool,
}
impl Store {
    pub fn new(directory: PathBuf, fingerprint: String) -> Self {
        Self {
            directory,
            fingerprint,
            discard_writes: false,
        }
    }
    pub fn discarding_writes(mut self) -> Self {
        self.discard_writes = true;
        self
    }
    pub(crate) fn accepts_writes(&self) -> bool {
        !self.discard_writes
    }
    pub fn for_replay(self, options: &crate::Options) -> Self {
        #[cfg(not(target_os = "vita"))]
        if let Some(directory) = isolated_replay_directory(
            std::env::var_os("LOOKING_GLASS_REPLAY_WRITES").as_deref(),
            options.save_dir_explicit.then_some(self.directory.as_path()),
            &crate::default_save_dir(),
        ) {
            return Self { directory, ..self };
        }
        #[cfg(target_os = "vita")]
        let _ = options;
        self.discarding_writes()
    }
    fn path(&self, slot: Slot, backup: bool) -> PathBuf {
        self.directory.join(format!(
            "{}{}.json",
            slot.name(),
            if backup { ".previous" } else { "" }
        ))
    }
    pub fn exists(&self, slot: Slot) -> bool {
        self.path(slot, false).is_file() || self.path(slot, true).is_file()
    }
    pub fn write(&self, slot: Slot, game: &Game) -> Result<()> {
        self.write_with_preview(slot, game, None)
    }
    pub fn write_with_preview(
        &self,
        slot: Slot,
        game: &Game,
        preview: Option<&crate::save_preview::Preview>,
    ) -> Result<()> {
        self.write_with_preview_saved_at(slot, game, preview, SavedAt::Now, SaveWriter::Foreground)
    }
    fn write_with_preview_saved_at(
        &self,
        slot: Slot,
        game: &Game,
        preview: Option<&crate::save_preview::Preview>,
        saved_at: SavedAt,
        writer: SaveWriter,
    ) -> Result<()> {
        #[cfg(feature="native_timing")]
        crate::native_timing::operations::attempt();
        game.validate()?;
        ensure!(
            game.campaign
                .levels
                .values()
                .all(|l| l.map != "potears3" || l.interactions.has_duchess()),
            "Saved Duchess state is missing"
        );
        ensure!(
            game.campaign
                .levels
                .values()
                .all(|l| l.map != "pandemonium" || l.interactions.has_pandemonium_cinema()),
            "Saved cinematic state is missing"
        );
        ensure!(
            game.campaign
                .levels
                .values()
                .all(|l| l.key() != "skool1$return" || l.interactions.has_school_return()),
            "Saved observatory state is missing"
        );
        ensure!(
            game.campaign
                .levels
                .values()
                .all(|l| l.interactions.has_shared_state()),
            "Load legacy level state before saving in the current format"
        );
        let payload = serde_json::to_value(game)?;
        validate_json(&payload)?;
        // The writer guard: registered state never leaves in a format that predates it.
        require_format_for_levels(VERSION, &payload)?;
        let data = serde_json::to_vec(&payload)?;
        let envelope = Envelope {
            format: "looking-glass-save".into(),
            version: VERSION,
            game_data: self.fingerprint.clone(),
            saved_at: saved_at.read()?,
            checksum: format!("{:x}", Sha256::digest(&data)),
            payload,
            preview: preview
                .map(serde_json::to_value)
                .transpose()?
                .unwrap_or_default(),
        };
        let bytes = serde_json::to_vec(&envelope)?;
        ensure!(bytes.len() as u64 <= LIMIT, "Save exceeds size limit");
        if self.discard_writes {
            println!("[lg/replay] save not written slot={} map={} bytes={}", slot.name(), game.current, bytes.len());
            return Ok(());
        }
        fs::create_dir_all(&self.directory).context("Cannot create save folder")?;
        let path = self.path(slot, false);
        // Never replace a usable backup with a damaged primary file.
        if let Ok(previous) = read_limited(&path) {
            if self.decode(&previous).is_ok() {
                atomic_write(&self.path(slot, true), &previous, writer)?;
            }
        }
        atomic_write(&path, &bytes, writer)
            .context("Could not write save; the previous save remains available")?;
        println!(
            "Saved {}: {} ({})",
            slot.name(),
            game.current,
            path.display()
        );
        Ok(())
    }
    fn decode(&self, bytes: &[u8]) -> Result<Loaded> {
        let e: Envelope =
            serde_json::from_slice(bytes).context("Save file is damaged or incomplete")?;
        ensure!(
            e.format == "looking-glass-save" && (1..=VERSION).contains(&e.version),
            "This save uses an unsupported format version"
        );
        ensure!(
            e.game_data == self.fingerprint,
            "This save belongs to different game data"
        );
        let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&e.payload)?));
        ensure!(digest == e.checksum, "Save integrity check failed");
        validate_json(&e.payload)?;
        require_format_for_levels(e.version, &e.payload)?;
        ensure!(
            e.version < 3
                || (e.payload["character"]["projectiles"]["dice"].is_object()
                    && e.payload["character"]["projectiles"]["dice_count"].is_u64()),
            "Saved Demon Dice state is missing"
        );
        ensure!(
            e.version < 9
                || (e.payload["player"]["breath"].is_object()
                    && e.payload["stats"]["turtle_air"].is_boolean()),
            "Saved breath state is missing"
        );
        ensure!(
            e.version < 10
                || (e.payload["stats"]["powers"].is_object()
                    && e.payload["stats"]["loot"].is_object()
                    && e.payload["stats"]["difficulty"].is_string()),
            "Saved power-up state is missing"
        );
        ensure!(
            e.version < 11 || e.payload["stats"]["notarget"].is_boolean(),
            "Saved console targeting flag is missing"
        );
        let mut game: Game =
            serde_json::from_value(e.payload).context("Save contains invalid gameplay state")?;
        if e.version < 9 {
            let level = game.level()?;
            game.stats.turtle_air =
                crate::campaign::after_temple(&level.map, level.entry.as_deref())
                    || game.campaign.levels.values().any(|l| l.map == "utemple");
            game.player.breath.shell = game.stats.turtle_air;
        }
        game.validate()?;
        ensure!(
            e.version < 8
                || game
                    .campaign
                    .levels
                    .values()
                    .all(|l| l.map != "potears3" || l.interactions.has_duchess()),
            "Saved Duchess state is missing"
        );
        ensure!(
            e.version < 7
                || game
                    .campaign
                    .levels
                    .values()
                    .all(|l| l.map != "pandemonium" || l.interactions.has_pandemonium_cinema()),
            "Saved cinematic state is missing"
        );
        ensure!(
            e.version < 6
                || game
                    .campaign
                    .levels
                    .values()
                    .all(|l| l.key() != "skool1$return" || l.interactions.has_school_return()),
            "Saved observatory state is missing"
        );
        ensure!(
            e.version < 4
                || game
                    .campaign
                    .levels
                    .values()
                    .all(|l| l.map != "potears1" || l.interactions.has_encounters()),
            "Saved Ladybug encounter state is missing"
        );
        ensure!(
            e.version < 5
                || game.campaign.levels.values().all(|l| l.map != "pandemonium"
                    || (l.interactions.has_pandemonium() && l.interactions.has_encounters())),
            "Saved Pandemonium state is missing"
        );
        ensure!(
            e.version == 1
                || game
                    .campaign
                    .levels
                    .values()
                    .all(|l| l.interactions.has_shared_state()),
            "Saved shared entity state is missing"
        );
        Ok(Loaded {
            game,
            saved_at: e.saved_at,
            backup: false,
            preview: crate::save_preview::Preview::from_value(e.preview),
        })
    }
    // The simulation bench must use the exact reference save, never its backup.
    #[cfg(any(target_os = "vita", test))]
    pub fn read_bench_auto(&self) -> Result<Loaded> {
        read_limited(&self.path(Slot::Auto, false)).and_then(|b| self.decode(&b))
    }
    pub fn read(&self, slot: Slot) -> Result<Loaded> {
        match read_limited(&self.path(slot, false)).and_then(|b| self.decode(&b)) {
            Ok(s) => Ok(s),
            Err(primary) => {
                match read_limited(&self.path(slot, true)).and_then(|b| self.decode(&b)) {
                    Ok(mut s) => {
                        s.backup = true;
                        Ok(s)
                    }
                    Err(_) => Err(primary).context(format!("Cannot load {} save", slot.name())),
                }
            }
        }
    }
    pub fn latest(&self) -> Option<(Slot, Loaded)> {
        self.latest_with(menu_keys().pages)
    }
    /// With `pages`, Continue also considers the later pages' slots that have a file.
    fn latest_with(&self, pages: bool) -> Option<(Slot, Loaded)> {
        let extra = Slot::extra().filter(|&slot| pages && self.exists(slot));
        let latest = Slot::ALL
            .into_iter()
            .chain(extra)
            .filter_map(|slot| self.read(slot).ok().map(|s| (slot, s)))
            .max_by_key(|(_, s)| s.saved_at);
        // Completion leaves the six player slots intact. Continue can replay
        // the final encounter from its separate, pre-ending checkpoint.
        if let Ok(bytes) = read_limited(&self.directory.join("campaign-complete.json")) {
            if let Ok(at) = serde_json::from_slice::<u64>(&bytes) {
                if latest.as_ref().is_none_or(|(_, s)| s.saved_at <= at) {
                    if let Ok(mut saved) = self.finale_store().read(Slot::Auto) {
                        saved.game.campaign.completed.insert("qlair$first".into());
                        return Some((Slot::Auto, saved));
                    }
                }
            }
        }
        latest
    }
    /// The order `delete` removes a slot's two files in: the file the slot does not load from goes
    /// first, the one it loads from goes last. Until the last unlink the slot still loads exactly
    /// what the screen showed, so a crash between the two never exposes an older backup in place
    /// of the deleted save, and never leaves a save half removed.
    fn delete_order(
        &self, slot: Slot, read_primary: impl FnOnce(File) -> Result<Vec<u8>>,
    ) -> Result<[PathBuf; 2]> {
        let primary = self.path(slot, false);
        let backup = self.path(slot, true);
        let usable = match File::open(&primary) {
            Ok(file) => {
                // A primary over the size limit can never load, so the slot reads its
                // backup: treat it as not usable and delete it first. Any other read
                // failure, a stale descriptor after suspend (ENODEV) included, still
                // aborts the delete.
                if file
                    .metadata()
                    .with_context(|| format!("Could not read {}", primary.display()))?
                    .len()
                    > LIMIT
                {
                    false
                } else {
                    let bytes = read_primary(file)
                        .with_context(|| format!("Could not read {}", primary.display()))?;
                    self.decode(&bytes).is_ok()
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e).with_context(|| format!("Could not open {}", primary.display())),
        };
        Ok(if usable { [backup, primary] } else { [primary, backup] })
    }
    /// Delete one slot's save and its backup (`save_delete`). The automatic save is refused.
    pub fn delete(&self, slot: Slot) -> Result<()> {
        self.delete_with(slot, read_limited_file)
    }
    fn delete_with(&self, slot: Slot, read_primary: impl FnOnce(File) -> Result<Vec<u8>>) -> Result<()> {
        #[cfg(feature="native_timing")]
        crate::native_timing::operations::attempt();
        ensure!(slot.deletable(), "The automatic save cannot be deleted");
        if self.discard_writes {
            println!("[lg/replay] save not deleted slot={}", slot.name());
            return Ok(());
        }
        for path in self.delete_order(slot, read_primary)? {
            match fs::remove_file(&path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => {
                    return Err(e).with_context(|| format!("Could not delete {}", path.display()))
                }
            }
        }
        println!("[lg/save] deleted slot={} ({})", slot.name(), self.directory.display());
        Ok(())
    }
    fn finale_store(&self) -> Self {
        Self {
            directory: self.directory.join("finale-checkpoint"),
            fingerprint: self.fingerprint.clone(),
            discard_writes: self.discard_writes,
        }
    }
    pub fn write_finale_checkpoint(&self, game: &Game) -> Result<()> {
        self.write_finale_checkpoint_with_preview(game, None)
    }
    pub fn write_finale_checkpoint_with_preview(
        &self,
        game: &Game,
        preview: Option<&crate::save_preview::Preview>,
    ) -> Result<()> {
        self.write_checkpoint_pair(|store, _| store.write_with_preview(Slot::Auto, game, preview))
    }
    fn write_checkpoint_pair(&self, mut write: impl FnMut(&Self, usize) -> Result<()>) -> Result<()> {
        write(&self.finale_store(), 0)?;
        write(self, 1)
    }
    pub fn mark_complete(&self) -> Result<()> {
        if self.discard_writes {
            println!("[lg/replay] completion marker not written");
            return Ok(());
        }
        std::fs::create_dir_all(&self.directory)?;
        let at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        atomic_write(
            &self.directory.join("campaign-complete.json"),
            &serde_json::to_vec(&at)?,
            SaveWriter::Foreground,
        )
    }
}

/// Reserve a fresh directory exclusively for this diagnostic run.
#[cfg(not(target_os = "vita"))]
fn isolated_replay_directory(
    enabled: Option<&std::ffi::OsStr>,
    explicit: Option<&Path>,
    player: &Path,
) -> Option<PathBuf> {
    fn canonical_destination(path: &Path) -> Option<PathBuf> {
        let parent = path.parent()?;
        let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        let parent = parent.canonicalize().ok()?;
        Some(parent.join(path.file_name()?))
    }
    if enabled != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    let directory = canonical_destination(explicit?)?;
    if canonical_destination(player).is_some_and(|player| {
        player.parent() == directory.parent()
            && player.file_name().unwrap().eq_ignore_ascii_case(directory.file_name().unwrap())
    }) {
        return None;
    }
    fs::create_dir(&directory).ok()?;
    Some(directory)
}

/// Where the envelope's `saved_at` comes from: the wall clock read where the write runs
/// (RC19, and every store without the background writer), or a value captured at the
/// frame boundary that requested the save, so the bytes cannot depend on when the
/// writer gets to them.
#[derive(Clone, Copy)]
enum SavedAt {
    Now,
    At(u64),
}
impl SavedAt {
    fn read(self) -> Result<u64> {
        match self {
            Self::Now => saved_at_now(),
            Self::At(at) => Ok(at),
        }
    }
}
/// The envelope timestamp. A test may pin this clock so a byte-for-byte comparison
/// of the foreground and background paths does not depend on the wall.
fn saved_at_now() -> Result<u64> {
    #[cfg(test)]
    if let Some(at) = TEST_SAVED_AT.with(std::cell::Cell::get) {
        return Ok(at);
    }
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    if let Some(raw) = std::env::var_os("LOOKING_GLASS_SAVE_FIXED_AT") {
        let text = raw.to_string_lossy();
        return text
            .trim()
            .parse::<u64>()
            .with_context(|| format!("Invalid LOOKING_GLASS_SAVE_FIXED_AT={text:?}"));
    }
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64)
}
#[cfg(test)]
thread_local! {
    static TEST_SAVED_AT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[derive(Default)]
pub(crate) struct CheckpointSubmitTiming {
    pub(crate) snapshot_ms: f64,
    pub(crate) capture_ms: f64,
    pub(crate) readback_ms: f64,
    retry_ms: f64,
    prepare_ms: f64,
    job_ms: f64,
    permit_ms: f64,
    send_ms: f64,
    flags_ms: f64,
}

impl CheckpointSubmitTiming {
    pub(crate) fn measure<T>(ms: &mut f64, run: impl FnOnce() -> T) -> T {
        let start = std::time::Instant::now();
        let result = run();
        *ms = start.elapsed().as_secs_f64() * 1000.;
        result
    }

    pub(crate) fn log(&self, frame: u64, ok: bool, has_readback: bool) {
        let jpeg = if ok && has_readback { "queued" } else { "none" };
        let Self { snapshot_ms, capture_ms, readback_ms, retry_ms,
            prepare_ms, job_ms, permit_ms, send_ms, flags_ms } = self;
        crate::spike_log::checkpoint_submit(frame, format_args!(
            "ok={ok} snapshot_ms={snapshot_ms:.3} capture_ms={capture_ms:.3} \
             readback_ms={readback_ms:.3} retry_ms={retry_ms:.3} prepare_ms={prepare_ms:.3} \
             job_ms={job_ms:.3} permit_ms={permit_ms:.3} send_ms={send_ms:.3} \
             flags_ms={flags_ms:.3} jpeg={jpeg}"
        ));
    }
}

#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
struct WriterTestGate {
    state: std::sync::Mutex<(u64, bool)>,
    cv: std::sync::Condvar,
    fail: bool,
}

#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
impl WriterTestGate {
    fn parse_env() -> Option<(u64, bool)> {
        let raw = std::env::var("LOOKING_GLASS_CHECKPOINT_WRITER_TEST").ok()?;
        let (kind, count) = raw.trim().split_once(':')?;
        let polls: u64 = count.parse().ok()?;
        let fail = match kind {
            "delay" => false,
            "fail" => true,
            _ => return None,
        };
        Some((polls, fail))
    }

    fn new(polls: u64, fail: bool) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            state: std::sync::Mutex::new((polls, false)),
            cv: std::sync::Condvar::new(),
            fail,
        })
    }

    fn wait_for_release(&self) {
        let guard = self.state.lock().unwrap();
        let _guard = self.cv.wait_while(guard, |state| !state.1).unwrap();
    }

    /// Returns true once released. Only an ordinary (non-deferred) diagnostic job
    /// can immediately wait for its result to keep its replay schedule deterministic.
    fn poll_or_release(&self, wait: bool) -> bool {
        let mut guard = self.state.lock().unwrap();
        if wait || guard.0 <= 1 {
            guard.0 = 0;
            guard.1 = true;
            self.cv.notify_all();
            true
        } else {
            guard.0 -= 1;
            false
        }
    }
}

/// The frame captures both envelope timestamps before handing the checkpoint to the writer.
struct CheckpointJob {
    game: Box<Game>,
    readback: Option<Readback>,
    /// `save_preview_gpu_thumb`: the thumbnail arrives after submission, once its frame's GPU
    /// work retired. A closed channel writes the checkpoint without a preview.
    deferred: Option<Receiver<Option<Readback>>>,
    saved_at: [u64; 2],
    completed: SyncSender<Result<()>>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    test_gate: Option<std::sync::Arc<WriterTestGate>>,
}

pub struct PendingCheckpoint {
    completed: Receiver<Result<()>>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    deferred: bool,
    retry_snapshot: Box<Game>,
    requesters: Vec<&'static str>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    test_gate: Option<std::sync::Arc<WriterTestGate>>,
}
impl PendingCheckpoint {
    /// A committed pair installs its request-frame retry point. A failure restores
    /// only the requests consumed by this job, leaving any newer request in place.
    pub fn finish(
        pending: &mut Option<Self>,
        wait: bool,
        levels: &mut [crate::level::Slot],
        retry: &mut crate::recovery::RetryPoint,
    ) -> Option<Result<()>> {
        let job = pending.as_ref()?;
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        let gate_ready = if let Some(gate) = &job.test_gate {
            if !gate.poll_or_release(wait) {
                return None;
            }
            // A deferred job may still be waiting for this same thread to send pixels.
            !job.deferred
        } else {
            false
        };
        #[cfg(not(all(feature = "sim_maps_probe", not(target_os = "vita"))))]
        let gate_ready = false;
        let result = match job.completed.try_recv() {
            Err(TryRecvError::Empty) if wait => {
                let start = std::time::Instant::now();
                let result = job.completed.recv().context("The save writer stopped");
                eprintln!("[lg/checkpoint] barrier_wait_ms={:.3}", start.elapsed().as_secs_f64() * 1000.);
                result
            }
            Err(TryRecvError::Empty) if gate_ready => {
                job.completed.recv().context("The save writer stopped")
            }
            Err(TryRecvError::Empty) => return None,
            result => result.context("The save writer stopped"),
        }
        .and_then(|result| result);
        let job = pending.take().unwrap();
        if result.is_ok() {
            retry.remember(*job.retry_snapshot);
        } else {
            for slot in levels.iter_mut().filter(|slot| job.requesters.contains(&slot.reg.id)) {
                slot.ctl.checkpoint_failed();
            }
        }
        Some(result)
    }
}

/// One writer and one permit. A second submission waits for the first pair to finish,
/// and each submitter keeps its own result even if it waits to collect it.
pub struct CheckpointWriter {
    submit: Option<SyncSender<CheckpointJob>>,
    idle: Receiver<()>,
    thread: Option<JoinHandle<()>>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    test_config: Option<(u64, bool)>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    last_test_gate: std::cell::RefCell<Option<std::sync::Arc<WriterTestGate>>>,
}
impl CheckpointWriter {
    pub fn start(store: &Store) -> std::io::Result<Self> {
        let store = Store {
            directory: store.directory.clone(),
            fingerprint: store.fingerprint.clone(),
            discard_writes: store.discard_writes,
        };
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        let test_config = WriterTestGate::parse_env();
        #[allow(unused_mut)]
        let mut writer = Self::spawn(move |job, preview| {
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            if let Some(gate) = &job.test_gate {
                gate.wait_for_release();
                if gate.fail {
                    anyhow::bail!("injected checkpoint writer failure");
                }
            }
            store.write_checkpoint_pair(|destination, index| {
                destination.write_with_preview_saved_at(
                    Slot::Auto, &job.game, preview, SavedAt::At(job.saved_at[index]),
                    SaveWriter::Background,
                )
            })
        })?;
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        {
            writer.test_config = test_config;
        }
        Ok(writer)
    }

    fn spawn(
        write: impl Fn(&CheckpointJob, Option<&Preview>) -> Result<()> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (submit, jobs) = mpsc::sync_channel::<CheckpointJob>(1);
        let (ready, idle) = mpsc::sync_channel(1);
        ready.send(()).unwrap();
        let thread = thread::Builder::new()
            .name("save-writer".into())
            .stack_size(1024 * 1024)
            .spawn(move || {
                #[cfg(target_os = "vita")]
                {
                    let policy = crate::audio::background_service_policy();
                    eprintln!("[lg/worker-probe] role=save-writer {}", policy.describe());
                }
                for mut job in jobs {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let readback = job.readback.take()
                            .or_else(|| job.deferred.take().and_then(|pixels| pixels.recv().ok().flatten()));
                        let preview = readback.and_then(Readback::encode);
                        write(&job, preview.as_ref())
                    }))
                    .unwrap_or_else(|panic| {
                        Err(anyhow::anyhow!("The save writer failed unexpectedly: {panic:?}"))
                    });
                    let _ = job.completed.send(result);
                    if ready.send(()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            submit: Some(submit),
            idle,
            thread: Some(thread),
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            test_config: None,
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            last_test_gate: std::cell::RefCell::default(),
        })
    }

    #[cfg(test)]
    pub fn submit(
        &self,
        game: Game,
        readback: Option<Readback>,
        interactions: &mut Interactions,
        snapshot: impl FnOnce(&Interactions) -> Game,
    ) -> Result<PendingCheckpoint> {
        self.submit_timed(game, readback, interactions, snapshot, &mut CheckpointSubmitTiming::default())
    }

    pub(crate) fn submit_timed(
        &self,
        game: Game,
        readback: Option<Readback>,
        interactions: &mut Interactions,
        snapshot: impl FnOnce(&Interactions) -> Game,
        timing: &mut CheckpointSubmitTiming,
    ) -> Result<PendingCheckpoint> {
        self.submit_job(game, readback, None, interactions, snapshot, timing)
    }

    /// `submit_timed` with the preview pixels still to come on `pixels`. Everything that
    /// touches game state (request flags, retry snapshot) happens now, as for `submit_timed`.
    /// The caller must send or drop the other end before it waits for this job or submits
    /// another one: the single writer is busy until the pixels arrive.
    pub(crate) fn submit_timed_deferred(
        &self,
        game: Game,
        pixels: Receiver<Option<Readback>>,
        interactions: &mut Interactions,
        snapshot: impl FnOnce(&Interactions) -> Game,
        timing: &mut CheckpointSubmitTiming,
    ) -> Result<PendingCheckpoint> {
        self.submit_job(game, None, Some(pixels), interactions, snapshot, timing)
    }

    fn submit_job(
        &self,
        game: Game,
        readback: Option<Readback>,
        deferred: Option<Receiver<Option<Readback>>>,
        interactions: &mut Interactions,
        snapshot: impl FnOnce(&Interactions) -> Game,
        timing: &mut CheckpointSubmitTiming,
    ) -> Result<PendingCheckpoint> {
        use CheckpointSubmitTiming as Timing;
        let (saved_at, completed, result) = Timing::measure(&mut timing.prepare_ms, || {
            let saved_at = [saved_at_now()?, saved_at_now()?];
            let (completed, result) = mpsc::sync_channel(1);
            Ok::<_, anyhow::Error>((saved_at, completed, result))
        })?;
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        self.release_test_gate();
        Timing::measure(&mut timing.permit_ms, || self.idle.recv()).context("The save writer stopped")?;
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        let test_gate = self.test_config.map(|(polls, fail)| WriterTestGate::new(polls, fail));
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        let deferred_preview = deferred.is_some();
        let job = Timing::measure(&mut timing.job_ms, || CheckpointJob {
            game: Box::new(game),
            readback,
            deferred,
            saved_at,
            completed,
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            test_gate: test_gate.clone(),
        });
        Timing::measure(&mut timing.send_ms, || self.submit.as_ref().unwrap().send(job))
            .map_err(|_| anyhow::anyhow!("The save writer stopped"))?;
        let requesters = Timing::measure(&mut timing.flags_ms, || {
            let requesters = interactions.levels.iter()
                .filter(|slot| slot.ctl.checkpoint_requested())
                .map(|slot| slot.reg.id)
                .collect();
            interactions.checkpoint_written();
            requesters
        });
        let retry_snapshot = Timing::measure(&mut timing.retry_ms, || Box::new(snapshot(interactions)));
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        self.last_test_gate.replace(test_gate.clone());
        Ok(PendingCheckpoint {
            completed: result,
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            deferred: deferred_preview,
            retry_snapshot,
            requesters,
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            test_gate,
        })
    }

    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    fn release_test_gate(&self) {
        // Submission and teardown are barriers, not diagnostic polls. Do not depend
        // on the viewer continuing to poll after taking either path.
        if let Some(gate) = self.last_test_gate.take() {
            gate.poll_or_release(true);
        }
    }
}
impl Drop for CheckpointWriter {
    fn drop(&mut self) {
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        self.release_test_gate();
        // Close submissions, then drain and join even on an early return from the viewer.
        drop(self.submit.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
/// What the viewer does with the map after a bench validation.
/// `Restored::build` already called `Scene::load`. Loading again builds the village twice
/// and the second scene is thrown away when that `Restored` is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchScene {
    ReuseValidated,
    LoadFresh,
}
pub fn bench_scene(validated: bool) -> BenchScene {
    if validated {
        BenchScene::ReuseValidated
    } else {
        BenchScene::LoadFresh
    }
}
fn read_limited(path: &Path) -> Result<Vec<u8>> {
    let file =
        File::open(path).with_context(|| format!("No readable save at {}", path.display()))?;
    read_limited_file(file)
}
fn read_limited_file(file: File) -> Result<Vec<u8>> {
    ensure!(file.metadata()?.len() <= LIMIT, "Save file is too large");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Save file is too large");
    Ok(bytes)
}
#[derive(Clone, Copy)]
enum SaveWriter {
    Foreground,
    Background,
}
impl SaveWriter {
    fn temp_path(self, path: &Path) -> PathBuf {
        let writer = match self {
            Self::Foreground => "",
            Self::Background => ".bg",
        };
        path.with_extension(format!("json.{}{writer}.tmp", std::process::id()))
    }
}
fn atomic_write(path: &Path, bytes: &[u8], writer: SaveWriter) -> Result<()> {
    let temp = writer.temp_path(path);
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
/// Whether any cached visit holds registered-controller state. It fails closed: a `levels` value
/// that is anything but absent, null or an empty object counts as state.
fn holds_registry_state(payload: &serde_json::Value) -> bool {
    payload["campaign"]["levels"]
        .as_object()
        .is_some_and(|visits| {
            visits
                .values()
                .any(|visit| match &visit["interactions"]["levels"] {
                    serde_json::Value::Null => false,
                    serde_json::Value::Object(map) => !map.is_empty(),
                    _ => true,
                })
        })
}
/// Registered-controller state exists only in format 12 and later. The reader rejects it in an
/// older file; the writer never writes it under an older version.
fn require_format_for_levels(version: u32, payload: &serde_json::Value) -> Result<()> {
    ensure!(
        version >= LEVELS_SINCE || !holds_registry_state(payload),
        "Saved level-controller state needs save format {LEVELS_SINCE}"
    );
    Ok(())
}
pub(crate) fn validate_json(value: &serde_json::Value) -> Result<()> {
    match value {
        serde_json::Value::Number(n) => ensure!(
            n.as_f64().is_some_and(|v| v.is_finite() && v.abs() <= 1e12),
            "Invalid save number"
        ),
        serde_json::Value::String(s) => ensure!(s.len() <= 1024, "Invalid save string"),
        serde_json::Value::Array(a) => {
            ensure!(a.len() <= 10000, "Invalid save array");
            for v in a {
                validate_json(v)?;
            }
        }
        serde_json::Value::Object(o) => {
            for v in o.values() {
                validate_json(v)?;
            }
        }
        _ => (),
    }
    Ok(())
}

/// Construct a replacement scene first. A failed load cannot partially mutate live play.
pub struct Restored {
    pub scene: Scene,
    pub world: World,
    pub interactions: Interactions,
    pub story: Story,
    pub hints: Hints,
    pub npcs: Npcs,
    pub alice: Character,
    pub game: Game,
    pub steam: crate::particles::Steam,
}
impl Level {
    /// A cached visit whose saved logic predates a shared-state, traversal or controller upgrade.
    fn needs_upgrade(&self) -> bool {
        let i = &self.interactions;
        !i.has_traversal()
            || !i.has_shared_state()
            || (self.map == "potears3" && !i.has_duchess())
            || (self.map == "fortress1" && !i.has_fortress())
            || (self.map == "fortress2" && !i.has_beyond())
            || (self.map == "potears1" && !i.has_encounters())
            || (self.map == "skool2" && !i.has_encounters())
            || (self.map == "potears1" && !i.has_pool())
            || (self.map == "potears1" && !i.has_pool_pilot())
            || (self.map == "potears1" && !i.has_pool_arrival())
            || (self.map == "potears1" && !i.has_pool_boulders())
            || (self.map == "pandemonium" && !i.has_pandemonium_cinema())
            || (self.key() == "skool1$return" && !i.has_school_return())
            || self.registry_upgrade()
    }
    /// A registered controller now serves this visit that the save has no state for (F2).
    fn registry_upgrade(&self) -> bool {
        self.interactions
            .registry_upgrade(&self.map, self.entry.as_deref())
    }
    /// Rebuild a cached visit's logic in the current format. The fortress cast is regenerated
    /// from its models, which needs a window: window-free callers pass `regenerate_cast: false`.
    fn upgrade(
        &mut self,
        assets: &mut Assets,
        difficulty: crate::powerups::Difficulty,
        regenerate_cast: bool,
    ) -> Result<()> {
        let mut map = Bsp::parse(&assets.read(&format!("maps/{}.bsp", self.map))?)?;
        map.difficulty = difficulty;
        let registry = self.registry_upgrade();
        let school2 = self.map == "skool2" && !self.interactions.has_encounters();
        let (mut i, _, _) = self.restore_logic(assets, &map)?;
        if school2 {
            // Keep legacy decorative slots so saved Club hit/loot identities do
            // not shift. The rebuilt NPC owner suppresses Diamonds everywhere.
            self.npcs
                .matches_placements(&map, "skool2", self.entry.as_deref())?;
            if regenerate_cast {
                let fresh =
                    Npcs::load(assets, &map, &self.map, self.entry.as_deref(), false, false)?
                        .snapshot();
                self.npcs = self.npcs.adopt(fresh, &[]);
            }
        }
        if self.map == "pandemonium" {
            if let Some(c) = &mut i.encounters {
                self.npcs.import_guards(c);
            }
        }
        if regenerate_cast && matches!(self.map.as_str(), "fortress1" | "fortress2") {
            self.npcs = Npcs::load(assets, &map, &self.map, self.entry.as_deref(), false, false)?
                .snapshot();
        }
        // F2 step 7: a controller that took actors over changes who the generic cast simulates.
        // The saved cast is regenerated from the models and keeps the state of every actor the
        // controller does not own.
        if regenerate_cast && registry {
            let serving =
                crate::levels::serving(&self.map, self.entry.as_deref()).collect::<Vec<_>>();
            let entry = self.entry.clone();
            if let Some(cast) = adopt_cast(&self.npcs, &serving, || {
                Ok(Npcs::load(assets, &map, &self.map, entry.as_deref(), false, false)?.snapshot())
            })? {
                self.npcs = cast;
            }
        }
        self.interactions = i.snapshot();
        Ok(())
    }
}

/// F2 step 7: the saved cast after registered controllers took actors over, or `None` when they
/// own none of it and the saved cast stands. `fresh` loads the cast a new visit spawns (it needs
/// the NPC models, so it is only called when something changed).
fn adopt_cast(
    saved: &crate::npc::Snapshot,
    serving: &[&'static crate::levels::Registration],
    fresh: impl FnOnce() -> Result<crate::npc::Snapshot>,
) -> Result<Option<crate::npc::Snapshot>> {
    if !saved.owned_by(serving) {
        return Ok(None);
    }
    Ok(Some(saved.adopt(fresh()?, serving)))
}

/// Visits whose older saves start at the level entrance, because their movement was rebuilt.
#[derive(Clone, Copy)]
struct Migrations {
    pool: bool,
    beyond: bool,
    fortress: bool,
    duchess: bool,
    /// A registered controller joined the visit after the save was made (F2).
    levels: bool,
    retail_motion: bool,
}
/// What a restore needs from the map's logic and collision alone: no window, model or texture.
pub struct Logic {
    pub interactions: Interactions,
    pub story: Story,
    pub hints: Hints,
}
/// Validation and cached-visit upgrades shared by `Restored::build` and `rebuild_headless`.
/// Returns the current visit and the player-moving migrations that apply to it.
fn prepare(
    assets: &mut Assets,
    game: &mut Game,
    regenerate_cast: bool,
    retail_motion: bool,
) -> Result<(Level, Migrations)> {
    game.validate()?;
    let migrate = Migrations {
        pool: game.level()?.map == "potears1" && !game.level()?.interactions.has_pool(),
        beyond: game.level()?.map == "fortress2" && !game.level()?.interactions.has_beyond(),
        fortress: game.level()?.map == "fortress1" && !game.level()?.interactions.has_fortress(),
        duchess: game.level()?.map == "potears3" && !game.level()?.interactions.has_duchess(),
        levels: game.level()?.registry_upgrade(),
        retail_motion,
    };
    // Upgrade every cached visit, including newly supported encounter ownership.
    let difficulty = game.stats.difficulty;
    for level in game
        .campaign
        .levels
        .values_mut()
        .filter(|l| l.needs_upgrade())
    {
        level.upgrade(assets, difficulty, regenerate_cast)?;
    }
    let level = game.level()?.clone();
    let maps = assets.maps();
    ensure!(
        game.campaign.levels.values().all(|l| maps.contains(&l.map)),
        "A saved campaign level is unavailable"
    );
    Ok((level, migrate))
}
/// Restore the current visit's logic against its map and collision world, then validate and
/// (for migrated visits) reset the player. Shared by `Restored::build` and `rebuild_headless`.
fn resume(
    assets: &mut Assets,
    game: &mut Game,
    level: &Level,
    map: &Bsp,
    world: &mut World,
    migrate: Migrations,
    install_voices: bool,
) -> Result<Logic> {
    let (mut interactions, story, hints) =
        level.restore_logic_with_voices(assets, map, install_voices, Some(world))?;
    for slot in &mut interactions.levels { slot.ctl.restore_position(&game.player, map)?; }
    settle(
        game,
        level.entry.as_deref(),
        &mut interactions,
        map,
        world,
        migrate,
    )?;
    repair_ice_on_restore(assets, game, level, &interactions)?;
    Ok(Logic {
        interactions,
        story,
        hints,
    })
}

/// Old Ice Wand placement used an eye-relative Alice box. A wall from that
/// writer can overlap her actual movement hull (or overlap another live actor).
/// Repair the restored snapshot before either a fresh or reused Alice publishes it.
fn repair_ice_on_restore(
    assets: &mut Assets,
    game: &mut Game,
    level: &Level,
    interactions: &Interactions,
) -> Result<()> {
    if game.character.saved_ice_targets()?.is_empty() {
        return Ok(());
    }
    let bodies = interactions.ice_wall_occupants(
        game.player.feet,
        level.npcs.ice_wall_occupants(assets, &level.map, level.entry.as_deref()),
        game.character.saved_summon_target(),
    );
    game.character.remove_saved_ice_overlaps(bodies);
    Ok(())
}
/// Owner decision (S15 legacy saves): a save written under the legacy movement
/// policy, including an older v1.1 slot, resumes under the retail policy a new
/// player ships with, so the next rope grab uses the S15 angular controller.
/// The saved payload and its checksum are not touched; the next write records
/// the migrated player. Runs after the legacy state has validated against the
/// world, and validates the migrated state again.
fn migrate_movement_policy(game: &mut Game, interactions: &mut Interactions, world: &World) -> Result<()> {
    let outcome = game.player.migrate_to_retail_motion(world);
    if outcome == crate::movement::RetailMigration::Unchanged {
        return Ok(());
    }
    let mut managed = false;
    if let Some(p) = interactions.pandemonium.as_mut() {
        managed = p.adopt_retail_grip(world, &mut game.player)?;
        if managed {
            // In-game load installs this Game directly as the death checkpoint.
            // Rewrite both halves of the grip before that checkpoint can be used.
            game.campaign.levels.get_mut(&game.current)
                .context("Saved current level is missing")?
                .interactions.save_migrated_rope(p)?;
        }
    }
    crate::route::trace(|| format!("save: legacy movement policy migrated to retail ({outcome:?}, managed grip adopted: {managed})"));
    game.player.validate_save()?;
    game.player.validate_world(world).context("Migrated player does not fit the restored world")
}
/// Put Alice back in a restored visit: sync the world, validate her, move her to the entrance
/// where a migration or an upgrade says so, and refuse a position that cannot stand.
fn settle(
    game: &mut Game,
    entry: Option<&str>,
    interactions: &mut Interactions,
    map: &Bsp,
    world: &mut World,
    migrate: Migrations,
) -> Result<()> {
    interactions.sync(world);
    game.stats.prepare_player(&mut game.player);
    game.player.validate_world(world)?;
    if migrate.retail_motion {
        migrate_movement_policy(game, interactions, world)?;
    }
    // F2 step 6: a visit a controller joined restarts at the entrance instead of failing when the
    // controller rejects the saved position or her body is not clear there.
    let joined =
        migrate.levels && interactions.levels_respawn(&game.player, world, game.view.flying);
    if migrate.beyond
        || migrate.pool
        || (migrate.duchess && !world.body_clear(game.player.feet))
        || (migrate.fortress && (game.player.feet.x > 2000. || !world.body_clear(game.player.feet)))
        || joined
    {
        let (eye, yaw) = crate::interaction::spawn_with_static(map, entry, Some(world.audio_geometry()));
        game.player = Player::spawn(world, eye).context("Migrated level entrance obstructed")?;
        game.stats.prepare_player(&mut game.player);
        game.view.position = game.player.eye();
        game.view.yaw = yaw;
        game.recovery.clear();
    }
    if let Some(p) = &interactions.pandemonium {
        p.validate_player(&game.player)?;
    }
    interactions.validate_levels(&game.player)?;
    ensure!(
        game.view.flying
            || interactions
                .village
                .as_ref()
                .is_some_and(|v| v.cinema.active())
            || interactions.duchess.as_ref().is_some_and(|d| d.cinematic())
            || interactions
                .pandemonium
                .as_ref()
                .is_some_and(|p| p.cinematic())
            || interactions.school.as_ref().is_some_and(|s| s.cinematic())
            || interactions.levels_scripted()
            || world.body_clear(game.player.feet),
        "The saved player position is obstructed"
    );
    Ok(())
}
/// The window-free part of `Restored::build`, in the same order: validation, cached-visit
/// upgrades, then the current visit's logic against its collision world. Only the fortress
/// cast regeneration, the scene, NPC models, Alice and steam need a window and are left out.
pub struct Headless {
    pub game: Game,
    pub level: Level,
    pub map: Bsp,
    pub world: World,
    pub logic: Logic,
}
pub fn rebuild_headless(assets: &mut Assets, game: Game) -> Result<Headless> {
    rebuild_headless_with_policy(assets, game, Player::shipped_retail_motion())
}

fn rebuild_headless_with_policy(assets: &mut Assets, mut game: Game, retail_motion: bool) -> Result<Headless> {
    let (level, migrate) = prepare(assets, &mut game, false, retail_motion)?;
    let mut map = Bsp::parse(&assets.read(&format!("maps/{}.bsp", level.map))?)?;
    // `Scene::load` builds its world before the saved difficulty is applied to the map.
    let mut world = World::from_bsp(&map)?;
    map.difficulty = game.stats.difficulty;
    let logic = resume(assets, &mut game, &level, &map, &mut world, migrate, false)?;
    world.set_weapon_obstacles(game.character.saved_ice_targets()?);
    Ok(Headless {
        level: game.level()?.clone(),
        game,
        map,
        world,
        logic,
    })
}
impl Restored {
    pub fn build(assets: &mut Assets, game: Game) -> Result<Self> {
        crate::loading_screen::run_ready(Self::build_async(assets, game, false))
    }

    pub fn build_with_voices(assets: &mut Assets, game: Game) -> Result<Self> {
        crate::loading_screen::run_ready(Self::build_async(assets, game, true))
    }
    /// `build` with its stage boundaries open to a loading frame.
    pub async fn build_async(assets: &mut Assets, game: Game, install_voices: bool) -> Result<Self> {
        Self::build_transition(assets, game, install_voices, None, None).await
    }

    pub(crate) async fn build_transition(
        assets: &mut Assets,
        mut game: Game,
        install_voices: bool,
        reusable: Option<&mut Option<Character>>,
        collision: Option<crate::collision::RetryCollision>,
    ) -> Result<Self> {
        let mut timing = crate::startup::Phase::new("save_restore");
        let (level, migrate) = prepare(assets, &mut game, true, Player::shipped_retail_motion())?;
        timing.mark("prepare_migrate");
        crate::transition_memory::fault("prepare")?;
        let crate::render::Loaded { mut scene, mut world } =
            Scene::load_retry(assets, &level.map, Default::default(), collision)?;
        timing.mark("scene_ready");
        crate::loading_screen::between("scene_ready").await;
        crate::transition_memory::fault("scene")?;
        // The fresh scene still owns the only map handle during restore.
        scene.map_mut().difficulty = game.stats.difficulty;
        crate::lighting::ensure_level(&scene.map);
        let Logic {
            interactions,
            story,
            hints,
        } = resume(
            assets,
            &mut game,
            &level,
            &scene.map,
            &mut world,
            migrate,
            install_voices,
        )?;
        timing.mark("logic_story_hints");
        crate::loading_screen::between("logic_story_hints").await;
        crate::transition_memory::fault("logic")?;
        let mut npcs = Npcs::load(
            assets,
            &scene.map,
            &level.map,
            level.entry.as_deref(),
            false,
            false,
        )?;
        npcs.restore(&level.npcs)?;
        timing.mark("npc_models_restore");
        crate::loading_screen::between("npc_models_restore").await;
        crate::transition_memory::fault("npcs")?;
        let fresh = if let Some(alice) = reusable.as_deref().and_then(Option::as_ref) {
            alice.validate_reuse(&game.character)?;
            None
        } else {
            let mut alice = Character::load(assets)?;
            alice.restore(&game.character)?;
            world.set_weapon_obstacles(alice.ice_targets());
            alice.power_appearance(&game.stats);
            Some(alice)
        };
        timing.mark("alice_models_restore");
        crate::loading_screen::between("alice_models_restore").await;
        crate::transition_memory::fault("alice")?;
        let steam = crate::particles::Steam::load(assets, &scene.map)?;
        timing.mark("steam_textures");
        crate::transition_memory::fault("steam")?;
        let alice = match fresh {
            Some(alice) => alice,
            None => {
                let mut alice = reusable.and_then(Option::take).expect("validated reusable character")
                    .restore_reused(&game.character);
                world.set_weapon_obstacles(alice.ice_targets());
                alice.power_appearance(&game.stats);
                timing.mark("alice_runtime_restore");
                alice
            }
        };
        Ok(Self {
            scene,
            world,
            interactions,
            story,
            hints,
            npcs,
            alice,
            game,
            steam,
        })
    }
}

#[cfg(test)]
pub(crate) mod format12;

#[cfg(test)]
mod continuity {
    use super::*;
    use crate::movement::{Controls, FIXED_DT};
    use serde_json::{json, Value};

    // The writer keeps its live controller and runs on. A fresh copy of the test
    // executable reads only the slot and must reproduce the whole observed sequence.
    fn compare<T>(
        setup: impl FnOnce(Option<Game>) -> Result<(Game, T)>,
        advance: impl FnOnce(&mut Game, &mut T) -> Result<Value>,
    ) -> Result<()> {
        const READER: &str = "LOOKING_GLASS_SV01_READER";
        if let Some(dir) = std::env::var_os(READER) {
            let dir = PathBuf::from(dir);
            let store = Store::new(dir.clone(), "synthetic-game-data".into());
            let slot = store.read(Slot::Quick)?;
            ensure!(!slot.backup, "Expected the primary slot");
            let (mut game, mut state) = setup(Some(slot.game))?;
            let observed = advance(&mut game, &mut state)?;
            let expected: Value = serde_json::from_slice(&fs::read(dir.join("expected.json"))?)?;
            assert_eq!(observed, expected);
        } else {
            let thread = thread::current();
            let name = thread.name().context("Missing test name")?;
            let dir = format12::Scratch::new(&name.replace(':', "-"));
            let (mut game, mut state) = setup(None)?;
            game.view.position = game.player.eye();
            dir.store().write(Slot::Quick, &game)?;
            let expected = advance(&mut game, &mut state)?;
            fs::write(dir.0.join("expected.json"), serde_json::to_vec(&expected)?)?;
            let reader = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact", name, "--nocapture"])
                .env(READER, &dir.0)
                .output()?;
            ensure!(
                reader.status.success()
                    && String::from_utf8_lossy(&reader.stdout).contains("1 passed"),
                "Continuation reader failed: {}",
                String::from_utf8_lossy(&reader.stderr)
            );
        }
        Ok(())
    }

    fn game(map: &str) -> Game {
        format12::game(vec![format12::level(map, None, Value::Null)])
    }

    #[test]
    fn s8_fix_restore_legacy_ice_overlaps_without_touching_clear_walls() -> Result<()> {
        let dir = format12::Scratch::new("s8-f5ebc3c4-ice-overlap");
        let mut archive = zip::ZipWriter::new(File::create(dir.0.join("pak0.pk3"))?);
        archive.start_file("models/c_insanechild_fixture.tik", zip::write::FileOptions::default())?;
        archive.write_all(br#"init { server { setsize "-12 -12 0" "12 12 48" } }"#)?;
        archive.finish()?;
        let mut assets = Assets::open(&dir.0)?;
        // The native Store envelope was written at f5ebc3c4 after placing both
        // walls with that revision's Ice Wand, not manufactured by this reader.
        let loaded = dir.store().decode(include_bytes!("save/fixtures/s8-f5ebc3c4-ice-overlap.json"))?;
        let old = loaded.game;
        let feet = old.player.feet;
        let walls = old.character.saved_ice_targets()?;
        assert_eq!(walls.len(), 2);
        let mut world = World::fixture(&[(vec3(-300., -100., -20.), vec3(300., 100., 0.))]);
        let stride = feet + Vec3::X * 2.;
        world.set_weapon_obstacles(walls.clone());
        assert!(world.body_trace(feet, stride).all_solid, "the baseline slot traps Alice");

        let char_before = serde_json::to_value(&old.character)?;
        let snapshot = |game: &Game| serde_json::to_value(&game.character).unwrap();
        let interactions = Interactions::empty();
        let level = old.level()?.clone();
        let mut restored = old.clone();
        repair_ice_on_restore(&mut assets, &mut restored, &level, &interactions)?;
        world.set_weapon_obstacles(restored.character.saved_ice_targets()?);
        assert_eq!(restored.player.feet, feet);
        assert_eq!(restored.stats.will(), old.stats.will());
        assert!(!world.body_trace(feet, stride).start_solid);
        let mut expected = char_before.clone();
        expected["projectiles"]["ice"]["walls"].as_array_mut().unwrap().remove(0);
        assert_eq!(snapshot(&restored), expected);

        // The same old walls are both valid with Alice standing on the first one.
        let mut standing = old.clone();
        standing.player.feet.z = walls[0].center.z + walls[0].half.z;
        repair_ice_on_restore(&mut assets, &mut standing, &level, &interactions)?;
        assert_eq!(snapshot(&standing), char_before, "surface contact is not penetration");

        // A protected pupil has no combat target. Its saved position and authored
        // contact bounds still remove an intersecting wall, keeping the other one.
        let mut pupil_visit = level.clone();
        pupil_visit.npcs = serde_json::from_value(json!({
            "actors": [{
                "model": 0, "spawn": {
                    "name": "pupil", "model": "c_insanechild_fixture", "origin": [-64., 0., 0.1],
                    "hidden": false, "yaw": 0., "scale": 1.
                },
                "story_visible": false, "speaking": false, "yaw": 0., "time": 0.,
                "greeting": 0., "cooldown": 0.
            }],
            "greetings": 0
        }))?;
        repair_ice_on_restore(&mut assets, &mut standing, &pupil_visit, &interactions)?;
        let mut expected = char_before.clone();
        expected["projectiles"]["ice"]["walls"].as_array_mut().unwrap().remove(1);
        assert_eq!(snapshot(&standing), expected);

        let mut melting = old;
        let mut expected = char_before;
        expected["projectiles"]["ice"]["walls"][0]["melt_at"] = json!(0.);
        melting.character = serde_json::from_value(expected.clone())?;
        repair_ice_on_restore(&mut assets, &mut melting, &level, &interactions)?;
        assert_eq!(snapshot(&melting), expected, "melt visuals are not colliders");
        Ok(())
    }

    #[test]
    fn s8_fix_restore_ice_rejects_a_protected_white_pawn() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = Assets::open(Path::new(&base))?;
        let name = "wchess1";
        let map = Bsp::parse(&assets.read("maps/wchess1.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        let mut interactions = Interactions::load(&map)?;
        interactions.set_entry(&mut assets, &map, name, None)?;
        let owner = &interactions.levels[0].ctl;
        assert_eq!(owner.id(), name);
        let mut game = game(name);
        let (eye, _) = map.spawn();
        game.player = Player::spawn(&world, eye).context("Obstructed chess entrance")?;
        let mut level = game.level()?.clone();
        level.interactions = interactions.snapshot();

        // Find an actual stock white pawn and a wall intersecting only that pawn.
        use crate::collision::BodyObstacle;
        let occupied = interactions.ice_wall_occupants(game.player.feet, std::iter::empty(), None);
        let (pawn, origin) = occupied.iter().find_map(|pawn| {
            if owner.blood_model(pawn.id) != Some("c_chess_pawn")
                || owner.targets().iter().any(|target| target.id == pawn.id)
                || owner.bodies().iter().any(|target| target.id == pawn.id)
            {
                return None;
            }
            let center = (pawn.min + pawn.max) * 0.5;
            let origin = vec3(center.x, center.y, pawn.min.z);
            let wall = BodyObstacle {
                id: 800_000_000,
                min: origin - vec3(24., 24., 0.),
                max: origin + vec3(24., 24., 118.),
            };
            (wall.penetrates(*pawn)
                && occupied.iter().all(|other| other.id == pawn.id || !wall.penetrates(*other)))
                .then_some((*pawn, origin))
        }).context("No isolated live protected white pawn in the stock cast")?;

        let mut character = serde_json::to_value(&game.character)?;
        let ice = &mut character["projectiles"]["ice"];
        ice["walls"] = json!([
            {"id": 0, "origin": origin, "yaw": 0., "age": 1., "health": 100., "melt_at": null},
            {"id": 1, "origin": origin + Vec3::X * 10000., "yaw": 0., "age": 1., "health": 100., "melt_at": null}
        ]);
        ice["next_id"] = json!(2);
        game.character = serde_json::from_value(character)?;
        assert_eq!(game.character.saved_ice_targets()?.len(), 2);

        // Call the shared resume entry point, not just the wall-filtering helper.
        let restored = resume(&mut assets, &mut game, &level, &map, &mut world, Migrations {
            pool: false, beyond: false, fortress: false, duchess: false, levels: false, retail_motion: false,
        }, false)?;
        let saved_walls = game.character.saved_ice_targets()?;
        assert_eq!(saved_walls.len(), 1);
        assert_eq!(saved_walls[0].id, 800_000_001);
        assert!(restored.interactions.ice_wall_occupants(game.player.feet, std::iter::empty(), None)
            .contains(&pawn));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Xvfb and ALICE_BASE_DIR with the local game archives"]
    fn s8_fix_live_and_restored_ice_occupancy_sets_match() {
        let base = std::env::var_os("ALICE_BASE_DIR").expect("game archive directory");
        macroquad::Window::new("Ice wall occupancy fixtures", async move {
            let mut assets = Assets::open(Path::new(&base)).unwrap();
            for name in ["gvillage", "potears1", "skool1", "skool2", "grounds2", "wchess1", "wchess2", "tower1"] {
                let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp")).unwrap()).unwrap();
                let mut interactions = Interactions::load(&map).unwrap();
                interactions.set_entry(&mut assets, &map, name, None).unwrap();
                let npcs = Npcs::load(&mut assets, &map, name, None, false, false).unwrap();
                let snapshot = npcs.snapshot();
                let (sim, _art) = npcs.into_parts();
                let feet = map.spawn().0 - Vec3::Z * crate::movement::EYE_HEIGHT;
                let live = interactions.ice_wall_occupants(feet, sim.ice_wall_occupants(name, None), None);

                let mut level = game(name).level().unwrap().clone();
                level.npcs = snapshot;
                level.interactions = interactions.snapshot();
                let level: Level = serde_json::from_slice(&serde_json::to_vec(&level).unwrap()).unwrap();
                let (restored, _, _) = level.restore_logic(&mut assets, &map).unwrap();
                let saved = restored.ice_wall_occupants(
                    feet, level.npcs.ice_wall_occupants(&mut assets, name, None), None,
                );
                assert_eq!(live, saved, "{name}");
                if name == "tower1" {
                    // The initial tower cast is controller scenery and gated actors.
                    assert_eq!(live.len(), 1, "inactive cast must not block placement");
                } else {
                    assert!(live.len() > 1, "{name} did not exercise an actor body");
                }
                println!("PASS {name} occupied bodies including Alice: {}", live.len());
            }
            // Run the real Boulder3 trigger and release clock, then roundtrip the
            // visit and a living Dice summon together as a late-state control.
            let name = "potears1";
            let map = Bsp::parse(&assets.read("maps/potears1.bsp").unwrap()).unwrap();
            let mut waiting = Vec::new();
            for (case, released) in [("pool-boulder-three-wait", false), ("pool-boulder-three-live", true)] {
                let mut interactions = Interactions::load(&map).unwrap();
                let mut world = World::from_bsp(&map).unwrap();
                let mut player = Player::new(Vec3::ZERO);
                let story = crate::pool::boulder_check::stage(
                    case, &mut assets, &map, &mut interactions, &mut world, &mut player,
                ).unwrap();
                let mut dice = serde_json::to_value(crate::dice::State::default()).unwrap();
                if released {
                    dice["demon"] = json!({
                        "kind": 0, "feet": player.feet + Vec3::X * 100., "yaw": 0.,
                        "health": 50., "phase": "Idle", "time": 0.25, "life": 0.25,
                        "idle": 0., "cooldown": 0., "target": null, "hostile": false, "fired": 0,
                    });
                }
                let state: crate::dice::State = serde_json::from_value(dice.clone()).unwrap();
                state.validate().unwrap();
                let mut game = game(name);
                let mut character = serde_json::to_value(&game.character).unwrap();
                character["projectiles"]["dice"] = dice;
                game.character = serde_json::from_value(character).unwrap();
                let level = game.campaign.levels.get_mut(&game.current).unwrap();
                level.interactions = interactions.snapshot();
                level.story = story.snapshot();
                let live = interactions.ice_wall_occupants(player.feet, std::iter::empty(), state.target());
                let game: Game = serde_json::from_slice(&serde_json::to_vec(&game).unwrap()).unwrap();
                let (restored, _, _) = game.level().unwrap().restore_logic(&mut assets, &map).unwrap();
                let saved = restored.ice_wall_occupants(
                    player.feet, std::iter::empty(), game.character.saved_summon_target(),
                );
                assert_eq!(live, saved, "{case}");
                let ants = interactions.pool.as_ref().unwrap().targets();
                assert_eq!(ants.len(), if released { 2 } else { 0 });
                for ant in ants {
                    assert!(live.contains(&crate::collision::BodyObstacle::from_target(ant)));
                    assert!(!waiting.contains(&ant.id), "an unreleased ant occupied the visit");
                }
                assert_eq!(live.iter().any(|body| body.id == crate::dice::SUMMON), released);
                if let Some(summon) = state.target() {
                    assert!(live.contains(&crate::collision::BodyObstacle::from_target(summon)));
                }
                if !released {
                    // Other Pool encounter actors are already active at this point.
                    waiting.extend(live.iter().map(|body| body.id));
                }
                println!("PASS {case} occupied bodies including Alice: {}", live.len());
            }
            macroquad::miniquad::window::quit();
        });
    }

    #[test]
    fn queued_takeoff_survives_disk() -> Result<()> {
        compare(
            |saved| {
                let world = World::fixture(&[(Vec3::splat(-500.), vec3(500., 500., 0.))]);
                let game = saved.unwrap_or_else(|| {
                    let mut game = game("gvillage");
                    game.player = Player::retail(Vec3::Z * 0.04);
                    game.player.tick(
                        &world,
                        Controls {
                            jump: true,
                            ..Default::default()
                        },
                    );
                    assert!(game.player.jump_pose().is_some() && game.player.jumps == 0);
                    game
                });
                Ok((game, world))
            },
            |game, world| {
                let mut trajectory = Vec::new();
                for _ in 0..120 {
                    game.player.tick(world, Default::default());
                    trajectory.push((game.player.feet, game.player.velocity, game.player.jumps));
                }
                assert_eq!(game.player.jumps, 1);
                Ok(json!(trajectory))
            },
        )
    }

    #[test]
    fn deferred_liquid_damage_survives_disk() -> Result<()> {
        compare(
            |saved| {
                let game = saved.unwrap_or_else(|| {
                    let mut game = game("gvillage");
                    let mut world = World::fixture(&[]);
                    world.add_liquid(Vec3::splat(-80.), Vec3::splat(80.), 8, None);
                    game.player = Player::retail(Vec3::ZERO);
                    game.player.tick(&world, Default::default());
                    game.player.feet = Vec3::X * 100.;
                    game.player.tick(&world, Default::default());
                    game
                });
                Ok((game, ()))
            },
            |game, _| {
                let hits: Vec<_> = game.player.take_liquid_hits().collect();
                assert_eq!(hits, [(crate::water::Liquid::Lava, 30.)]);
                for &(kind, amount) in &hits {
                    game.stats.liquid_damage(amount, kind);
                }
                assert_eq!(game.player.take_liquid_hits().count(), 0);
                Ok(json!([hits, game.stats.sanity()]))
            },
        )
    }

    #[test]
    fn watch_thaw_survives_disk() -> Result<()> {
        compare(
            |saved| {
                let game = saved.unwrap_or_else(|| {
                    let mut game = game("gvillage");
                    game.stats
                        .apply(crate::inventory::PickupKind::Weapon(9), 1.);
                    game.stats.watch().unwrap();
                    game.stats.update(19.875);
                    game
                });
                Ok((game, ()))
            },
            |game, _| {
                let mut slices = Vec::new();
                for dt in [0.0625, 0.09375, 0.0625] {
                    let will = game.stats.will();
                    assert!(game.stats.watch().is_err());
                    assert_eq!(game.stats.will(), will);
                    slices.push(game.stats.powers.world_dt(dt));
                    game.stats.update(dt);
                }
                assert_eq!(slices, [0., 0.03125, 0.0625]);
                Ok(json!([slices, game.stats]))
            },
        )
    }

    struct Visit {
        map: Bsp,
        world: World,
        interactions: Interactions,
        story: Story,
    }

    fn visit(
        map: &str,
        saved: Option<Game>,
        setup: impl FnOnce(&mut Game, &mut Visit) -> Result<()>,
    ) -> Result<(Game, Visit)> {
        let base = std::env::var_os("ALICE_BASE_DIR").context("Missing test archives")?;
        let mut assets = Assets::open(Path::new(&base))?;
        let bsp = Bsp::parse(&assets.read(&format!("maps/{map}.bsp"))?)?;
        let mut interactions = Interactions::load(&bsp)?;
        interactions.set_entry(&mut assets, &bsp, map, None)?;
        let mut visit = Visit {
            world: World::from_bsp(&bsp)?,
            interactions,
            story: Story::load(&mut assets, map),
            map: bsp,
        };
        let game = if let Some(game) = saved {
            visit
                .interactions
                .restore(&game.level()?.interactions, &visit.map)?;
            game
        } else {
            let mut game = game(map);
            setup(&mut game, &mut visit)?;
            game.campaign
                .levels
                .get_mut(&game.current)
                .unwrap()
                .interactions = visit.interactions.snapshot();
            game
        };
        visit.interactions.sync(&mut visit.world);
        Ok((game, visit))
    }

    fn lift_step(g: &mut Game, v: &mut Visit) -> Result<()> {
        v.interactions
            .advance_school(FIXED_DT, &v.map, &mut v.world, &mut g.player)?;
        g.player.tick(&v.world, Controls::default());
        Ok(())
    }

    fn lift_continuation(waiting: bool) -> Result<()> {
        if std::env::var_os("ALICE_BASE_DIR").is_none() {
            return Ok(());
        }
        compare(
            |saved| {
                visit("skool1", saved, |g, v| {
                    g.player = Player::new(vec3(-276., 4280., 432.04));
                    g.player.grounded = true;
                    v.interactions
                        .school
                        .as_mut()
                        .unwrap()
                        .event("Skool1_Elevator_Up")
                        .unwrap();
                    for _ in 0..if waiting { 1000 } else { 190 } {
                        lift_step(g, v)?;
                    }
                    Ok(())
                })
            },
            |g, v| {
                let start = g.player.feet.z;
                let mut path = Vec::new();
                for _ in 0..180 {
                    lift_step(g, v)?;
                    path.push(g.player.feet.z);
                }
                if waiting {
                    assert_eq!(path[0], start);
                    assert!(g.player.feet.z < start - 10.);
                } else {
                    assert!(path[0] > start && g.player.feet.z > start + 100.);
                }
                Ok(json!([
                    path,
                    v.interactions.school.as_ref().unwrap().snapshot()
                ]))
            },
        )
    }

    #[test]
    fn moving_lift_survives_disk() -> Result<()> {
        lift_continuation(false)
    }

    #[test]
    fn pending_lift_waiter_survives_disk() -> Result<()> {
        lift_continuation(true)
    }

    fn pin_floor(feet: Vec3) -> World {
        World::fixture(&[(feet - vec3(80., 80., 20.), feet + vec3(80., 80., -0.04))])
    }

    #[test]
    fn blocked_crusher_survives_disk_with_one_pending_impact() -> Result<()> {
        if std::env::var_os("ALICE_BASE_DIR").is_none() {
            return Ok(());
        }
        compare(
            |saved| {
                visit("hedge3", saved, |g, v| {
                    let model: usize = v
                        .map
                        .entities
                        .iter()
                        .find(|e| e.get("targetname").is_some_and(|s| s == "pendulum02"))
                        .unwrap()["model"]
                        .trim_start_matches('*')
                        .parse()?;
                    let ctl = &mut v
                        .interactions
                        .levels
                        .iter_mut()
                        .find(|s| s.ctl.id() == "hedge3")
                        .unwrap()
                        .ctl;
                    let (_, top, _) = ctl.transforms().into_iter().find(|t| t.0 == model).unwrap();
                    g.player = Player::new(
                        top - Vec3::Z * (151. + crate::collision::PLAYER_HALF.z * 2. + 0.1),
                    );
                    let mut floor = pin_floor(g.player.feet);
                    ctl.advance(FIXED_DT, &v.map, &mut floor, &mut g.player, &[])?;
                    assert_eq!(ctl.snapshot()["crush"], true);
                    Ok(())
                })
            },
            |g, v| {
                let ctl = &mut v
                    .interactions
                    .levels
                    .iter_mut()
                    .find(|s| s.ctl.id() == "hedge3")
                    .unwrap()
                    .ctl;
                let mut floor = pin_floor(g.player.feet);
                let mut impacts = Vec::new();
                for tick in 0..65 {
                    if tick > 0 {
                        ctl.advance(FIXED_DT, &v.map, &mut floor, &mut g.player, &[])?;
                    }
                    let f = ctl.combat(&mut crate::level::Combat {
                        dt: FIXED_DT,
                        world: &floor,
                        player: &mut g.player,
                        stats: &mut g.stats,
                        story: &mut v.story,
                        notarget: false,
                        summon: None,
                        threatens: &|_| false,
                    });
                    if f.damage != 0. {
                        impacts.push((tick, f.damage));
                    }
                }
                assert_eq!(impacts, [(0, 1000.), (60, 1000.)]);
                Ok(json!([impacts, ctl.snapshot(), g.player]))
            },
        )
    }

    #[test]
    fn head_bite_survives_disk_after_first_damage_cue() -> Result<()> {
        if std::env::var_os("ALICE_BASE_DIR").is_none() {
            return Ok(());
        }
        compare(
            |saved| {
                visit("potears3", saved, |g, v| {
                    v.interactions.duchess.as_mut().unwrap().fixture(
                        "duchess-bite",
                        &v.map,
                        &mut v.world,
                        &mut g.player,
                        &mut g.stats,
                        &mut v.story,
                    )
                })
            },
            |g, v| {
                let d = v.interactions.duchess.as_mut().unwrap();
                let mut impacts = Vec::new();
                for tick in 0..600 {
                    let feedback = d.update(
                        FIXED_DT,
                        &v.world,
                        &mut g.player,
                        &mut g.stats,
                        &mut v.story,
                    );
                    if feedback.damage > 0. {
                        impacts.push((tick, feedback.damage));
                    }
                    g.stats.damage(feedback.damage);
                    if d.state.action != crate::duchess::Action::Bite {
                        break;
                    }
                }
                assert_eq!(impacts.iter().map(|x| x.1).collect::<Vec<_>>(), [5., 5.]);
                assert!(g.player.velocity.z > 0. && !d.controlled());
                Ok(json!([impacts, d.snapshot(), g.stats, g.player]))
            },
        )
    }

    #[test]
    fn armed_ladybug_death_drops_one_acorn_after_disk_resume() -> Result<()> {
        if std::env::var_os("ALICE_BASE_DIR").is_none() {
            return Ok(());
        }
        compare(
            |saved| {
                visit("potears1", saved, |_, v| {
                    let cast = v.interactions.encounters.as_mut().unwrap();
                    cast.activate("lady3");
                    let actor = cast.actors.iter_mut().find(|a| a.name == "lady3").unwrap();
                    let crate::encounters::Enemy::Ladybug(b) = &mut actor.enemy else {
                        unreachable!()
                    };
                    assert!(b.carrying && b.drops == 0);
                    assert!(b.hit(100.).is_some());
                    Ok(())
                })
            },
            |g, v| {
                let cast = v.interactions.encounters.as_mut().unwrap();
                let index = cast.actors.iter().position(|a| a.name == "lady3").unwrap();
                let mut releases = Vec::new();
                let mut previous = 0;
                for tick in 0..480 {
                    cast.update(FIXED_DT, &v.world, g.player.eye());
                    let crate::encounters::Enemy::Ladybug(b) = &cast.actors[index].enemy else {
                        unreachable!()
                    };
                    if b.drops != previous {
                        releases.push((tick, b.drops));
                    }
                    previous = b.drops;
                }
                assert_eq!(releases, [(0, 1)]);
                Ok(json!([releases, cast.actors[index]]))
            },
        )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    /// Pin the envelope clock on this thread so byte-for-byte comparisons of the frame
    /// path and the background path do not depend on the wall. The suite runs one thread.
    struct Pinned(u64);
    impl Pinned {
        fn new(at: u64) -> Self {
            TEST_SAVED_AT.with(|c| c.set(Some(at)));
            Self(at)
        }
    }
    impl Drop for Pinned {
        fn drop(&mut self) {
            TEST_SAVED_AT.with(|c| c.set(None));
        }
    }
    pub(crate) fn jlair2_game() -> Game {
        format12::game(vec![format12::level("jlair2", None, serde_json::Value::Null)])
    }
    fn finale_file(root: &std::path::Path) -> PathBuf {
        root.join("finale-checkpoint").join("auto.json")
    }
    #[test]
    fn quicksave_keeps_accepted_rope_pain_between_movement_steps() -> Result<()> {
        use crate::movement::{Controls, FixedClock, RopeGrip};

        const STEP: f64 = 1. / 120.;
        let scratch = format12::Scratch::new("rope-pain-quicksave");
        let store = scratch.store();
        let mut world = World::fixture(&[]);
        let id = crate::entity::Id(1);
        world.traversal.ropes.push(crate::traversal::Rope {
            id, model: 1, enabled: true, origin: Vec3::Z * 150.,
            anchor: Vec3::Z * 300., length: 300.,
        });
        let mut game = format12::game(vec![format12::level("garden1", None, serde_json::Value::Null)]);
        let rope = &world.traversal.ropes[0];
        let mut player = Player::retail(rope.anchor - Vec3::Z * 150.);
        let length = player.swings.mount(&world, rope, &mut player.feet, Vec3::X * 50.).unwrap();
        player.rope = Some(RopeGrip { id, length, rise: 0. });
        player.script_motion = 1;
        let impulse = vec3(-37., 14., 11.);
        player.knockback(impulse);
        game.view.position = player.eye();
        game.player = player;
        game.stats = Stats::default();

        let input = Controls { wish: Vec2::X, ..Default::default() };
        let pain_seed = |g: &Game| -> Result<u64> {
            serde_json::to_value(&g.stats.pain)?["seed"].as_u64().context("missing pain seed")
        };
        let saved_payload = || -> Result<serde_json::Value> {
            Ok(serde_json::from_slice::<Envelope>(&fs::read(scratch.file(Slot::Quick))?)?.payload)
        };

        // A missed draw leaves a queued clip, but the quicksave has the old shape.
        let mut missed = game.clone();
        assert!(missed.stats.pain.rope_release_draw() < 0.1);
        missed.stats.damage(10.);
        missed.player.prepare_rope_damage(&mut missed.stats);
        assert!(missed.stats.pain.current.is_some() && !missed.player.angular_pain_release());
        store.write(Slot::Quick, &missed)?;
        assert!(saved_payload()?["player"].get("grip_pain_release").is_none());
        let mut restored_miss = store.read(Slot::Quick)?.game;
        restored_miss.player.validate_world(&world)?;
        restored_miss.player.prepare_rope_damage(&mut restored_miss.stats);
        FixedClock::default().advance(STEP, &world, &mut restored_miss.player, input);
        assert!(restored_miss.player.swings.held(id));
        assert_eq!(pain_seed(&restored_miss)?, pain_seed(&missed)?);

        // Seed zero passes before a frame that runs no movement steps.
        game.stats.damage(10.);
        game.player.prepare_rope_damage(&mut game.stats);
        let mut clock = FixedClock::default();
        clock.advance(STEP / 2., &world, &mut game.player, input);
        assert_eq!(clock.ticks, 0);
        assert!(game.player.swings.held(id) && game.player.angular_pain_release());
        assert_eq!(pain_seed(&game)?, 2_531_011);
        store.write(Slot::Quick, &game)?;
        let payload = saved_payload()?;
        assert_eq!(payload["player"]["grip_pain_release"], true);
        assert!(payload["stats"]["pain"].get("damage_pending").is_none());

        let mut restored = store.read(Slot::Quick)?.game;
        restored.player.validate_world(&world)?;
        assert!(restored.player.swings.held(id) && restored.player.angular_pain_release());
        assert_eq!(pain_seed(&restored)?, pain_seed(&game)?);
        // The would-be next draw misses. A fresh hit before movement must
        // neither cancel the accepted release nor spend another RNG draw.
        let mut next = restored.stats.pain.clone();
        assert!(next.rope_release_draw() >= 0.1);
        restored.stats.damage(10.);
        restored.player.prepare_rope_damage(&mut restored.stats);
        assert_eq!(pain_seed(&restored)?, pain_seed(&game)?);

        clock.advance(STEP / 2., &world, &mut game.player, input);
        let mut resumed_clock = FixedClock::default();
        resumed_clock.advance(STEP, &world, &mut restored.player, input);
        assert_eq!((clock.ticks, resumed_clock.ticks), (1, 1));
        assert!(restored.player.rope.is_none() && restored.player.rope_locked(id));
        assert!(!restored.player.angular_pain_release());
        let expected = impulse + vec3(110., 0., 300. - 800. / 120.);
        assert!(restored.player.velocity.abs_diff_eq(expected, 1e-4), "{:?} != {expected:?}", restored.player.velocity);
        assert_eq!(serde_json::to_value(&restored.player)?, serde_json::to_value(&game.player)?);
        Ok(())
    }
    /// The v1.1 release wrote format 12. Its envelope checksum covers the payload only.
    const V11_FORMAT: u32 = 12;

    /// Write `payload` as a v1.1 quick slot, the way that release laid it out.
    fn write_v11_slot(scratch: &format12::Scratch, payload: serde_json::Value) -> Result<()> {
        let envelope = Envelope {
            format: "looking-glass-save".into(),
            version: V11_FORMAT,
            game_data: "synthetic-game-data".into(),
            saved_at: 1,
            checksum: format!("{:x}", Sha256::digest(serde_json::to_vec(&payload)?)),
            payload,
            preview: serde_json::Value::Null,
        };
        fs::write(scratch.file(Slot::Quick), serde_json::to_vec(&envelope)?)?;
        Ok(())
    }

    /// One ordinary rope hanging from (0, 0, 300), 300 u long, in open space.
    fn migration_rope_world() -> World {
        let mut world = World::fixture(&[]);
        let id = crate::entity::Id(1);
        world.traversal.ropes.push(crate::traversal::Rope {
            id, model: 1, enabled: true, origin: Vec3::Z * 150., anchor: Vec3::Z * 300., length: 300.,
        });
        world.traversal.rope_bounds.insert(id, (Vec2::splat(-8.), Vec2::splat(8.)));
        world
    }

    #[test]
    fn legacy_v11_save_loads_and_resumes_on_the_retail_rope_policy() -> Result<()> {
        use crate::movement::Controls;
        let world = migration_rope_world();
        let id = crate::entity::Id(1);
        let mut game = format12::game(vec![format12::level("garden1", None, serde_json::Value::Null)]);
        game.player = Player::legacy(vec3(-20., 0., 60.));
        game.view.position = game.player.eye();
        let legacy = serde_json::to_value(&game)?;
        assert_eq!(legacy["player"]["retail_motion"], false);
        let mut absent = legacy.clone();
        absent["player"].as_object_mut().context("player block")?.remove("retail_motion");
        // A v1.1 slot that recorded the legacy flag, and one written before the flag existed.
        for payload in [legacy, absent] {
            let scratch = format12::Scratch::new("v11-retail-migration");
            let store = scratch.store();
            write_v11_slot(&scratch, payload)?;
            let mut loaded = store.read(Slot::Quick)?.game;
            assert!(!loaded.player.uses_retail_motion(), "reading alone keeps the saved policy");
            migrate_movement_policy(&mut loaded, &mut Interactions::empty(), &world)?;
            assert!(loaded.player.uses_retail_motion());
            loaded.validate()?;
            // An airborne touch now takes the S15 angular hold, not the Cartesian grip.
            loaded.player.tick(&world, Controls { wish: Vec2::X, ..Default::default() });
            assert!(loaded.player.swings.held(id) && loaded.player.rope.is_some());
            // The next write records the migrated policy under a fresh, valid checksum.
            store.write(Slot::Quick, &loaded)?;
            let reread = store.read(Slot::Quick)?.game;
            assert!(reread.player.uses_retail_motion() && reread.player.swings.held(id));
            reread.player.validate_world(&world)?;
        }
        Ok(())
    }

    #[test]
    fn legacy_mid_rope_save_becomes_an_angular_hold_at_the_same_pose() -> Result<()> {
        use crate::movement::{Controls, RetailMigration};
        let world = migration_rope_world();
        let id = crate::entity::Id(1);
        // A genuine legacy Cartesian catch and a few swinging ticks.
        let mut player = Player::legacy(vec3(0., 0., 100.));
        player.tick(&world, Controls::default());
        assert!(player.rope.is_some() && !player.swings.held(id));
        for _ in 0..40 {
            player.tick(&world, Controls { wish: Vec2::X, ..Default::default() });
        }
        assert!(player.rope.is_some() && player.velocity.truncate().length() > 1.);
        let mut game = format12::game(vec![format12::level("garden1", None, serde_json::Value::Null)]);
        game.view.position = player.eye();
        game.player = player;
        let scratch = format12::Scratch::new("v11-mid-rope-migration");
        write_v11_slot(&scratch, serde_json::to_value(&game)?)?;
        let mut loaded = scratch.store().read(Slot::Quick)?.game;
        loaded.player.validate_world(&world)?;
        let feet = loaded.player.feet;
        assert_eq!(loaded.player.migrate_to_retail_motion(&world), RetailMigration::AngularGrip);
        assert_eq!(loaded.player.feet, feet, "migration must not move Alice");
        assert!(loaded.player.swings.held(id) && loaded.player.velocity == Vec3::ZERO);
        loaded.player.validate_save()?;
        loaded.player.validate_world(&world)?;
        // Reload once more, then release with the S15 angular launch and lockout.
        let mut resumed: Player = serde_json::from_value(serde_json::to_value(&loaded.player)?)?;
        resumed.validate_world(&world)?;
        for _ in 0..6 {
            resumed.tick(&world, Controls { wish: Vec2::X, ..Default::default() });
            resumed.validate_world(&world)?;
        }
        resumed.tick(&world, Controls { wish: Vec2::X, jump: true, ..Default::default() });
        assert!(resumed.rope.is_none() && resumed.rope_locked(id) && !resumed.swings.held(id));
        assert!(resumed.velocity.z > 285., "angular launch missing: {:?}", resumed.velocity);
        Ok(())
    }

    fn legacy_managed_rope_game(assets: &mut Assets, velocity: Vec3) -> Result<Game> {
        let map_name = "pandemonium";
        let map = Bsp::parse(&assets.read("maps/pandemonium.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        let mut interactions = Interactions::load(&map)?;
        interactions.set_entry(assets, &map, map_name, None)?;
        interactions.sync(&mut world);
        assert!(world.traversal.managed_ropes);
        let rope = world.traversal.ropes.iter().find(|r| {
            r.length >= 232. && world.body_clear(r.anchor - Vec3::Z * 272.)
        }).context("No clear 200-unit angular span on the stock managed ropes")?;
        let mut player = Player::legacy(rope.anchor - Vec3::Z * 272.);
        player.velocity = velocity;
        let pan = interactions.pandemonium.as_mut().context("missing rope controller")?;
        pan.update(&world, &player, true);
        let (_, hand) = pan.rope_hand().context("legacy Use did not grab the rope")?;
        assert_eq!(hand, player.rope_hand());
        player.script_motion = 1;
        player.script_rope_length = Some(232.);
        let mut level = format12::level(map_name, None, serde_json::Value::Null);
        level.interactions = interactions.snapshot();
        let mut game = format12::game(vec![level]);
        game.view.position = player.eye();
        game.player = player;
        Ok(game)
    }

    #[test]
    fn in_game_legacy_managed_load_preserves_momentum_and_retries_the_migrated_grip() -> Result<()> {
        use crate::movement::{Controls, FIXED_DT};
        let Some(base) = std::env::var_os("LOOKING_GLASS_TEST_DATA")
            .or_else(|| std::env::var_os("ALICE_BASE_DIR")) else { return Ok(()) };
        let mut assets = Assets::open(Path::new(&base))?;
        let legacy = legacy_managed_rope_game(&mut assets, Vec3::X * 200.)?;
        let scratch = format12::Scratch::new("legacy-managed-rope-retry");
        write_v11_slot(&scratch, serde_json::to_value(&legacy)?)?;
        let loaded = scratch.store().read(Slot::Quick)?.game;
        assert!(!loaded.player.uses_retail_motion());
        // This is the viewer's load/retry sequence, sharing restore logic with
        // the in-game loader but without the window and render assets.
        let mut live = rebuild_headless_with_policy(&mut assets, loaded, true)?;
        let feet = legacy.player.feet;
        assert_eq!(live.game.player.feet, feet);
        assert_eq!(live.game.player.script_rope_length, Some(200.));
        let id = live.game.player.swings.owner().context("load did not adopt the grip")?;
        let key = live.game.current.clone();
        let mut retry = crate::recovery::RetryPoint::default();
        for _ in 0..2 {
            retry.remember(live.game.clone());
            let pan = live.logic.interactions.pandemonium.as_mut().unwrap();
            pan.validate_player(&live.game.player)?;
            let jump = Controls { jump: true, wish: Vec2::X, ..Default::default() };
            assert!(!pan.control(FIXED_DT, &live.world, &mut live.game.player, jump));
            assert!(live.game.player.rope_locked(id) && pan.rope_hand().is_none());
            assert!(live.game.player.velocity.abs_diff_eq(vec3(300., 0., 300.), 1e-3),
                "200 u/s swing plus 100 u/s launch, got {:?}", live.game.player.velocity);
            live.game.stats.set_health(0.)?;
            assert!(!live.game.stats.alive());
            live = rebuild_headless_with_policy(&mut assets, retry.game_for(&key)?, true)?;
            assert!(live.game.stats.alive() && live.game.player.swings.held(id));
            assert_eq!(live.game.player.feet, feet);
            live.logic.interactions.pandemonium.as_ref().unwrap().validate_player(&live.game.player)?;
        }
        Ok(())
    }

    #[test]
    fn legacy_managed_load_rejects_a_mismatched_player_before_adoption() -> Result<()> {
        let Some(base) = std::env::var_os("LOOKING_GLASS_TEST_DATA")
            .or_else(|| std::env::var_os("ALICE_BASE_DIR")) else { return Ok(()) };
        let mut assets = Assets::open(Path::new(&base))?;
        let mut legacy = legacy_managed_rope_game(&mut assets, Vec3::ZERO)?;
        legacy.player.feet.x += 8.;
        legacy.view.position = legacy.player.eye();
        let scratch = format12::Scratch::new("legacy-managed-rope-mismatch");
        write_v11_slot(&scratch, serde_json::to_value(&legacy)?)?;
        let loaded = scratch.store().read(Slot::Quick)?.game;
        let err = rebuild_headless_with_policy(&mut assets, loaded, true)
            .err().context("mismatched managed grip was accepted")?;
        assert!(format!("{err:#}").contains("Saved player detached from rope"), "{err:#}");
        Ok(())
    }

    #[test]
    fn legacy_wide_rope_save_finishes_its_cartesian_swing_under_retail_motion() -> Result<()> {
        use crate::movement::{Controls, RetailMigration, RopeGrip};
        let world = migration_rope_world();
        let id = crate::entity::Id(1);
        // A legacy hold far out on the rope, past the angular per-axis lean limit.
        let mut player = Player::legacy(vec3(200., 0., 200.));
        let length = (player.feet + Vec3::Z * 40.).distance(Vec3::Z * 300.);
        player.rope = Some(RopeGrip { id, length, rise: 0. });
        player.script_motion = 1;
        player.validate_world(&world)?;
        let before = serde_json::to_value(&player)?;
        assert_eq!(player.migrate_to_retail_motion(&world), RetailMigration::CartesianGrip);
        let mut after = serde_json::to_value(&player)?;
        assert_eq!(after["retail_motion"], true);
        after["retail_motion"] = false.into();
        assert_eq!(after, before, "only the policy changes");
        player.validate_world(&world)?;
        player.tick(&world, Controls::default());
        assert!(player.rope.is_some() && !player.swings.held(id));
        player.validate_world(&world)?;
        player.tick(&world, Controls { jump: true, ..Default::default() });
        assert!(player.rope.is_none() && player.rope_locked(id));
        Ok(())
    }

    #[test]
    fn retail_saves_are_untouched_by_the_policy_migration() -> Result<()> {
        let world = migration_rope_world();
        let mut game = format12::game(vec![format12::level("garden1", None, serde_json::Value::Null)]);
        game.player = Player::retail(vec3(-20., 0., 60.));
        let before = serde_json::to_value(&game)?;
        migrate_movement_policy(&mut game, &mut Interactions::empty(), &world)?;
        assert_eq!(serde_json::to_value(&game)?, before);
        Ok(())
    }

    #[test]
    fn integrity_checked_decode_rejects_a_missing_current_level() {
        let scratch = format12::Scratch::new("missing-current-load");
        let store = scratch.store();
        let game = format12::game(vec![format12::level("gvillage", None, serde_json::Value::Null)]);
        store.write(Slot::Quick, &game).unwrap();
        let path = scratch.file(Slot::Quick);
        let mut envelope: Envelope = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        envelope.payload["current"] = "missing-current-fixture".into();
        envelope.checksum = format!("{:x}", Sha256::digest(serde_json::to_vec(&envelope.payload).unwrap()));
        fs::write(&path, serde_json::to_vec(&envelope).unwrap()).unwrap();
        let error = store.read(Slot::Quick).err().expect("invalid save must be refused");
        assert!(format!("{error:#}").contains("Saved current level is missing"));
    }
    #[test]
    fn throttled_capture_for_save_persists_the_latest_decodable_menu_thumbnail() {
        let scratch = format12::Scratch::new("throttled-preview");
        let store = scratch.store();
        let game = format12::game(vec![format12::level("gvillage", None, serde_json::Value::Null)]);
        let mut throttle = crate::frame_profile::PreviewThrottle::default();
        let mut preview = None;
        for frame in 0..38 {
            throttle.advance_frame();
            let required = frame == 37; // save/menu between periodic captures
            if throttle.capture_requested(crate::frame_profile::Mode::Full, true, required) {
                preview = Some(crate::save_preview::Preview::fixture(if required { macroquad::prelude::Color::new(1., 0., 0., 1.) } else { macroquad::prelude::Color::new(0., 0., 1., 1.) }));
            }
            if required {
                store.write_with_preview(Slot::Quick, &game, preview.as_ref()).unwrap();
                store.write_with_preview(Slot::One, &game, preview.as_ref()).unwrap();
                store.write_finale_checkpoint_with_preview(&game, preview.as_ref()).unwrap();
            }
        }
        assert!(store.finale_store().read(Slot::Auto).unwrap().preview.is_some());
        for slot in [Slot::Quick, Slot::One, Slot::Auto] {
            let loaded = store.read(slot).unwrap();
            let menu_image = loaded.preview.unwrap().image().unwrap();
            assert_eq!(menu_image.dimensions(), (320, 240));
            assert!(menu_image.get_pixel(160, 120)[0] > 240);
            assert!(menu_image.get_pixel(160, 120)[2] < 10);
        }
    }
    #[test]
    fn bench_auto_reads_only_the_reference_without_modifying_it_or_falling_back() {
        let scratch = format12::Scratch::new("bench-auto");
        let store = scratch.store();
        assert!(store.read_bench_auto().is_err());
        let game = format12::game(vec![format12::level("gvillage", None, serde_json::Value::Null)]);
        store.write(Slot::Auto, &game).unwrap();
        let path = scratch.file(Slot::Auto);
        let reference = fs::read(&path).unwrap();
        let loaded = store.read_bench_auto().unwrap();
        assert_eq!(loaded.game.current, "gvillage$first");
        assert!(!loaded.backup);
        assert_eq!(fs::read(&path).unwrap(), reference);
        fs::write(store.path(Slot::Auto, true), &reference).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(store.read_bench_auto().is_err());
        assert!(store.read(Slot::Auto).unwrap().backup);
        fs::write(&path, b"invalid json").unwrap();
        assert!(store.read_bench_auto().is_err());
        assert!(store.read(Slot::Auto).unwrap().backup);
        assert_eq!(fs::read(&path).unwrap(), b"invalid json");
    }
    #[test]
    fn bench_startup_reuses_a_validated_scene_and_loads_when_the_auto_save_is_absent() {
        assert_eq!(bench_scene(false), BenchScene::LoadFresh);
        let scratch = format12::Scratch::new("bench-scene");
        let store = scratch.store();
        assert!(store.read_bench_auto().is_err());
        assert_eq!(
            bench_scene(store.read_bench_auto().is_ok()),
            BenchScene::LoadFresh
        );
        let game = format12::game(vec![format12::level("gvillage", None, serde_json::Value::Null)]);
        store.write(Slot::Auto, &game).unwrap();
        assert!(store.read_bench_auto().is_ok());
        assert_eq!(
            bench_scene(store.read_bench_auto().is_ok()),
            BenchScene::ReuseValidated
        );
    }
    fn village() -> Game {
        format12::game(vec![format12::level("gvillage", None, serde_json::Value::Null)])
    }
    fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), fs::read(&p).unwrap()))
            .collect()
    }
    /// Every slot of every page written twice, so each has a primary and a backup file.
    fn every_slot(scratch: &format12::Scratch) -> Store {
        let store = scratch.store();
        let game = village();
        for (i, slot) in Slot::ALL.into_iter().chain(Slot::extra()).enumerate() {
            for round in 0..2 {
                let _at = Pinned::new(1_000 + 10 * i as u64 + round);
                store.write(slot, &game).unwrap();
            }
        }
        store
    }
    #[test]
    fn save_pages_extend_slot_names_and_keep_the_first_page() {
        for index in 0..6 {
            assert_eq!(Slot::on_page(0, index), Slot::ALL[index]);
        }
        assert_eq!(Slot::LAST, 28);
        let all: Vec<Slot> = (0..Slot::PAGES).flat_map(|p| (0..6).map(move |i| Slot::on_page(p, i))).collect();
        assert_eq!(all.len(), 30);
        let names: std::collections::BTreeSet<String> = all.iter().map(|s| s.name().into_owned()).collect();
        assert_eq!(names.len(), 30, "every page slot has its own file");
        assert_eq!(Slot::on_page(1, 0).name(), "slot5");
        assert_eq!(Slot::on_page(Slot::PAGES - 1, 5).name(), "slot28");
        assert_eq!(Slot::on_page(1, 3).title(), "Slot 8");
        assert_eq!(Slot::extra().count(), 24);
        let store = Store::new(PathBuf::from("test-saves"), "fixture".into());
        for slot in all {
            assert_eq!(store.path(slot, false).parent(), Some(Path::new("test-saves")));
            assert_ne!(store.path(slot, false), store.path(slot, true));
        }
        assert!(std::panic::catch_unwind(|| Slot::on_page(Slot::PAGES, 0)).is_err());
        assert!(std::panic::catch_unwind(|| Slot::on_page(0, 6)).is_err());
    }
    #[test]
    fn extra_slots_use_the_unchanged_save_format() {
        let scratch = format12::Scratch::new("extra-slot-format");
        let store = scratch.store();
        let game = village();
        let _at = Pinned::new(4_242);
        store.write(Slot::One, &game).unwrap();
        store.write(Slot::Extra(9), &game).unwrap();
        assert_eq!(fs::read(scratch.file(Slot::One)).unwrap(), fs::read(scratch.file(Slot::Extra(9))).unwrap());
        assert_eq!(store.read(Slot::Extra(9)).unwrap().saved_at, 4_242);
    }
    #[test]
    fn delete_removes_only_the_selected_slot_and_its_backup() {
        let scratch = format12::Scratch::new("delete-selected");
        let store = every_slot(&scratch);
        let before = files(&scratch.0);
        assert_eq!(before.len(), 60);
        for slot in [Slot::Extra(6), Slot::Quick, Slot::Two] {
            store.delete(slot).unwrap();
            assert!(!store.exists(slot) && store.read(slot).is_err());
        }
        let after = files(&scratch.0);
        let gone: Vec<&String> = before.keys().filter(|k| !after.contains_key(*k)).collect();
        assert_eq!(gone, ["quick.json", "quick.previous.json", "slot2.json", "slot2.previous.json",
                          "slot6.json", "slot6.previous.json"]);
        for (name, bytes) in &after {
            assert_eq!(&before[name], bytes, "{name} changed");
        }
        // Deleting an already empty slot changes nothing.
        store.delete(Slot::Extra(6)).unwrap();
        assert_eq!(files(&scratch.0), after);
    }
    #[test]
    fn the_automatic_save_is_never_deleted() {
        let scratch = format12::Scratch::new("delete-auto");
        let store = every_slot(&scratch);
        let before = files(&scratch.0);
        assert!(!Slot::Auto.deletable());
        assert!(store.delete(Slot::Auto).is_err());
        assert_eq!(files(&scratch.0), before);
    }
    #[test]
    fn a_crash_between_the_two_unlinks_shows_the_same_save() {
        let scratch = format12::Scratch::new("delete-crash");
        let store = every_slot(&scratch);
        // Usable primary: the backup (older save) goes first.
        let shown = store.read(Slot::Three).unwrap();
        assert!(!shown.backup);
        let [first, last] = store.delete_order(Slot::Three, read_limited_file).unwrap();
        assert_eq!((first.clone(), last.clone()), (store.path(Slot::Three, true), store.path(Slot::Three, false)));
        fs::remove_file(&first).unwrap();
        let mid = store.read(Slot::Three).unwrap();
        assert_eq!((mid.saved_at, mid.backup), (shown.saved_at, false));
        // Damaged primary, the screen shows the backup: the primary goes first.
        fs::write(store.path(Slot::Extra(11), false), b"{damaged").unwrap();
        let shown = store.read(Slot::Extra(11)).unwrap();
        assert!(shown.backup);
        let [first, _] = store.delete_order(Slot::Extra(11), read_limited_file).unwrap();
        assert_eq!(first, store.path(Slot::Extra(11), false));
        fs::remove_file(&first).unwrap();
        let mid = store.read(Slot::Extra(11)).unwrap();
        assert_eq!((mid.saved_at, mid.backup), (shown.saved_at, true));
    }
    #[test]
    fn a_failed_primary_read_keeps_both_files() {
        let scratch = format12::Scratch::new("delete-read-failure");
        let store = scratch.store();
        for at in [7_000, 8_000] {
            let _at = Pinned::new(at);
            store.write(Slot::One, &village()).unwrap();
        }
        let before = files(&scratch.0);
        assert_eq!(before.len(), 2);
        let err = store.delete_with(Slot::One, |_| {
            Err(std::io::Error::from_raw_os_error(19).into())
        }).unwrap_err();
        assert!(format!("{err:#}").contains("Could not read"));
        assert_eq!(err.downcast_ref::<std::io::Error>().unwrap().raw_os_error(), Some(19));
        assert_eq!(files(&scratch.0), before);
        assert_eq!(store.read(Slot::One).unwrap().saved_at, 8_000);
    }
    #[test]
    fn an_oversized_primary_is_not_usable_and_is_deleted_first() {
        let scratch = format12::Scratch::new("delete-oversized");
        let store = scratch.store();
        for at in [7_000, 8_000] {
            let _at = Pinned::new(at);
            store.write(Slot::One, &village()).unwrap();
        }
        // Over the limit the slot loads from its backup, so the primary goes first.
        fs::write(store.path(Slot::One, false), vec![b'x'; LIMIT as usize + 1]).unwrap();
        let shown = store.read(Slot::One).unwrap();
        assert!(shown.backup);
        assert_eq!(shown.saved_at, 7_000);
        let [first, last] = store.delete_order(Slot::One, read_limited_file).unwrap();
        assert_eq!((first, last), (store.path(Slot::One, false), store.path(Slot::One, true)));
        store.delete(Slot::One).unwrap();
        assert!(!store.exists(Slot::One));
        assert!(store.read(Slot::One).is_err());
        assert!(files(&scratch.0).is_empty());
    }
    #[test]
    fn an_enodev_primary_read_still_refuses_the_delete() {
        let scratch = format12::Scratch::new("delete-enodev");
        let store = scratch.store();
        for at in [7_000, 8_000] {
            let _at = Pinned::new(at);
            store.write(Slot::One, &village()).unwrap();
        }
        let before = files(&scratch.0);
        let err = store
            .delete_order(Slot::One, |_| {
                Err(std::io::Error::from_raw_os_error(19).into())
            })
            .unwrap_err();
        assert!(format!("{err:#}").contains("Could not read"));
        assert_eq!(err.downcast_ref::<std::io::Error>().unwrap().raw_os_error(), Some(19));
        assert_eq!(files(&scratch.0), before);
        // With the fault cleared the same slot deletes normally.
        store.delete(Slot::One).unwrap();
        assert!(files(&scratch.0).is_empty());
    }
    #[test]
    fn a_failed_unlink_leaves_the_slot_as_it_was() {
        let scratch = format12::Scratch::new("delete-failure");
        let store = scratch.store();
        let _at = Pinned::new(7_000);
        store.write(Slot::One, &village()).unwrap();
        // A directory where the backup file goes cannot be removed as a file.
        fs::create_dir_all(store.path(Slot::One, true).join("held")).unwrap();
        let before = fs::read(scratch.file(Slot::One)).unwrap();
        assert!(store.delete(Slot::One).is_err());
        assert_eq!(fs::read(scratch.file(Slot::One)).unwrap(), before);
        assert_eq!(store.read(Slot::One).unwrap().saved_at, 7_000);
    }
    #[test]
    fn a_replay_store_deletes_nothing() {
        let scratch = format12::Scratch::new("delete-discard");
        let before = {
            every_slot(&scratch);
            files(&scratch.0)
        };
        let store = scratch.store();
        assert!(store.accepts_writes());
        let store = store.discarding_writes();
        assert!(!store.accepts_writes());
        store.delete(Slot::Four).unwrap();
        assert_eq!(files(&scratch.0), before);
    }
    #[test]
    fn continue_reads_later_pages_only_with_the_key() {
        let scratch = format12::Scratch::new("pages-continue");
        let store = scratch.store();
        let game = village();
        {
            let _at = Pinned::new(1_000);
            store.write(Slot::One, &game).unwrap();
        }
        {
            let _at = Pinned::new(2_000);
            store.write(Slot::Extra(17), &game).unwrap();
        }
        assert_eq!(store.latest_with(false).unwrap().0, Slot::One);
        assert_eq!(store.latest().unwrap().0, Slot::One, "the key is off by default");
        assert_eq!(store.latest_with(true).unwrap().0, Slot::Extra(17));
    }
    #[test]
    fn manual_slots_have_separate_files_and_cannot_escape_save_directory() {
        let store = Store::new(PathBuf::from("test-saves"), "fixture".into());
        let paths = Slot::ALL.map(|slot| store.path(slot, false));
        assert_eq!(
            paths.iter().collect::<std::collections::HashSet<_>>().len(),
            6
        );
        for slot in Slot::ALL {
            assert_eq!(Slot::parse(&slot.name()).unwrap(), slot);
            assert_eq!(
                store.path(slot, false).parent(),
                Some(Path::new("test-saves"))
            );
            assert_ne!(store.path(slot, false), store.path(slot, true));
        }
        for invalid in ["slot0", "slot5", "../quick", "C:\\save"] {
            assert!(Slot::parse(invalid).is_err());
        }
    }
    #[test]
    fn campaign_cache_unifies_first_entrances_without_overwriting_return_visits() {
        for (map, first, returning) in [
            ("skool1", "skool1_start1", "skool1_start2"),
            ("fortress1", "fortress1_start1", "fortress1_start2"),
            ("wforest", "wforest_start1", "wforest_start2"),
        ] {
            assert_eq!(visit_key(map, None), visit_key(map, Some(first)));
            assert_ne!(visit_key(map, None), visit_key(map, Some(returning)));
        }
        assert_ne!(visit_key("skool1", None), visit_key("skool2", None));
    }
    fn finish(pending: &mut Option<PendingCheckpoint>) -> Result<()> {
        PendingCheckpoint::finish(pending, true, &mut [], &mut Default::default()).unwrap()
    }

    // Pause an active pair immediately before auto, after the finale write committed.
    pub(crate) fn gated_writer(store: Store) -> (CheckpointWriter, Receiver<()>, SyncSender<()>) {
        use std::time::Duration;
        let (entered, active) = mpsc::sync_channel(1);
        let (release, proceed) = mpsc::sync_channel(1);
        let writer = CheckpointWriter::spawn(move |job, preview| {
            store.write_checkpoint_pair(|destination, index| {
                if index == 1 {
                    entered.send(())?;
                    proceed.recv_timeout(Duration::from_secs(5))?;
                }
                destination.write_with_preview_saved_at(
                    Slot::Auto, &job.game, preview, SavedAt::At(job.saved_at[index]),
                    SaveWriter::Background,
                )
            })
        }).unwrap();
        (writer, active, release)
    }

    struct Request(bool);
    impl crate::level::LevelController for Request {
        fn id(&self) -> &'static str { "checkpoint-fixture" }
        fn checkpoint_requested(&self) -> bool { self.0 }
        fn checkpoint_written(&mut self) { self.0 = false; }
        fn snapshot(&self) -> serde_json::Value { serde_json::json!({ "checkpoint": self.0 }) }
        fn checkpoint_failed(&mut self) { self.0 = true; }
        fn as_any(&self) -> &dyn std::any::Any { self }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
    }

    pub(crate) fn requesting_interactions() -> Interactions {
        let mut interactions = Interactions::empty();
        interactions.levels.push(crate::level::Slot {
            reg: crate::levels::LEVELS[0],
            ctl: Box::new(Request(true)),
        });
        interactions
    }

    fn submit_game(
        writer: &CheckpointWriter,
        game: Game,
        readback: Option<Readback>,
    ) -> PendingCheckpoint {
        writer.submit(game.clone(), readback, &mut Interactions::empty(), |_| game).unwrap()
    }

    fn snapshot_game(mut game: Game, interactions: &Interactions) -> Game {
        game.campaign.levels.get_mut(&game.current).unwrap().interactions = interactions.snapshot();
        game
    }

    #[test]
    fn foreground_and_background_use_distinct_temporary_files() {
        let store = Store::new(PathBuf::from("test-saves"), String::new());
        for destination in [&store, &store.finale_store()] {
            for backup in [false, true] {
                let path = destination.path(Slot::Auto, backup);
                let foreground = SaveWriter::Foreground.temp_path(&path);
                let background = SaveWriter::Background.temp_path(&path);
                assert_ne!(foreground, background);
                assert_eq!(foreground.parent(), path.parent());
                assert_eq!(background.parent(), path.parent());
            }
        }
    }

    #[test]
    fn finale_checkpoint_background_writes_identical_bytes_to_the_frame_path() {
        let _pin = Pinned::new(1_795_031_414_000);
        let plain = format12::Scratch::new("checkpoint-frame");
        let background = format12::Scratch::new("checkpoint-background");
        let game = jlair2_game();
        let preview = crate::save_preview::Preview::fixture(RED);
        plain.store().write_finale_checkpoint_with_preview(&game, Some(&preview)).unwrap();
        let writer = CheckpointWriter::start(&background.store()).unwrap();
        let mut pending = Some(submit_game(&writer, game, Some(Readback::fixture(RED))));
        finish(&mut pending).unwrap();
        assert_eq!(fs::read(finale_file(&plain.0)).unwrap(), fs::read(finale_file(&background.0)).unwrap());
        assert_eq!(fs::read(plain.file(Slot::Auto)).unwrap(), fs::read(background.file(Slot::Auto)).unwrap());
        assert!(background.store().read(Slot::Auto).unwrap().preview.is_some());
    }

    /// A non-square, non-uniform readback: a wrong or doubled flip, a lost orientation or a
    /// different resize on the worker changes the JPEG bytes, and a readback the encoder rejects
    /// still writes the save without a preview, as the frame path does.
    fn oriented_readback(flip: bool, valid: bool) -> Readback {
        let (width, height) = (33u16, 17u16);
        let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(if y < 6 { &[255, 0, 0, 255] }
                    else if x < 11 { &[0, 0, 255, 255] } else { &[0, 255, 0, 255] });
            }
        }
        if !valid { bytes.truncate(10); }
        Readback::from_parts(macroquad::prelude::Image { width, height, bytes }, flip)
    }

    #[test]
    fn finale_checkpoint_background_preview_matches_the_frame_encode_for_an_oriented_readback() {
        let _pin = Pinned::new(1_795_031_416_000);
        let mut encoded = Vec::new();
        for (flip, valid) in [(true, true), (false, true), (true, false)] {
            let plain = format12::Scratch::new(&format!("checkpoint-oriented-frame-{flip}-{valid}"));
            let background = format12::Scratch::new(&format!("checkpoint-oriented-background-{flip}-{valid}"));
            let game = jlair2_game();
            let preview = oriented_readback(flip, valid).encode();
            assert_eq!(preview.is_some(), valid, "the encoder rejects only the truncated readback");
            plain.store().write_finale_checkpoint_with_preview(&game, preview.as_ref()).unwrap();
            let writer = CheckpointWriter::start(&background.store()).unwrap();
            let mut pending = Some(submit_game(&writer, game, Some(oriented_readback(flip, valid))));
            finish(&mut pending).unwrap();
            assert_eq!(fs::read(finale_file(&plain.0)).unwrap(), fs::read(finale_file(&background.0)).unwrap(),
                       "finale store, flip {flip}, valid {valid}");
            assert_eq!(fs::read(plain.file(Slot::Auto)).unwrap(), fs::read(background.file(Slot::Auto)).unwrap(),
                       "auto store, flip {flip}, valid {valid}");
            assert_eq!(background.store().read(Slot::Auto).unwrap().preview.is_some(), valid);
            encoded.push(preview.map(|p| serde_json::to_value(p).unwrap()));
        }
        assert_ne!(encoded[0], encoded[1], "the fixture is orientation-sensitive");
    }

    /// `save_preview_gpu_thumb`: the deferred submission consumes the request and takes the
    /// retry snapshot at submission, as the immediate one does. The writer waits for the
    /// pixels and then writes the same bytes as the frame path with the same thumbnail.
    #[test]
    fn deferred_thumbnail_checkpoint_matches_the_frame_path_and_consumes_flags_at_submission() {
        use std::time::Duration;
        let _pin = Pinned::new(1_795_031_417_000);
        let plain = format12::Scratch::new("checkpoint-thumb-frame");
        let background = format12::Scratch::new("checkpoint-thumb-background");
        let game = jlair2_game();
        let thumb = || {
            let (width, height) = (320u16, 181u16);
            let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
            for y in 0..height { for x in 0..width {
                bytes.extend_from_slice(if y < 60 { &[255, 0, 0, 255] } else if x < 100 { &[0, 0, 255, 255] } else { &[0, 255, 0, 255] });
            } }
            Readback::thumbnail_from_parts(macroquad::prelude::Image { width, height, bytes })
        };
        plain.store().write_finale_checkpoint_with_preview(&game, thumb().encode().as_ref()).unwrap();
        let writer = CheckpointWriter::start(&background.store()).unwrap();
        let mut interactions = requesting_interactions();
        let (pixels, receiver) = mpsc::sync_channel(1);
        let snapshot_game = game.clone();
        let mut pending = Some(writer.submit_timed_deferred(game.clone(), receiver, &mut interactions,
            |_| snapshot_game, &mut CheckpointSubmitTiming::default()).unwrap());
        assert!(!interactions.levels[0].ctl.checkpoint_requested(), "flags cleared at submission, as before");
        // The writer holds the job until the pixels arrive.
        std::thread::sleep(Duration::from_millis(50));
        assert!(PendingCheckpoint::finish(&mut pending, false, &mut interactions.levels, &mut Default::default()).is_none());
        pixels.send(Some(thumb())).unwrap();
        finish(&mut pending).unwrap();
        assert_eq!(fs::read(finale_file(&plain.0)).unwrap(), fs::read(finale_file(&background.0)).unwrap());
        assert_eq!(fs::read(plain.file(Slot::Auto)).unwrap(), fs::read(background.file(Slot::Auto)).unwrap());
        assert_eq!(background.store().read(Slot::Auto).unwrap().preview.unwrap().image().unwrap().dimensions(), (320, 181));
    }

    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    #[test]
    fn diagnostic_poll_returns_while_the_viewer_still_owns_thumbnail_pixels() {
        use std::{thread, time::Duration};
        let background = format12::Scratch::new("checkpoint-thumb-probe");
        let store = background.store();
        let mut writer = CheckpointWriter::start(&store).unwrap();
        writer.test_config = Some((1, false));
        let game = jlair2_game();
        let (pixels, receiver) = mpsc::sync_channel(1);
        let mut pending = Some(writer.submit_timed_deferred(game.clone(), receiver,
            &mut Interactions::empty(), |_| game, &mut CheckpointSubmitTiming::default()).unwrap());
        let (polled, result) = mpsc::sync_channel(1);
        let first = thread::scope(|scope| {
            scope.spawn(|| {
                let ready = PendingCheckpoint::finish(&mut pending, false, &mut [], &mut Default::default()).is_some();
                polled.send(ready).unwrap();
            });
            let first = result.recv_timeout(Duration::from_secs(2));
            // Unblock even a regressed implementation so the assertion, not a hung test, fails.
            pixels.send(None).unwrap();
            first
        });
        assert_eq!(first, Ok(false), "a poll must return before we send the pixels");
        finish(&mut pending).unwrap();
        assert!(store.read(Slot::Auto).is_ok());
    }

    /// A deferral dropped unsent (early return, failed read) never blocks the writer or its join.
    #[test]
    fn a_dropped_deferred_thumbnail_writes_the_checkpoint_without_a_preview() {
        let _pin = Pinned::new(1_795_031_418_000);
        let background = format12::Scratch::new("checkpoint-thumb-dropped");
        let game = jlair2_game();
        let writer = CheckpointWriter::start(&background.store()).unwrap();
        let (pixels, receiver) = mpsc::sync_channel::<Option<Readback>>(1);
        let snapshot_game = game.clone();
        let mut pending = Some(writer.submit_timed_deferred(game, receiver, &mut Interactions::empty(),
            |_| snapshot_game, &mut CheckpointSubmitTiming::default()).unwrap());
        drop(pixels);
        finish(&mut pending).unwrap();
        assert!(background.store().read(Slot::Auto).unwrap().preview.is_none());
        drop(writer);
    }

    #[test]
    fn an_ordinary_auto_save_is_unchanged_with_the_background_writer_installed() {
        let _pin = Pinned::new(1_795_031_415_000);
        let plain = format12::Scratch::new("checkpoint-ordinary-plain");
        let background = format12::Scratch::new("checkpoint-ordinary-background");
        let game = jlair2_game();
        let store = background.store();
        let _writer = CheckpointWriter::start(&store).unwrap();
        plain.store().write(Slot::Auto, &game).unwrap();
        store.write(Slot::Auto, &game).unwrap();
        assert_eq!(fs::read(plain.file(Slot::Auto)).unwrap(), fs::read(background.file(Slot::Auto)).unwrap());
    }

    #[test]
    fn slow_checkpoint_matches_foreground_state_each_frame_and_defers_retry_until_committed() {
        use std::time::Duration;
        let plain = format12::Scratch::new("checkpoint-state-frame");
        let background = format12::Scratch::new("checkpoint-state-background");
        let (writer, active, release) = gated_writer(background.store());
        let mut foreground = requesting_interactions();
        let mut interactions = requesting_interactions();
        let initial = jlair2_game();
        let mut frame = initial.clone();
        let state = |live: &Interactions, game: &Game| {
            serde_json::to_value(snapshot_game(game.clone(), live)).unwrap()
        };
        assert_eq!(state(&foreground, &frame), state(&interactions, &frame));

        frame.view.yaw = 1.25;
        plain.store().write_finale_checkpoint(&snapshot_game(frame.clone(), &foreground)).unwrap();
        foreground.checkpoint_written();
        let expected_retry = state(&foreground, &frame);

        let mut retry = crate::recovery::RetryPoint::default();
        retry.remember(initial.clone());
        let mut pending = Some(writer.submit(
            snapshot_game(frame.clone(), &interactions), None, &mut interactions,
            |live| snapshot_game(frame.clone(), live),
        ).unwrap());
        active.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(finale_file(&background.0).is_file());
        assert!(!background.file(Slot::Auto).exists());
        for yaw in [1.25, 1.3, 1.4] {
            frame.view.yaw = yaw;
            assert!(PendingCheckpoint::finish(
                &mut pending, false, &mut interactions.levels, &mut retry,
            ).is_none());
            assert_eq!(state(&foreground, &frame), state(&interactions, &frame));
            assert_eq!(retry.game_for(&initial.current).unwrap().view.yaw, 0.);
        }

        release.send(()).unwrap();
        PendingCheckpoint::finish(&mut pending, true, &mut interactions.levels, &mut retry)
            .unwrap().unwrap();
        assert_eq!(state(&foreground, &frame), state(&interactions, &frame));
        assert_eq!(serde_json::to_value(retry.game_for(&initial.current).unwrap()).unwrap(), expected_retry);
        assert!(background.file(Slot::Auto).is_file());
        assert!(pending.is_none());
    }

    #[test]
    fn a_request_raised_during_a_pending_checkpoint_is_written_after_it() {
        use std::time::Duration;
        let scratch = format12::Scratch::new("checkpoint-live-second-request");
        let store = scratch.store();
        let (writer, active, release) = gated_writer(scratch.store());
        let mut interactions = requesting_interactions();
        let mut retry = crate::recovery::RetryPoint::default();
        let mut frame = jlair2_game();
        let mut pending = Some(writer.submit(
            snapshot_game(frame.clone(), &interactions), None, &mut interactions,
            |live| snapshot_game(frame.clone(), live),
        ).unwrap());
        active.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!interactions.levels[0].ctl.checkpoint_requested());
        interactions.levels[0].ctl.as_any_mut().downcast_mut::<Request>().unwrap().0 = true;
        frame.view.yaw = 1.25;
        release.send(()).unwrap();
        PendingCheckpoint::finish(&mut pending, true, &mut interactions.levels, &mut retry)
            .unwrap().unwrap();
        assert!(interactions.levels[0].ctl.checkpoint_requested());
        assert_eq!(retry.game_for(&frame.current).unwrap().view.yaw, 0.);

        pending = Some(writer.submit(
            snapshot_game(frame.clone(), &interactions), None, &mut interactions,
            |live| snapshot_game(frame.clone(), live),
        ).unwrap());
        active.recv_timeout(Duration::from_secs(5)).unwrap();
        release.send(()).unwrap();
        PendingCheckpoint::finish(&mut pending, true, &mut interactions.levels, &mut retry)
            .unwrap().unwrap();
        assert!(!interactions.levels[0].ctl.checkpoint_requested());
        assert_eq!(retry.game_for(&frame.current).unwrap().view.yaw, frame.view.yaw);
        for destination in [&store, &store.finale_store()] {
            assert_eq!(destination.read(Slot::Auto).unwrap().game.view.yaw, frame.view.yaw);
            let backup = fs::read(destination.path(Slot::Auto, true)).unwrap();
            assert_eq!(destination.decode(&backup).unwrap().game.view.yaw, 0.);
        }
    }

    #[test]
    fn finale_failure_reraises_only_its_request_and_leaves_auto_and_backup_untouched() {
        let scratch = format12::Scratch::new("checkpoint-failure");
        let store = scratch.store();
        let game = jlair2_game();
        store.write(Slot::Auto, &game).unwrap();
        let primary = fs::read(scratch.file(Slot::Auto)).unwrap();
        let backup = scratch.0.join("auto.previous.json");
        fs::write(&backup, b"previous").unwrap();
        fs::write(store.finale_store().directory, b"blocks creation of the directory").unwrap();
        let writer = CheckpointWriter::start(&store).unwrap();
        let mut retry = crate::recovery::RetryPoint::default();
        retry.remember(game.clone());
        let mut next = game.clone();
        next.view.yaw = 1.;
        let mut interactions = requesting_interactions();
        interactions.levels.push(crate::level::Slot {
            reg: crate::levels::LEVELS[1],
            ctl: Box::new(Request(false)),
        });
        let mut pending = Some(writer.submit(next.clone(), None, &mut interactions, |_| next).unwrap());
        assert!(interactions.levels.iter().all(|slot| !slot.ctl.checkpoint_requested()));
        let error = PendingCheckpoint::finish(&mut pending, true, &mut interactions.levels, &mut retry)
            .unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("Cannot create save folder"));
        assert!(interactions.levels[0].ctl.checkpoint_requested());
        assert!(!interactions.levels[1].ctl.checkpoint_requested());
        assert_eq!(retry.game_for(&game.current).unwrap().view.yaw, 0.);
        assert_eq!(fs::read(scratch.file(Slot::Auto)).unwrap(), primary);
        assert_eq!(fs::read(backup).unwrap(), b"previous");
    }

    #[test]
    fn second_request_waits_and_preserves_both_stores_backup_order() {
        use std::time::Duration;
        let scratch = format12::Scratch::new("checkpoint-order");
        let store = scratch.store();
        let (writer, active, release) = gated_writer(scratch.store());
        let one = jlair2_game();
        let mut two = one.clone();
        two.stats.damage(5.);
        let mut first = Some(submit_game(&writer, one.clone(), None));
        active.recv_timeout(Duration::from_secs(5)).unwrap();
        thread::scope(|scope| {
            let (starting, started) = mpsc::sync_channel(1);
            let (submitted, pending) = mpsc::sync_channel(1);
            let expected = two.stats.sanity();
            scope.spawn(move || {
                starting.send(()).unwrap();
                let second = submit_game(&writer, two, None);
                submitted.send(second).ok();
            });
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(pending.recv_timeout(Duration::from_millis(30)).is_err());
            release.send(()).unwrap();
            let mut second = Some(pending.recv_timeout(Duration::from_secs(5)).unwrap());
            active.recv_timeout(Duration::from_secs(5)).unwrap();
            finish(&mut first).unwrap();
            assert_eq!(store.read(Slot::Auto).unwrap().game.stats.sanity(), one.stats.sanity());
            release.send(()).unwrap();
            finish(&mut second).unwrap();
            for destination in [&store, &store.finale_store()] {
                assert_eq!(destination.read(Slot::Auto).unwrap().game.stats.sanity(), expected);
                let backup = fs::read(destination.path(Slot::Auto, true)).unwrap();
                assert_eq!(destination.decode(&backup).unwrap().game.stats.sanity(), one.stats.sanity());
            }
        });
    }

    #[test]
    fn exit_flushes_an_active_checkpoint_before_quitting() {
        use std::time::Duration;
        let scratch = format12::Scratch::new("checkpoint-flush");
        let (writer, active, release) = gated_writer(scratch.store());
        let game = jlair2_game();
        let mut pending = Some(submit_game(&writer, game, None));
        active.recv_timeout(Duration::from_secs(5)).unwrap();
        let (starting, started) = mpsc::sync_channel(1);
        let (result, exited) = mpsc::sync_channel(1);
        let exit = thread::spawn(move || {
            starting.send(()).unwrap();
            let completion = finish(&mut pending);
            drop(writer);
            result.send(completion).unwrap();
        });
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(exited.recv_timeout(Duration::from_millis(30)).is_err());
        release.send(()).unwrap();
        exited.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        exit.join().unwrap();
        assert!(finale_file(&scratch.0).is_file());
        assert!(scratch.file(Slot::Auto).is_file());
    }

    #[test]
    fn the_discarding_store_still_writes_nothing_in_both_arms() {
        let scratch = format12::Scratch::new("checkpoint-discard");
        let game = jlair2_game();
        let store = scratch.store().discarding_writes();
        store.write_finale_checkpoint_with_preview(&game, None).unwrap();
        let writer = CheckpointWriter::start(&store).unwrap();
        let mut pending = Some(submit_game(&writer, game, None));
        finish(&mut pending).unwrap();
        assert!(!scratch.file(Slot::Auto).exists());
        assert!(!finale_file(&scratch.0).exists());
    }

    #[cfg(not(target_os = "vita"))]
    #[test]
    fn replay_write_opt_in_requires_one_and_a_fresh_explicit_directory() {
        use std::ffi::OsStr;
        let scratch = format12::Scratch::new("checkpoint-replay-writes");
        let player = scratch.0.join("default-saves");
        let isolated = scratch.0.join("isolated");
        for value in [None, Some(OsStr::new("0")), Some(OsStr::new("true")), Some(OsStr::new(""))] {
            assert!(isolated_replay_directory(value, Some(&isolated), &player).is_none());
        }
        let enabled = Some(OsStr::new("1"));
        assert!(isolated_replay_directory(enabled, None, &player).is_none());
        assert!(isolated_replay_directory(enabled, Some(&player), &player).is_none());
        let case_alias = scratch.0.join("DEFAULT-SAVES");
        assert!(isolated_replay_directory(enabled, Some(&case_alias), &player).is_none());
        assert!(!player.exists());
        #[cfg(unix)]
        {
            let alias = scratch.0.join("alias");
            std::os::unix::fs::symlink(&scratch.0, &alias).unwrap();
            assert!(isolated_replay_directory(enabled, Some(&alias.join("default-saves")), &player).is_none());
            let link = scratch.0.join("link");
            std::os::unix::fs::symlink(&player, &link).unwrap();
            assert!(isolated_replay_directory(enabled, Some(&link), &player).is_none());
        }
        assert_eq!(
            isolated_replay_directory(enabled, Some(&isolated), &player),
            Some(scratch.0.canonicalize().unwrap().join("isolated")),
        );
        assert!(isolated_replay_directory(enabled, Some(&isolated), &player).is_none());
    }
}

/// Serialize the real format-12 save types/checksum with a fixed test timestamp.
/// This keeps simulation equivalence tests independent of wall or frame time.
#[cfg(test)]
pub(crate) fn simulation_save_bytes(player: &Player, village: crate::village::Snapshot) -> Vec<u8> {
    let mut level = format12::level("gvillage", None, serde_json::Value::Null);
    let mut interactions = serde_json::to_value(&level.interactions).unwrap();
    interactions["village"] = serde_json::to_value(village).unwrap();
    level.interactions = serde_json::from_value(interactions).unwrap();
    let mut game = format12::game(vec![level]);
    game.player = player.clone();
    game.view.position = player.eye();
    game.validate().unwrap();
    let payload = serde_json::to_value(&game).unwrap();
    validate_json(&payload).unwrap();
    require_format_for_levels(VERSION, &payload).unwrap();
    let checksum = format!("{:x}", Sha256::digest(serde_json::to_vec(&payload).unwrap()));
    serde_json::to_vec(&Envelope {
        format: "looking-glass-save".into(), version: VERSION,
        game_data: "synthetic-game-data".into(), saved_at: 0,
        checksum, payload, preview: serde_json::Value::Null,
    }).unwrap()


}

#[cfg(all(test,feature="native_timing"))]
mod native_isolation_tests {
    use super::*;
    #[cfg(feature="native_timing")]
    #[test]
    fn actual_failed_save_attempt_is_visible_to_native_isolation_guard() {
        crate::native_timing::operations::enable();
        let mut game=format12::game(vec![format12::level("gvillage",None,serde_json::Value::Null)]);
        game.current="missing-visit".into();
        let before=crate::native_timing::operations::snapshot().0;
        let store=Store::new(PathBuf::from("unused-invalid-save-must-not-be-created"),"fixture".into());
        assert!(store.write(Slot::Auto,&game).is_err());
        assert_eq!(crate::native_timing::operations::snapshot().0,before+1);
        assert!(!store.directory.exists());
    }
}

#[cfg(all(test, feature = "sim_maps_probe", not(target_os = "vita")))]
mod writer_test_gate_tests {
    use super::*;

    #[test]
    fn writer_test_gate_holds_for_configured_polls_and_releases_on_barrier() {
        let gate = WriterTestGate::new(3, false);
        assert!(!gate.poll_or_release(false));
        assert!(!gate.poll_or_release(false));
        assert!(gate.poll_or_release(false));
        gate.wait_for_release();

        let barrier_gate = WriterTestGate::new(5, true);
        assert!(!barrier_gate.poll_or_release(false));
        assert!(barrier_gate.poll_or_release(true));
        barrier_gate.wait_for_release();
    }
}
