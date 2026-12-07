//! Selected dialogue beats read from the user's archives. Never executes game scripts.
use crate::{assets::{Assets, LegacyTextEncoding}, audio::step::VoiceRequest, bsp::Bsp};
use crate::preferences::SubtitleFont;
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Cursor;

pub mod registry;
pub mod speakers;
pub use registry::BeatSpec;

pub fn supports(map: &str, event: &str) -> bool {
    registry::for_map(map).iter().any(|b| b.event == event)
}
fn voice_path(path: &str) -> bool {
    path.starts_with("sound/character/")
        && path.ends_with(".wav")
        && !path.contains("..")
        && path.len() < 256
}

// Windows-1250 bytes 0x80..=0xff in order. Preserve the five undefined bytes
// as C1 controls, as in the web-compatible Windows code pages.
pub(crate) const WINDOWS_1250_HIGH: [char; 128] = [
    '€', '\u{0081}', '‚', '\u{0083}', '„', '…', '†', '‡',
    '\u{0088}', '‰', 'Š', '‹', 'Ś', 'Ť', 'Ž', 'Ź',
    '\u{0090}', '‘', '’', '“', '”', '•', '–', '—',
    '\u{0098}', '™', 'š', '›', 'ś', 'ť', 'ž', 'ź',
    '\u{00a0}', 'ˇ', '˘', 'Ł', '¤', 'Ą', '¦', '§',
    '¨', '©', 'Ş', '«', '¬', '\u{00ad}', '®', 'Ż',
    '°', '±', '˛', 'ł', '´', 'µ', '¶', '·',
    '¸', 'ą', 'ş', '»', 'Ľ', '˝', 'ľ', 'ż',
    'Ŕ', 'Á', 'Â', 'Ă', 'Ä', 'Ĺ', 'Ć', 'Ç',
    'Č', 'É', 'Ę', 'Ë', 'Ě', 'Í', 'Î', 'Ď',
    'Đ', 'Ń', 'Ň', 'Ó', 'Ô', 'Ő', 'Ö', '×',
    'Ř', 'Ů', 'Ú', 'Ű', 'Ü', 'Ý', 'Ţ', 'ß',
    'ŕ', 'á', 'â', 'ă', 'ä', 'ĺ', 'ć', 'ç',
    'č', 'é', 'ę', 'ë', 'ě', 'í', 'î', 'ď',
    'đ', 'ń', 'ň', 'ó', 'ô', 'ő', 'ö', '÷',
    'ř', 'ů', 'ú', 'ű', 'ü', 'ý', 'ţ', '˙',
];

/// Prefer UTF-8 even in legacy packs. Normalize unsupported typography but
/// keep letters intact so font fallback does not alter the underlying text.
pub(crate) fn decode_localized_text(bytes: &[u8], legacy: LegacyTextEncoding) -> Cow<'_, str> {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text.trim_start_matches('\u{feff}')),
        Err(_) => match legacy {
            LegacyTextEncoding::Windows1252 => {
                encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes).0
            }
            LegacyTextEncoding::Windows1251 => {
                encoding_rs::WINDOWS_1251.decode_without_bom_handling(bytes).0
            }
            LegacyTextEncoding::Windows1250 => Cow::Owned(
                bytes.iter().map(|&byte| {
                    if byte.is_ascii() {
                        char::from(byte)
                    } else {
                        WINDOWS_1250_HIGH[(byte - 0x80) as usize]
                    }
                }).collect()
            ),
        },
    };
    fn substitute(c: char) -> Option<&'static str> {
        Some(match c {
            '‘' | '’' | '‚' => "'",
            '“' | '”' | '„' => "\"",
            '–' | '—' | '−' => "-",
            '…' => "...",
            '‹' => "<",
            '›' => ">",
            _ => return None,
        })
    }
    let Some((offset, _)) = text.char_indices().find(|&(_, c)| substitute(c).is_some()) else {
        return text;
    };
    let mut plain = String::with_capacity(text.len());
    plain.push_str(&text[..offset]);
    for c in text[offset..].chars() {
        if let Some(replacement) = substitute(c) {
            plain.push_str(replacement);
        } else {
            plain.push(c);
        }
    }
    Cow::Owned(plain)
}

/// TLK is a quoted sound path followed by one or more plain-text lines.
/// Legacy text encodings and the game's CRCRLF newlines are handled before parsing.
pub(crate) fn subtitles(bytes: &[u8], legacy: LegacyTextEncoding) -> BTreeMap<String, String> {
    let text = decode_localized_text(bytes, legacy);
    let mut out = BTreeMap::<String, String>::new();
    let mut key = None;
    for line in text.replace('\r', "\n").lines().map(str::trim) {
        if line.is_empty() || line.starts_with("//") || line == "TALK" {
            continue;
        }
        if let Some(path) = line.strip_prefix('"').and_then(|s| s.split_once('"'))
            .filter(|(path, rest)| rest.trim().is_empty() && path.to_ascii_lowercase().ends_with(".wav"))
            .map(|(path, _)| path)
        {
            let path = path.replace('\\', "/").to_lowercase();
            key = voice_path(&path).then_some(path);
        } else if let Some(key) = &key {
            let value = out.entry(key.clone()).or_default();
            if value.len() + line.len() > 8192 {
                continue;
            }
            if !value.is_empty() {
                value.push(' ');
            }
            value.push_str(line);
        }
    }
    out
}

pub(crate) fn read_subtitles(assets: &mut Assets, path: &str) -> Result<BTreeMap<String, String>> {
    let bytes = assets.read(path)?;
    Ok(subtitles(&bytes, assets.text_encoding(path)))
}

/// Small lexical reader: quoted literals, braces and comments, not a script VM.
fn tokens(text: &str) -> Result<Vec<String>> {
    ensure!(text.len() <= 2_000_000, "Story script too large");
    let mut chars = text.chars().peekable();
    let mut out = Vec::new();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\r' || c == '\n' {
                    break;
                }
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut last = ' ';
            let mut closed = false;
            for c in chars.by_ref() {
                if last == '*' && c == '/' {
                    closed = true;
                    break;
                }
                last = c;
            }
            ensure!(closed, "Unclosed story comment");
            continue;
        }
        if c == '"' || c == '\'' {
            let mut value = String::new();
            let mut closed = false;
            for next in chars.by_ref() {
                if next == c {
                    closed = true;
                    break;
                }
                value.push(next);
            }
            ensure!(closed, "Unclosed story literal");
            out.push(value);
        } else if "{}().;,".contains(c) {
            out.push(c.to_string());
        } else {
            let mut value = c.to_string();
            while chars
                .peek()
                .is_some_and(|c| !c.is_whitespace() && !"{}().;,\"'".contains(*c))
            {
                value.push(chars.next().unwrap());
            }
            out.push(value);
        }
    }
    Ok(out)
}
// Only unconditional commands in a reviewed linear function are used. A
// controller target is retained across its lines, never inferred from the speaker.
fn dialogue_watches(text: &str, name: &str) -> Result<Vec<BTreeMap<String, String>>> {
    let t = tokens(text)?;
    let start = t
        .windows(5)
        .position(|w| w[0] == "void" && w[1] == name && w[2] == "(" && w[3] == ")" && w[4] == "{")
        .with_context(|| format!("Missing dialogue function {name}"))?
        + 5;
    let mut depth = 1;
    let mut watches = BTreeMap::new();
    let mut result = Vec::new();
    for i in start..t.len() {
        match t[i].as_str() {
            "{" => depth += 1,
            "}" => depth -= 1,
            _ => (),
        }
        if depth == 0 {
            break;
        }
        let Some(w) = t.get(i..i + 6) else {
            continue;
        };
        if w[0].starts_with('$') && w[1] == "." && w[3] == "(" {
            if depth == 1 && w[2] == "headwatch" && w[4].starts_with('$') {
                watches.insert(
                    w[0].trim_start_matches('$').to_owned(),
                    w[4].trim_start_matches('$').to_owned(),
                );
            }
            if w[2] == "playdialog" && w[5] == ")" && voice_path(&w[4]) {
                result.push(watches.clone());
            }
        }
    }
    Ok(result)
}
fn dialogue_calls(text: &str, name: &str) -> Result<Vec<(String, String)>> {
    let t = tokens(text)?;
    let start = t
        .windows(5)
        .position(|w| w[0] == "void" && w[1] == name && w[2] == "(" && w[3] == ")" && w[4] == "{")
        .with_context(|| format!("Missing dialogue function {name}"))?
        + 5;
    let mut depth = 1;
    let mut end = start;
    while end < t.len() {
        match t[end].as_str() {
            "{" => depth += 1,
            "}" => depth -= 1,
            _ => (),
        }
        if depth == 0 {
            break;
        }
        end += 1;
    }
    ensure!(depth == 0, "Unclosed dialogue function");
    let lines = t[start..end]
        .windows(6)
        .filter(|w| {
            w[0].starts_with('$')
                && w[1] == "."
                && w[2] == "playdialog"
                && w[3] == "("
                && w[5] == ")"
                && voice_path(&w[4])
        })
        .map(|w| (w[0].trim_start_matches('$').to_owned(), w[4].clone()))
        .collect::<Vec<_>>();
    ensure!(
        !lines.is_empty() && lines.len() <= 32,
        "Unsupported dialogue list {name}"
    );
    Ok(lines)
}
/// Select only a reviewed list. Conditional branches need named owner gates.
fn reviewed_calls(text: &str, spec: &BeatSpec) -> Result<Vec<(usize, (String, String))>> {
    use registry::Calls;
    let calls = dialogue_calls(text, spec.thread)?;
    ensure!(
        calls.len() == spec.source_lines,
        "Dialogue call count changed: {}/{}",
        spec.map,
        spec.thread
    );
    match spec.calls {
        Calls::Legacy => Ok(calls.into_iter().enumerate().collect()),
        Calls::Linear => {
            let t = tokens(text)?;
            let start = t
                .windows(5)
                .position(|w| {
                    w[0] == "void"
                        && w[1] == spec.thread
                        && w[2] == "("
                        && w[3] == ")"
                        && w[4] == "{"
                })
                .context("Missing dialogue function")?
                + 5;
            let mut depth = 1;
            for word in &t[start..] {
                if word == "{" {
                    depth += 1;
                }
                if word == "}" {
                    depth -= 1;
                }
                if depth == 0 {
                    break;
                }
                ensure!(
                    !["if", "else", "switch", "while", "for"].contains(&word.as_str()),
                    "Conditional dialogue needs an explicit owner gate: {}",
                    spec.thread
                );
            }
            Ok(calls.into_iter().enumerate().collect())
        }
        Calls::Gated { key, indices } => {
            ensure!(
                !key.is_empty() && !indices.is_empty() && indices.windows(2).all(|p| p[0] < p[1]),
                "Invalid dialogue branch selection"
            );
            indices
                .iter()
                .map(|&i| {
                    Ok((
                        i,
                        calls
                            .get(i)
                            .context("Dialogue branch index outside source")?
                            .clone(),
                    ))
                })
                .collect()
        }
    }
}
fn speaker(path: &str) -> &'static str {
    speakers::for_voice(path).map_or("Voice", |s| s.label)
}
#[derive(Clone)]
pub struct Line {
    pub watches: BTreeMap<String, String>,
    pub lips: crate::facial::LipTrack,
    pub actor: String,
    pub path: String,
    pub text: String,
    pub duration: f32,
}
#[derive(Clone)]
struct Sequence {
    repeat: bool,
    id: String,
    lines: Vec<Line>,
}
impl Sequence {
    fn pause_after_line(&self, index: usize) -> f32 {
        if matches!(self.id.as_str(), crate::levels::wchess2::TALK | crate::levels::wchess2::LAST) { return 1.; }
        if self.id == crate::levels::garden4::TALK {
            return [0.3, 0.4, 0.5, 1., 0.4, 1., 0.4, 0.2, 0.3, 0.2][index.min(9)];
        }
        if self.id == crate::levels::garden4::END { return 0.2; }
        if self.id == "Torchgnome3_Dialog_part2" && index < 6 {
            return crate::village::cinema::gnome3::PAUSES[index];
        }
        if self.id == crate::levels::garden1::TURTLE {
            return [0.5, 0.3, 0.4, 0.2, 0.4][index.min(4)];
        }
        if self.id == crate::levels::garden1::RABBIT {
            return [0.4, 0., 0.3, 0.4, 0.2][index.min(4)];
        }
        if self.id == crate::levels::potears2::DIALOGUE {
            return if index == 0 { 1. } else { 0.2 };
        }
        // Reviewed school waits include their authored post-voice delays.
        if self.id == crate::school2::cinema::MUSHROOM {
            return [0.3, 0.4, 0.][index.min(2)];
        }
        if self.id == crate::school2::cinema::FINAL {
            return if index == 0 { 1. } else { 0.2 };
        }
        if matches!(self.id.as_str(), crate::school2::cinema::SPICE | crate::school2::cinema::DICE) {
            return 1.;
        }
        if self.id == crate::school::cinema::THEATRE
            || self.id == "Book_Ingredients_Exit"
            || (self.id == "book_cinematic" && index < 2)
        {
            1.
        } else if self.id == "book_cinematic" {
            0.
        } else {
            0.35
        }
    }
}
struct Playing {
    sequence: Sequence,
    index: usize,
    elapsed: f32,
    started: bool,
}
#[derive(Default)]
pub struct Story {
    /// A scene can hold the next line until its actor movement has finished.
    /// Recomputed from the saved scene every frame, not a second saved clock.
    pub line_limit: Option<usize>,
    map: String,
    available: BTreeMap<String, Sequence>,
    seen: BTreeSet<String>,
    queue: VecDeque<Sequence>,
    current: Option<Playing>,
    exit: Option<(String, Option<String>)>,
    pub completed: u64,
    finished: Vec<String>,
    #[cfg(feature = "vita_renderer")]
    pub(crate) prefetched_voices: Option<crate::audio::voice::Cache>,
}
impl Story {
    pub fn has_seen(&self, event: &str) -> bool {
        self.seen.contains(event)
    }
    pub fn snapshot(&self) -> Snapshot {
        let reference = |seq: &Sequence| SequenceSave {
            id: seq.id.clone(),
            hint: (seq.id == "cheshire_hint").then(|| seq.lines[0].path.clone()),
            repeat: seq.repeat,
        };
        Snapshot {
            music: None,
            seen: self.seen.clone(),
            queue: self.queue.iter().map(reference).collect(),
            current: self
                .current
                .as_ref()
                .map(|p| (reference(&p.sequence), p.index, p.elapsed)),
            exit: self.exit.clone(),
            completed: self.completed,
            finished: self.finished.clone(),
        }
    }
    pub fn restore(&mut self, s: &Snapshot, hints: &crate::cheshire::Hints) -> Result<()> {
        ensure!(
            s.seen
                .iter()
                .chain(&s.finished)
                .all(|id| self.available.contains_key(id)),
            "Unknown saved dialogue event"
        );
        let sequence = |r: &SequenceSave| -> Result<Sequence> {
            if r.id == "cheshire_hint" {
                let line = hints
                    .saved_line(r.hint.as_deref().context("Missing saved hint")?)
                    .context("Unknown saved hint")?;
                Ok(Sequence {
                    repeat: false,
                    id: r.id.clone(),
                    lines: vec![line],
                })
            } else {
                ensure!(
                    !r.repeat || (self.repeatable(&r.id) && s.seen.contains(&r.id)),
                    "Invalid repeated conversation"
                );
                let mut sequence = self
                    .available
                    .get(&r.id)
                    .cloned()
                    .context("Unknown saved dialogue")?;
                sequence.repeat = r.repeat;
                if r.repeat && self.map == "gvillage" && r.id == "Torchgnome2_Dialog" {
                    sequence.lines.truncate(4);
                }
                Ok(sequence)
            }
        };
        let queue = s
            .queue
            .iter()
            .map(sequence)
            .collect::<Result<VecDeque<_>>>()?;
        let current = if let Some((r, index, elapsed)) = &s.current {
            let sequence = sequence(r)?;
            ensure!(
                *index < sequence.lines.len()
                    && *elapsed >= 0.
                    && *elapsed
                        <= sequence.lines[*index].duration
                            + sequence.pause_after_line(*index).max(0.35)
                            + 0.25,
                "Invalid saved dialogue position"
            );
            Some(Playing {
                sequence,
                index: *index,
                elapsed: *elapsed,
                started: false,
            })
        } else {
            None
        };
        if let Some((map, entry)) = &s.exit {
            ensure!(
                crate::interaction::destination(&format!(
                    "{map}{}",
                    entry.as_ref().map_or(String::new(), |e| format!("${e}"))
                ))
                .is_some(),
                "Invalid saved story exit"
            );
        }
        self.seen = s.seen.clone();
        self.queue = queue;
        self.current = current;
        self.exit = s.exit.clone();
        self.completed = s.completed;
        self.finished = s.finished.clone();
        Ok(())
    }
    pub fn load(assets: &mut Assets, map: &str) -> Self {
        Self::load_with_voices(assets, map, false)
    }

    pub(crate) fn load_with_voices(assets: &mut Assets, map: &str, _install_voices: bool) -> Self {
        Self::load_with_voice_cache(
            assets,
            map,
            #[cfg(feature = "vita_renderer")]
            (_install_voices && crate::render::vita_renderer::config().audio_voice_prefetch)
                .then(crate::audio::voice::Cache::configured),
        )
    }

    fn load_with_voice_cache(
        assets: &mut Assets,
        map: &str,
        #[cfg(feature = "vita_renderer")] cache: Option<crate::audio::voice::Cache>,
    ) -> Self {
        let _r13_memory = crate::allocation_census::Scope::new(5);
        let mut s = Self {
            map: map.into(),
            ..Self::default()
        };
        #[cfg(feature = "vita_renderer")]
        let mut cache = cache;
        let mut prefetch = |_path: &str, _wav: Vec<u8>, _first_line: bool| {
            #[cfg(feature = "vita_renderer")]
            if let Some(cache) = &mut cache {
                cache.add(_path, _wav, _first_line);
            }
        };
        let table = read_subtitles(assets, &format!("dialog/{map}.tlk")).unwrap_or_default();
        let mut failed = BTreeSet::new();
        for spec in registry::for_map(map) {
            let (event, script, function) = (spec.event, spec.script, spec.thread);
            let path = if script.starts_with("../") {
                format!("maps/{}.scr", script.trim_start_matches("../"))
            } else {
                format!("maps/cinematics/{script}.scr")
            };
            let result = (|| -> Result<Vec<Line>> {
                let bytes = assets.read(&path)?;
                let text = String::from_utf8_lossy(&bytes);
                let watches = dialogue_watches(&text, function)?;
                ensure!(
                    watches.len() == spec.source_lines,
                    "Headwatch/dialogue count differs"
                );
                let first_function = s.available.get(event).is_none_or(|sequence| sequence.lines.is_empty());
                reviewed_calls(&text, spec)?
                    .into_iter()
                    .map(|(index, call)| (call, watches[index].clone()))
                    .enumerate()
                    .map(|(index, ((actor, path), watches))| {
                        let reviewed = !matches!(spec.calls, registry::Calls::Legacy);
                        let mut line = load_line_with_voice(
                            assets, &table, actor, path, reviewed,
                            &mut |path, wav| prefetch(path, wav, first_function && index == 0),
                        )?;
                        line.watches = watches;
                        Ok(line)
                    })
                    .collect()
            })();
            match result {
                Ok(lines) => s
                    .available
                    .entry(event.into())
                    .or_insert_with(|| Sequence {
                        repeat: false,
                        id: event.into(),
                        lines: Vec::new(),
                    })
                    .lines
                    .extend(lines),
                Err(e) => {
                    failed.insert(event);
                    eprintln!("Dialogue unavailable {map}/{event}: {e:#}");
                }
            }
        }
        // A multi-function event is atomic: never publish a truncated call list.
        for event in failed {
            s.available.remove(event);
        }
        // These are authored spatial Cat hints, not arbitrary code entry points.
        if map == "skool2" {
            if let Ok(bsp) = assets.read("maps/skool2.bsp").and_then(|b| Bsp::parse(&b)) {
                for e in &bsp.entities {
                    if e.get("classname")
                        .is_some_and(|c| c == "trigger_catmessage")
                    {
                        if let Some(path) = e.get("target").filter(|p| voice_path(p)) {
                            if let Ok(line) = load_line_with_voice(
                                assets, &table, String::new(), path.clone(), false,
                                &mut |path, wav| prefetch(path, wav, true),
                            )
                            {
                                s.available.insert(
                                    path.clone(),
                                    Sequence {
                                        repeat: false,
                                        id: path.clone(),
                                        lines: vec![line],
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
        #[cfg(feature = "vita_renderer")]
        if let Some(mut cache) = cache {
            let registered: BTreeSet<_> = s.available.values()
                .flat_map(|sequence| sequence.lines.iter().map(|line| line.path.as_str()))
                .collect();
            let first_lines = s.available.values()
                .filter_map(|sequence| sequence.lines.first().map(|line| line.path.as_str()));
            cache.retain(|path| registered.contains(path), first_lines);
            s.prefetched_voices = Some(cache);
        }
        println!(
            "Story {map}: {} conversations, {} voiced lines",
            s.available.len(),
            s.available.values().map(|v| v.lines.len()).sum::<usize>()
        );
        s
    }
    pub fn trigger(&mut self, event: &str) -> bool {
        if registry::for_map(&self.map)
            .iter()
            .any(|b| b.event == event && b.gate().is_some())
        {
            return false;
        }
        self.enqueue(event, false)
    }
    /// Owner evaluates the named quest condition before selecting a fixed branch.
    /// The selected event and its stable indices are already saved by Story.
    pub fn trigger_gated(&mut self, event: &str, gate: &str, allowed: bool) -> bool {
        let specs = registry::for_map(&self.map);
        let matching: Vec<_> = specs.iter().filter(|b| b.event == event).collect();
        allowed
            && !matching.is_empty()
            && matching.iter().any(|b| b.gate() == Some(gate))
            && matching
                .iter()
                .all(|b| b.gate().is_none_or(|key| key == gate))
            && self.enqueue(event, false)
    }
    fn enqueue(&mut self, event: &str, replay: bool) -> bool {
        let Some(sequence) = self.available.get(event) else {
            return false;
        };
        if self.seen.contains(event) && !replay {
            return true;
        }
        if self.queue.len() >= 8 {
            return false;
        }
        self.seen.insert(event.into());
        let mut sequence = sequence.clone();
        sequence.repeat = replay;
        if replay && self.map == "gvillage" && event == "Torchgnome2_Dialog" {
            // Repeatable Gnome talk does not replay the one-time Cat cutaway.
            sequence.lines.truncate(4);
        }
        self.queue.push_back(sequence);
        true
    }
    fn repeatable(&self, event: &str) -> bool {
        self.map == "gvillage"
            && matches!(
                event,
                "Torchgnome1_Dialog"
                    | "Torchgnome2_Dialog"
                    | "Torchgnome3_Dialog_part2"
                    | "Torchgnome4_Dialog"
            )
    }
    /// A replay is speech only: it cannot publish completion/reward callbacks.
    /// The interaction owner additionally checks the original scene has finished.
    pub fn repeat_conversation(&mut self, event: &str) -> bool {
        !self.busy()
            && self.repeatable(event)
            && self.seen.contains(event)
            && self.enqueue(event, true)
    }
    pub fn progress(&self, event: &str) -> Option<(usize, f32)> {
        self.current
            .as_ref()
            .filter(|p| p.sequence.id == event)
            .map(|p| (p.index, p.elapsed))
    }
    pub fn sequence_pending(&self, event: &str) -> bool {
        self.current
            .as_ref()
            .is_some_and(|p| p.sequence.id == event)
            || self.queue.iter().any(|s| s.id == event)
    }
    /// A scene retains its own line cursor when speech is interrupted. Restore only
    /// that registered sequence, without clearing other dialogue or emitting rewards.
    pub fn resume_scene(&mut self, event: &str, index: usize, elapsed: f32) -> bool {
        if self.progress(event).is_some() {
            return true;
        }
        if self.current.is_some() || self.queue.iter().any(|s| s.id != event) {
            return false;
        }
        let Some(sequence) = self.available.get(event).cloned() else {
            return false;
        };
        let Some(line) = sequence.lines.get(index) else {
            return false;
        };
        if !elapsed.is_finite()
            || elapsed < 0.
            || elapsed > line.duration + sequence.pause_after_line(index).max(0.35) + 0.25
        {
            return false;
        }
        self.queue.retain(|s| s.id != event);
        self.finished.retain(|s| s != event);
        self.seen.insert(event.into());
        self.current = Some(Playing {
            sequence,
            index,
            elapsed,
            started: false,
        });
        true
    }
    pub fn line_finished(&self) -> bool {
        self.current.as_ref().is_some_and(|p| {
            p.elapsed >= p.sequence.lines[p.index].duration + p.sequence.pause_after_line(p.index)
        })
    }
    /// Finish only the requested scene, preserving other queued conversations and their order.
    /// Completion is emitted once through the normal callback path, even before its first line.
    pub fn finish_sequence(&mut self, event: &str) -> bool {
        let playing = self
            .current
            .as_ref()
            .is_some_and(|p| p.sequence.id == event);
        let queued = self.queue.iter().any(|p| p.id == event);
        if !playing && !queued {
            return false;
        }
        let commits = self
            .current
            .as_ref()
            .is_some_and(|p| p.sequence.id == event && !p.sequence.repeat)
            || self.queue.iter().any(|p| p.id == event && !p.repeat);
        if playing {
            self.current = None;
        }
        self.queue.retain(|p| p.id != event);
        if commits && event != "cheshire_hint" {
            self.completed += 1;
            self.finished.push(event.into());
        }
        true
    }
    pub fn busy(&self) -> bool {
        self.current.is_some() || !self.queue.is_empty()
    }
    /// User-requested hints never enter the quest's seen/completion registry.
    pub fn summon_hint(&mut self, line: Line) -> bool {
        if self.busy() {
            return false;
        }
        self.queue.push_back(Sequence {
            repeat: false,
            id: "cheshire_hint".into(),
            lines: vec![line],
        });
        true
    }
    pub fn hint_active(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|p| p.sequence.id == "cheshire_hint")
            || self.queue.iter().any(|s| s.id == "cheshire_hint")
    }
    pub fn defer_exit(&mut self, exit: (String, Option<String>)) {
        self.exit = Some(exit);
    }
    pub fn pending_exit_map(&self) -> Option<&str> {
        self.exit.as_ref().map(|e| e.0.as_str())
    }
    pub fn clear_exit(&mut self) {
        self.exit = None;
    }
    pub fn take_exit(&mut self) -> Option<(String, Option<String>)> {
        if self.busy() {
            None
        } else {
            self.exit.take()
        }
    }
    pub fn line(&self) -> Option<&Line> {
        self.current.as_ref().map(|p| &p.sequence.lines[p.index])
    }
    /// Sample the exact saved dialogue clock; no separate mouth timer can drift.
    pub fn mouth(&self, actors: &[&str]) -> f32 {
        self.current.as_ref().map_or(0., |p| {
            let line = &p.sequence.lines[p.index];
            if actors
                .iter()
                .any(|actor| speakers::same_actor(actor, &line.actor))
            {
                line.lips.sample(p.elapsed)
            } else {
                0.
            }
        })
    }
    pub fn cast(&self) -> Vec<&str> {
        self.current
            .as_ref()
            .map(|p| p.sequence.lines.iter().map(|l| l.actor.as_str()).collect())
            .unwrap_or_default()
    }
    // Clock is shared with gameplay. Audio has its own pausable sink; unavailable audio
    // retains the same subtitle timeline. Advance only skips the currently visible line.
    pub(crate) fn tick(&mut self, dt: f32, advance: bool) -> bool {
        if dt <= 0. || !dt.is_finite() {
            return false;
        }
        if let Some(p) = &mut self.current {
            let end = p.sequence.lines[p.index].duration + p.sequence.pause_after_line(p.index);
            p.elapsed = (p.elapsed + dt.min(0.25)).min(end);
            if advance && p.started {
                p.elapsed = end;
            }
            if p.started && p.elapsed >= end && self.line_limit.is_none_or(|limit| p.index < limit)
            {
                p.index += 1;
                p.elapsed = 0.;
                p.started = false;
                if p.index >= p.sequence.lines.len() {
                    println!("Story completed: {}", p.sequence.id);
                    if !p.sequence.repeat && p.sequence.id != "cheshire_hint" {
                        self.completed += 1;
                        self.finished.push(p.sequence.id.clone());
                    }
                    self.current = None;
                }
            }
        }
        if self.current.is_none() {
            self.current = self.queue.pop_front().map(|sequence| Playing {
                sequence,
                index: 0,
                elapsed: 0.,
                started: false,
            });
        }
        if let Some(p) = &mut self.current {
            if !p.started {
                p.started = true;
                return true;
            }
        }
        false
    }
    pub fn update(&mut self, dt: f32, advance: bool) -> Option<VoiceRequest> {
        let had_line = self.line().is_some();
        if self.tick(dt, advance) {
            self.line().map(|line| VoiceRequest::Play {
                path: line.path.clone(),
                offset_seconds: self.current.as_ref().map_or(0., |p| p.elapsed),
            })
        } else if had_line && self.line().is_none() {
            Some(VoiceRequest::Stop)
        } else {
            None
        }
    }
    pub fn take_completed(&mut self) -> Vec<String> {
        std::mem::take(&mut self.finished)
    }
    /// On recovery replay an interrupted beat from the start, retaining finished history.
    /// In particular discard a pending exit so retry never transports Alice from the entrance.
    pub fn recover(&mut self) -> VoiceRequest {
        self.exit = None;
        if let Some(p) = self.current.take() {
            if p.sequence.id != "cheshire_hint" {
                self.queue.push_front(p.sequence);
            }
        }
        self.queue.retain(|s| s.id != "cheshire_hint");
        VoiceRequest::Stop
    }
    pub fn objective(&self) -> Option<&str> {
        match self.map.as_str() {
            "skool2" if !self.seen.contains("Old_Gnome_Mushroom") => {
                Some("Explore the east gymnasium. E uses its lever; the Elder Gnome waits above.")
            }
            "skool2" => Some("Gather the ingredients and help the Elder Gnome prepare the potion."),
            "gvillage" => Some("Explore the village; approach its gnomes and press E to talk."),
            _ => None,
        }
    }
    pub(crate) fn subtitle_input(&self) -> Option<crate::render_snapshot::Subtitle> {
        let line = self.line()?;
        Some(crate::render_snapshot::Subtitle {
            text: line.text.clone(), speaker: speaker(&line.path).to_owned(),
            elapsed: self.current.as_ref().unwrap().elapsed, duration: line.duration,
        })
    }
    pub fn draw(&self, use_key: &str, icons: bool, subtitle_font: SubtitleFont, ui: &crate::ui::Ui) {
        let Some(line) = self.line() else {
            return;
        };
        draw_subtitle(&line.text, speaker(&line.path), use_key, icons,
            self.current.as_ref().unwrap().elapsed, line.duration, subtitle_font, ui);
    }
}

const SUBTITLE_ROWS_PER_PAGE: usize = 3;

struct SubtitleLayout {
    scale: f32,
    screen_height: f32,
    width: f32,
    x: f32,
    line_height: f32,
    text_size: f32,
}

impl SubtitleLayout {
    fn new(w: f32, h: f32, font: SubtitleFont) -> Self {
        let s = crate::ui::overlay_scale_for(w, h);
        let width = (w - 180. * s).clamp(220. * s, 850. * s);
        let original_size = (h / (32. * s)).clamp(16., 23.) * s;
        // The baseline already uses stock Verdana for dialogue. Clean gives
        // its glyphs 3 more pixels at native size, within the original row pitch.
        let text_size = match font {
            SubtitleFont::Original => original_size,
            SubtitleFont::Clean => original_size + 3. * s,
        };
        Self { scale: s, screen_height: h, width, x: (w - width) / 2.,
            line_height: original_size + 4. * s, text_size }
    }

    fn wrap_width(&self) -> f32 {
        self.width - 36. * self.scale
    }

    fn panel(&self, rows: usize) -> Rect {
        let height = 46. * self.scale + rows as f32 * self.line_height;
        Rect::new(self.x, self.screen_height - 95. * self.scale - height, self.width, height)
    }

    fn row_bottom(&self, panel: Rect, row: usize) -> f32 {
        panel.y + 49. * self.scale + row as f32 * self.line_height
    }
}

pub(crate) fn draw_subtitle(text: &str, speaker_name: &str, use_key: &str, icons: bool, elapsed: f32, duration: f32, font: SubtitleFont, ui: &crate::ui::Ui) {
    let layout = SubtitleLayout::new(screen_width(), screen_height(), font);
    let s = layout.scale;
    let wrap_width = layout.wrap_width();
    let rows = wrap(text, wrap_width, |row| ui.body.width(row, layout.text_size));
    // Paginate unusually long lines instead of obscuring the play area.
    let pages = rows.len().div_ceil(SUBTITLE_ROWS_PER_PAGE).max(1);
    let page = ((elapsed / duration.max(1.) * pages as f32) as usize).min(pages - 1);
    let start = page * SUBTITLE_ROWS_PER_PAGE;
    let rows = &rows[start.min(rows.len())..(start + SUBTITLE_ROWS_PER_PAGE).min(rows.len())];
    let panel = layout.panel(rows.len());
    ui.dialog(panel);
    let text_x = panel.x + 18. * s;
    ui.label(
        speaker_name,
        text_x,
        panel.y + 25. * s,
        20. * s,
        Color::from_hex(0xf3d6a0),
    );
    let hint = format!("{use_key}  next line");
    let prompt = ui.prompt_body(icons);
    prompt.left(
        &hint,
        panel.x + panel.w - prompt.width(&hint, 16. * s) - 18. * s,
        panel.y + 24. * s,
        16. * s,
        WHITE,
    );
    for (i, row) in rows.iter().enumerate() {
        let bottom = layout.row_bottom(panel, i);
        match font {
            SubtitleFont::Original => ui.body.left(row, text_x, bottom, layout.text_size, WHITE),
            // A single unbreakable word can exceed the wrapping width in a custom pack.
            SubtitleFont::Clean => ui.body.left_bounded(row, text_x, bottom, layout.text_size, wrap_width, WHITE),
        }
    }
}
pub(crate) fn load_line(
    assets: &mut Assets,
    table: &BTreeMap<String, String>,
    actor: String,
    path: String,
) -> Result<Line> {
    load_line_with_voice(assets, table, actor, path, false, &mut |_, _| {})
}

fn load_line_with_voice(
    assets: &mut Assets,
    table: &BTreeMap<String, String>,
    actor: String,
    path: String,
    reviewed: bool,
    prefetch: &mut impl FnMut(&str, Vec<u8>),
) -> Result<Line> {
    let text = table.get(&path).context("No matching subtitle")?.clone();
    if reviewed {
        ensure!(speakers::for_voice(&path).is_some(), "Unregistered speaker {path}");
    }
    let duration = assets.read(&path).and_then(|bytes| {
        let wav = hound::WavReader::new(Cursor::new(bytes.as_slice()))?;
        let duration = wav.duration() as f32 / wav.spec().sample_rate as f32;
        if reviewed {
            // New beats use the recording length, including subsecond answers.
            ensure!(
                duration.is_finite() && duration > 0. && duration <= 120.,
                "Invalid dialogue duration"
            );
        }
        prefetch(&path, bytes);
        Ok(duration)
    });
    let duration = if reviewed {
        duration?
    } else {
        // Retain the shipped floor for legacy saved clocks.
        duration.unwrap_or_else(|e| {
            eprintln!("Voice unavailable {path}: {e:#}; using subtitles");
            (text.split_whitespace().count() as f32 / 2.6).max(3.)
        }).clamp(1., 120.)
    };
    // Some source lines assign the Cat's voice to fakeplayer. Label and animate the
    // actual speaker, never Alice speaking with the Cat's voice.
    let actor = speakers::bind_actor(&actor, &path).to_owned();
    Ok(Line {
        watches: BTreeMap::new(),
        lips: crate::facial::LipTrack::load(assets, &path),
        actor,
        path,
        text,
        duration,
    })
}
pub(crate) fn wrap(text: &str, width: f32, measure: impl Fn(&str) -> f32) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        let next = if row.is_empty() {
            word.to_owned()
        } else {
            format!("{row} {word}")
        };
        if !row.is_empty() && measure(&next) > width {
            rows.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.push_str(word);
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SequenceSave {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    repeat: bool,
    id: String,
    hint: Option<String>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    // Visit-scoped presentation data. Story playback itself does not own the music mixer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) music: Option<crate::audio::SavedMusic>,
    seen: BTreeSet<String>,
    queue: Vec<SequenceSave>,
    current: Option<(SequenceSave, usize, f32)>,
    exit: Option<(String, Option<String>)>,
    completed: u64,
    finished: Vec<String>,
}
pub fn check_faces(assets: &mut Assets) -> Result<()> {
    let mut count = 0;
    for map in registry::maps() {
        let story = Story::load(assets, map);
        ensure!(!story.available.is_empty(), "Missing dialogue for {map}");
        for seq in story.available.values() {
            for line in &seq.lines {
                let track = crate::facial::LipTrack::checked(assets, &line.path)?;
                for i in 0..(line.duration * 40.) as usize {
                    let sample = track.sample(i as f32 / 40.);
                    ensure!(
                        sample == line.lips.sample(i as f32 / 40.),
                        "Lip binding differs from source {}",
                        line.path
                    );
                    ensure!((0. ..=1.).contains(&sample), "Invalid lip envelope");
                }
                ensure!(
                    line.lips.sample(line.duration + 0.35) == 0.,
                    "Mouth not closed after {}",
                    line.path
                );
                count += 1;
            }
        }
    }
    let voice = "sound/character/cheshire_cat/vo/catz306.wav";
    let table = read_subtitles(assets, "dialog/hatter1.tlk")?;
    let line = load_line(assets, &table, "cat".into(), voice.into())?;
    let track = crate::facial::LipTrack::checked(assets, voice)?;
    ensure!(
        !assets.contains(&format!("{}.lip", voice.trim_end_matches(".wav"))),
        "Neutral-mouth fixture changed"
    );
    ensure!(
        (0..(line.duration * 40.) as usize)
            .all(|i| track.sample(i as f32 / 40.) == 0. && line.lips.sample(i as f32 / 40.) == 0.),
        "Missing lip track moved the mouth"
    );
    println!("PASS {count} registered story lines bind supplied lip envelopes; catz306 missing-track fixture remains neutral");
    Ok(())
}

pub fn check(assets: &mut Assets) -> Result<()> {
    use rodio::Source;
    let mut count = 0;
    for map in registry::maps() {
        let mut s = Story::load(assets, map);
        let mut expected = registry::events(map).len();
        if map == "skool2" {
            let bsp = Bsp::parse(&assets.read("maps/skool2.bsp")?)?;
            expected += bsp
                .entities
                .iter()
                .filter(|e| {
                    e.get("classname")
                        .is_some_and(|c| c == "trigger_catmessage")
                })
                .filter_map(|e| e.get("target").filter(|p| voice_path(p)))
                .collect::<BTreeSet<_>>()
                .len();
        }
        ensure!(s.available.len() == expected, "Missing {map} story beats");
        for event in registry::events(map) {
            let expected: usize = registry::for_map(map)
                .iter()
                .filter(|b| b.event == event)
                .map(|b| b.line_count())
                .sum();
            ensure!(
                s.available[event].lines.len() == expected,
                "Wrong line count {map}/{event}"
            );
        }
        for seq in s.available.values() {
            for line in &seq.lines {
                ensure!(
                    speakers::for_voice(&line.path).is_some(),
                    "Unregistered voice {}",
                    line.path
                );
                let wav = hound::WavReader::new(Cursor::new(assets.read(&line.path)?))?;
                ensure!(
                    wav.duration() > 0 && !line.text.is_empty(),
                    "Empty dialogue asset"
                );
                let decoded = rodio::Decoder::new(Cursor::new(assets.read(&line.path)?))?;
                let rate = decoded.sample_rate();
                let channels = decoded.channels();
                let mut samples = 0usize;
                let mut peak = 0f32;
                for sample in decoded.convert_samples::<f32>() {
                    ensure!(sample.is_finite(), "Nonfinite decoded voice");
                    samples += 1;
                    peak = peak.max(sample.abs());
                }
                let seconds = samples as f32 / rate as f32 / channels as f32;
                ensure!(
                    peak > 0.001 && (seconds - line.duration).abs() < 0.01,
                    "Voice decode/timing mismatch: {} (decoded {seconds}, scheduled {})",
                    line.path,
                    line.duration
                );
                count += 1;
            }
        }
        // Registered owners may gate speech behind combat, movement or a shot.
        // Validate their real contact/lifecycle contracts instead of demanding
        // immediate dialogue from a bare touch in an unsolved fresh visit.
        let owners: Vec<_> = crate::levels::for_map(map).collect();
        for owner in &owners {
            let flag = format!("--{}-check", owner.id);
            let check = owner.checks.iter().find(|c| c.flag == flag)
                .with_context(|| format!("Missing scene owner contract: {flag}"))?;
            let crate::levels::Run::Headless(run) = check.run else {
                anyhow::bail!("Scene owner contract needs a window: {flag}");
            };
            println!("Story {map}: checking owned gates and scene clocks through {flag}");
            run(assets)?;
        }
        if owners.is_empty() && !matches!(map, "skool1" | "potears3") {
            use crate::{
                collision::World,
                interaction::{self, Interactions},
                movement::{Controls, Player},
            };
            let bsp = Bsp::parse(&assets.read(&format!("maps/{map}.bsp"))?)?;
            let mut world = World::from_bsp(&bsp)?;
            let mut events = Interactions::load(&bsp)?;
            events.set_entry(assets, &bsp, map, None)?;
            events.sync(&mut world);
            let mut player = Player::spawn(&world, interaction::spawn(&bsp, None).0)
                .context("Blocked story map spawn")?;
            for _ in 0..240 {
                player.tick(&world, Controls::default());
            }
            ensure!(
                world.body_clear(player.feet) && player.grounded,
                "Story map arrival does not reach solid ground"
            );
            println!("Story {map}: arrival settles safely at {:?}", player.feet);
            for e in &bsp.entities {
                if !bsp.difficulty.allows(
                    e.get("spawnflags")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                ) {
                    continue;
                }
                let expected = e.get("thread").filter(|s| supports(map, s)).or_else(|| {
                    e.get("target").filter(|_| {
                        map == "skool2"
                            && e.get("classname")
                                .is_some_and(|s| s == "trigger_catmessage")
                    })
                });
                if let Some(expected) = expected {
                    if map == "fortress1" && expected == crate::fortress::cinema::ARRIVAL {
                        ensure!(
                            e.get("classname").is_some_and(|s| s == "info_player_start"),
                            "Fortress arrival is no longer attached to the level entrance"
                        );
                        events.entry_story(&mut s);
                        ensure!(
                            events.scripted() && s.queue.iter().any(|seq| seq.id == *expected),
                            "Fortress entry did not queue its arrival scene"
                        );
                        continue;
                    }
                    if (map == "skool2" && expected == "Skool2_LastGnome_Cinema")
                        || (map == "pandemonium" && expected == "Pand_End_Ship")
                        || (map == "fortress1" && expected == "skool_cat")
                    {
                        continue;
                    } // Progression-gated conversations are covered by their map and continuous route checks.

                    let feet = e
                        .get("origin")
                        .and_then(|s| interaction::vector(s))
                        .context("Story trigger lacks origin")?
                        - crate::collision::PLAYER_CENTER;
                    events.reset_contacts();
                    ensure!(
                        events.triggers(0., feet, feet).story.is_empty(),
                        "Paused story trigger fired"
                    );
                    let fired = events.triggers(0.01, feet, feet);
                    ensure!(
                        fired.story.contains(expected),
                        "Story trigger missing: {map}/{expected}"
                    );
                    ensure!(
                        events.triggers(0.01, feet, feet).story.is_empty(),
                        "Story trigger repeats while occupied"
                    );
                }
                if map == "skool2"
                    && e.get("classname")
                        .is_some_and(|s| s == "trigger_changelevel")
                {
                    let feet = e
                        .get("origin")
                        .and_then(|s| interaction::vector(s))
                        .unwrap();
                    ensure!(
                        events.triggers(0.01, feet, feet).transition.is_none(),
                        "Premature school exit"
                    );
                }
            }
        }
    }
    println!("Story check passed: {count} original voice/subtitle pairs across registered maps");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_conditional_speech_requires_an_explicit_stable_branch() {
        let text = "void dialog() { $fakeplayer.playdialog(\"sound/character/fixture_a.wav\"); if (ready) { $bill.playdialog(\"sound/character/fixture_b.wav\"); } }";
        let mut spec = BeatSpec::linear("test", "event", "test", "dialog", 2);
        assert!(reviewed_calls(text, &spec).is_err());
        spec.calls = registry::Calls::Gated {
            key: "test.ready",
            indices: &[1],
        };
        let calls = reviewed_calls(text, &spec).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, 1);
        assert_eq!(calls[0].1 .0, "bill");
        spec.calls = registry::Calls::Gated {
            key: "test.ready",
            indices: &[1, 0],
        };
        assert!(reviewed_calls(text, &spec).is_err());
        spec.calls = registry::Calls::Gated {
            key: "test.ready",
            indices: &[2],
        };
        assert!(reviewed_calls(text, &spec).is_err());
    }
    #[test]
    fn registered_owner_gate_cannot_be_bypassed_by_generic_trigger() {
        let mut s = story();
        s.map = "potears2".into();
        let event = crate::levels::potears2::DIALOGUE;
        let mut sequence = s.available.remove("a").unwrap();
        sequence.id = event.into();
        s.available.insert(event.into(), sequence);
        assert!(!s.trigger(event));
        assert!(!s.trigger_gated(event, "wrong", true));
        assert!(!s.trigger_gated(event, "potears2.bill_dialogue_ready", false));
        assert!(!s.busy() && !s.has_seen(event));
        assert!(s.trigger_gated(event, "potears2.bill_dialogue_ready", true));
        let bytes = serde_json::to_vec(&s.snapshot()).unwrap();
        s.restore(
            &serde_json::from_slice(&bytes).unwrap(),
            &crate::cheshire::Hints::default(),
        )
        .unwrap();
        assert!(s.sequence_pending(event));
        assert!(!String::from_utf8_lossy(&bytes).contains("gate"));
        s.finish_sequence(event);
        assert_eq!(s.take_completed(), vec![event]);
        assert!(s.trigger_gated(event, "potears2.bill_dialogue_ready", true));
        assert!(!s.busy());
    }
    #[test]
    fn headwatch_uses_only_explicit_targets_before_the_current_line() {
        let text = "void dialog() { // $cat.headwatch($wrong);\n $cat.headwatch($player,2); $cat.playdialog(\"sound/character/cat.wav\"); if (condition) { $cat.headwatch($branch); } $cat.headwatch($gnome,2); $alice.playdialog(\"sound/character/alice.wav\"); }";
        let w = dialogue_watches(text, "dialog").unwrap();
        assert_eq!(w.len(), 2);
        assert_eq!(w[0]["cat"], "player");
        assert_eq!(w[1]["cat"], "gnome");
        assert!(!w[1].contains_key("alice"));
    }
    fn story() -> Story {
        let line = Line {
            watches: BTreeMap::new(),
            lips: Default::default(),
            actor: "gnome".into(),
            path: "sound/character/test.wav".into(),
            text: "Synthetic test line".into(),
            duration: 1.,
        };
        Story {
            available: BTreeMap::from([(
                "a".into(),
                Sequence {
                    repeat: false,
                    id: "a".into(),
                    lines: vec![line.clone(), line],
                },
            )]),
            ..Default::default()
        }
    }
    #[test]
    fn conversation_repeats_restore_and_finish_without_quest_callbacks() {
        for skip in [false, true] {
            for queued in [false, true] {
                let mut s = story();
                s.map = "gvillage".into();
                let id = "Torchgnome3_Dialog_part2";
                let mut sequence = s.available.remove("a").unwrap();
                sequence.id = id.into();
                s.available.insert(id.into(), sequence);
                assert!(!s.repeat_conversation(id));
                assert!(s.trigger(id));
                assert!(!serde_json::to_string(&s.snapshot())
                    .unwrap()
                    .contains("repeat"));
                s.finish_sequence(id);
                assert_eq!(s.take_completed(), vec![id]);
                assert_eq!(s.completed, 1);
                assert!(s.repeat_conversation(id));
                assert!(!s.repeat_conversation(id));
                if !queued {
                    s.tick(0.01, false);
                }
                let saved = serde_json::to_vec(&s.snapshot()).unwrap();
                s.restore(
                    &serde_json::from_slice(&saved).unwrap(),
                    &crate::cheshire::Hints::default(),
                )
                .unwrap();
                if skip {
                    assert!(s.finish_sequence(id));
                } else {
                    for _ in 0..30 {
                        s.tick(0.25, true);
                    }
                }
                assert!(!s.busy());
                assert!(s.take_completed().is_empty());
                assert_eq!(s.completed, 1);
                assert!(s.take_exit().is_none());
            }
        }
    }
    #[test]
    fn old_sequence_saves_default_to_authored_completion() {
        let mut s = story();
        s.trigger("a");
        let bytes = serde_json::to_vec(&s.snapshot()).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("repeat"));
        s.restore(
            &serde_json::from_slice(&bytes).unwrap(),
            &crate::cheshire::Hints::default(),
        )
        .unwrap();
        s.finish_sequence("a");
        assert_eq!(s.take_completed(), vec!["a"]);
        assert!(!s.repeat_conversation("a"));
    }
    #[test]
    fn theatre_pause_survives_save_without_replaying_voice_or_completing_early() {
        let mut s = story();
        let mut sequence = s.available.remove("a").unwrap();
        sequence.id = crate::school::cinema::THEATRE.into();
        s.available.insert(sequence.id.clone(), sequence);
        let id = crate::school::cinema::THEATRE;
        s.trigger(id);
        s.tick(0.01, false);
        for _ in 0..7 {
            s.tick(0.25, false);
        }
        assert_eq!(s.progress(id), Some((0, 1.75)));
        assert!(!s.line_finished());
        let saved = s.snapshot();
        s.restore(&saved, &crate::cheshire::Hints::default())
            .unwrap();
        s.tick(0.01, false);
        assert_eq!(s.progress(id).unwrap().0, 0);
        s.tick(0.25, false);
        assert_eq!(s.progress(id), Some((1, 0.)));
        assert_eq!(s.completed, 0);
        assert!(s.finish_sequence(id));
        assert!(!s.finish_sequence(id));
        assert_eq!(s.completed, 1);
    }
    #[test]
    fn staged_movement_holds_next_line_and_keeps_save_clock_bounded() {
        let mut s = story();
        s.trigger("a");
        s.line_limit = Some(0);
        for _ in 0..100 {
            s.tick(0.1, true);
        }
        assert_eq!(s.progress("a"), Some((0, 1.35)));
        assert!(s.line_finished());
        let snapshot = s.snapshot();
        s.restore(&snapshot, &crate::cheshire::Hints::default())
            .unwrap();
        s.line_limit = None;
        s.tick(0.01, false);
        s.tick(0.01, false);
        assert_eq!(s.progress("a").unwrap().0, 1);
    }
    #[test]
    fn mouth_follows_speaker_pause_skip_and_saved_dialogue_clock() {
        let mut s = story();
        let lines = &mut s.available.get_mut("a").unwrap().lines;
        lines[0].lips = crate::facial::LipTrack::parse(b"1 4 0 255 0 0").unwrap();
        lines[1].actor = "alice".into();
        s.trigger("a");
        s.tick(0.01, false);
        s.tick(0.05, false);
        assert_eq!(s.mouth(&["gnome"]), 1.);
        assert_eq!(s.mouth(&["alice"]), 0.);
        let saved = s.snapshot();
        s.tick(0., true);
        assert_eq!(s.mouth(&["gnome"]), 1.);
        s.tick(0.01, true);
        assert_eq!(s.mouth(&["gnome"]), 0.);
        s.restore(&saved, &crate::cheshire::Hints::default())
            .unwrap();
        assert_eq!(s.mouth(&["gnome"]), 1.);
        s.finish_sequence("a");
        assert_eq!(s.mouth(&["gnome"]), 0.);
    }
    #[test]
    fn reads_calls_without_comments_prototypes_or_other_functions() {
        let t = "void test(); void other(){ $bad.playdialog(\"sound/character/wrong.wav\"); } void test() { /* $bad.playdialog(\"sound/character/wrong.wav\"); */ // ignored\n $good.playdialog(\"sound/character/right.wav\"); }";
        assert_eq!(
            dialogue_calls(t, "test").unwrap(),
            vec![("good".into(), "sound/character/right.wav".into())]
        );
        assert!(dialogue_calls(t, "absent").is_err());
    }
    #[test]
    fn tlk_multiline_crcrlf_encoding_and_paths() {
        let t = b"TALK\r\r\n// comment\n\"sound/character/test.wav\"\r\r\nA test\r\nwith \x93quotes\x94.\n\"../bad.wav\"\nIgnore";
        let parsed = subtitles(t, LegacyTextEncoding::Windows1252);
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed["sound/character/test.wav"],
            "A test with \"quotes\"."
        );
    }
    #[test]
    fn localized_subtitles_accept_utf8_and_cp1252_without_losing_accents() {
        let western = LegacyTextEncoding::Windows1252;
        let parsed = subtitles(b"TALK\n\"sound/character/test.wav\"\n\x93Fran\xe7ais\x94: d\xe9j\xe0\x85\nGr\xfc\xdfe, gro\xdf\x96Espa\xf1ol: \xa1s\xed!\n", western);
        let line = &parsed["sound/character/test.wav"];
        assert_eq!(line, r#""Français": déjà... Grüße, groß-Español: ¡sí!"#);
        assert_eq!(subtitles(format!("\"sound/character/test.wav\"\n{line}").as_bytes(), western), parsed);
        assert!(!line.contains('\u{fffd}'));
        assert_eq!(decode_localized_text("\u{feff}Écoute — sí…".as_bytes(), western), "Écoute - sí...");
    }

    #[test]
    fn localized_subtitles_decode_central_european_and_western_bytes() {
        let central = LegacyTextEncoding::Windows1250;
        let western = LegacyTextEncoding::Windows1252;
        let czech = b"\"sound/character/test.wav\"\r\r\nZn\xe1m\xe1 tv\xe1\xf8\r\nZv\xecdavec";
        assert_eq!(subtitles(czech, central)["sound/character/test.wav"], "Známá tvář Zvědavec");
        assert_eq!(decode_localized_text(b"\xf8\xec\x9e\x9a\xe8\xd8\xf9", central), "řěžščŘů");
        assert_eq!(decode_localized_text(b"\xf5\xfb \xb3\xf1\x9c\x9f\xbf", central), "őű łńśźż");
        assert_eq!(decode_localized_text(b"Niet treuzelen: \xeb \xef \xe9", western), "Niet treuzelen: ë ï é");
        assert_eq!(decode_localized_text(b"\xe0 \xe8 \xe9 \xec \xf2 \xf9", western), "à è é ì ò ù");
        assert_eq!(decode_localized_text("\u{feff}Zvědavec è".as_bytes(), central), "Zvědavec è");
    }

    #[test]
    fn localized_subtitles_decode_russian_windows_1251() {
        let cyrillic = LegacyTextEncoding::Windows1251;
        assert_eq!(decode_localized_text(&[0xC0, 0xEB, 0xE8, 0xF1, 0xE0], cyrillic), "Алиса");
        assert_eq!(decode_localized_text(b"\xa8\xb8 \xc0\xdf\xe0\xff", cyrillic), "Ёё АЯая");
        let tlk = b"\"sound/character/test.wav\"\r\r\n\x93\xc0\xeb\xe8\xf1\xe0\x94 \x97 \xea\xee\xf2\x85";
        assert_eq!(subtitles(tlk, cyrillic)["sound/character/test.wav"], "\"Алиса\" - кот...");
        // UTF-8 still wins over the legacy code page.
        assert_eq!(decode_localized_text("Алиса".as_bytes(), cyrillic), "Алиса");
        // The same bytes under Windows-1252 are Latin-1 letters, the old behaviour.
        assert_eq!(decode_localized_text(&[0xC0, 0xEB, 0xE8, 0xF1, 0xE0], LegacyTextEncoding::Windows1252), "Àëèñà");
    }

    #[test]
    fn pause_skip_once_queue_and_deferred_exit() {
        let mut s = story();
        assert!(s.trigger("a"));
        assert!(s.trigger("a"));
        assert_eq!(s.queue.len(), 1);
        s.defer_exit(("next".into(), None));
        assert!(!s.tick(0., true));
        assert!(s.line().is_none());
        assert!(s.tick(0.01, false));
        assert!(!s.tick(0., true));
        assert_eq!(s.current.as_ref().unwrap().index, 0);
        assert!(s.tick(0.01, true));
        assert_eq!(s.current.as_ref().unwrap().index, 1);
        assert!(s.take_exit().is_none());
        assert!(!s.tick(0.01, true));
        assert!(!s.busy());
        assert_eq!(s.take_exit().unwrap().0, "next");
        assert!(s.take_exit().is_none());
        assert_eq!(s.completed, 1);
    }
    #[test]
    fn wraps_by_measured_width_without_losing_words() {
        let rows = wrap("one two three four", 8., |s| s.len() as f32);
        assert_eq!(rows, vec!["one two", "three", "four"]);
        assert_eq!(rows.join(" "), "one two three four");
    }

    fn assert_subtitle_rows_fit(
        layout: &SubtitleLayout,
        text: &str,
        measure: impl Fn(&str) -> f32,
        source: &str,
    ) -> (usize, f32) {
        let rows = wrap(text, layout.wrap_width(), &measure);
        assert_eq!(rows.join(" "), text.split_whitespace().collect::<Vec<_>>().join(" "), "{source}");
        let mut widest = 0_f32;
        for page in rows.chunks(SUBTITLE_ROWS_PER_PAGE) {
            let panel = layout.panel(page.len());
            assert!(panel.x >= 0. && panel.right() <= 960. && panel.y >= 0. && panel.bottom() <= 544.);
            for (i, row) in page.iter().enumerate() {
                let width = measure(row);
                widest = widest.max(width);
                assert!(width <= layout.wrap_width(), "{source}: {width} exceeds wrap width");
                let bottom = layout.row_bottom(panel, i);
                assert!(bottom - layout.text_size >= panel.y + 25. * layout.scale);
                if i > 0 {
                    assert!(bottom - layout.text_size >= layout.row_bottom(panel, i - 1));
                }
                assert!(bottom <= panel.bottom());
            }
        }
        (rows.len(), widest)
    }

    #[test]
    fn clean_subtitles_resolve_real_french_german_and_spanish_accents() -> Result<()> {
        use crate::ui::{FontFace, FontMetrics};
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else {
            eprintln!("Skipping stock subtitle font check without ALICE_BASE_DIR");
            return Ok(());
        };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let verdana = FontMetrics::load(&mut assets, "verdana-12")?;
        let courier = FontMetrics::load(&mut assets, "courier-14")?;
        let layout = SubtitleLayout::new(960., 544., SubtitleFont::Clean);
        let primary: String = (0x20..=0xff).map(char::from).filter(|&c| verdana.glyph(c).is_some()).collect();
        assert_eq!(primary, (b' '..=b'~').map(char::from).collect::<String>());
        for (locale, text) in [
            ("FR", "Écoute, François. Le château est près d'ici, déjà couvert de neige."),
            ("DE", "Grüße aus dem großen Wald. Hinter den Bäumen führt ein schmaler Weg."),
            ("ES", "¡Sí, señor! Mañana el pájaro dormirá detrás del árbol."),
        ] {
            for c in text.chars().filter(|&c| !c.is_ascii() && c.is_alphabetic()) {
                assert!(verdana.glyph(c).is_none());
                let exact = courier.glyph(c).with_context(|| format!("{locale}: missing Courier {c:?}"))?;
                assert!(exact.w > 0. && exact.h > 0.);
                assert_eq!(verdana.resolve_glyph(Some(&courier), c), Some((FontFace::Fallback, exact)));
            }
            assert_subtitle_rows_fit(&layout, text, |s| verdana.width(Some(&courier), s, layout.text_size), locale);
        }
        Ok(())
    }

    #[test]
    fn stock_subtitle_corpus_fits_both_styles_at_vita_resolution() -> Result<()> {
        use crate::ui::FontMetrics;
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else {
            eprintln!("Skipping stock subtitle layout check without ALICE_BASE_DIR");
            return Ok(());
        };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let verdana = FontMetrics::load(&mut assets, "verdana-12")?;
        let courier = FontMetrics::load(&mut assets, "courier-14")?;
        let files = assets.names().filter(|name| name.starts_with("dialog/") && name.ends_with(".tlk"))
            .map(str::to_owned).collect::<Vec<_>>();
        let original = SubtitleLayout::new(960., 544., SubtitleFont::Original);
        let clean = SubtitleLayout::new(960., 544., SubtitleFont::Clean);
        assert_eq!(original.line_height, clean.line_height);
        assert_eq!(original.wrap_width(), clean.wrap_width());
        assert_eq!(clean.text_size - original.text_size, 3.);
        let (mut count, mut widest_row) = (0, 0_f32);
        let mut longest = Vec::new();
        for file in &files {
            for (path, text) in read_subtitles(&mut assets, file)? {
                if text.is_empty() { continue; }
                count += 1;
                let measure = |s: &str| verdana.width(Some(&courier), s, clean.text_size);
                let (rows, max_width) = assert_subtitle_rows_fit(&clean, &text, measure, &path);
                widest_row = widest_row.max(max_width);
                longest.push((measure(&text), rows, format!("{file} {path}")));
                assert_subtitle_rows_fit(&original, &text,
                    |s| verdana.width(Some(&courier), s, original.text_size), &path);
            }
        }
        longest.sort_by(|a, b| b.0.total_cmp(&a.0));
        assert!(count > 0 && longest.iter().any(|entry| entry.1 > SUBTITLE_ROWS_PER_PAGE),
            "The stock corpus should exercise pagination");
        println!("{} TLKs, {count} lines, widest Clean row {widest_row:.1}/{} px; longest by advance: {:?}",
            files.len(), clean.wrap_width(), &longest[..longest.len().min(5)]);
        Ok(())
    }

    #[test]
    fn recovery_replays_interrupted_dialogue_but_cancels_exit() {
        let mut s = story();
        let play = || {
            Some(VoiceRequest::Play {
                path: "sound/character/test.wav".into(),
                offset_seconds: 0.,
            })
        };
        s.trigger("a");
        assert_eq!(s.update(0.01, false), play());
        assert_eq!(s.update(0.01, true), play());
        s.defer_exit(("next".into(), None));
        assert_eq!(s.recover(), VoiceRequest::Stop);
        assert_eq!(s.update(0.01, false), play());
        assert_eq!(s.current.as_ref().unwrap().index, 0);
        assert_eq!(s.update(0.01, true), play());
        assert_eq!(s.update(0.01, true), Some(VoiceRequest::Stop));
        assert!(s.update(0.01, false).is_none());
        assert!(s.take_exit().is_none());
        assert!(s.trigger("a"));
        assert!(!s.busy());
    }
    #[test]
    fn whole_scene_skip_finishes_once_and_retains_unrelated_queue() {
        for start in [false, true] {
            let mut s = story();
            let mut other = s.available["a"].clone();
            other.id = "b".into();
            s.available.insert("b".into(), other);
            s.trigger("a");
            s.trigger("b");
            if start {
                s.tick(0.01, false);
            }
            assert!(s.finish_sequence("a"));
            assert!(!s.finish_sequence("a"));
            assert_eq!(s.take_completed(), ["a"]);
            assert_eq!(s.completed, 1);
            assert!(s.tick(0.01, false));
            assert!(s.progress("b").is_some());
            s.trigger("a");
            assert_eq!(s.queue.len(), 0);
        }
    }
}

#[cfg(all(test, feature = "vita_renderer"))]
mod voice_cap_census {
    use super::*;

    /// Every registered voice map at the 1 MiB and the 1.25 MiB WAV cap: PCM bytes, first lines
    /// cached, and the lines whose WAV is over 1 MiB. No map may lose a cached first line.
    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA; story-voice cache census at both WAV caps"]
    fn voice_wav_cap_keeps_every_first_line() {
        let data = std::env::var("LOOKING_GLASS_TEST_DATA").expect("LOOKING_GLASS_TEST_DATA");
        let mut assets = Assets::open(std::path::Path::new(&data)).unwrap();
        let mut maps: Vec<&str> = registry::maps().into_iter().collect();
        maps.push("skool2");
        maps.sort_unstable();
        maps.dedup();
        for map in maps {
            let [off, on] = [false, true].map(|raised| {
                let story = Story::load_with_voice_cache(&mut assets, map, Some(crate::audio::voice::Cache::for_cap(raised)));
                let firsts: BTreeSet<String> = story.available.values()
                    .filter_map(|sequence| sequence.lines.first().map(|line| line.path.clone())).collect();
                let lines: BTreeSet<String> = story.available.values()
                    .flat_map(|sequence| sequence.lines.iter().map(|line| line.path.clone())).collect();
                let (bytes, first_lines, clips) = story.prefetched_voices.as_ref().unwrap().census();
                let clips: BTreeSet<String> = clips.into_iter().map(str::to_owned).collect();
                (bytes, first_lines, clips, firsts, lines)
            });
            let large: Vec<String> = on.4.iter().filter_map(|path| {
                let size = assets.read(path).ok()?.len();
                (size > 1024 * 1024).then(|| format!("{path}:{size}"))
            }).collect();
            let lost: Vec<&String> = off.3.iter().filter(|p| off.2.contains(*p) && !on.2.contains(*p)).collect();
            let evicted: Vec<&String> = off.2.difference(&on.2).collect();
            let added: Vec<&String> = on.2.difference(&off.2).collect();
            println!("VOICE_CAP map={map} off_bytes={} off_first={}/{} on_bytes={} on_first={}/{} delta_bytes={} \
                added={added:?} evicted={evicted:?} over_1mib={large:?}",
                off.0, off.1 .0, off.1 .1, on.0, on.1 .0, on.1 .1, on.0 as i64 - off.0 as i64);
            assert!(lost.is_empty(), "{map} loses cached first lines {lost:?}");
        }
    }
}
