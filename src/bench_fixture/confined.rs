//! Open a validated relative path without following links.
#[cfg(unix)]
use anyhow::{ensure, Result};
#[cfg(unix)]
use std::{fs::File, path::Path};

#[cfg(all(unix, not(target_os = "vita")))]
pub(super) fn open_confined_file(base: &Path, relative: &Path) -> Result<File> {
    open_relative(open_at(libc::AT_FDCWD, base, libc::O_DIRECTORY)?, relative)
}

#[cfg(all(unix, not(target_os = "vita")))]
fn open_at(parent: libc::c_int, name: &Path, flags: libc::c_int) -> Result<File> {
    use std::{ffi::CString, io, os::{fd::FromRawFd, unix::ffi::OsStrExt}};

    let name = CString::new(name.as_os_str().as_bytes())?;
    // A successful open returns a new descriptor owned by the caller.
    let fd = unsafe {
        libc::openat(parent, name.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | flags)
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(all(unix, not(target_os = "vita")))]
fn open_relative(mut dir: File, relative: &Path) -> Result<File> {
    use std::os::fd::AsRawFd;

    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            // NONBLOCK avoids waiting on a FIFO before fstat rejects it.
            let file = open_at(dir.as_raw_fd(), Path::new(part), libc::O_NONBLOCK)?;
            ensure!(file.metadata()?.is_file(), "pinned input must be a regular file");
            return Ok(file);
        }
        dir = open_at(dir.as_raw_fd(), Path::new(part), libc::O_DIRECTORY)?;
    }
    anyhow::bail!("missing pinned file name")
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::open_confined_file;

#[cfg(target_os = "vita")]
pub(super) fn open_confined_file(base: &Path, relative: &Path) -> Result<File> {
    use std::{fs, os::unix::fs::MetadataExt, path::Component};

    // Vita's newlib does not supply openat. Accept only the native user storage
    // and read-only application mounts, which do not support symlink creation.
    // In particular, do not accept paths on arbitrary driver mounts.
    let mut parts = base.components();
    let Some(Component::Normal(mount)) = parts.next() else {
        anyhow::bail!("Vita fixture root must be mount qualified");
    };
    let (device, first) = mount.to_str()
        .and_then(|part| part.split_once(':'))
        .ok_or_else(|| anyhow::anyhow!("Vita fixture root must be mount qualified"))?;
    ensure!(matches!(device, "ux0" | "app0"), "unsupported Vita fixture mount");
    let mut path = std::path::PathBuf::from(format!("{device}:"));
    if !first.is_empty() {
        ensure!(!matches!(first, "." | "..") && !first.contains(['\\', ':']), "invalid Vita fixture root");
        path = std::path::PathBuf::from(format!("{device}:{first}"));
        ensure!(fs::symlink_metadata(&path)?.file_type().is_dir(), "invalid Vita fixture root");
    }
    for part in parts {
        let Component::Normal(part) = part else { anyhow::bail!("invalid Vita fixture root"); };
        ensure!(part.to_str().is_some_and(|p| !p.contains(['\\', ':'])), "invalid Vita fixture root");
        path.push(part);
        ensure!(fs::symlink_metadata(&path)?.file_type().is_dir(), "invalid Vita fixture root");
    }
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let expected = fs::symlink_metadata(&path)?;
        if parts.peek().is_none() {
            ensure!(expected.is_file(), "pinned input must be a regular file");
            let file = File::open(&path)?;
            let opened = file.metadata()?;
            ensure!(opened.is_file() && (opened.dev(), opened.ino()) == (expected.dev(), expected.ino()),
                "opened pinned input changed identity or file type");
            return Ok(file);
        }
        ensure!(expected.is_dir(), "pinned input parent must be a directory");
    }
    anyhow::bail!("missing pinned file name")
}


#[cfg(all(test, unix, not(target_os = "vita")))]
#[test]
fn opened_fixture_directory_keeps_its_identity_after_rename() {
    use std::{fs, io::Read};
    let temp = super::tests::temp_dir("pinned-directory");
    let root = temp.join("fixture");
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(root.join("nested/input"), "original").unwrap();
    let dir = open_at(libc::AT_FDCWD, &root, libc::O_DIRECTORY).unwrap();
    fs::rename(&root, temp.join("renamed")).unwrap();
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(root.join("nested/input"), "replacement").unwrap();

    let mut input = String::new();
    open_relative(dir, Path::new("nested/input")).unwrap().read_to_string(&mut input).unwrap();
    assert_eq!(input, "original");
    fs::remove_dir_all(temp).unwrap();
}
