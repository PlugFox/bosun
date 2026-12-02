//! Read only plain files reached through plain directories inside the designated checkout.

use std::ffi::OsStr;
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::lfs::{Pointer, hex};

pub(super) fn os_path(path: &[u8]) -> Option<&OsStr> {
    if path.contains(&0) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        Some(OsStr::from_bytes(path))
    }
    #[cfg(windows)]
    {
        std::str::from_utf8(path).ok().map(OsStr::new)
    }
}

/// Git paths consist of literal, slash-separated components. In particular, Windows
/// backslashes, drive prefixes and alternate data streams never become filesystem paths.
pub(super) fn relative_path(path: &[u8]) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for part in path.split(|&b| b == b'/') {
        if matches!(part, b"" | b"." | b"..")
            || cfg!(windows)
                && (part.iter().any(|b| matches!(b, b'\\' | b':'))
                    || part.ends_with(b".")
                    || part.ends_with(b" "))
        {
            return None;
        }
        let part = Path::new(os_path(part)?);
        if !matches!(part.components().next(), Some(Component::Normal(_))) {
            return None;
        }
        relative.push(part);
    }
    Some(relative)
}

pub(super) fn plain_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| {
        #[cfg(windows)]
        if windows_reparse(&meta) {
            return false;
        }
        meta.is_dir()
    })
}

pub(super) struct CheckedFile {
    file: File,
    #[cfg(unix)]
    before: std::fs::Metadata,
    #[cfg(windows)]
    _parents: Vec<File>,
}

impl CheckedFile {
    pub(super) fn matching(root: &Path, relative: &Path, pointer: &Pointer) -> Option<Self> {
        let checked = Self::open(root, relative)?;
        if checked.file.metadata().ok()?.len() != pointer.size {
            return None;
        }
        let mut remaining = (&checked.file).take(pointer.size.saturating_add(1));
        let mut digest = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut size = 0u64;
        loop {
            let n = remaining.read(&mut buffer).ok()?;
            if n == 0 {
                break;
            }
            size += n as u64;
            digest.update(&buffer[..n]);
        }
        // Mutant (`mutant_follow_lfs_ignores_oid_mismatch`): a matching size proves equality.
        if size != pointer.size
            || (!bosun_mutant::mutant!("mutant_follow_lfs_ignores_oid_mismatch")
                && hex(&digest.finalize()) != pointer.oid)
        {
            return None;
        }
        Some(checked)
    }

    #[cfg(unix)]
    fn open(root: &Path, relative: &Path) -> Option<Self> {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags, open, openat, statat};

        let dirs = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut parent = open("/", dirs, Mode::empty()).ok()?;
        // Walk descriptor-relative from the filesystem root so even a replaced ancestor
        // of the checkout cannot redirect an open through a symlink.
        for part in root
            .components()
            .skip(1)
            .chain(relative.parent()?.components())
        {
            parent = openat(&parent, part.as_os_str(), dirs, Mode::empty()).ok()?;
        }
        let name = relative.file_name()?;
        let stat = statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return None;
        }
        // NONBLOCK protects the open itself if a FIFO replaces the regular file.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = File::from(openat(&parent, name, flags, Mode::empty()).ok()?);
        let before = file.metadata().ok()?;
        before.is_file().then_some(Self { file, before })
    }

    #[cfg(unix)]
    pub(super) fn is_current(&self, root: &Path, relative: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;

        let stamp = |meta: &std::fs::Metadata| {
            (
                meta.dev(),
                meta.ino(),
                meta.mode(),
                meta.len(),
                meta.mtime(),
                meta.mtime_nsec(),
                meta.ctime(),
                meta.ctime_nsec(),
            )
        };
        Self::open(root, relative).is_some_and(|now| stamp(&now.before) == stamp(&self.before))
    }

    #[cfg(windows)]
    fn open(root: &Path, relative: &Path) -> Option<Self> {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, FILE_TRAVERSE,
        };

        let path = root.join(relative);
        let mut parents: Vec<_> = path
            .ancestors()
            .skip(1)
            .take_while(|parent| parent.starts_with(root))
            .collect();
        parents.reverse();
        // Pin each directory without sharing delete access before opening its child.
        let mut pinned = Vec::new();
        for parent in parents {
            let dir = OpenOptions::new()
                .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(parent)
                .ok()?;
            let meta = dir.metadata().ok()?;
            if !meta.is_dir() || windows_reparse(&meta) {
                return None;
            }
            pinned.push(dir);
        }
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || windows_reparse(&meta) || path.canonicalize().ok()? != path {
            return None;
        }
        Some(Self {
            file,
            _parents: pinned,
        })
    }

    #[cfg(windows)]
    pub(super) fn is_current(&self, root: &Path, relative: &Path) -> bool {
        // The file denies writes and deletion while we hold it. The directory handles
        // pin its name; check the exact canonical spelling again before accepting it.
        let path = root.join(relative);
        self.file
            .metadata()
            .is_ok_and(|meta| meta.is_file() && !windows_reparse(&meta))
            && path.canonicalize().is_ok_and(|actual| actual == path)
    }
}

#[cfg(windows)]
fn windows_reparse(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}
