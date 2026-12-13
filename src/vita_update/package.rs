//! Validate an entire release before releasing app0:. No archive-supplied path
//! ever reaches the filesystem. File indices also name the recovery copies.
use super::release::{Release, MAX_DOWNLOAD};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const FILES: &str = include_str!("files.txt");
const MAX_EXPANDED: u64 = 64 * 1024 * 1024;
const SFO: &str = "sce_sys/param.sfo";
const SELF: &str = "eboot.bin";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Storage,
    Existing,
    Download,
    Invalid,
    Restored,
    Recovery,
}

pub(super) trait Device {
    fn space(&self, needed: u64) -> bool;
    fn fetch(&self, release: &Release, to: &mut File) -> bool;
    fn progress(&self, percent: u8);
    fn sync(&self) -> bool;
    fn unmount(&self) -> bool;
    fn move_file(&self, old: &Path, new: &Path) -> bool;
}

fn word(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn short(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn parse_sfo(b: &[u8]) -> Option<u16> {
    if !b.starts_with(b"\0PSF\x01\x01\0\0") {
        return None;
    }
    let (keys, data, n) = (word(b, 8)?, word(b, 12)?, word(b, 16)?);
    if n > 128 || keys < 20 + n * 16 || data < keys || data > b.len() {
        return None;
    }
    let mut alice = false;
    let mut version = None;
    for i in 0..n {
        let start = 20 + 16 * i;
        let key = b.get(keys + short(b, start)?..data)?;
        let key = &key[..key.iter().position(|&x| x == 0)?];
        let (len, cap, pos) = (
            word(b, start + 4)?,
            word(b, start + 8)?,
            word(b, start + 12)?,
        );
        if len > cap || pos > b.len() - data || cap > b.len() - data - pos {
            return None;
        }
        if key != b"TITLE_ID" && key != b"APP_VER" {
            continue;
        }
        if short(b, start + 2)? != 0x0204 {
            return None;
        }
        let value = &b[data + pos..data + pos + len];
        if key == b"TITLE_ID" {
            if alice || value != b"ALICELG01\0" {
                return None;
            }
            alice = true;
        } else {
            if version.is_some() {
                return None;
            }
            let [a, b, b'.', c, d, 0] = *value else {
                return None;
            };
            let mut v = 0u16;
            for digit in [a, b, c, d] {
                if !digit.is_ascii_digit() {
                    return None;
                }
                v = v * 10 + u16::from(digit - b'0');
            }
            version = Some(v);
        }
    }
    version.filter(|_| alice)
}

pub(super) fn installed(app: &Path) -> Option<u16> {
    let path = app.join(SFO);
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(16385)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 16384 {
        return None;
    }
    parse_sfo(&bytes)
}

fn valid_self(path: &Path) -> bool {
    fn check(mut f: File) -> Option<()> {
        let mut h = [0; 128];
        f.read_exact(&mut h).ok()?;
        let size = f.metadata().ok()?.len();
        let elf = word(&h, 0x40)?;
        if !h.starts_with(b"SCE\0")
            || word(&h, 0x44)? != 0
            || !(128..=65536).contains(&elf)
            || word(&h, 0x20)? as u64 != size
            || word(&h, 0x24)? != 0
            || size < 4096
        {
            return None;
        }
        // This edition needs the ordinary extended homebrew identity. Reject
        // a different package accidentally published under the updater name.
        let info = word(&h, 0x38)?;
        if word(&h, 0x3c)? != 0 || !(128..=65536).contains(&info) || info + 8 > elf {
            return None;
        }
        let mut auth = [0; 8];
        f.seek(SeekFrom::Start(info as u64)).ok()?;
        f.read_exact(&mut auth).ok()?;
        if u64::from_le_bytes(auth) != 0x2f00_0000_0000_0001 {
            return None;
        }
        f.seek(SeekFrom::Start(elf as u64)).ok()?;
        let mut arm = [0; 52];
        f.read_exact(&mut arm).ok()?;
        if !arm.starts_with(b"\x7fELF\x01\x01\x01")
            || short(&arm, 16)? != 0xfe04
            || short(&arm, 18)? != 40
        {
            return None;
        }
        Some(())
    }
    File::open(path).ok().and_then(check).is_some()
}

fn hash(reader: &mut impl Read, len: u64) -> io::Result<[u8; 32]> {
    let mut sha = Sha256::new();
    if io::copy(&mut reader.take(len + 1), &mut sha)? != len {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(sha.finalize().into())
}

struct Change {
    target: PathBuf,
    new: PathBuf,
    old: PathBuf,
    existed: bool,
    saved: bool,
    placed: bool,
}

// Check the ordinary, single-disk end record before the ZIP reader allocates
// its directory. VitaSDK packages have neither comments nor ZIP64 records.
fn plain_zip(f: &mut File, count: usize) -> bool {
    let mut b = [0; 22];
    let Ok(start) = f.seek(SeekFrom::End(-22)) else {
        return false;
    };
    if f.read_exact(&mut b).is_err() {
        return false;
    }
    b.starts_with(b"PK\x05\x06\0\0\0\0")
        && short(&b, 8) == Some(count)
        && short(&b, 10) == Some(count)
        && short(&b, 20) == Some(0)
        && word(&b, 12).unwrap() as u64 + word(&b, 16).unwrap() as u64 == start
        && word(&b, 12).unwrap() <= 65536
}

fn stage(
    app: &Path,
    scratch: &Path,
    next: &Release,
    device: &impl Device,
) -> Result<Vec<Change>, Failure> {
    use Failure::*;
    let download = scratch.join("update.vpk");
    {
        let mut f = File::create(&download).map_err(|_| Storage)?;
        if !device.fetch(next, &mut f) {
            return Err(Download);
        }
        f.flush().and_then(|_| f.sync_all()).map_err(|_| Storage)?;
    }
    device.progress(70);
    let mut f = File::open(&download).map_err(|_| Storage)?;
    let count = FILES.lines().count();
    if hash(&mut f, next.size).map_err(|_| Invalid)? != next.digest || !plain_zip(&mut f, count) {
        return Err(Invalid);
    }
    let mut zip = zip::ZipArchive::new(BufReader::new(f)).map_err(|_| Invalid)?;
    if zip.len() != count || zip.offset() != 0 {
        return Err(Invalid);
    }
    let mut remaining = MAX_EXPANDED;
    let mut changes = Vec::with_capacity(count);
    let mut buf = vec![0; 64 * 1024];
    // Exactly N unique required names in an N-member archive leaves no room
    // for duplicates, directories, aliases or unexpected files.
    for (i, name) in FILES.lines().enumerate() {
        let mut member = zip.by_name(name).map_err(|_| Invalid)?;
        let len = member.size();
        if member.name_raw() != name.as_bytes()
            || len == 0
            || len > remaining
            || !matches!(
                member.compression(),
                zip::CompressionMethod::Deflated | zip::CompressionMethod::Stored
            )
            || member
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
        {
            return Err(Invalid);
        }
        remaining -= len;
        let new = scratch.join(format!("new-{i}"));
        let target = app.join(name);
        let mut output = File::create(&new).map_err(|_| Storage)?;
        let mut left = len;
        let mut sha = Sha256::new();
        loop {
            let n = member.read(&mut buf).map_err(|_| Invalid)?;
            if n == 0 {
                break;
            }
            left = left.checked_sub(n as u64).ok_or(Invalid)?;
            sha.update(&buf[..n]);
            output.write_all(&buf[..n]).map_err(|_| Storage)?;
        }
        if left != 0 {
            return Err(Invalid);
        }
        output.flush().map_err(|_| Storage)?;
        drop(output);
        let expected: [u8; 32] = sha.finalize().into();
        let mut saved = File::open(&new).map_err(|_| Storage)?;
        if hash(&mut saved, len).map_err(|_| Storage)? != expected {
            return Err(Storage);
        }
        if name == SELF && !valid_self(&new) {
            return Err(Invalid);
        }
        if name == SFO {
            let mut bytes = Vec::new();
            if len > 16384 {
                return Err(Invalid);
            }
            File::open(&new)
                .and_then(|mut file| file.read_to_end(&mut bytes))
                .map_err(|_| Storage)?;
            if parse_sfo(&bytes) != Some(next.version) {
                return Err(Invalid);
            }
        }
        let existed = match fs::metadata(&target) {
            Ok(meta) if meta.is_file() => {
                if meta.len() == len
                    && hash(&mut File::open(&target).map_err(|_| Storage)?, len)
                        .map_err(|_| Storage)?
                        == expected
                {
                    continue;
                }
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && name != SFO && name != SELF => false,
            _ => return Err(Storage),
        };
        changes.push(Change {
            target,
            new,
            old: scratch.join(format!("old-{i}")),
            existed,
            saved: false,
            placed: false,
        });
        device.progress(72 + (i * 22 / count) as u8);
    }
    Ok(changes)
}

fn apply(device: &impl Device, changes: &mut [Change]) -> Result<(), Failure> {
    for item in changes.iter_mut() {
        if item.existed {
            if !device.move_file(&item.target, &item.old) {
                return rollback(device, changes);
            }
            item.saved = true;
        }
        if !device.move_file(&item.new, &item.target) {
            return rollback(device, changes);
        }
        item.placed = true;
    }
    if !device.sync() {
        return rollback(device, changes);
    }
    device.progress(100);
    Ok(())
}

fn rollback(device: &impl Device, changes: &[Change]) -> Result<(), Failure> {
    let mut ok = true;
    for item in changes.iter().rev() {
        if item.placed && !device.move_file(&item.target, &item.new) {
            ok = false;
        } else if item.saved && !device.move_file(&item.old, &item.target) {
            ok = false;
        }
    }
    Err(if device.sync() && ok {
        Failure::Restored
    } else {
        Failure::Recovery
    })
}

pub(super) fn install(
    app: &Path,
    scratch: &Path,
    current: u16,
    next: &Release,
    device: &impl Device,
) -> Result<(), Failure> {
    use Failure::*;
    if next.version <= current
        || !(1024..=MAX_DOWNLOAD).contains(&next.size)
        || installed(app) != Some(current)
    {
        return Err(Invalid);
    }
    if !device.space(next.size + MAX_EXPANDED + 4 * 1024 * 1024) {
        return Err(Storage);
    }
    fs::create_dir(scratch).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            Existing
        } else {
            Storage
        }
    })?;
    let result = stage(app, scratch, next, device).and_then(|mut changes| {
        if installed(app) != Some(current) {
            return Err(Invalid);
        }
        if !device.sync() {
            return Err(Storage);
        }
        device.progress(96);
        if !device.unmount() {
            return Err(Storage);
        }
        apply(device, &mut changes)
    });
    if result != Err(Recovery) {
        // Delete only our own paths. An interrupted update always survives a retry.
        for (i, _) in FILES.lines().enumerate() {
            let _ = fs::remove_file(scratch.join(format!("old-{i}")));
            let _ = fs::remove_file(scratch.join(format!("new-{i}")));
        }
        let _ = fs::remove_file(scratch.join("update.vpk"));
        let _ = fs::remove_dir(scratch);
    }
    result
}
