//! The commit step of this crate's safe writes: move a staged, already synced
//! file over its destination.

use std::io;
use std::path::Path;

/// [`tokscale_core::fs_atomic::replace_file`], plus one fallback on Windows
/// (#238).
///
/// `MoveFileExW` answers `ERROR_ACCESS_DENIED` while the destination is open,
/// even by a reader that shares delete. After the engine's retries,
/// `std::fs::rename` is tried once: on that error it renames with POSIX
/// semantics, so such a reader keeps the old file and the name takes the new
/// one. A reader that does not share delete still fails the replace, with the
/// engine's error.
///
/// `std::fs::rename` does not ask for write-through, so the moved file is
/// flushed through a handle opened before the rename. A failed flush is not an
/// error of the replace: callers take `Err` to mean that the old file is still
/// in place, and the staged bytes were synced before.
pub(crate) fn replace_file(staged: &Path, destination: &Path) -> io::Result<()> {
    let result = tokscale_core::fs_atomic::replace_file(staged, destination);
    #[cfg(windows)]
    let result = result.or_else(|error| {
        const ERROR_ACCESS_DENIED: i32 = 5;
        if error.raw_os_error() != Some(ERROR_ACCESS_DENIED) {
            return Err(error);
        }
        let Ok(moved) = std::fs::OpenOptions::new().write(true).open(staged) else {
            return Err(error);
        };
        if std::fs::rename(staged, destination).is_err() {
            return Err(error);
        }
        let _ = moved.sync_all();
        Ok(())
    });
    result
}
