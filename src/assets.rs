use anyhow::{bail, Context, Result};
use std::borrow::Cow;
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Cursor, Read},
    sync::{atomic::{AtomicUsize, Ordering}, mpsc, Arc},
    thread::{self, JoinHandle},
    path::{Path, PathBuf},
};
use zip::ZipArchive;
#[path = "assets/pk3.rs"]
mod pk3;
pub(crate) use pk3::{Codec, MemberStream};
#[cfg(feature = "vita_renderer")]
pub(crate) use pk3::MAX_READ_WINDOW_KIB;
pub(crate) use pk3::{read_stats, release_read_window};
#[cfg(test)]
pub(crate) use pk3::StreamStats;
#[cfg(test)]
#[path = "assets/reopen_tests.rs"]
mod reopen_tests;
#[cfg(test)]
#[path = "assets/read_window_tests.rs"]
mod read_window_tests;

const MAX_ENTRY: u64 = 128 * 1024 * 1024;

#[path = "assets/parsed_load.rs"]
mod parsed_load;
pub(crate) use parsed_load::{Parsed, ParsedLoad};

/// A small FIFO of decoded ZIP payloads for a single art installation.
#[derive(Default)]
struct ArtReadCache {
    entries: BTreeMap<String, Vec<u8>>,
    order: VecDeque<String>,
    bytes: usize,
    hits: usize,
}

impl ArtReadCache {
    const BYTE_LIMIT: usize = 1024 * 1024;
    const FILE_LIMIT: usize = 64 * 1024;
    const ENTRY_LIMIT: usize = 128;

    fn get(&mut self, name: &str) -> Option<Vec<u8>> {
        let saved = self.entries.get(name)?;
        self.hits += 1;
        Some(saved.clone())
    }

    fn insert(&mut self, name: &str, data: &[u8]) {
        if data.len() > Self::FILE_LIMIT {
            return;
        }
        while self.bytes + data.len() > Self::BYTE_LIMIT || self.order.len() >= Self::ENTRY_LIMIT {
            let oldest = self.order.pop_front().unwrap();
            self.bytes -= self.entries.remove(&oldest).unwrap().len();
        }
        self.entries.insert(name.to_owned(), data.to_vec());
        self.order.push_back(name.to_owned());
        self.bytes += data.len();
    }
}

/// Read-only game filesystem containing retail packs and the active language pack.
pub struct Assets {
    packs: Vec<ZipArchive<pk3::PackReader>>,
    paths: Vec<PathBuf>,
    /// `pk3_reopen_on_enodev`, also given to streamed entries.
    reopen: bool,
    entries: PackIndex,
    pub base: PathBuf,
    content_fingerprint: String,
    /// The language pack index and its legacy code page, when it is not Windows-1252.
    legacy_pack: Option<(usize, LegacyTextEncoding)>,
    art_read_cache: Option<ArtReadCache>,
    pub(crate) parsed_load: Option<Box<ParsedLoad>>,
    // One immutable, override-resolved shader library per mounted corpus.
    pub(crate) material_specs: Option<std::rc::Rc<BTreeMap<String, crate::texture::MaterialSpec>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PackLanguage {
    French,
    German,
    Spanish,
    Custom(PackFilename),
}

/// A leaf PK3 name, including its original spelling and extension.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(try_from = "String")]
pub struct PackFilename(String);

impl PackFilename {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    fn stem(&self) -> &str {
        self.0.rsplit_once('.').unwrap().0
    }
}

impl TryFrom<String> for PackFilename {
    type Error = &'static str;

    fn try_from(name: String) -> std::result::Result<Self, Self::Error> {
        let is_pk3 = Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pk3"));
        if !is_pk3
            || name.contains(['/', '\\', ':'])
            || name.contains("..")
            || name.chars().any(char::is_control)
        {
            return Err("Language pack must be a plain PK3 filename");
        }
        Ok(Self(name))
    }
}

impl PackLanguage {
    pub(crate) const FRENCH_FILE: &str = "base_f.pk3";
    pub(crate) const GERMAN_FILE: &str = "base_g.pk3";
    pub(crate) const SPANISH_FILE: &str = "base_s.pk3";

    fn from_filename(filename: &str) -> Option<Self> {
        Some(match filename {
            Self::FRENCH_FILE => Self::French,
            Self::GERMAN_FILE => Self::German,
            Self::SPANISH_FILE => Self::Spanish,
            _ => Self::Custom(filename.to_owned().try_into().ok()?),
        })
    }

    pub(crate) fn filename(&self) -> &str {
        match self {
            Self::French => Self::FRENCH_FILE,
            Self::German => Self::GERMAN_FILE,
            Self::Spanish => Self::SPANISH_FILE,
            Self::Custom(filename) => filename.as_str(),
        }
    }

    fn known_pack(stem: &str) -> Option<(&'static str, LegacyTextEncoding)> {
        use LegacyTextEncoding::{Windows1250, Windows1251, Windows1252};
        if stem.starts_with("pak5_dutch") {
            return Some(("Dutch", Windows1252));
        }
        if stem.starts_with("pak5_italiano") {
            return Some(("Italian", Windows1252));
        }
        match stem {
            "base_f" => return Some(("French", Windows1252)),
            "base_g" => return Some(("German", Windows1252)),
            "base_s" => return Some(("Spanish", Windows1252)),
            "base_d" => return Some(("Dutch", Windows1252)),
            "base_i" => return Some(("Italian", Windows1252)),
            "base_j" => return Some(("Japanese", Windows1252)),
            _ => {}
        }
        Some(match Self::strip_pack_prefix(stem) {
            "french" => ("French", Windows1252),
            "german" => ("German", Windows1252),
            "spanish" => ("Spanish", Windows1252),
            "dutch" | "nl" => ("Dutch", Windows1252),
            "italian" | "italiano" | "it" => ("Italian", Windows1252),
            "czech" | "cestina" | "čeština" | "cs" => ("Czech", Windows1250),
            "hungarian" | "magyar" | "hun" | "hu" => ("Hungarian", Windows1250),
            "polish" | "polski" | "pl" => ("Polish", Windows1250),
            "portuguese" | "ptbr" | "pt" => ("Portuguese", Windows1252),
            "russian" | "ru" => ("Russian", Windows1251),
            "japanese" | "jp" => ("Japanese", Windows1252),
            "slovak" | "slovencina" | "slovenčina" | "sk" => ("Slovak", Windows1250),
            "croatian" | "hrvatski" | "hr" => ("Croatian", Windows1250),
            "slovenian" | "slovene" | "slovenscina" | "slovenščina" | "sl" => ("Slovenian", Windows1250),
            "romanian" | "romana" | "română" | "ro" => ("Romanian", Windows1250),
            _ => return None,
        })
    }

    fn strip_pack_prefix(stem: &str) -> &str {
        stem.strip_prefix("pak5_")
            .or_else(|| stem.strip_prefix("base_"))
            .filter(|s| !s.is_empty())
            .unwrap_or(stem)
    }

    pub(crate) fn label_for_filename(filename: &PackFilename) -> Cow<'static, str> {
        let original = filename.stem();
        let stem = original.to_lowercase();
        if let Some((label, _)) = Self::known_pack(&stem) {
            return Cow::Borrowed(label);
        }
        let label = Self::strip_pack_prefix(&stem)
            .split(|c: char| c == '_' || c == '-' || c.is_whitespace())
            .filter(|word| !word.is_empty())
            .map(|word| {
                let mut chars = word.chars();
                chars.next().unwrap().to_uppercase().collect::<String>() + chars.as_str()
            })
            .collect::<Vec<_>>()
            .join(" ");
        Cow::Owned(if label.is_empty() { original.into() } else { label })
    }

    /// Code page of the pack's non-UTF-8 text. Unknown packs keep Windows-1252.
    fn legacy_encoding(&self) -> LegacyTextEncoding {
        match self {
            Self::Custom(filename) => Self::known_pack(&filename.stem().to_lowercase())
                .map_or(LegacyTextEncoding::Windows1252, |(_, encoding)| encoding),
            _ => LegacyTextEncoding::Windows1252,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyTextEncoding {
    Windows1252,
    Windows1250,
    /// Cyrillic, used by Russian packs.
    Windows1251,
}

const RETAIL_PACKS: [&str; 6] = [
    "pak0.pk3", "pak1_large.pk3", "pak2.pk3", "pak3.pk3", "pak4_english.pk3", "pak5_mod.pk3",
];

fn retail_pack_mask(paths: &[PathBuf]) -> Vec<bool> {
    let candidate = |spelling: &str| {
        let mut matches = paths.iter().enumerate()
            .filter(|(_, path)| path.file_name().unwrap_or_default().eq_ignore_ascii_case(spelling));
        let (first, file) = matches.next()?;
        let second = matches.next();
        if file.file_name().unwrap_or_default() == spelling || second.is_none() {
            Some(first)
        } else {
            second.into_iter().chain(matches)
                .find(|(_, path)| path.file_name().unwrap_or_default() == spelling)
                .map(|(i, _)| i)
        }
    };
    let mut retail = RETAIL_PACKS.map(candidate);
    for (slot, alias) in [(1, "pak1.pk3"), (4, "pak4.pk3"), (5, "pak5.pk3")] {
        retail[slot] = retail[slot].or_else(|| candidate(alias));
    }
    let mut mask = vec![false; paths.len()];
    for i in retail.into_iter().flatten() {
        mask[i] = true;
    }
    mask
}

type PackIndex = BTreeMap<String, (usize, usize, u64, u32)>;

fn corpus_fingerprint(entries: &PackIndex) -> String {
    // Central-directory CRC/size metadata avoids decoding every asset at startup.
    use sha2::{Digest, Sha256};
    let start = std::time::Instant::now();
    eprintln!("[lg/startup] corpus_identity begin entries={}", entries.len());
    let mut hash = Sha256::new();
    for (name, &(_, _, size, crc)) in entries {
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(size.to_le_bytes());
        hash.update(crc.to_le_bytes());
    }
    eprintln!("[lg/startup] corpus_identity done elapsed_ms={:.3}", start.elapsed().as_secs_f64() * 1000.);
    format!("{:x}", hash.finalize())
}

/// Reuse the optional-pack validation for the exact-name prompt icon loader.
pub(crate) fn open_prompt_pk3(file: fs::File) -> Result<ZipArchive<impl Read + io::Seek>> {
    pk3::open_optional(pk3::Handle::plain(file))
}

impl Assets {
    /// Pre-S7 save identity of all top-level PK3s, before any language overlay.
    pub fn fingerprint(&mut self) -> Result<String> {
        Ok(self.content_fingerprint.clone())
    }

    pub fn available_languages(base: &Path) -> Vec<PackLanguage> {
        let Ok(loc) = fs::read_dir(base.join("loc")) else { return Vec::new() };
        let mut languages = loc
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let language = PackLanguage::from_filename(entry.file_name().to_str()?)?;
                let path = entry.path();
                if !path.is_file() {
                    return None;
                }
                // Check the central directory without reading any payloads.
                let file = pk3::Handle::open(&path).ok()?;
                pk3::open_mounted_configured(file, &path, false, false, 0).ok()?;
                Some(language)
            })
            .collect::<Vec<_>>();
        languages.sort_by_cached_key(|pack| {
            (pack.filename().to_ascii_lowercase(), pack.filename().to_owned())
        });
        languages
    }
    /// The original mount, used by tests and tools; the game mounts through `open_configured`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(base: &Path) -> Result<Self> {
        Self::open_configured(base, false, false, None)
    }
    /// Mount with `pk3_reopen_on_enodev`. The recovery exists on Vita (and in unit tests);
    /// elsewhere the key is accepted and the original I/O path is kept.
    #[cfg(test)]
    pub fn open_with(base: &Path, reopen: bool) -> Result<Self> {
        Self::open_configured(base, reopen, false, None)
    }

    pub fn open_configured(
        base: &Path,
        reopen: bool,
        buffered: bool,
        language: Option<PackLanguage>,
    ) -> Result<Self> {
        Self::open_windowed(base, reopen, buffered, 0, language)
    }

    /// `open_configured` plus `load_read_window_kib`, as bytes: the largest sequential fill of
    /// the per-thread read window during a load. 0 keeps the original read path.
    pub fn open_windowed(
        base: &Path,
        reopen: bool,
        buffered: bool,
        read_window: usize,
        language: Option<PackLanguage>,
    ) -> Result<Self> {
        let reopen = reopen && cfg!(any(target_os = "vita", test));
        let mount_start=std::time::Instant::now();
        eprintln!("[lg/startup] pk3_mount begin data={}",base.display());
        let mut paths = fs::read_dir(base)
            .with_context(|| {
                format!(
                    "Cannot read game data at {}. Pass --data <base folder>.",
                    base.display()
                )
            })?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|s| s.eq_ignore_ascii_case("pk3")))
            .collect::<Vec<_>>();
        eprintln!("[lg/startup] pk3_directory done packs={} elapsed_ms={:.3}",paths.len(),mount_start.elapsed().as_secs_f64()*1000.);
        if paths.is_empty() {
            bail!("No PK3 archives found in {}", base.display());
        }
        // Match the pre-S7 stable sort exactly, including directory order for
        // equal (case-only variant) names. Last normalized member wins below.
        paths.sort_by_key(|p| p.file_name().unwrap_or_default().to_ascii_lowercase());
        let mut retail = retail_pack_mask(&paths);
        let mut save_entries = retail.contains(&false).then(PackIndex::new);
        let base_count = paths.len();
        let legacy_pack = language.as_ref()
            .map(PackLanguage::legacy_encoding)
            .filter(|&encoding| encoding != LegacyTextEncoding::Windows1252)
            .map(|encoding| (retail.iter().filter(|&&mount| mount).count(), encoding));
        if let Some(language) = language {
            paths.push(base.join("loc").join(language.filename()));
            retail.push(true);
        }
        let mut entries = PackIndex::new();
        let mut packs = Vec::new();
        let mut mounted_paths = Vec::new();
        let mut content_fingerprint = None;
        for (index, (path, mount)) in paths.into_iter().zip(retail).enumerate() {
            if index == base_count {
                content_fingerprint = Some(corpus_fingerprint(save_entries.as_ref().unwrap_or(&entries)));
                save_entries = None;
            }
            let start=std::time::Instant::now();
            eprintln!("[lg/startup] pk3_open begin file={}",path.display());
            let opened = (|| {
                let file = pk3::Handle::open(&path)?;
                eprintln!("[lg/startup] pk3_open done elapsed_ms={:.3}; central_directory begin",start.elapsed().as_secs_f64()*1000.);
                if mount {
                    pk3::open_mounted_configured(file, &path, reopen, buffered, read_window)
                        .map(|(pack, metadata)| (Some(pack), metadata))
                } else {
                    pk3::optional_metadata(file).map(|metadata| (None, metadata))
                }.with_context(|| format!("Invalid PK3: {}", path.display()))
            })();
            let (pack, metadata) = match opened {
                Ok(archive) => archive,
                // An unreadable extra could never produce a pre-S7 save. It
                // must not prevent startup or the icon loader's glyph fallback.
                Err(error) if !mount => {
                    eprintln!("[lg/pk3] save metadata skipped file={} error={error:#}", path.display());
                    continue;
                }
                Err(error) => return Err(error),
            };
            let p = packs.len();
            let total = metadata.len();
            eprintln!("[lg/startup] pk3_central_directory done entries={total} elapsed_ms={:.3}; index begin",start.elapsed().as_secs_f64()*1000.);
            let index_start = std::time::Instant::now();
            for (i, entry) in metadata.into_iter().enumerate() {
                if !entry.name.ends_with(['/', '\\']) {
                    let name = normalize(&entry.name);
                    if let Some(catalog) = &mut save_entries {
                        catalog.insert(name.clone(), (index, i, entry.size, entry.crc));
                    }
                    if mount {
                        entries.insert(name, (p, i, entry.size, entry.crc));
                    }
                }
                if (i+1)%1024==0 || i+1==total {
                    eprintln!("[lg/startup] pk3_index progress={}/{} elapsed_ms={:.3}",i+1,total,start.elapsed().as_secs_f64()*1000.);
                }
            }
            eprintln!("[lg/startup] pk3_index done entries={total} elapsed_ms={:.3}", index_start.elapsed().as_secs_f64()*1000.);
            if let Some(pack) = pack {
                packs.push(pack);
                mounted_paths.push(path);
            } else {
                eprintln!("[lg/pk3] save metadata only file={}", path.display());
            }
        }
        if packs.is_empty() {
            bail!("No usable PK3 archives found in {}", base.display());
        }
        let content_fingerprint = content_fingerprint
            .unwrap_or_else(|| corpus_fingerprint(save_entries.as_ref().unwrap_or(&entries)));
        eprintln!("[lg/startup] pk3_mount done packs={} names={} elapsed_ms={:.3}",packs.len(),entries.len(),mount_start.elapsed().as_secs_f64()*1000.);
        if read_window > 0 {
            eprintln!("[lg/startup] pk3_read_window kib={}", read_window / 1024);
        }
        pk3::read_stats::report("pk3_mount");
        Ok(Self {
            packs,
            paths: mounted_paths,
            reopen,
            entries,
            base: base.to_path_buf(),
            content_fingerprint,
            legacy_pack,
            art_read_cache: None,
            parsed_load: None,
            material_specs: None,
        })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(&normalize(name))
    }
    /// A partial translation must not change the decoding of entries inherited from the base.
    pub(crate) fn text_encoding(&self, name: &str) -> LegacyTextEncoding {
        match self.legacy_pack {
            Some((pack, encoding))
                if self.entries.get(&normalize(name)).is_some_and(|entry| entry.0 == pack) => encoding,
            _ => LegacyTextEncoding::Windows1252,
        }
    }
    pub(crate) fn entry_size(&self, name: &str) -> Option<u64> {
        self.entries.get(&normalize(name)).map(|&(_, _, size, _)| size)
    }
    pub fn pack_count(&self) -> usize {
        self.packs.len()
    }
    /// Stream an override-resolved entry through a bounded ZIP reader.
    pub fn open_stream(&mut self, name: &str) -> Result<EntryReader> {
        restart_once(name, || self.open_stream_once(name))
    }
    fn open_stream_once(&mut self, name: &str) -> Result<EntryReader> {
        let &(p, i, size, crc) = self
            .entries
            .get(&normalize(name))
            .with_context(|| format!("Asset not found: {name}"))?;
        let entry = self.packs[p].by_index(i)?;
        if entry.size() > MAX_ENTRY {
            bail!("Asset exceeds 128 MiB limit: {name}");
        }
        Ok(EntryReader {
            pack: self.paths[p].clone(),
            reopen: self.reopen,
            entry_index: i,
            name: entry.name().to_owned(),
            size,
            crc,
            stream: None,
            usage: Arc::new(StreamUse {
                live: AtomicUsize::new(0),
                peak: Arc::new(AtomicUsize::new(0)),
            }),
        })
    }
    /// A seekable, bounded reader over an override-resolved Stored or Deflate member, on its
    /// own descriptor (re-opened after ENODEV when the mount has `pk3_reopen_on_enodev`). It
    /// holds about 96 KiB of buffers plus the inflater's state, never the inflated file.
    pub(crate) fn open_member_stream(&mut self, name: &str) -> Result<MemberStream> {
        restart_once(name, || self.open_member_stream_once(name))
    }
    fn open_member_stream_once(&mut self, name: &str) -> Result<MemberStream> {
        let &(p, i, size, crc) = self
            .entries
            .get(&normalize(name))
            .with_context(|| format!("Asset not found: {name}"))?;
        // The raw view parses the local header without building a decompressor.
        let entry = self.packs[p].by_index_raw(i)?;
        let codec = match entry.compression() {
            zip::CompressionMethod::Stored => pk3::Codec::Stored,
            zip::CompressionMethod::Deflated => pk3::Codec::Deflated,
            other => bail!("Cannot stream {name}: compression {other:?}"),
        };
        anyhow::ensure!(entry.size() == size && entry.crc32() == crc,
            "PK3 member changed since mount: {name}");
        let placement = pk3::Placement {
            path: self.paths[p].clone(),
            codec,
            header_start: entry.header_start(),
            data_start: entry.data_start(),
            packed: entry.compressed_size(),
            size,
            crc: Some(crc),
            central: Some((i, entry.central_header_start())),
        };
        drop(entry);
        MemberStream::open(placement, self.reopen).with_context(|| format!("Streaming {name}"))
    }
    pub(crate) fn with_art_read_cache<T>(&mut self, load: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        debug_assert!(self.art_read_cache.is_none());
        self.art_read_cache = Some(ArtReadCache::default());
        let result = load(self);
        let cache = self.art_read_cache.take().unwrap();
        println!("[lg/art-read-cache] hits={} retained_bytes={}", cache.hits, cache.bytes);
        result
    }

    pub(crate) fn with_parsed_load<T>(&mut self, load: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        #[cfg(feature = "vita_renderer")]
        let enabled = crate::render::vita_renderer::config().load_fast_r3;
        #[cfg(not(feature = "vita_renderer"))]
        let enabled = false;
        if !enabled || self.parsed_load.is_some() {
            return load(self);
        }
        self.parsed_load = Some(Box::default());
        let result = load(self);
        let cache = self.parsed_load.take().unwrap();
        println!("[lg/parsed-load] tik={} skb={} ska={} tan={} hits",
                 cache.definition.hits, cache.skeleton.hits, cache.animation.hits, cache.tan.hits);
        result
    }

    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let _timing = crate::startup::WorkTimer::new(crate::startup::Work::AssetRead);
        let late = (crate::spike_log::on() && !crate::startup::in_phase()).then(std::time::Instant::now);
        let hit = self.art_read_cache.as_mut().and_then(|cache| cache.get(name));
        let result = match hit {
            Some(data) => Ok(data),
            None => {
                let read = self.read_limited(name, MAX_ENTRY);
                if let (Some(cache), Ok(data)) = (&mut self.art_read_cache, &read) {
                    cache.insert(name, data);
                }
                read
            }
        };
        if let Some(start) = late {
            crate::spike_log::late(crate::startup::Work::AssetRead as usize, start.elapsed().as_secs_f64() * 1000.,
                Some(name), result.as_ref().ok().map(Vec::len));
        }
        result
    }
    pub(crate) fn read_limited(&mut self, name: &str, limit: u64) -> Result<Vec<u8>> {
        restart_once(name, || self.read_member(name, limit))
    }
    fn read_member(&mut self, name: &str, limit: u64) -> Result<Vec<u8>> {
        let &(p, i, _, _) = self
            .entries
            .get(&normalize(name))
            .with_context(|| format!("Asset not found: {name}"))?;
        let entry = self.packs[p].by_index(i)?;
        if entry.size() > limit {
            bail!("Asset exceeds read limit: {name}");
        }
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry
            .take(limit + 1)
            .read_to_end(&mut data)
            .with_context(|| format!("Reading {name}"))?;
        if data.len() as u64 > limit {
            bail!("Expanded asset exceeds limit: {name}");
        }
        #[cfg(not(target_os = "vita"))]
        read_digest::note(name, &data);
        Ok(data)
    }
    pub fn maps(&self) -> Vec<String> {
        self.names()
            .filter(|n| n.starts_with("maps/") && n.ends_with(".bsp"))
            .map(|n| {
                n.trim_start_matches("maps/")
                    .trim_end_matches(".bsp")
                    .to_owned()
            })
            .collect()
    }
}
/// Run a member operation again, once, when the pack's descriptor was replaced after it had
/// delivered part of the member: the second run reads all of it from the new descriptor.
fn restart_once<T>(name: &str, mut run: impl FnMut() -> Result<T>) -> Result<T> {
    match run() {
        Err(error) if pk3::is_member_restart(&error) => restart_member(name, run),
        result => result,
    }
}
#[inline(never)]
#[cold]
fn restart_member<T>(name: &str, mut run: impl FnMut() -> Result<T>) -> Result<T> {
    eprintln!("[lg/pk3] member read restarted after a reopen: {name}");
    run()
}

/// Host proof only: `LOOKING_GLASS_ASSET_READ_DIGEST=<file>` appends one line per pack entry
/// read through `read_limited`: the normalized name, the byte count and the SHA-256 of the bytes
/// returned. Two runs that differ only in a read setting can then be compared line by line.
#[cfg(not(target_os = "vita"))]
mod read_digest {
    use std::{io::Write, sync::{Mutex, OnceLock}};
    static OUT: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    pub(super) fn note(name: &str, data: &[u8]) {
        let out = OUT.get_or_init(|| {
            let path = std::env::var_os("LOOKING_GLASS_ASSET_READ_DIGEST")?;
            let file = std::fs::OpenOptions::new().create(true).append(true).open(path)
                .expect("LOOKING_GLASS_ASSET_READ_DIGEST must name a writable file");
            Some(Mutex::new(file))
        });
        let Some(out) = out else { return };
        use sha2::{Digest, Sha256};
        let line = format!("{}\t{}\t{:x}\n", super::normalize(name), data.len(), Sha256::digest(data));
        out.lock().unwrap().write_all(line.as_bytes()).expect("asset read digest write");
    }
}
// zip 0.6.6's ZipFile erases Send on its borrowed reader. Keep it entirely on
// one worker thread; only owned chunks cross the bounded channel. This also lets
// a stream can outlive the mount without borrowing Assets.
const STREAM_CHUNK: usize = 32 * 1024;
struct StreamUse {
    live: AtomicUsize,
    peak: Arc<AtomicUsize>,
}
impl StreamUse {
    fn reserve(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let now = self.live.fetch_add(bytes, Ordering::Relaxed) + bytes;
        let mut seen = self.peak.load(Ordering::Relaxed);
        while now > seen {
            match self.peak.compare_exchange_weak(
                seen,
                now,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => seen = actual,
            }
        }
    }
    fn release(&self, bytes: usize) {
        if bytes > 0 {
            self.live.fetch_sub(bytes, Ordering::Relaxed);
        }
    }
}
struct EntryStream {
    receiver: Option<mpsc::Receiver<io::Result<Vec<u8>>>>,
    buffer: Cursor<Vec<u8>>,
    worker: Option<JoinHandle<()>>,
    finished: bool,
    usage: Arc<StreamUse>,
}
impl Drop for EntryStream {
    fn drop(&mut self) {
        let leftover = std::mem::replace(&mut self.buffer, Cursor::new(Vec::new()));
        self.usage.release(leftover.into_inner().capacity());
        // Disconnect before joining so a producer blocked on send can exit.
        if let Some(receiver) = self.receiver.take() {
            while let Ok(message) = receiver.try_recv() {
                if let Ok(bytes) = message {
                    self.usage.release(bytes.capacity());
                }
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub(crate) struct EntryReader {
    pack: PathBuf,
    reopen: bool,
    entry_index: usize,
    name: String,
    size: u64,
    crc: u32,
    stream: Option<EntryStream>,
    usage: Arc<StreamUse>,
}
impl EntryReader {
    #[cfg(test)]
    fn peak_bytes(&self) -> usize {
        self.usage.peak.load(Ordering::Relaxed)
    }
    #[cfg(target_os = "vita")]
    pub(crate) fn peak_counter(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.usage.peak)
    }
    fn start(&mut self) -> io::Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let pack = self.pack.clone();
        let reopen = self.reopen;
        let entry_index = self.entry_index;
        let name = self.name.clone();
        let (size, crc) = (self.size, self.crc);
        let usage = Arc::clone(&self.usage);
        // std's default thread stack on Vita is not a settled size: one port
        // reports 64 KiB, the std we read reserves 2 MiB. Pin 256 KiB so ZIP
        // inflate on this worker does not depend on that default.
        let worker = thread::Builder::new()
            .stack_size(256 * 1024)
            .name("asset-stream".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let mut archive = ZipArchive::new(pk3::PackReader::open(&pack, reopen)?)?;
                    // ZIPs may contain the same spelling twice. Use the same
                    // central-directory member as the in-memory asset lookup.
                    let mut entry = archive.by_index(entry_index)?;
                    anyhow::ensure!(
                        entry.name() == name && entry.size() == size && entry.crc32() == crc,
                        "PK3 member changed since mount: {name}"
                    );
                    loop {
                        let mut bytes = vec![0; STREAM_CHUNK];
                        let count = entry.read(&mut bytes)?;
                        if count == 0 {
                            let _ = sender.send(Ok(Vec::new()));
                            return Ok(());
                        }
                        bytes.truncate(count);
                        let reserved = bytes.capacity();
                        usage.reserve(reserved);
                        if sender.send(Ok(bytes)).is_err() {
                            usage.release(reserved);
                            return Ok(());
                        }
                    }
                };
                if let Err(error) = run() {
                    let _ = sender.send(Err(io::Error::new(io::ErrorKind::InvalidData, error)));
                }
            })?;
        self.stream = Some(EntryStream {
            receiver: Some(receiver),
            buffer: Cursor::new(Vec::new()),
            worker: Some(worker),
            finished: false,
            usage: Arc::clone(&self.usage),
        });
        Ok(())
    }
}
impl Read for EntryReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.stream.is_none() {
            self.start()?;
        }
        let stream = self.stream.as_mut().unwrap();
        loop {
            let count = stream.buffer.read(output)?;
            if count > 0 {
                return Ok(count);
            }
            if stream.finished {
                return Ok(0);
            }
            let bytes = stream
                .receiver
                .as_ref()
                .unwrap()
                .recv()
                .map_err(|_| io::Error::other("Asset reader worker stopped"))??;
            stream.finished = bytes.is_empty();
            let previous = std::mem::replace(&mut stream.buffer, Cursor::new(bytes));
            stream.usage.release(previous.into_inner().capacity());
        }
    }
}
/// Host tests: mount only the private retail pack so fault injection is isolated from the
/// installation. Return `None` if no test data is configured or found.
#[cfg(test)]
pub(crate) fn retail_pak2(label: &str, reopen: bool) -> Option<(crate::config_input::TestDir, PathBuf, Assets)> {
    let real = ["LOOKING_GLASS_TEST_DATA", "ALICE_BASE_DIR"].into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(["HOME", "USERPROFILE"].into_iter().filter_map(std::env::var_os)
            .map(|home| Path::new(&home).join("vita-work/alice-data/Alice1/bin/base")))
        .chain(["E:/Tools/Alice/Alice1_2011_vanilla/Alice1/bin/base",
            "/mnt/e/Tools/Alice/Alice1_2011_vanilla/Alice1/bin/base"].into_iter()
            .map(PathBuf::from))
        .map(|base| base.join("pak2.pk3"))
        .find(|pack| pack.is_file());
    let Some(real) = real else {
        eprintln!("skipping retail pak2.pk3 check: set LOOKING_GLASS_TEST_DATA to the retail base directory");
        return None;
    };
    let dir = crate::config_input::TestDir::new(label);
    let pack = dir.0.join("pak2.pk3");
    // A copy also works on Windows accounts without permission to create symlinks.
    fs::copy(&real, &pack).unwrap();
    let assets = Assets::open_with(&dir.0, reopen).unwrap();
    Some((dir, pack, assets))
}
/// Host tests outside this module: simulated PS-button suspends for descriptors opened on
/// `path` after this call (see `pk3::faults`).
#[cfg(test)]
pub(crate) struct Suspender(Arc<pk3::faults::Plan>);
#[cfg(test)]
impl Suspender {
    pub(crate) fn install(path: &Path) -> Self {
        Self(pk3::faults::install(path))
    }
    pub(crate) fn suspend(&self) {
        self.0.suspend()
    }
    pub(crate) fn set_unavailable(&self, unavailable: bool) {
        self.0.persistent.store(unavailable, Ordering::SeqCst);
    }
    /// Let the next descriptor read complete, then fail its following payload read.
    pub(crate) fn suspend_reads_after_next_read(&self) {
        self.0.stale_seek.store(false, Ordering::SeqCst);
        self.0.suspend_after_reads.store(1, Ordering::SeqCst);
    }
    pub(crate) fn successful_reads(&self) -> usize {
        self.0.reads.load(Ordering::SeqCst)
    }
    /// Suspends so far.
    pub(crate) fn count(&self) -> u64 {
        self.0.generation()
    }
}
fn normalize(s: &str) -> String {
    s.replace('\\', "/").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Write};
    fn pack(path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
        let mut archive = zip::ZipWriter::new(File::create(path)?);
        for &(name, bytes) in entries {
            archive.start_file(name, zip::write::FileOptions::default())?;
            archive.write_all(bytes)?;
        }
        archive.finish()?;
        Ok(())
    }

    #[test]
    fn s7_exact_retail_name_wins_over_case_only_duplicate() -> Result<()> {
        let scratch = crate::config_input::TestDir::new("retail-case");
        let base = &scratch.0;
        pack(&base.join("pak0.pk3"), &[("retail", b"original")])?;
        let duplicate = base.join("PAK0.PK3");
        match File::options().write(true).create_new(true).open(&duplicate) {
            Ok(mut file) => file.write_all(b"corrupt duplicate")?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        let mut assets = Assets::open(base)?;
        assert_eq!(assets.pack_count(), 1);
        assert_eq!(assets.read("retail")?, b"original");
        // A valid impostor must not contribute even otherwise new names.
        pack(&duplicate, &[("retail", b"impostor"), ("bonus", b"ignored")])?;
        let mut assets = Assets::open(base)?;
        assert_eq!(assets.pack_count(), 1);
        assert_eq!(assets.read("retail")?, b"original");
        assert!(!assets.contains("bonus"));
        Ok(())
    }

    #[test]
    fn s7_ambiguous_case_variants_do_not_mount() {
        let paths = ["PAK0.PK3", "Pak0.pk3", "PAK2.PK3", "pak6.pk3"].map(PathBuf::from);
        assert_eq!(retail_pack_mask(&paths), [false, false, true, false]);
    }

    #[test]
    fn s7_optional_payloads_never_enter_asset_lookups() -> Result<()> {
        let scratch = crate::config_input::TestDir::new("optional-isolation");
        let base = &scratch.0;
        pack(&base.join("pak0.pk3"), &[
            ("scripts/z-retail.shader", b"textures/wall\n{\n {\n map textures/wall.tga\n }\n}\n"),
            ("textures/wall.tga", b"retail art"),
            ("shared", b"retail"),
        ])?;
        let stock_identity = Assets::open(base)?.fingerprint()?;
        fs::create_dir(base.join("loc"))?;
        pack(&base.join("loc/base_f.pk3"), &[("shared", b"locale")])?;
        fs::write(base.join("00-corrupt.pk3"), b"invalid archive")?;
        for filename in ["pak6_ps3_buttons.pk3", "pak6_VorpalFix.pk3", "pak5.pk3", "zzz.pk3"] {
            // pak5 is an alias only when the canonical retail slot is empty.
            pack(&base.join(filename), &[
                ("scripts/A-extra.SHADER", b"textures/wall\n{\n {\n map textures/optional.tga\n }\n}\n"),
                ("textures/wall.ftx", b"same-stem precedence candidate"),
                ("maps/gvillage.snd", b"audio definition"),
                ("maps/gvillage.mus", b"music definition"),
                ("maps/extra.scr", b"script"),
                ("cross_button_ps3.tga", b"icon payload"),
                ("SHARED", b"not retail or locale"),
            ])?;
        }
        pack(&base.join("pak5_mod.pk3"), &[])?;
        let mut assets = Assets::open_configured(base, false, false, Some(PackLanguage::French))?;
        assert_eq!(assets.pack_count(), 3);
        assert_eq!(assets.names().collect::<Vec<_>>(), ["scripts/z-retail.shader", "shared", "textures/wall.tga"]);
        assert_eq!(assets.read("shared")?, b"locale");
        assert!(assets.open_stream("textures/wall.ftx").is_err());
        let materials = crate::texture::read_materials(&mut assets)?;
        assert_eq!(materials["textures/wall"].stages[0].images, ["textures/wall.tga"]);
        assert_ne!(assets.fingerprint()?, stock_identity);
        assert_eq!(assets.fingerprint()?, Assets::open(base)?.fingerprint()?);
        Ok(())
    }

    #[test]
    fn s7_retail_duplicate_members_stream_the_selected_entry() -> Result<()> {
        let scratch = crate::config_input::TestDir::new("retail-duplicate-member");
        pack(&scratch.0.join("pak0.pk3"), &[
            ("bonus/new", b"first member"),
            ("bonus/new", b"duplicate member"),
        ])?;
        let mut assets = Assets::open(&scratch.0)?;
        assert_eq!(assets.read("BONUS\\NEW")?, b"duplicate member");
        let mut streamed = Vec::new();
        assets.open_stream("BONUS\\NEW")?.read_to_end(&mut streamed)?;
        assert_eq!(streamed, b"duplicate member");
        Ok(())
    }

    #[test]
    #[ignore = "requires user-supplied PK3s; set LG_PK3_TEST_DATA"]
    fn real_pk3_metadata_identity_and_phase_timings() -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::time::Instant;
        let base = PathBuf::from(std::env::var("LG_PK3_TEST_DATA")?);
        let mut paths = fs::read_dir(&base)?.map(|e| e.map(|e| e.path()))
            .collect::<io::Result<Vec<_>>>()?;
        paths.retain(|p| p.extension().is_some_and(|s| s.eq_ignore_ascii_case("pk3")));
        paths.sort_by_key(|p| p.file_name().unwrap_or_default().to_ascii_lowercase());
        assert!(!paths.is_empty() && retail_pack_mask(&paths).into_iter().all(|mount| mount),
            "Set LG_PK3_TEST_DATA to a retail-only base for this mount benchmark");
        let mut reference_identity = String::new();
        let mut reference_names = Vec::new();
        for run in 0..5 {
            let mut old_packs = Vec::new();
            let mut old_entries = BTreeMap::new();
            let mut new_entries = BTreeMap::new();
            let mut phases = [0.; 5];
            for (p, path) in paths.iter().enumerate() {
                let start = Instant::now();
                let mut old = ZipArchive::new(File::open(path)?)?;
                let old_cd = start.elapsed().as_secs_f64() * 1000.;
                let start = Instant::now();
                for i in 0..old.len() {
                    let e = old.by_index(i)?;
                    if !e.is_dir() { old_entries.insert(normalize(e.name()), (p, i)); }
                }
                let old_index = start.elapsed().as_secs_f64() * 1000.;
                let start = Instant::now();
                let (mut new, metadata, reads) = pk3::open_counted(File::open(path)?)?;
                let new_cd = start.elapsed().as_secs_f64() * 1000.;
                assert!(reads <= 2, "{} used {reads} reads during directory + metadata", path.display());
                let start = Instant::now();
                for (i, e) in metadata.iter().enumerate() {
                    if !e.name.ends_with(['/', '\\']) {
                        new_entries.insert(normalize(&e.name), (p, i, e.size, e.crc));
                    }
                }
                let new_index = start.elapsed().as_secs_f64() * 1000.;
                // Verify every entry, in directory order, including overridden
                // entries and directories. Local data offsets are checked too.
                if run == 0 {
                    assert_eq!(old.len(), metadata.len());
                    for (i, e) in metadata.iter().enumerate() {
                        let a = old.by_index(i)?;
                        let b = new.by_index(i)?;
                        assert_eq!(e.name, a.name());
                        assert_eq!((e.size, e.crc, e.compressed_size, e.header_start, e.central_start),
                            (a.size(), a.crc32(), a.compressed_size(), a.header_start(), a.central_header_start()));
                        assert_eq!((b.name(), b.size(), b.crc32(), b.compressed_size(), b.header_start(), b.data_start()),
                            (a.name(), a.size(), a.crc32(), a.compressed_size(), a.header_start(), a.data_start()));
                    }
                }
                eprintln!("[j6/bench] run={run} pack={} entries={} central_ms={old_cd:.3}->{new_cd:.3} index_ms={old_index:.3}->{new_index:.3}", path.file_name().unwrap().to_string_lossy(), old.len());
                for (sum, ms) in phases.iter_mut().zip([old_cd, new_cd, old_index, new_index]) { *sum += ms; }
                old_packs.push(old);
            }
            let start = Instant::now();
            let mut hash = Sha256::new();
            for (name, &(p, i)) in &old_entries {
                let e = old_packs[p].by_index(i)?;
                hash.update((name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                hash.update(e.size().to_le_bytes());
                hash.update(e.crc32().to_le_bytes());
            }
            phases[4] = start.elapsed().as_secs_f64() * 1000.;
            let expected = format!("{:x}", hash.finalize());
            assert_eq!(old_entries.iter().map(|(n, &(p, i))| (n, p, i)).collect::<Vec<_>>(),
                new_entries.iter().map(|(n, &(p, i, _, _))| (n, p, i)).collect::<Vec<_>>());
            let mut assets = Assets::open(&base)?;
            assert_eq!(
                assets.entries.iter().filter(|(_, location)| location.0 < paths.len()).collect::<Vec<_>>(),
                new_entries.iter().collect::<Vec<_>>(),
            );
            let start = Instant::now();
            assert_eq!(assets.fingerprint()?, expected);
            let identity_ms = start.elapsed().as_secs_f64() * 1000.;
            eprintln!("[j6/bench] totals run={run} names={} central_ms={:.3}->{:.3} index_ms={:.3}->{:.3} identity_ms={:.3}->{identity_ms:.3} identity={expected}", old_entries.len(), phases[0], phases[1], phases[2], phases[3], phases[4]);
            reference_identity = expected;
            reference_names = old_entries.keys().cloned().collect();
            // Verify real decompression through both readers, outside timing.
            if run == 0 {
                for name in ["maps/gvillage.bsp", "ui/main.urc", "ui/loadsave.urc", "ui/quit.urc"] {
                    let &(p, i) = old_entries.get(name).context("Missing test asset")?;
                    let mut bytes = Vec::new();
                    old_packs[p].by_index(i)?.read_to_end(&mut bytes)?;
                    assert_eq!(assets.read(name)?, bytes);
                }
            }
        }
        assert_eq!(reference_names.len(), 10_221);
        eprintln!("[j6/proof] identity={reference_identity} resolved_names={}", reference_names.len());
        Ok(())
    }
    #[test]
    fn discovers_and_mounts_dynamic_language_packs_without_changing_the_base_identity() -> Result<()> {
        use crate::story::read_subtitles;
        const LINE: &str = "sound/character/test.wav";
        const SHARED: &str = "dialog/shared.tlk";
        const BASE_ONLY: &str = "dialog/base_only.tlk";

        fn pack(path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
            let mut archive = zip::ZipWriter::new(File::create(path)?);
            for &(name, bytes) in entries {
                archive.start_file(name, zip::write::FileOptions::default())?;
                archive.write_all(bytes)?;
            }
            archive.finish()?;
            Ok(())
        }

        let scratch = crate::config_input::TestDir::new("dynamic-language");
        let base = &scratch.0;
        pack(&base.join("pak0.pk3"), &[
            (SHARED, b"\"sound/character/test.wav\"\nEnglish"),
            (BASE_ONLY, b"\"sound/character/test.wav\"\nmar\xec"),
        ])?;
        let identity = Assets::open(base)?.fingerprint()?;
        assert!(Assets::available_languages(base).is_empty());

        let loc = base.join("loc");
        fs::create_dir(&loc)?;
        fs::create_dir(loc.join("folder.pk3"))?;
        fs::write(loc.join("corrupt.pk3"), b"Not a PK3 archive")?;
        assert!(PackLanguage::from_filename("../custom_pack.pk3").is_none());
        pack(&loc.join("invalid..name.pk3"), &[])?;
        pack(&loc.join("ignore.zip"), &[])?;
        for (filename, tlk) in [
            ("pak5_italiano.pk3", &b"\"sound/character/test.wav\"\n\xe8 \xec \xf9"[..]),
            ("pak5_dutch2.pk3", &b"\"sound/character/test.wav\"\nNiet treuzelen: \xeb"[..]),
            ("custom_pack.pk3", &b"\"sound/character/test.wav\"\nA custom line"[..]),
            ("czech.pk3", &b"\"sound/character/test.wav\"\r\r\nZn\xe1m\xe1 tv\xe1\xf8"[..]),
            ("Extra.PK3", &b"\"sound/character/test.wav\"\nMixed-case extension"[..]),
            ("russian.pk3", &b"\"sound/character/test.wav\"\n\xc0\xeb\xe8\xf1\xe0 \xa8\xb8"[..]),
        ] {
            pack(&loc.join(filename), &[(SHARED, tlk)])?;
        }

        let expected = [
            ("custom_pack.pk3", "A custom line"),
            ("czech.pk3", "Známá tvář"),
            ("Extra.PK3", "Mixed-case extension"),
            ("pak5_dutch2.pk3", "Niet treuzelen: ë"),
            ("pak5_italiano.pk3", "è ì ù"),
            ("russian.pk3", "Алиса Ёё"),
        ];
        let available = Assets::available_languages(base);
        assert_eq!(available.iter().map(PackLanguage::filename).collect::<Vec<_>>(),
            expected.map(|(filename, _)| filename));
        for (language, (_, line)) in available.into_iter().zip(expected) {
            let mut assets = Assets::open_configured(base, false, false, Some(language))?;
            assert_eq!(read_subtitles(&mut assets, SHARED)?[LINE], line);
            // Entries inherited from the base keep Windows-1252, even under a Russian pack.
            assert_eq!(read_subtitles(&mut assets, "DIALOG/BASE_ONLY.TLK")?[LINE], "marì");
            assert_eq!(assets.fingerprint()?, identity);
        }
        let mut english = Assets::open(base)?;
        assert_eq!(english.pack_count(), 1);
        assert_eq!(read_subtitles(&mut english, SHARED)?[LINE], "English");
        assert_eq!(english.fingerprint()?, identity);
        Ok(())
    }

    #[test]
    fn classifies_language_aliases_case_insensitively() {
        for (expected, stems) in [
            ("French", "base_f french"),
            ("German", "base_g german"),
            ("Spanish", "base_s spanish"),
            ("Dutch", "pak5_dutch2 dutch base_d base_nl nl"),
            ("Italian", "pak5_italiano-v2 italian italiano base_i it"),
            ("Czech", "czech cestina base_cs cs"),
            ("Hungarian", "hungarian magyar hun base_hu hu"),
            ("Polish", "polish polski base_pl pl"),
            ("Portuguese", "portuguese ptbr base_pt pt"),
            ("Russian", "russian base_ru ru"),
            ("Japanese", "japanese base_j jp"),
            ("Slovak", "slovak base_sk"),
            ("Croatian", "croatian base_hr"),
            ("Slovenian", "slovenian base_sl"),
            ("Romanian", "romanian base_ro"),
        ] {
            for stem in stems.split_whitespace() {
                let filename: PackFilename = format!("{}.PK3", stem.to_uppercase()).try_into().unwrap();
                let language = PackLanguage::Custom(filename.clone());
                assert_eq!(PackLanguage::label_for_filename(&filename), expected);
                let central = matches!(expected,
                    "Czech" | "Hungarian" | "Polish" | "Slovak" | "Croatian" | "Slovenian" | "Romanian");
                assert_eq!(language.legacy_encoding(), match expected {
                    "Russian" => LegacyTextEncoding::Windows1251,
                    _ if central => LegacyTextEncoding::Windows1250,
                    _ => LegacyTextEncoding::Windows1252,
                }, "{stem}");
            }
        }
        let filename = "PaK5_CUSTOM-pack.pk3".to_owned().try_into().unwrap();
        assert_eq!(PackLanguage::label_for_filename(&filename), "Custom Pack");
    }

    #[test]
    #[ignore = "requires the original FR/DE/ES data packs in LOOKING_GLASS_TEST_DATA"]
    fn localized_tlk_glyph_coverage() -> Result<()> {
        let base = PathBuf::from(std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Set LOOKING_GLASS_TEST_DATA")?);
        let mut english = Assets::open(&base)?;
        let identity = english.fingerprint()?;
        for (language, expected_tlk, expected_text) in [
            (PackLanguage::French, 43, 0), (PackLanguage::German, 43, 1), (PackLanguage::Spanish, 44, 0),
        ] {
            let mut catalog = ZipArchive::new(File::open(base.join("loc").join(language.filename()))?)?;
            let names: Vec<_> = catalog.file_names().map(normalize).collect();
            let mut assets = Assets::open_configured(&base, false, false, Some(language.clone()))?;
            assert_eq!(assets.fingerprint()?, identity);
            let body = crate::ui::FontMetrics::load(&mut assets, "verdana-12")?;
            let courier = crate::ui::FontMetrics::load(&mut assets, "courier-14")?;
            let mut menu = crate::ui::FontMetrics::load(&mut assets, "asrafel")?;
            menu.strip_high_placeholders();
            for choice in crate::preferences::LanguageChoice::ALL {
                for c in choice.label().chars() {
                    assert!(menu.glyph(c).is_some(), "Menu glyph {c:?}");
                }
            }
            for c in "Français Español".chars() {
                assert!(menu.glyph(c).or_else(|| courier.glyph(c)).is_some(), "Fallback glyph {c:?}");
            }
            let (mut tlk, mut txt, mut subtitles, mut accent_glyphs) = (0, 0, 0, 0);
            for name in names {
                if name.ends_with(".tlk") {
                    tlk += 1;
                } else if name.ends_with(".tlk.txt") {
                    txt += 1;
                } else {
                    continue;
                }
                let mut bytes = Vec::new();
                catalog.by_name(&name)?.read_to_end(&mut bytes)?;
                assert_eq!(assets.read(&name)?, bytes);
                let encoding = assets.text_encoding(&name);
                let decoded = crate::story::decode_localized_text(&bytes, encoding);
                assert!(!decoded.contains('\u{fffd}'), "{language:?} {name}: replacement character");
                let lines = crate::story::subtitles(&bytes, encoding);
                subtitles += lines.len();
                for c in decoded.chars().chain(lines.values().flat_map(|line| line.chars())) {
                    if c.is_whitespace() { continue; }
                    let resolved = body.resolve_glyph(Some(&courier), c);
                    if !c.is_ascii() {
                        assert_ne!(resolved, body.resolve_glyph(Some(&courier), '?'), "{language:?} {name}: generic fallback for {c:?}");
                    }
                    let glyph = resolved.map(|(_, rect)| rect);
                    assert!(glyph.is_some_and(|r| r.w > 0. && r.h > 0.), "{language:?} {name}: missing glyph {c:?}");
                    accent_glyphs += usize::from(!c.is_ascii());
                }
            }
            assert_eq!((tlk, txt), (expected_tlk, expected_text));
            assert!(subtitles > 0 && accent_glyphs > 0);
            println!("{language:?}: .tlk={tlk} .tlk.txt={txt} parsed_subtitles={subtitles} non_ascii_codepoints_checked={accent_glyphs} U+FFFD=0 missing_glyphs=0 fingerprint={identity}");
        }
        Ok(())
    }

    #[test]
    fn streaming_reports_crc_errors_and_can_be_dropped_early() -> Result<()> {
        use std::io::{Seek, SeekFrom};
        let dir = std::env::temp_dir().join(format!("looking-glass-stream-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("pak0.pk3");
        let mut archive = zip::ZipWriter::new(File::create(&path)?);
        archive.start_file("large.bin", zip::write::FileOptions::default())?;
        archive.write_all(&vec![7; STREAM_CHUNK * 8])?;
        archive.finish()?;
        let mut assets = Assets::open(&dir)?;
        // Producer may already be blocked on the bounded queue when its reader drops.
        let mut reader = assets.open_stream("large.bin")?;
        reader.read_exact(&mut [0; 1])?;
        drop(reader);
        let offset = assets.packs[0].by_name("large.bin")?.data_start();
        let mut file = fs::OpenOptions::new().write(true).open(&path)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&[8])?;
        drop(file);
        let mut reader = assets.open_stream("large.bin")?;
        assert!(io::copy(&mut reader, &mut io::sink()).is_err());
        drop(reader);
        drop(assets);
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn material_library_is_shared_per_mount_and_respects_pack_overrides() -> Result<()> {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("looking-glass-material-cache-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        for (name, image) in [("pak0.pk3", "old"), ("pak5.pk3", "new")] {
            let mut z = zip::ZipWriter::new(File::create(dir.join(name))?);
            z.start_file("scripts/test.shader", zip::write::FileOptions::default())?;
            z.write_all(format!("test\n{{\n{{\nmap {image}\n}}\n}}\n").as_bytes())?;
            z.finish()?;
        }
        let mut a = Assets::open(&dir)?;
        let first = crate::texture::read_materials(&mut a)?;
        assert_eq!(first["test"].candidates, ["new"]);
        let again = crate::texture::read_materials(&mut a)?;
        assert!(std::rc::Rc::ptr_eq(&first, &again));
        let mut other = Assets::open(&dir)?;
        let independent = crate::texture::read_materials(&mut other)?;
        assert!(!std::rc::Rc::ptr_eq(&first, &independent));
        drop((a, other));
        fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn later_pack_wins_and_paths_are_case_insensitive() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("looking-glass-vfs-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        for (name, value) in [("pak0.pk3", b"old"), ("pak5.pk3", b"new")] {
            let mut z = zip::ZipWriter::new(File::create(dir.join(name))?);
            z.start_file("Textures/Test.ftx", zip::write::FileOptions::default())?;
            z.write_all(value)?;
            z.finish()?;
        }
        let mut a = Assets::open(&dir)?;
        assert_eq!(a.read("TEXTURES\\test.ftx")?, b"new");
        assert!(a.read("missing").is_err());
        assert!(a.open_stream("missing").is_err());
        let mut reader = a.open_stream("TEXTURES\\test.ftx")?;
        let mut prefix = [0; 2]; reader.read_exact(&mut prefix)?;
        assert_eq!(&prefix, b"ne");
        let mut tail = Vec::new(); reader.read_to_end(&mut tail)?;
        assert_eq!(tail, b"w");
        assert_eq!(reader.peak_bytes(), STREAM_CHUNK);
        let mut independent = a.open_stream("textures/test.ftx")?;
        drop(reader);
        let identity=a.fingerprint()?;
        assert_eq!(identity,a.fingerprint()?);
        drop(a);
        let mut replay = Vec::new(); independent.read_to_end(&mut replay)?;
        assert_eq!(replay, b"new"); drop(independent);
        let mut z=zip::ZipWriter::new(File::create(dir.join("pak5.pk3"))?);
        z.start_file("Textures/Test.ftx",zip::write::FileOptions::default())?;
        z.write_all(b"changed")?;z.finish()?;
        let mut updated=Assets::open(&dir)?;
        assert_ne!(identity,updated.fingerprint()?);
        drop(updated);
        for name in ["pak0.pk3", "pak5.pk3"] {
            fs::remove_file(dir.join(name))?;
        }
        fs::remove_dir(dir)?;
        Ok(())
    }
}
