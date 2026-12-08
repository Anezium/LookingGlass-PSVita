//! Preflight unmounted PK3s before handing them to zip 0.6.6. In particular,
//! a central AES extra field without the encrypted flag can make by_name and
//! by_index unwrap an invalid-password result. A Vita panic aborts the process.
use super::{u16_at, u32_at, Metadata, PackReader};
use anyhow::{ensure, Context, Result};
use std::io::{Read, Seek, SeekFrom};
use zip::ZipArchive;

const ZIP32_MAX: u64 = u32::MAX as u64;
const EOCD: &[u8; 4] = b"PK\x05\x06";
const ZIP64_END: &[u8; 4] = b"PK\x06\x06";
const ZIP64_LOCATOR: &[u8; 4] = b"PK\x06\x07";

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn read_at(reader: &mut PackReader, offset: u64, bytes: &mut [u8]) -> Result<()> {
    reader.seek(SeekFrom::Start(offset))?;
    reader.read_exact(bytes)?;
    Ok(())
}

struct Directory {
    start: u64,
    end: u64,
    prefix: u64,
    count: usize,
}

impl Directory {
    fn locate(reader: &mut PackReader) -> Result<Self> {
        // Match zip's search range and chosen signature, even within a comment.
        let tail = &reader.tail;
        ensure!(tail.len() >= 22, "truncated ZIP footer");
        let at = tail[..tail.len() - 18].windows(4).rposition(|b| b == EOCD)
            .context("missing ZIP footer")?;
        let footer = &tail[at..];
        // zip accepts bytes after the declared comment. Keep the same footer
        // choice so harmless trailing data does not change legacy save IDs.
        let comment_len = u16_at(footer, 20) as u64;
        ensure!(footer.len() as u64 >= 22 + comment_len, "truncated ZIP comment");
        let end = reader.tail_start + at as u64;
        // zip looks for the ZIP64 locator 42 + comment bytes before the end of
        // the file, not before the footer. With trailing data it misses the
        // locator and reads the 32-bit footer, so this must check the same one.
        if let Some(locator_at) = reader.len.checked_sub(42 + comment_len) {
            let mut locator = [0; 20];
            read_at(reader, locator_at, &mut locator)?;
            if &locator[..4] == ZIP64_LOCATOR {
                ensure!(u32_at(&locator, 4) == 0 && u32_at(&locator, 16) == 1, "split ZIP64 pack");
                let nominal = u64_at(&locator, 8);
                let last = locator_at.checked_sub(56).context("truncated ZIP64 footer")?;
                let record_at = find_zip64_end(reader, nominal, last)?;
                let mut record = [0; 56];
                read_at(reader, record_at, &mut record)?;
                let record_len = u64_at(&record, 4);
                ensure!(record_len >= 44 && record_len == locator_at - record_at - 12,
                    "invalid ZIP64 footer length");
                ensure!(u32_at(&record, 16) == 0 && u32_at(&record, 20) == 0, "split ZIP64 pack");
                let count = u64_at(&record, 32);
                ensure!(u64_at(&record, 24) == count, "split ZIP64 directory");
                let prefix = record_at - nominal;
                let start = prefix.checked_add(u64_at(&record, 48)).context("invalid ZIP64 offset")?;
                let end = start.checked_add(u64_at(&record, 40))
                    .filter(|&end| end <= record_at).context("invalid ZIP64 directory size")?;
                return Self::new(start, end, prefix, count);
            }
        }
        let footer = &reader.tail[at..];
        ensure!(u16_at(footer, 4) == 0 && u16_at(footer, 6) == 0
            && u16_at(footer, 8) == u16_at(footer, 10), "split ZIP pack");
        let start = end.checked_sub(u32_at(footer, 12) as u64).context("invalid ZIP directory size")?;
        let prefix = start.checked_sub(u32_at(footer, 16) as u64).context("invalid ZIP offset")?;
        Self::new(start, end, prefix, u16_at(footer, 8) as u64)
    }

    fn new(start: u64, end: u64, prefix: u64, count: u64) -> Result<Self> {
        ensure!(count <= (end - start) / 46, "ZIP entry count exceeds directory");
        Ok(Self { start, end, prefix, count: usize::try_from(count)? })
    }
}

// A ZIP may be prefixed with other data. Search the same range as zip does,
// with fixed-size overlapping reads instead of using the locator as a size.
fn find_zip64_end(reader: &mut PackReader, mut at: u64, last: u64) -> Result<u64> {
    let mut block = [0; 4096];
    while at <= last {
        let n = (last - at + 4).min(block.len() as u64) as usize;
        read_at(reader, at, &mut block[..n])?;
        if let Some(i) = block[..n].windows(4).position(|b| b == ZIP64_END) {
            return Ok(at + i as u64);
        }
        at += (n - 3) as u64;
    }
    anyhow::bail!("missing ZIP64 footer");
}

fn check_method(flags: u16, method: u16) -> Result<()> {
    ensure!(flags & (1 | (1 << 6) | (1 << 13)) == 0, "encrypted ZIP member");
    ensure!(matches!(method, 0 | 8), "unsupported ZIP compression method");
    Ok(())
}

fn check_extra(mut fields: &[u8], mut zip64: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    while !fields.is_empty() {
        ensure!(fields.len() >= 4, "truncated ZIP extra header");
        let len = u16_at(fields, 2) as usize;
        ensure!(len <= fields.len() - 4, "truncated ZIP extra field");
        match u16_at(fields, 0) {
            0x9901 => anyhow::bail!("AES ZIP extra field"),
            1 => zip64(&fields[4..4 + len])?,
            _ => {}
        }
        fields = &fields[4 + len..];
    }
    Ok(())
}

fn validate(reader: &mut PackReader, dir: &Directory, catalog: bool) -> Result<Option<Vec<Metadata>>> {
    // The terminal ZIP32 directory is already cached. Build its save catalog
    // in the validation walk rather than having zip reopen every local header.
    let mut entries = (catalog && dir.start == reader.directory_start
        && dir.end - dir.start == reader.directory.len() as u64)
        .then(|| Vec::with_capacity(dir.count));
    let mut pos = dir.start;
    let mut extra = Vec::new();
    for _ in 0..dir.count {
        let mut central = [0; 46];
        ensure!(dir.end - pos >= central.len() as u64, "truncated ZIP directory member");
        read_at(reader, pos, &mut central)?;
        ensure!(&central[..4] == b"PK\x01\x02", "invalid ZIP directory member");
        let method = u16_at(&central, 10);
        check_method(u16_at(&central, 8), method)?;
        let name_len = u16_at(&central, 28) as u64;
        let extra_len = u16_at(&central, 30) as usize;
        let record_len = 46 + name_len + extra_len as u64 + u16_at(&central, 32) as u64;
        ensure!(record_len <= dir.end - pos, "invalid ZIP directory member lengths");
        let central_at = pos;
        let extra_start = pos + 46 + name_len;
        pos += record_len;
        extra.resize(extra_len, 0);
        read_at(reader, extra_start, &mut extra)?;

        let mut size = u32_at(&central, 24) as u64;
        let mut compressed = u32_at(&central, 20) as u64;
        let mut offset = u32_at(&central, 42) as u64;
        check_extra(&extra, |mut data| {
            for value in [&mut size, &mut compressed, &mut offset] {
                if *value == ZIP32_MAX {
                    ensure!(data.len() >= 8, "truncated ZIP64 member field");
                    *value = u64_at(data, 0);
                    data = &data[8..];
                }
            }
            Ok(())
        })?;
        let header_at = dir.prefix.checked_add(offset)
            .filter(|&at| at <= dir.start && dir.start - at >= 30)
            .context("invalid ZIP local header offset")?;
        let mut local = [0; 30];
        read_at(reader, header_at, &mut local)?;
        ensure!(&local[..4] == b"PK\x03\x04", "invalid ZIP local header");
        let local_method = u16_at(&local, 8);
        check_method(u16_at(&local, 6), local_method)?;
        ensure!(local_method == method, "inconsistent ZIP compression method");
        let name_len = u16_at(&local, 26) as u64;
        let extra_len = u16_at(&local, 28) as usize;
        let header_len = 30 + name_len + extra_len as u64;
        ensure!(header_len <= dir.start - header_at && compressed <= dir.start - header_at - header_len,
            "ZIP member exceeds payload region");
        let extra_start = header_at + 30 + name_len;
        extra.resize(extra_len, 0);
        read_at(reader, extra_start, &mut extra)?;
        check_extra(&extra, |_| Ok(()))?;

        if let Some(entries_ref) = &mut entries {
            let start = (central_at - dir.start) as usize + 46;
            let raw = &reader.directory[start..start + name_len as usize];
            // Legacy non-ASCII names must go through zip's CP437 decoding.
            if u16_at(&central, 8) & (1 << 11) != 0 || raw.is_ascii() {
                entries_ref.push(Metadata {
                    name: String::from_utf8_lossy(raw).into_owned(), size, crc: u32_at(&central, 16),
                    #[cfg(test)] compressed_size: compressed,
                    #[cfg(test)] header_start: header_at,
                    #[cfg(test)] central_start: central_at,
                });
            } else {
                entries = None;
            }
        }
    }
    Ok(entries)
}

pub(super) fn open(mut reader: PackReader) -> Result<ZipArchive<PackReader>> {
    let dir = Directory::locate(&mut reader)?;
    validate(&mut reader, &dir, false)?;
    checked_archive(reader, &dir)
}

pub(super) fn metadata(mut reader: PackReader) -> Result<Vec<Metadata>> {
    let dir = Directory::locate(&mut reader)?;
    if let Some(entries) = validate(&mut reader, &dir, true)? {
        return Ok(entries);
    }
    let mut pack = checked_archive(reader, &dir)?;
    (0..pack.len()).map(|i| {
        let entry = pack.by_index_raw(i)?;
        Ok(super::entry_metadata(&entry))
    }).collect()
}

fn checked_archive(reader: PackReader, dir: &Directory) -> Result<ZipArchive<PackReader>> {
    let pack = ZipArchive::new(reader)?;
    ensure!(pack.len() == dir.count && pack.offset() == dir.prefix, "inconsistent ZIP directory");
    Ok(pack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::{Cursor, Write}};

    #[test]
    fn s7_optional_catalog_visits_each_local_header_once() -> Result<()> {
        use std::sync::atomic::Ordering;
        let temp = crate::config_input::TestDir::new("optional-catalog-reads");
        let path = temp.0.join("optional.pk3");
        let mut writer = zip::ZipWriter::new(fs::File::create(&path)?);
        for (name, payload) in [("repeat.txt", b'a'), ("repeat.txt", b'b'), ("caf\u{e9}.txt", b'c')] {
            // Keep each local header outside the footer cache, even for repetitive data.
            writer.start_file(name, zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored))?;
            writer.write_all(&vec![payload; 70_000])?;
        }
        writer.finish()?;
        let reader = PackReader::new(fs::File::open(&path)?)?;
        let reads = reader.reads.clone();
        let before = reads.load(Ordering::Relaxed);
        let entries = metadata(reader)?;
        assert_eq!(reads.load(Ordering::Relaxed) - before, 3);
        let mut legacy = super::super::open(fs::File::open(&path)?)?.0;
        assert_eq!(entries.len(), 3);
        for (i, entry) in entries.iter().enumerate() {
            let expected = legacy.by_index(i)?;
            assert_eq!((&entry.name[..], entry.size, entry.crc),
                (expected.name(), expected.size(), expected.crc32()));
        }
        assert_ne!(entries[0].crc, entries[1].crc);
        Ok(())
    }

    #[test]
    fn s7_optional_zip_retains_zip64_cp437_and_prefix_metadata() -> Result<()> {
        // Use ZIP64 both in the local header (large_file) and in the footer.
        // Include a legacy encoded name, a comment and prepended data.
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("x.txt", zip::write::FileOptions::default().large_file(true))?;
        writer.write_all(b"zip64 test")?;
        writer.set_comment("ZIP64 package");
        let mut bytes = writer.finish()?.into_inner();
        let eocd = bytes.windows(4).rposition(|b| b == EOCD).unwrap();
        let dir_start = u32_at(&bytes[eocd..], 16);
        let dir_size = u32_at(&bytes[eocd..], 12);
        bytes[30] = 0x82;
        bytes[dir_start as usize + 46] = 0x82;
        let mut footer64 = ZIP64_END.to_vec();
        footer64.extend(44_u64.to_le_bytes());
        footer64.extend([45, 0, 45, 0]);
        footer64.extend([0; 8]); // Single-disk archive.
        for value in [1, 1, dir_size as u64, dir_start as u64] {
            footer64.extend(value.to_le_bytes());
        }
        footer64.extend(ZIP64_LOCATOR);
        footer64.extend(0_u32.to_le_bytes());
        footer64.extend((eocd as u64).to_le_bytes());
        footer64.extend(1_u32.to_le_bytes());
        bytes.splice(eocd..eocd, footer64);
        let prefix = vec![b'P'; 4097];
        let temp = crate::config_input::TestDir::new("optional-zip64");
        let path = temp.0.join("optional.pk3");
        fs::write(&path, [&prefix[..], &bytes].concat())?;
        assert_same_entry(&path, "é.txt")?;

        // zip 0.6.6 finds the ZIP64 locator from the end of the file, so
        // trailing data hides it. Both readers must then reject the pack.
        bytes.extend(b"trailing data");
        fs::write(&path, [prefix, bytes].concat())?;
        assert!(super::super::open(std::fs::File::open(&path)?).is_err());
        assert!(super::super::optional_metadata(super::super::Handle::open(&path)?).is_err());
        Ok(())
    }

    #[test]
    fn s7_optional_zip_accepts_trailing_data_like_legacy() -> Result<()> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("x.txt", zip::write::FileOptions::default())?;
        writer.write_all(b"trailing test")?;
        writer.set_comment("package");
        let mut bytes = writer.finish()?.into_inner();
        bytes.extend(b"trailing data");
        let temp = crate::config_input::TestDir::new("optional-trailing");
        let path = temp.0.join("optional.pk3");
        fs::write(&path, bytes)?;
        assert_same_entry(&path, "x.txt")
    }

    fn assert_same_entry(path: &std::path::Path, name: &str) -> Result<()> {
        let mut legacy = super::super::open(std::fs::File::open(path)?)?;
        let guarded = super::super::optional_metadata(super::super::Handle::open(path)?)?;
        let entry = legacy.0.by_index(0)?;
        assert_eq!(entry.name(), name);
        assert_eq!(guarded.len(), 1);
        assert_eq!((&guarded[0].name[..], guarded[0].size, guarded[0].crc),
            (entry.name(), entry.size(), entry.crc32()));
        Ok(())
    }
}
