//! Open a validated relative path without following links.
use anyhow::{ensure, Result};
use std::{fs::File, path::{Component, Path}};

#[cfg(windows)]
mod windows;

/// On Unix and Windows the verified directory stays open for the entire run.
pub(super) struct ConfinedRoot(
    #[cfg(not(target_os = "vita"))] File,
    #[cfg(target_os = "vita")] std::path::PathBuf,
);

impl ConfinedRoot {
    pub(super) fn open(base: &Path) -> Result<Self> {
        #[cfg(all(unix, not(target_os = "vita")))]
        let root = open_at(libc::AT_FDCWD, base, libc::O_DIRECTORY)?;
        #[cfg(windows)]
        let root = windows::open_root(base)?;
        #[cfg(target_os = "vita")]
        let root = vita_root(base)?;
        Ok(Self(root))
    }

    pub(super) fn open_file(&self, relative: &Path) -> Result<File> {
        ensure!(relative.components().all(|part| matches!(
            part, Component::Normal(name) if !name.to_string_lossy().contains(['\\', ':'])
        )), "pinned path must contain only relative normal components");
        #[cfg(all(unix, not(target_os = "vita")))]
        return open_relative(&self.0, relative);
        #[cfg(windows)]
        return windows::open_relative(&self.0, relative);
        #[cfg(target_os = "vita")]
        return open_vita_file(&self.0, relative);
    }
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
fn open_relative(root: &File, relative: &Path) -> Result<File> {
    use std::os::fd::AsRawFd;

    let mut child: Option<File> = None;
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        let dir = child.as_ref().unwrap_or(root);
        if parts.peek().is_none() {
            // NONBLOCK avoids waiting on a FIFO before fstat rejects it.
            let file = open_at(dir.as_raw_fd(), Path::new(part), libc::O_NONBLOCK)?;
            ensure!(file.metadata()?.is_file(), "pinned input must be a regular file");
            return Ok(file);
        }
        child = Some(open_at(dir.as_raw_fd(), Path::new(part), libc::O_DIRECTORY)?);
    }
    anyhow::bail!("missing pinned file name")
}

#[cfg(target_os = "vita")]
fn vita_root(base: &Path) -> Result<std::path::PathBuf> {
    use std::fs;

    // Vita has no openat. Only use native user storage and read-only
    // application mounts, which do not support symlink creation. The SDK's
    // lstat delegates to stat and its device/inode fields are zero, so these
    // pathname checks cannot pin the root or detect a directory replacement.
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
    Ok(path)
}

#[cfg(target_os = "vita")]
fn open_vita_file(base: &Path, relative: &Path) -> Result<File> {
    let mut path = base.to_path_buf();
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let expected = std::fs::metadata(&path)?;
        if parts.peek().is_none() {
            ensure!(expected.is_file(), "pinned input must be a regular file");
            let file = File::open(&path)?;
            ensure!(file.metadata()?.is_file(), "opened pinned input must be a regular file");
            return Ok(file);
        }
        ensure!(expected.is_dir(), "pinned input parent must be a directory");
    }
    anyhow::bail!("missing pinned file name")
}
