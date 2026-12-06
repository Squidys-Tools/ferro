use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
    FILE_OPEN_FOR_BACKUP_INTENT, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION,
    FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS, FILE_SYNCHRONOUS_IO_NONALERT,
    FileRenameInformation, FileRenameInformationEx, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, NTSTATUS,
    OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FileAttributeTagInfo, FileDispositionInfo,
    FileDispositionInfoEx, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, SYNCHRONIZE,
    SetFileInformationByHandle, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use crate::archive::validate_archive_path;
use crate::paths::canonicalize_path;

pub struct SecureDir {
    root: File,
    path: PathBuf,
    can_delete_root: bool,
}

struct ParentChain {
    handle: RawHandle,
    _guards: Vec<File>,
}

impl SecureDir {
    pub fn create_or_open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)
            .with_context(|| format!("couldn't create install folder {}", path.display()))?;
        Self::open_verified(path, false)
    }

    pub fn open_for_removal(path: &Path) -> Result<Self> {
        Self::open_verified(path, true)
    }

    fn open_verified(path: &Path, can_delete_root: bool) -> Result<Self> {
        let root = open_root(path)
            .with_context(|| format!("couldn't open install folder {}", path.display()))?;
        verify_directory(&root, path)?;
        let final_path = final_path_by_handle(&root)
            .with_context(|| format!("couldn't resolve install folder {}", path.display()))?;
        let path = canonicalize_path(&final_path)
            .with_context(|| format!("couldn't canonicalise {}", final_path.display()))?;
        Ok(Self {
            root,
            path,
            can_delete_root,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write_file(&self, relative: &str, data: &[u8]) -> Result<()> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = self
            .open_parent_chain(parents, true)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't create the parent folders for {relative}"))?;
        refuse_existing_reparse(parent.handle, leaf[0], relative)?;
        write_replacement_file(parent.handle, leaf[0], data)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't write {relative}"))
    }

    pub fn read_file(&self, relative: &str) -> Result<Option<Vec<u8>>> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = match self.open_parent_chain(parents, false) {
            Ok(parent) => parent,
            Err(error) if is_not_found(&error) => return Ok(None),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open the parent folders for {relative}"));
            }
        };
        let mut file = match nt_create_file(
            parent.handle,
            leaf[0],
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(file) => file,
            Err(error) if is_not_found(&error) => return Ok(None),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open {relative}"));
            }
        };
        refuse_reparse_file(&file, relative)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)
            .with_context(|| format!("couldn't read {relative}"))?;
        Ok(Some(data))
    }

    pub fn delete_file_or_link(&self, relative: &str) -> Result<bool> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = match self.open_parent_chain(parents, false) {
            Ok(parent) => parent,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open the parent folders for {relative}"));
            }
        };
        let file = match nt_create_file(
            parent.handle,
            leaf[0],
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(file) => file,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open {relative} for deletion"));
            }
        };
        let attributes = attribute_tag(&file)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't inspect {relative}"))?;
        let is_reparse = attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        let is_directory = attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if is_directory && !is_reparse {
            return Ok(false);
        }
        delete_by_handle(&file)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't delete {relative}"))?;
        drop(file);
        Ok(true)
    }

    pub fn remove_empty_dir(&self, relative: &str) -> Result<bool> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = match self.open_parent_chain(parents, false) {
            Ok(parent) => parent,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open the parent folders for {relative}"));
            }
        };
        let file = match nt_create_file(
            parent.handle,
            leaf[0],
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(file) => file,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open {relative} for removal"));
            }
        };
        let attributes = attribute_tag(&file)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't inspect {relative}"))?;
        let is_reparse = attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        let is_directory = attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if !is_directory && !is_reparse {
            return Ok(false);
        }
        match delete_by_handle(&file) {
            Ok(()) => {
                drop(file);
                Ok(true)
            }
            Err(error) if error.raw_os_error() == Some(ERROR_DIR_NOT_EMPTY as i32) => Ok(false),
            Err(error) => {
                Err(anyhow::Error::from(error)).with_context(|| format!("couldn't remove {relative}"))
            }
        }
    }

    pub fn remove_root(self) {
        if !self.can_delete_root {
            return;
        }
        let Ok(root) = nt_create_file(
            self.root.as_raw_handle(),
            "",
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_OPEN_REPARSE_POINT
                | FILE_SYNCHRONOUS_IO_NONALERT,
        ) else {
            return;
        };
        let _ = delete_by_handle(&root);
    }

    fn open_parent_chain(&self, parents: &[&str], create: bool) -> io::Result<ParentChain> {
        let mut guards = Vec::new();
        let mut current = self.root.as_raw_handle();
        for part in parents {
            let directory = open_directory_relative(current, part, create)?;
            verify_directory(&directory, Path::new(part))?;
            current = directory.as_raw_handle();
            guards.push(directory);
        }
        Ok(ParentChain {
            handle: current,
            _guards: guards,
        })
    }
}

fn archive_parts(relative: &str) -> Result<Vec<&str>> {
    validate_archive_path(relative).map_err(anyhow::Error::msg)?;
    Ok(relative.split('/').collect())
}

fn open_root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn open_directory_relative(parent: RawHandle, name: &str, create: bool) -> io::Result<File> {
    nt_create_file(
        parent,
        name,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        if create { FILE_OPEN_IF } else { FILE_OPEN },
        FILE_DIRECTORY_FILE
            | FILE_OPEN_FOR_BACKUP_INTENT
            | FILE_OPEN_REPARSE_POINT
            | FILE_SYNCHRONOUS_IO_NONALERT,
    )
}

static WRITE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn refuse_existing_reparse(parent: RawHandle, leaf: &str, relative: &str) -> Result<()> {
    let file = match nt_create_file(
        parent,
        leaf,
        FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
    ) {
        Ok(file) => file,
        Err(error) if is_not_found(&error) => return Ok(()),
        Err(error) => {
            return Err(anyhow::Error::from(error))
                .with_context(|| format!("couldn't open {relative}"));
        }
    };
    refuse_reparse_file(&file, relative)
}

fn write_replacement_file(parent: RawHandle, leaf: &str, data: &[u8]) -> io::Result<()> {
    for _ in 0..100 {
        let counter = WRITE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".ferro-write-{}-{counter:x}.tmp", std::process::id());
        let temp = match nt_create_file(
            parent,
            &temp_name,
            DELETE | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(temp) => temp,
            Err(error) if is_already_exists(&error) => continue,
            Err(error) => return Err(error),
        };
        return write_temp_and_rename(temp, parent, leaf, data);
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "too many installer temporary file name collisions",
    ))
}

fn write_temp_and_rename(
    mut temp: File,
    parent: RawHandle,
    leaf: &str,
    data: &[u8],
) -> io::Result<()> {
    if let Err(error) = temp.write_all(data) {
        let _ = delete_by_handle(&temp);
        return Err(error);
    }
    if let Err(error) = rename_replace_by_handle(&temp, parent, leaf) {
        let _ = delete_by_handle(&temp);
        return Err(error);
    }
    Ok(())
}

fn rename_replace_by_handle(file: &File, parent: RawHandle, name: &str) -> io::Result<()> {
    let wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
    let name_bytes = wide
        .len()
        .checked_mul(2)
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "file name is too long"))?;
    let info_len = core::mem::offset_of!(FILE_RENAME_INFORMATION, FileName) + name_bytes;
    let info_len_u32 = u32::try_from(info_len)
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "file name is too long"))?;
    let mut storage = vec![0u64; info_len.div_ceil(size_of::<u64>())];
    let info = storage.as_mut_ptr() as *mut FILE_RENAME_INFORMATION;
    unsafe {
        (*info).Anonymous.Flags = FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS;
        (*info).RootDirectory = parent as _;
        (*info).FileNameLength = u32::try_from(name_bytes)
            .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "file name is too long"))?;
        std::ptr::copy_nonoverlapping(wide.as_ptr(), (*info).FileName.as_mut_ptr(), wide.len());
    }

    let mut io_status = IO_STATUS_BLOCK::default();
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle() as _,
            &mut io_status,
            storage.as_ptr() as *const _,
            info_len_u32,
            FileRenameInformationEx,
        )
    };
    if status >= 0 {
        return Ok(());
    }
    let error = nt_error(status);
    if !is_unsupported(&error) {
        return Err(error);
    }

    unsafe {
        (*info).Anonymous.ReplaceIfExists = true;
    }
    let mut io_status = IO_STATUS_BLOCK::default();
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle() as _,
            &mut io_status,
            storage.as_ptr() as *const _,
            info_len_u32,
            FileRenameInformation,
        )
    };
    if status < 0 {
        return Err(nt_error(status));
    }
    Ok(())
}

fn nt_create_file(
    parent: RawHandle,
    name: &str,
    desired_access: u32,
    share_access: u32,
    create_disposition: u32,
    create_options: u32,
) -> io::Result<File> {
    let mut wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
    let byte_len = u16::try_from(wide.len() * 2)
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "file name is too long"))?;
    wide.push(0);
    let maximum_len = u16::try_from(wide.len() * 2)
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "file name is too long"))?;
    let object_name = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: maximum_len,
        Buffer: wide.as_mut_ptr(),
    };
    let object_attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent as _,
        ObjectName: &object_name,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut io_status = IO_STATUS_BLOCK::default();
    let mut handle = null_mut();
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            desired_access,
            &object_attributes,
            &mut io_status,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share_access,
            create_disposition,
            create_options,
            null(),
            0,
        )
    };
    if status < 0 {
        return Err(nt_error(status));
    }
    if handle.is_null() {
        return Err(io::Error::other(
            "NtCreateFile succeeded without returning a handle",
        ));
    }
    Ok(unsafe { File::from_raw_handle(handle as RawHandle) })
}

fn nt_error(status: NTSTATUS) -> io::Error {
    let code = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(code as i32)
}

fn attribute_tag(file: &File) -> io::Result<FILE_ATTRIBUTE_TAG_INFO> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileAttributeTagInfo,
            &mut info as *mut _ as *mut _,
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn verify_directory(file: &File, path: &Path) -> io::Result<()> {
    let info = attribute_tag(file)?;
    if info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("{} is a junction or symbolic link", path.display()),
        ));
    }
    if info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("{} is not a folder", path.display()),
        ));
    }
    Ok(())
}

fn refuse_reparse_file(file: &File, relative: &str) -> Result<()> {
    let info = attribute_tag(file)
        .map_err(anyhow::Error::from)
        .with_context(|| format!("couldn't inspect {relative}"))?;
    if info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        bail!("{relative} is a junction or symbolic link");
    }
    if info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        bail!("{relative} is a folder, not a file");
    }
    Ok(())
}

fn delete_by_handle(file: &File) -> io::Result<()> {
    let info_ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as _,
            FileDispositionInfoEx,
            &info_ex as *const _ as *const _,
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if !is_unsupported(&error) {
        return Err(error);
    }

    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as _,
            FileDispositionInfo,
            &info as *const _ as *const _,
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn final_path_by_handle(file: &File) -> io::Result<PathBuf> {
    let mut capacity = 1024usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle() as _,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len as usize >= buffer.len() {
            capacity = len as usize + 1;
            continue;
        }
        return Ok(PathBuf::from(std::ffi::OsString::from_wide(
            &buffer[..len as usize],
        )));
    }
}

fn is_not_found(error: &io::Error) -> bool {
    error.kind() == ErrorKind::NotFound || matches!(error.raw_os_error(), Some(2 | 3))
}

fn is_already_exists(error: &io::Error) -> bool {
    error.kind() == ErrorKind::AlreadyExists || matches!(error.raw_os_error(), Some(80 | 183))
}

fn is_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == ERROR_INVALID_PARAMETER as i32 || code == ERROR_NOT_SUPPORTED as i32
    )
}
