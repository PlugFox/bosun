//! Windows directory removal by handle, for an empty directory whose identity was verified.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Component, Path, Prefix};

use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_STREAM_INFO, FILE_TRAVERSE, FileDispositionInfoEx, FileIdInfo, FileStreamInfo,
    GetFileInformationByHandleEx, SetFileInformationByHandle,
};

use super::size_of_u32;

/// A plain directory and its pinned ancestors on a drive-letter path. Holding them open without
/// sharing delete access prevents renames during use.
#[derive(Debug)]
pub struct Directory {
    file: File,
    parents: Vec<File>,
}

impl Directory {
    /// Open each component from the drive root down. `delete` requests delete access on the
    /// final component so it can later be removed through this same handle.
    ///
    /// # Errors
    ///
    /// Requires an absolute drive-letter path with plain, accessible directory components.
    pub fn open(path: &Path, delete: bool) -> io::Result<Self> {
        if !path.is_absolute()
            || !matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || path.components().any(|part| part == Component::ParentDir)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let ancestors: Vec<_> = path.ancestors().skip(1).collect();
        let parents = ancestors
            .into_iter()
            .rev()
            .map(|parent| open_dir(parent, false))
            .collect::<io::Result<_>>()?;
        let file = open_dir(path, delete)?;
        Ok(Self { file, parents })
    }

    /// Stable filesystem identities of the parent and final component.
    ///
    /// # Errors
    ///
    /// Returns an error when the filesystem cannot supply their identities.
    pub fn identities(&self) -> io::Result<[[u8; 32]; 2]> {
        let parent = self.parents.last().ok_or(io::ErrorKind::InvalidInput)?;
        Ok([identity(parent)?, identity(&self.file)?])
    }

    /// Whether the directory holds named data streams, which a directory listing omits.
    ///
    /// # Errors
    /// Returns an error if the filesystem cannot query stream information.
    pub fn has_data_streams(&self) -> io::Result<bool> {
        let mut info = FILE_STREAM_INFO::default();
        // SAFETY: The pointer and size describe aligned writable memory for the specified
        // information class. A stream list that does not fit is already evidence of data.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                self.file.as_raw_handle(),
                FileStreamInfo,
                (&raw mut info).cast(),
                size_of_u32::<FILE_STREAM_INFO>(),
            )
        };
        if ok != 0 {
            return Ok(info.StreamNameLength != 0 || info.NextEntryOffset != 0);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(i32::cast_unsigned) {
            Some(ERROR_HANDLE_EOF) => Ok(false),
            Some(ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER) => Ok(true),
            _ => Err(error),
        }
    }

    /// Remove this exact directory. Windows checks emptiness as part of the operation.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory is nonempty, delete access was not granted, or the
    /// filesystem refuses removal by handle.
    pub fn remove_empty(self) -> io::Result<()> {
        check_directory(&self.file)?;
        if self.has_data_streams()? {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
        let info = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
        };
        // SAFETY: The handle and typed input buffer are valid for this call. The information
        // class matches the buffer, and the handle was opened without following reparse points.
        let ok = unsafe {
            SetFileInformationByHandle(
                self.file.as_raw_handle(),
                FileDispositionInfoEx,
                (&raw const info).cast(),
                size_of_u32::<FILE_DISPOSITION_INFO_EX>(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // Close the delete handle before releasing the ancestors. POSIX disposition removes
        // its name on close, even if another handle remains open.
        drop(self.file);
        Ok(())
    }
}

fn open_dir(path: &Path, delete: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES | if delete { DELETE } else { 0 })
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    check_directory(&file)?;
    Ok(file)
}

fn check_directory(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

/// Open a plain file without following a reparse point or sharing write or delete access.
/// The caller must already have pinned its containing path.
///
/// # Errors
///
/// Refuses reparse points, non-files and inaccessible paths.
pub fn open_plain_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Identify an open object by its volume, file ID and creation time, including across renames.
///
/// # Errors
///
/// Returns an error when handle metadata or filesystem identities cannot be queried.
pub fn identity(file: &File) -> io::Result<[u8; 32]> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: The handle and writable output buffer are valid for the call, and the
    // information class matches the type and size of the buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of_u32::<FILE_ID_INFO>(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut id = [0; 32];
    id[..8].copy_from_slice(&info.VolumeSerialNumber.to_le_bytes());
    id[8..24].copy_from_slice(&info.FileId.Identifier);
    id[24..].copy_from_slice(&file.metadata()?.creation_time().to_le_bytes());
    Ok(id)
}
