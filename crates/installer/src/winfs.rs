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
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_DIRECTORY_INFORMATION, FILE_NON_DIRECTORY_FILE,
    FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT,
    FILE_RENAME_IGNORE_READONLY_ATTRIBUTE, FILE_RENAME_INFORMATION, FILE_RENAME_POSIX_SEMANTICS,
    FILE_RENAME_REPLACE_IF_EXISTS, FILE_SYNCHRONOUS_IO_NONALERT, FILE_WRITE_THROUGH,
    FileDirectoryInformation, FileRenameInformation, FileRenameInformationEx, NtCreateFile,
    NtQueryDirectoryFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, NTSTATUS,
    OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_NO_MORE_FILES, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO,
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FileAttributeTagInfo,
    FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, SYNCHRONIZE, SetFileInformationByHandle, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use crate::archive::validate_archive_path;
use crate::paths::canonicalize_path;

pub struct SecureDir {
    root: File,
    path: PathBuf,
    can_delete_root: bool,
}

pub struct InstallerTempCleanup {
    pub removed: usize,
    pub warnings: Vec<String>,
    pub removed_files: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteFileOutcome {
    Deleted,
    Missing,
    NotDeletable,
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

    /// Atomically replaces a file with durable contents. The temporary file is written through and
    /// flushed before the rename publishes it.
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

    /// Atomically publishes a file that must not already exist. The temporary file is written
    /// through and flushed before a no-replace rename publishes it, so a partially written file is
    /// never visible at `relative` and an existing file is never replaced.
    pub fn write_new_file(&self, relative: &str, data: &[u8]) -> Result<()> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = self
            .open_parent_chain(parents, true)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't create the parent folders for {relative}"))?;
        refuse_existing_reparse(parent.handle, leaf[0], relative)?;
        write_no_replace_file(parent.handle, leaf[0], data)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't write {relative}"))
    }

    /// Writes a complete temporary file next to `relative` and returns its install-root-relative path.
    /// The caller decides when to rename it into place, which lets an upgrade stage every file before
    /// it touches the live installation.
    pub fn write_temp_file(&self, relative: &str, data: &[u8]) -> Result<String> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = self
            .open_parent_chain(parents, true)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't create the parent folders for {relative}"))?;
        refuse_existing_reparse(parent.handle, leaf[0], relative)?;
        let temp_name = write_new_temp_file(parent.handle, data)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't stage {relative}"))?;
        Ok(join_archive_path(parents, &temp_name))
    }

    pub fn rename_file(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        if self.rename_file_if_exists(from, to, replace)? {
            return Ok(());
        }
        bail!("couldn't rename {from} because it does not exist")
    }

    /// Renames one verified file inside the install root. Both the source open and the rename target
    /// are handle-relative, and reparse points themselves are never followed.
    pub fn rename_file_if_exists(&self, from: &str, to: &str, replace: bool) -> Result<bool> {
        let from_parts = archive_parts(from)?;
        let (from_parents, from_leaf) = from_parts.split_at(from_parts.len() - 1);
        let from_parent = match self.open_parent_chain(from_parents, false) {
            Ok(parent) => parent,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open the parent folders for {from}"));
            }
        };

        let to_parts = archive_parts(to)?;
        let (to_parents, to_leaf) = to_parts.split_at(to_parts.len() - 1);
        let to_parent = self
            .open_parent_chain(to_parents, true)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't open the parent folders for {to}"))?;

        let file = match nt_create_file(
            from_parent.handle,
            from_leaf[0],
            DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(file) => file,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open {from} for renaming"));
            }
        };
        refuse_reparse_file(&file, from)?;
        retry_transient(|| rename_by_handle(&file, to_parent.handle, to_leaf[0], replace))
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't rename {from} to {to}"))?;
        Ok(true)
    }

    pub fn file_exists(&self, relative: &str) -> Result<bool> {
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
        match nt_create_file(
            parent.handle,
            leaf[0],
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(_) => Ok(true),
            Err(error) if is_not_found(&error) => Ok(false),
            Err(error) => Err(anyhow::Error::from(error))
                .with_context(|| format!("couldn't inspect {relative}")),
        }
    }

    /// Returns true only for an existing non-directory, non-reparse file. Callers that need the
    /// object at `relative` to be usable as a plain file can skip directories and links without
    /// following them.
    pub fn plain_file_exists(&self, relative: &str) -> Result<bool> {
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
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(file) => file,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't inspect {relative}"));
            }
        };
        let attributes = attribute_tag(&file)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't inspect {relative}"))?;
        Ok(
            attributes.FileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                == 0,
        )
    }

    /// Opens a file with the access a replacement needs. This preflight catches ordinary handles
    /// that were opened without delete sharing. It is not a running-image check: Windows generally
    /// permits renaming a running executable or loaded DLL aside, so those files can pass here even
    /// while their moved-aside backup remains impossible to delete until the image is unloaded.
    pub fn ensure_replaceable(&self, relative: &str) -> Result<()> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = match self.open_parent_chain(parents, false) {
            Ok(parent) => parent,
            Err(error) if is_not_found(&error) => return Ok(()),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open the parent folders for {relative}"));
            }
        };
        let file = match nt_create_file(
            parent.handle,
            leaf[0],
            DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        ) {
            Ok(file) => file,
            Err(error) if is_not_found(&error) => return Ok(()),
            Err(error) => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("couldn't open {relative} for replacement"));
            }
        };
        refuse_reparse_file(&file, relative)
    }

    /// Lists installer backup files inside the install root without following reparse points.
    /// A running executable or loaded DLL can still be using one of these files after setup moved
    /// it aside, so Restart Manager needs their current paths as well as the live manifest paths.
    pub fn installer_backup_files(&self) -> Result<Vec<String>> {
        let root = nt_create_file(
            self.root.as_raw_handle(),
            "",
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_OPEN_REPARSE_POINT
                | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(anyhow::Error::from)
        .context("couldn't open the install folder to look for backup files")?;

        let mut backups = Vec::new();
        let mut stack = vec![(root, String::new())];
        while let Some((directory, prefix)) = stack.pop() {
            let entries = list_directory(&directory)
                .map_err(anyhow::Error::from)
                .context("couldn't list the install folder while looking for backup files")?;
            for entry in entries {
                let is_directory = entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                let is_reparse = entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                let relative = if prefix.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{prefix}/{}", entry.name)
                };
                if !is_directory && !is_reparse && is_backup_file_name(&entry.name) {
                    backups.push(relative);
                } else if is_directory && !is_reparse {
                    let child = match open_directory_relative(
                        directory.as_raw_handle(),
                        &entry.name,
                        false,
                    ) {
                        Ok(child) => child,
                        Err(error) if is_not_found(&error) => continue,
                        Err(error) => {
                            return Err(anyhow::Error::from(error)).with_context(|| {
                                format!("couldn't open install subfolder {} while looking for backup files", entry.name)
                            });
                        }
                    };
                    verify_directory(&child, Path::new(&entry.name))
                        .map_err(anyhow::Error::from)
                        .with_context(|| {
                            format!("couldn't verify install subfolder {}", entry.name)
                        })?;
                    stack.push((child, relative));
                }
            }
        }
        backups.sort();
        Ok(backups)
    }

    /// Lists the leaf names directly inside the install root without following reparse points.
    /// Callers decide which names are meaningful; even directories are returned so a malformed
    /// entry cannot silently impersonate a missing file.
    pub fn root_entry_names(&self) -> Result<Vec<String>> {
        let root = nt_create_file(
            self.root.as_raw_handle(),
            "",
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_OPEN_REPARSE_POINT
                | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(anyhow::Error::from)
        .context("couldn't open the install folder to list its files")?;
        let entries = list_directory(&root)
            .map_err(anyhow::Error::from)
            .context("couldn't list the install folder")?;
        Ok(entries.into_iter().map(|entry| entry.name).collect())
    }

    /// Removes crash leftovers matching the installer's own `.ferro-write-<pid>-<n>.tmp` and
    /// `.ferro-backup-*.tmp` patterns. Backup deletion failures are warnings because a backup can
    /// still be the image of a running executable or a loaded DLL; a later setup run removes it.
    /// Traversal is handle-relative and only enters verified non-reparse directories inside the root.
    pub fn cleanup_installer_temps(&self) -> Result<InstallerTempCleanup> {
        let root = nt_create_file(
            self.root.as_raw_handle(),
            "",
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_OPEN_REPARSE_POINT
                | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(anyhow::Error::from)
        .context("couldn't open the install folder to clean temporary files")?;

        let mut cleanup = InstallerTempCleanup {
            removed: 0,
            warnings: Vec::new(),
            removed_files: Vec::new(),
        };
        let mut stack = vec![(root, String::new())];
        while let Some((directory, prefix)) = stack.pop() {
            let entries = list_directory(&directory)
                .map_err(anyhow::Error::from)
                .context("couldn't list the install folder while cleaning temporary files")?;
            for entry in entries {
                let is_directory = entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                let is_reparse = entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                let relative = if prefix.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{prefix}/{}", entry.name)
                };
                let is_backup = is_backup_file_name(&entry.name);
                if !is_directory
                    && !is_reparse
                    && (is_write_temp_file_name(&entry.name) || is_backup)
                {
                    match delete_child_file(&directory, &entry.name) {
                        Ok(true) => {
                            cleanup.removed += 1;
                            cleanup.removed_files.push(relative);
                        }
                        Ok(false) => {}
                        Err(error) if is_backup => {
                            cleanup.warnings.push(format!(
                                "couldn't remove backup {relative}: {error}; setup will try again later"
                            ));
                        }
                        Err(error) => {
                            return Err(anyhow::Error::from(error)).with_context(|| {
                                format!("couldn't remove temporary file {relative}")
                            });
                        }
                    }
                } else if is_directory && !is_reparse {
                    let child = match open_directory_relative(
                        directory.as_raw_handle(),
                        &entry.name,
                        false,
                    ) {
                        Ok(child) => child,
                        Err(error) if is_not_found(&error) => continue,
                        Err(error) => {
                            return Err(anyhow::Error::from(error)).with_context(|| {
                                format!("couldn't open install subfolder {} while cleaning temporary files", entry.name)
                            });
                        }
                    };
                    verify_directory(&child, Path::new(&entry.name))
                        .map_err(anyhow::Error::from)
                        .with_context(|| {
                            format!("couldn't verify install subfolder {}", entry.name)
                        })?;
                    stack.push((child, relative));
                }
            }
        }
        Ok(cleanup)
    }

    /// Removes what the launcher's in-app updater leaves in an install: the `.ferro-update` folder (downloads,
    /// staged payload, swap journal, lock) and `<file>.old-<digits>` copies kept until a new version confirmed.
    /// Handle-relative like the rest of the uninstaller: links are deleted, never followed, and only verified
    /// non-reparse folders inside the root are entered. Failures come back as warnings (an old copy can still be
    /// the image of a running process).
    pub fn remove_in_app_update_leftovers(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let root = match open_directory_relative(self.root.as_raw_handle(), "", false) {
            Ok(root) => root,
            Err(error) => {
                warnings.push(format!("couldn't open the install folder to remove update leftovers: {error}"));
                return warnings;
            }
        };
        let mut stack = vec![(root, String::new())];
        while let Some((directory, prefix)) = stack.pop() {
            let entries = match list_directory(&directory) {
                Ok(entries) => entries,
                Err(error) => {
                    warnings.push(format!("couldn't list {}: {error}", if prefix.is_empty() { "the install folder" } else { &prefix }));
                    continue;
                }
            };
            for entry in entries {
                let is_directory = entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                let is_reparse = entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                let relative = if prefix.is_empty() { entry.name.clone() } else { format!("{prefix}/{}", entry.name) };
                if prefix.is_empty() && entry.name.eq_ignore_ascii_case(".ferro-update") {
                    if let Err(error) = remove_tree(&directory, &entry.name, is_directory && !is_reparse) {
                        warnings.push(format!("couldn't remove {relative}: {error}"));
                    }
                } else if !is_directory && !is_reparse && is_in_app_old_file_name(&entry.name) {
                    if let Err(error) = delete_child_file(&directory, &entry.name) {
                        warnings.push(format!("couldn't remove {relative}: {error}"));
                    }
                } else if is_directory && !is_reparse {
                    match open_directory_relative(directory.as_raw_handle(), &entry.name, false) {
                        Ok(child) if verify_directory(&child, Path::new(&entry.name)).is_ok() => stack.push((child, relative)),
                        Ok(_) => warnings.push(format!("skipped {relative}: it isn't a plain folder")),
                        Err(error) if is_not_found(&error) => {}
                        Err(error) => warnings.push(format!("couldn't open {relative}: {error}")),
                    }
                }
            }
        }
        warnings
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

    pub fn delete_file_or_link(&self, relative: &str) -> Result<DeleteFileOutcome> {
        let parts = archive_parts(relative)?;
        let (parents, leaf) = parts.split_at(parts.len() - 1);
        let parent = match self.open_parent_chain(parents, false) {
            Ok(parent) => parent,
            Err(error) if is_not_found(&error) => return Ok(DeleteFileOutcome::Missing),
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
            Err(error) if is_not_found(&error) => return Ok(DeleteFileOutcome::Missing),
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
            return Ok(DeleteFileOutcome::NotDeletable);
        }
        delete_by_handle(&file)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("couldn't delete {relative}"))?;
        drop(file);
        Ok(DeleteFileOutcome::Deleted)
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
            Err(error) => Err(anyhow::Error::from(error))
                .with_context(|| format!("couldn't remove {relative}")),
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

fn join_archive_path(parents: &[&str], leaf: &str) -> String {
    if parents.is_empty() {
        return leaf.to_string();
    }
    format!("{}/{leaf}", parents.join("/"))
}

pub(crate) fn is_backup_file_name(name: &str) -> bool {
    name.starts_with(".ferro-backup-") && name.ends_with(".tmp")
}

pub(crate) fn is_write_temp_file_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(".ferro-write-") else {
        return false;
    };
    let Some(rest) = rest.strip_suffix(".tmp") else {
        return false;
    };
    let Some((pid, counter)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && pid.chars().all(|c| c.is_ascii_digit())
        && !counter.is_empty()
        && counter.chars().all(|c| c.is_ascii_hexdigit())
}

fn create_temp_file(parent: RawHandle) -> io::Result<(String, File)> {
    for _ in 0..100 {
        let counter = WRITE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".ferro-write-{}-{counter:x}.tmp", std::process::id());
        let temp = match retry_transient(|| {
            nt_create_file(
                parent,
                &temp_name,
                DELETE
                    | FILE_WRITE_DATA
                    | FILE_WRITE_ATTRIBUTES
                    | FILE_READ_ATTRIBUTES
                    | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_CREATE,
                FILE_NON_DIRECTORY_FILE
                    | FILE_OPEN_FOR_BACKUP_INTENT
                    | FILE_WRITE_THROUGH
                    | FILE_SYNCHRONOUS_IO_NONALERT,
            )
        }) {
            Ok(temp) => temp,
            Err(error) if is_already_exists(&error) => continue,
            Err(error) => return Err(error),
        };
        return Ok((temp_name, temp));
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "too many installer temporary file name collisions",
    ))
}

fn write_temp_contents(temp: &mut File, data: &[u8]) -> io::Result<()> {
    temp.write_all(data)?;
    temp.sync_all()
}

fn write_new_temp_file(parent: RawHandle, data: &[u8]) -> io::Result<String> {
    let (temp_name, mut temp) = create_temp_file(parent)?;
    if let Err(error) = write_temp_contents(&mut temp, data) {
        let _ = delete_by_handle(&temp);
        return Err(error);
    }
    Ok(temp_name)
}

fn write_replacement_file(parent: RawHandle, leaf: &str, data: &[u8]) -> io::Result<()> {
    let (_, temp) = create_temp_file(parent)?;
    write_temp_and_rename(temp, parent, leaf, data, true)
}

fn write_no_replace_file(parent: RawHandle, leaf: &str, data: &[u8]) -> io::Result<()> {
    let (_, temp) = create_temp_file(parent)?;
    write_temp_and_rename(temp, parent, leaf, data, false)
}

fn write_temp_and_rename(
    mut temp: File,
    parent: RawHandle,
    leaf: &str,
    data: &[u8],
    replace: bool,
) -> io::Result<()> {
    if let Err(error) = write_temp_contents(&mut temp, data) {
        let _ = delete_by_handle(&temp);
        return Err(error);
    }
    if let Err(error) = retry_transient(|| rename_by_handle(&temp, parent, leaf, replace)) {
        let _ = delete_by_handle(&temp);
        return Err(error);
    }
    Ok(())
}

fn rename_by_handle(file: &File, parent: RawHandle, name: &str, replace: bool) -> io::Result<()> {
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
    let ex_flags = if replace {
        FILE_RENAME_REPLACE_IF_EXISTS
            | FILE_RENAME_POSIX_SEMANTICS
            | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE
    } else {
        0
    };
    unsafe {
        (*info).Anonymous.Flags = ex_flags;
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

    // Older Windows versions do not know FileRenameInformationEx or its read-only replacement flag.
    // Clear the attribute through the already verified parent before using the legacy rename class.
    if replace {
        match clear_readonly_attribute(parent, name) {
            Ok(()) => {}
            Err(error) if is_not_found(&error) => {}
            Err(error) => return Err(error),
        }
    }
    unsafe {
        (*info).Anonymous.ReplaceIfExists = replace;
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

fn clear_readonly_attribute(parent: RawHandle, name: &str) -> io::Result<()> {
    let file = nt_create_file(
        parent,
        name,
        FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
    )?;
    let mut info = FILE_BASIC_INFO::default();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileBasicInfo,
            &mut info as *mut _ as *mut _,
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.FileAttributes & FILE_ATTRIBUTE_READONLY == 0 {
        return Ok(());
    }
    info.FileAttributes &= !FILE_ATTRIBUTE_READONLY;
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as _,
            FileBasicInfo,
            &info as *const _ as *const _,
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct DirectoryEntry {
    name: String,
    attributes: u32,
}

fn list_directory(directory: &File) -> io::Result<Vec<DirectoryEntry>> {
    let mut storage = vec![0u64; 8192];
    let byte_len = u32::try_from(storage.len() * size_of::<u64>())
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "directory buffer is too large"))?;
    let mut restart_scan = true;
    let mut out = Vec::new();
    loop {
        let mut io_status = IO_STATUS_BLOCK::default();
        let status = unsafe {
            NtQueryDirectoryFile(
                directory.as_raw_handle() as _,
                null_mut(),
                None,
                null(),
                &mut io_status,
                storage.as_mut_ptr().cast(),
                byte_len,
                FileDirectoryInformation,
                false,
                null(),
                restart_scan,
            )
        };
        restart_scan = false;
        if status == STATUS_NO_MORE_FILES {
            break;
        }
        if status < 0 {
            return Err(nt_error(status));
        }
        if io_status.Information == 0 {
            break;
        }

        let base = storage.as_ptr() as usize;
        let end = base + io_status.Information;
        let mut offset = 0usize;
        loop {
            let fixed_end =
                base + offset + core::mem::offset_of!(FILE_DIRECTORY_INFORMATION, FileName);
            if fixed_end > end {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "directory enumeration returned a truncated entry",
                ));
            }
            let entry_ptr = (base + offset) as *const FILE_DIRECTORY_INFORMATION;
            let entry = unsafe { &*entry_ptr };
            let name_units = entry.FileNameLength as usize / 2;
            let name_start =
                base + offset + core::mem::offset_of!(FILE_DIRECTORY_INFORMATION, FileName);
            let name_end = name_start + entry.FileNameLength as usize;
            if name_end > end {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "directory enumeration returned a truncated file name",
                ));
            }
            let name_wide =
                unsafe { std::slice::from_raw_parts(name_start as *const u16, name_units) };
            if name_wide != [b'.' as u16]
                && name_wide != [b'.' as u16, b'.' as u16]
                && let Ok(name) = String::from_utf16(name_wide)
            {
                out.push(DirectoryEntry {
                    name,
                    attributes: entry.FileAttributes,
                });
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            offset += entry.NextEntryOffset as usize;
        }
    }
    Ok(out)
}

/// `<file>.old-<digits>`: a payload file the launcher's in-app updater set aside.
pub(crate) fn is_in_app_old_file_name(name: &str) -> bool {
    name.rsplit_once(".old-").is_some_and(|(base, stamp)| !base.is_empty() && !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()))
}

/// Deletes `name` in `parent` and, for a verified plain folder, everything in it first. Links (files or
/// folders) are deleted themselves, never followed.
fn remove_tree(parent: &File, name: &str, is_directory: bool) -> io::Result<()> {
    if is_directory {
        let directory = open_directory_relative(parent.as_raw_handle(), name, false)?;
        verify_directory(&directory, Path::new(name))?;
        for entry in list_directory(&directory)? {
            let child_is_directory = entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0;
            remove_tree(&directory, &entry.name, child_is_directory)?;
        }
    }
    let file = match nt_create_file(
        parent.as_raw_handle(),
        name,
        DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
    ) {
        Ok(file) => file,
        Err(error) if is_not_found(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    delete_by_handle(&file)
}

fn delete_child_file(directory: &File, name: &str) -> io::Result<bool> {
    let file = match nt_create_file(
        directory.as_raw_handle(),
        name,
        DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
    ) {
        Ok(file) => file,
        Err(error) if is_not_found(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    let attributes = attribute_tag(&file)?;
    if attributes.FileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Ok(false);
    }
    delete_by_handle(&file)?;
    Ok(true)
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

/// Antivirus scanners, the search indexer and backup agents open freshly written files for a
/// moment without sharing delete access, which makes a create or replacing rename fail with
/// access denied, a sharing violation or a lock violation (a pending delete also reports access
/// denied). Those clear on their own, so retry them briefly before giving up.
fn retry_transient<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const DELAYS_MS: [u64; 8] = [10, 20, 40, 80, 120, 160, 250, 320];
    let mut delays = DELAYS_MS.iter();
    loop {
        match op() {
            Err(error) if is_transient_sharing_error(&error) => match delays.next() {
                Some(&ms) => std::thread::sleep(std::time::Duration::from_millis(ms)),
                None => return Err(error),
            },
            result => return result,
        }
    }
}

fn is_transient_sharing_error(error: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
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
