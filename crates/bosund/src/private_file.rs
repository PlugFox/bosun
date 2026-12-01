//! Files readable and writable by the current user alone.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::Path;

/// Creates a new file with an owner-only DACL on Windows or mode 0600 on Unix.
pub(crate) fn create(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    return bosun_proc::pipe::OwnerOnly::new()?.create_file(path);
    #[cfg(not(windows))]
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)
    }
}

/// Replaces any file left at `path` with a new private file.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = create(path)?;
    file.write_all(bytes)?;
    file.flush()
}
