use super::package::{self, Device, Failure};
use super::release::{select, Release, MAX_FEED};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn row(tag: &str) -> Value {
    json!({"tag_name":tag,"draft":false,"prerelease":true,"assets":[
        {"name":"looking-glass-updater.vpk","state":"uploaded","size":8192,
         "browser_download_url":format!("https://github.com/Anezium/LookingGlass-PSVita/releases/download/{tag}/looking-glass-updater.vpk"),
         "digest":format!("sha256:{}","ab".repeat(32))}
    ]})
}

#[test]
fn choose_highest_compatible_release_and_never_downgrade() {
    let mut draft = row("v9.9");
    draft["draft"] = json!(true);
    let list = json!([
        row("v2.00-beta"),
        null,
        row("v2.0.3-beta"),
        draft,
        row("v1.9"),
        row("v2.01")
    ]);
    let data = list.to_string();
    let found = select(data.as_bytes(), 110).unwrap();
    assert_eq!(found.version, 203);
    assert_eq!(super::release::label(found.version), "02.03");
    assert_eq!(found.digest, [0xab; 32]);
    assert!(found
        .url
        .ends_with("/v2.0.3-beta/looking-glass-updater.vpk"));
    assert!(select(data.as_bytes(), 203).is_none());
    assert_eq!(
        select(json!([row("v1.1")]).to_string().as_bytes(), 100)
            .unwrap()
            .version,
        110
    );
    for tag in [
        "v2.10.0",
        "v100.1",
        "v2.1-rc",
        "v2..1",
        "v+2.01",
        "v2.0/../x",
        "v2.001",
        "v2.0-β",
    ] {
        assert!(select(json!([row(tag)]).to_string().as_bytes(), 0).is_none());
    }
}

#[test]
fn ignore_wrong_assets_missing_digests_and_ambiguous_names() {
    for (field, val) in [
        ("digest", json!(null)),
        ("digest", json!("sha256:abc")),
        ("digest", json!("z".repeat(71))),
        ("size", json!(0)),
        ("size", json!(33554433)),
        ("size", json!(-1)),
        ("state", json!("new")),
        ("name", json!("looking-glass.vpk")),
        (
            "browser_download_url",
            json!("https://github.com.invalid/looking-glass-updater.vpk"),
        ),
    ] {
        let mut r = row("v2.01");
        r["assets"][0][field] = val;
        assert!(
            select(json!([r]).to_string().as_bytes(), 200).is_none(),
            "{field}"
        );
    }
    let mut dupe = row("v2.01");
    let file = dupe["assets"][0].clone();
    dupe["assets"].as_array_mut().unwrap().push(file);
    assert!(select(json!([dupe]).to_string().as_bytes(), 200).is_none());
    assert!(select(&vec![0; MAX_FEED + 1], 110).is_none());
    assert!(select(b"[]", 110).is_none());
}

fn sfo(id: &[u8; 10], ver: &[u8; 6]) -> Vec<u8> {
    let mut b = vec![0u8; 88];
    b[..8].copy_from_slice(b"\0PSF\x01\x01\0\0");
    b[8] = 52;
    b[12] = 72;
    b[16] = 2;
    b[22] = 4;
    b[23] = 2;
    b[24] = 10;
    b[28] = 10;
    b[36] = 9;
    b[38] = 4;
    b[39] = 2;
    b[40] = 6;
    b[44] = 6;
    b[48] = 10;
    b[52..69].copy_from_slice(b"TITLE_ID\0APP_VER\0");
    b[72..82].copy_from_slice(id);
    b[82..88].copy_from_slice(ver);
    b
}

fn elf() -> Vec<u8> {
    let mut b = vec![0u8; 4096];
    b[..4].copy_from_slice(b"SCE\0");
    b[0x21] = 16;
    b[0x38] = 128;
    b[128..136].copy_from_slice(&0x2f00_0000_0000_0001u64.to_le_bytes());
    b[0x40] = 160;
    b[160..167].copy_from_slice(b"\x7fELF\x01\x01\x01");
    b[176..180].copy_from_slice(b"\x04\xfe\x28\0");
    b
}

const FILES: &str = include_str!("files.txt");
const SFO: &str = "sce_sys/param.sfo";
fn vpk(defect: &str) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (i, mut name) in FILES.lines().enumerate() {
        if i == 0 {
            match defect {
                "missing" => continue,
                "escape" => name = "../save",
                "duplicate" => name = "eboot.bin",
                "link" => {
                    z.add_symlink(name, "../save", Default::default()).unwrap();
                    continue;
                }
                _ => {}
            }
        }
        z.start_file(name, zip::write::FileOptions::default())
            .unwrap();
        let data = match name {
            SFO if defect == "title" => sfo(b"OTHER0001\0", b"02.01\0"),
            SFO if defect == "version" => sfo(b"ALICELG01\0", b"02.00\0"),
            SFO if defect == "truncated" => vec![0; 24],
            SFO => sfo(b"ALICELG01\0", b"02.01\0"),
            "eboot.bin" if defect == "other_identity" => {
                let mut bytes = elf();
                bytes[128] = 2;
                bytes
            }
            "eboot.bin" if defect != "self" => elf(),
            _ => format!("changed-{i}").into_bytes(),
        };
        z.write_all(&data).unwrap();
    }
    z.finish().unwrap().into_inner()
}

struct Fixture {
    root: PathBuf,
    bytes: Vec<u8>,
    moves: Cell<usize>,
    fail: Vec<usize>,
    unmounted: Cell<bool>,
    full: bool,
    reject: bool,
    syncs: Cell<usize>,
    fail_sync: usize,
}
impl Fixture {
    fn new(bytes: Vec<u8>) -> Self {
        static SERIAL: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "lg-upgrade-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let app = root.join("app");
        fs::create_dir(&app).unwrap();
        for name in FILES.lines() {
            let dest = app.join(name);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            let b = if name == SFO {
                sfo(b"ALICELG01\0", b"02.00\0")
            } else {
                b"before".to_vec()
            };
            fs::write(dest, b).unwrap();
        }
        fs::write(app.join("sce_sys/kept"), "credential").unwrap();
        fs::write(root.join("save"), "mine").unwrap();
        Self {
            root,
            bytes,
            moves: Cell::new(0),
            fail: Vec::new(),
            unmounted: Cell::new(false),
            full: false,
            reject: false,
            syncs: Cell::new(0),
            fail_sync: 0,
        }
    }
    fn app(&self) -> PathBuf {
        self.root.join("app")
    }
    fn scratch(&self) -> PathBuf {
        self.root.join("update")
    }
    fn offer(&self) -> Release {
        Release {
            version: 201,
            size: self.bytes.len() as u64,
            digest: Sha256::digest(&self.bytes).into(),
            url: String::new(),
        }
    }
    fn run(&self, next: &Release) -> Result<(), Failure> {
        package::install(&self.app(), &self.scratch(), 200, next, self)
    }
    fn untouched(&self) {
        assert_eq!(fs::read(self.root.join("save")).unwrap(), b"mine");
        assert_eq!(
            fs::read(self.app().join("sce_sys/kept")).unwrap(),
            b"credential"
        );
    }
    fn original(&self) {
        self.untouched();
        assert_eq!(package::installed(&self.app()), Some(200));
        for name in FILES.lines().filter(|x| *x != SFO) {
            assert_eq!(
                fs::read(self.app().join(name)).unwrap(),
                b"before",
                "{name}"
            );
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
impl Device for Fixture {
    fn space(&self, _: u64) -> bool {
        !self.full
    }
    fn progress(&self, p: u8) {
        assert!(p <= 100);
    }
    fn fetch(&self, _: &Release, f: &mut File) -> bool {
        f.write_all(&self.bytes).is_ok()
    }
    fn unmount(&self) -> bool {
        self.unmounted.set(!self.reject);
        !self.reject
    }
    fn sync(&self) -> bool {
        self.syncs.set(self.syncs.get() + 1);
        self.syncs.get() != self.fail_sync
    }
    fn move_file(&self, a: &Path, b: &Path) -> bool {
        assert!(self.unmounted.get());
        assert!(!b.exists());
        self.moves.set(self.moves.get() + 1);
        !self.fail.contains(&self.moves.get()) && fs::rename(a, b).is_ok()
    }
}

#[test]
fn upgrade_preserves_credentials_and_only_swaps_changed_files() {
    let f = Fixture::new(vpk(""));
    fs::write(f.app().join("CREDITS.txt"), b"changed-1").unwrap();
    fs::remove_file(f.app().join("NOTICE")).unwrap();
    f.run(&f.offer()).unwrap();
    f.untouched();
    assert_eq!(package::installed(&f.app()), Some(201));
    assert_eq!(fs::read(f.app().join("eboot.bin")).unwrap(), elf());
    assert_eq!(fs::read(f.app().join("NOTICE")).unwrap(), b"changed-2");
    assert_eq!(f.moves.get(), FILES.lines().count() * 2 - 3);
    assert!(!f.scratch().exists());
}

#[test]
fn reject_invalid_updates_before_unmount() {
    for defect in [
        "title",
        "truncated",
        "version",
        "missing",
        "duplicate",
        "link",
        "escape",
        "self",
        "other_identity",
        "size",
        "sha",
        "downgrade",
    ] {
        let f = Fixture::new(vpk(defect));
        let mut next = f.offer();
        match defect {
            "sha" => next.digest[0] ^= 1,
            "size" => next.size -= 1,
            "downgrade" => next.version = 200,
            _ => {}
        }
        assert_eq!(f.run(&next), Err(Failure::Invalid), "{defect}");
        assert!(!f.unmounted.get() && !f.scratch().exists());
        f.original();
    }
}

#[test]
fn existing_recovery_out_of_space_and_mount_failure_are_non_destructive() {
    let mut f = Fixture::new(vpk(""));
    f.full = true;
    assert_eq!(f.run(&f.offer()), Err(Failure::Storage));
    f.full = false;
    f.reject = true;
    assert_eq!(f.run(&f.offer()), Err(Failure::Storage));
    assert!(!f.scratch().exists());
    fs::create_dir(f.scratch()).unwrap();
    fs::write(f.scratch().join("old-1"), "prior").unwrap();
    assert_eq!(f.run(&f.offer()), Err(Failure::Existing));
    assert_eq!(fs::read(f.scratch().join("old-1")).unwrap(), b"prior");
    assert!(!f.unmounted.get());
    f.original();
}

#[test]
fn rollback_works_up_to_the_last_rename_and_final_sync() {
    let body = vpk("");
    for fail in 0..=2 * FILES.lines().count() {
        let mut f = Fixture::new(body.clone());
        if fail == 0 {
            f.fail_sync = 2;
        } else {
            f.fail.push(fail);
        }
        assert_eq!(f.run(&f.offer()), Err(Failure::Restored), "{fail:?}");
        f.original();
        assert!(!f.scratch().exists());
    }
}

#[test]
fn second_failure_keeps_backup_for_manual_recovery() {
    let mut f = Fixture::new(vpk(""));
    f.fail = vec![2, 3];
    assert_eq!(f.run(&f.offer()), Err(Failure::Recovery));
    assert_eq!(fs::read(f.scratch().join("old-0")).unwrap(), b"before");
    f.untouched();
}

#[test]
fn language_matches_the_game_and_fits_the_system_dialog() {
    use crate::preferences::LanguageChoice::*;
    for (choice, word) in [
        (French, "Télécharger"),
        (German, "herunterladen"),
        (Spanish, "Descargar"),
        (English, "Download"),
    ] {
        let m = super::messages::for_language(&choice);
        assert!(m.prompt.contains(word));
        for text in [
            m.prompt, m.getting, m.writing, m.failed, m.storage, m.restored, m.recovery, m.relaunch,
        ] {
            assert!(text.len() < 450 && !text.contains('\0'));
        }
    }
}

/// Offline install with an optional real previous VPK. Only the temporary
/// fixture receives files. Both inputs are opened read-only.
#[test]
#[ignore = "requires LG_UPDATER_TEST_VPK and LG_UPDATER_TEST_VERSION"]
fn real_package() {
    fn unpack(bytes: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert_eq!(zip.len(), FILES.lines().count());
        FILES
            .lines()
            .map(|name| {
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut zip.by_name(name).unwrap(), &mut data).unwrap();
                (name, data)
            })
            .collect()
    }
    fn matches(app: &Path, contents: &[(&str, Vec<u8>)]) {
        for (name, expected) in contents {
            assert!(
                fs::read(app.join(name)).unwrap() == *expected,
                "mismatch in {name}"
            );
        }
    }

    let path = std::env::var_os("LG_UPDATER_TEST_VPK").unwrap();
    let mut f = Fixture::new(fs::read(path).unwrap());
    let mut release = f.offer();
    release.version = std::env::var("LG_UPDATER_TEST_VERSION")
        .unwrap()
        .parse()
        .unwrap();
    if let Some(old) = std::env::var_os("LG_UPDATER_FROM_VPK") {
        for (name, data) in unpack(&fs::read(old).unwrap()) {
            fs::write(f.app().join(name), data).unwrap();
        }
    } else {
        fs::write(f.app().join(SFO), sfo(b"ALICELG01\0", b"01.00\0")).unwrap();
    }
    let current = package::installed(&f.app()).unwrap();
    assert!(release.version > current);
    let before: Vec<_> = FILES
        .lines()
        .map(|name| (name, fs::read(f.app().join(name)).unwrap()))
        .collect();
    let after = unpack(&f.bytes);
    let renames = 2 * before.iter().zip(&after).filter(|(a, b)| a != b).count();
    // Fail on the final rename after every earlier changed file has moved.
    f.fail.push(renames);
    assert_eq!(
        package::install(&f.app(), &f.scratch(), current, &release, &f),
        Err(Failure::Restored)
    );
    matches(&f.app(), &before);
    f.untouched();
    assert!(!f.scratch().exists());
    f.fail.clear();
    f.moves.set(0);
    package::install(&f.app(), &f.scratch(), current, &release, &f).unwrap();
    f.untouched();
    assert_eq!(f.moves.get(), renames);
    assert_eq!(package::installed(&f.app()), Some(release.version));
    matches(&f.app(), &after);
    assert!(!f.scratch().exists());
}
