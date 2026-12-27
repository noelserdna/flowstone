//! Names of the files of a store and the ways of making them durable.

use crate::error::{on, Result};
use std::fs::File;
use std::path::{Path, PathBuf};

pub const LOCK: &str = "lock";
pub const INDEX: &str = "index";
pub const NEW_INDEX: &str = "index.new";
pub const VALUES: &str = "values";
pub const LOG_PREFIX: &str = "log-";
pub const TABLE_PREFIX: &str = "table-";

/// Data goes to the disk in pieces of this size.
pub const PIECE: usize = 512 << 10;

pub fn log_path(dir: &Path, number: u64) -> PathBuf {
    dir.join(format!("{LOG_PREFIX}{number}"))
}

pub fn table_path(dir: &Path, number: u64) -> PathBuf {
    dir.join(format!("{TABLE_PREFIX}{number}"))
}

/// Makes the creation, renaming and removal of files in `dir` durable.
pub fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir).and_then(|d| d.sync_all()).map_err(on(dir))
}

/// Sends the piece just written to the disk and waits for it, without forcing the file system to commit its own
/// journal. It guarantees nothing: that is what the `sync_data` at the end is for. The point is that there is never
/// much pending, which is what makes somebody else's `fsync` slow.
pub fn write_out(file: &File, path: &Path, from: u64, len: usize) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn sync_file_range(fd: i32, offset: i64, len: i64, flags: u32) -> i32;
        }
        // Wait for what was already on its way, start the rest, wait for it
        const WAIT_BEFORE_WRITE_WAIT_AFTER: u32 = 7;
        // SAFETY: plain system call on a descriptor that is open during the call
        let done = unsafe {
            sync_file_range(
                file.as_raw_fd(),
                from as i64,
                len as i64,
                WAIT_BEFORE_WRITE_WAIT_AFTER,
            )
        };
        if done == 0 {
            return Ok(());
        }
    }
    let _ = (from, len);
    file.sync_data().map_err(on(path))
}
