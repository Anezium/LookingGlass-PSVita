use serde::Deserialize;

pub(super) const MAX_FEED: usize = 512 * 1024;
pub(super) const MAX_DOWNLOAD: u64 = 32 * 1024 * 1024;
const ASSET: &str = "looking-glass-updater.vpk";
const DOWNLOADS: &str = "https://github.com/Anezium/LookingGlass-PSVita/releases/download/";

#[derive(Clone, Debug)]
pub(super) struct Release {
    pub version: u16,
    pub url: String,
    pub size: u64,
    pub digest: [u8; 32],
}

// LiveArea stores DD.DD. A two-digit minor is already in that format.
// Single minor and patch digits are separate, e.g. v1.1 -> 01.10.
fn version(tag: &str) -> Option<u16> {
    let v = tag.strip_prefix('v')?;
    let v = v.strip_suffix("-beta").unwrap_or(v);
    let (major, digits) = v.split_once('.')?;
    if !(1..=2).contains(&major.len()) || !major.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (tens, ones) = match *digits.as_bytes() {
        [a] => (a, b'0'),
        [a, b] | [a, b'.', b] => (a, b),
        _ => return None,
    };
    if !tens.is_ascii_digit() || !ones.is_ascii_digit() {
        return None;
    }
    Some(major.parse::<u16>().ok()? * 100 + u16::from(tens - b'0') * 10 + u16::from(ones - b'0'))
}

pub(super) fn label(v: u16) -> String {
    format!("{:02}.{:02}", v / 100, v % 100)
}

#[derive(Deserialize)]
struct Row {
    draft: bool,
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

fn candidate(row: Row, installed: u16) -> Option<Release> {
    let v = version(&row.tag_name)?;
    if row.draft || v <= installed {
        return None;
    }
    let mut matching = row.assets.into_iter().filter(|a| a.name == ASSET);
    let asset = matching.next()?;
    let url = format!("{DOWNLOADS}{}/{ASSET}", row.tag_name);
    if matching.next().is_some()
        || asset.state != "uploaded"
        || !(1024..=MAX_DOWNLOAD).contains(&asset.size)
        || asset.browser_download_url != url
    {
        return None;
    }
    let hash = asset.digest.as_deref()?.strip_prefix("sha256:")?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut digest = [0; 32];
    for (i, b) in digest.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(Release {
        version: v,
        url,
        size: asset.size,
        digest,
    })
}

pub(super) fn select(bytes: &[u8], installed: u16) -> Option<Release> {
    if bytes.len() > MAX_FEED {
        return None;
    }
    // Ignore a malformed or unrelated release without suppressing valid ones.
    let rows: Vec<serde_json::Value> = serde_json::from_slice(bytes).ok()?;
    rows.into_iter()
        .take(10)
        .filter_map(|row| candidate(serde_json::from_value(row).ok()?, installed))
        .max_by_key(|r| r.version)
}
