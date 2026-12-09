//! Walk one component at a time using NT directory handles. Win32 pathname
//! opens do not offer a directory-relative form.
use anyhow::{ensure, Result};
use std::{
    ffi::{c_void, OsStr},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, RawHandle},
    },
    path::Path,
    ptr,
};

const FILE_READ_DATA: u32 = 0x01;
const FILE_TRAVERSE: u32 = 0x20;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const SYNCHRONIZE: u32 = 0x0010_0000;
const SHARE_READ_WRITE_DELETE: u32 = 0x07;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_TYPE_DISK: u32 = 1;

const OBJ_CASE_INSENSITIVE: u32 = 0x0040;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const FILE_OPEN: u32 = 1;
const FILE_DIRECTORY_FILE: u32 = 0x01;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: RawHandle,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *const c_void,
    security_quality_of_service: *const c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status_or_pointer: usize,
    information: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        handle: *mut RawHandle, access: u32, attributes: *const ObjectAttributes,
        status: *mut IoStatusBlock, allocation_size: *const i64, file_attributes: u32,
        share_access: u32, disposition: u32, options: u32,
        extra_attributes: *const c_void, extra_length: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileType(handle: RawHandle) -> u32;
}

fn verify(file: &File, directory: bool) -> Result<()> {
    let meta = file.metadata()?;
    ensure!(meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "pinned path contains a reparse point");
    ensure!(if directory { meta.is_dir() } else { meta.is_file() }, "invalid pinned file type");
    ensure!(unsafe { GetFileType(file.as_raw_handle()) } == FILE_TYPE_DISK, "pinned path is not a disk file");
    Ok(())
}

fn open_at(parent: &File, part: &OsStr, directory: bool) -> Result<File> {
    let name: Vec<u16> = part.encode_wide().collect();
    let length = u16::try_from(name.len() * 2)?;
    let name = UnicodeString { length, maximum_length: length, buffer: name.as_ptr() };
    let attributes = ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &name,
        attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        security_descriptor: ptr::null(),
        security_quality_of_service: ptr::null(),
    };
    let mut status = IoStatusBlock { status_or_pointer: 0, information: 0 };
    let mut handle = ptr::null_mut();
    let (access, kind) = if directory {
        (FILE_TRAVERSE, FILE_DIRECTORY_FILE)
    } else {
        (FILE_READ_DATA, FILE_NON_DIRECTORY_FILE)
    };
    // Only one component is passed. The verified parent is held open during
    // lookup. Both flags prevent the filesystem from redirecting the lookup.
    let result = unsafe {
        NtCreateFile(
            &mut handle, access | FILE_READ_ATTRIBUTES | SYNCHRONIZE, &attributes,
            &mut status, ptr::null(), 0, SHARE_READ_WRITE_DELETE, FILE_OPEN,
            kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT, ptr::null(), 0,
        )
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(result) } as i32).into());
    }
    let file = unsafe { File::from_raw_handle(handle) };
    verify(&file, directory)?;
    Ok(file)
}

pub(super) fn open_root(base: &Path) -> Result<File> {
    let dir = OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(base)?;
    verify(&dir, true)?;
    Ok(dir)
}

pub(super) fn open_relative(root: &File, relative: &Path) -> Result<File> {
    let mut child: Option<File> = None;
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        let directory = parts.peek().is_some();
        let file = open_at(child.as_ref().unwrap_or(root), part, directory)?;
        if !directory {
            return Ok(file);
        }
        child = Some(file);
    }
    anyhow::bail!("missing pinned file name")
}
