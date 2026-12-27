use crate::entry::{HEAD, MAX_INLINE};
use crate::error::{Error, Result};

/// Limits of a store. They are not recorded on disk: a store can be reopened with different ones.
///
/// ```
/// let options = flowstone::Options { table_bytes: 16 << 20, ..Default::default() };
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// How much flushed data is gathered in memory before it goes to a table. Larger means fewer rewrites and more
    /// memory: a store holds about this much, and up to three times as much if the disk falls behind. 64 MiB.
    pub table_bytes: usize,
    /// How much may be written without having been flushed. Past it, [`Store::write`](crate::Store::write) waits for
    /// the next flush to begin. 256 MiB.
    pub memory_limit: usize,
    /// Values of at least this many bytes are written once to a file of their own and never moved. Their space is not
    /// recovered. Between 32 bytes and 1 MiB; 16 KiB.
    pub large_value: usize,
    /// Pace of a flush, in bytes per second as they reach the disk. 0 for no limit; 64,000,000.
    pub flush_rate: u64,
    /// Pace of the background tables. It is ignored while they are falling behind. 0 for no limit; 20,000,000.
    pub table_rate: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            table_bytes: 64 << 20,
            memory_limit: 256 << 20,
            large_value: 16 << 10,
            flush_rate: 64_000_000,
            table_rate: 20_000_000,
        }
    }
}

impl Options {
    pub(crate) fn check(&self) -> Result<()> {
        if self.table_bytes == 0 {
            return Err(Error::InvalidOptions("table_bytes must not be zero"));
        }
        if !(HEAD..=MAX_INLINE).contains(&self.large_value) {
            return Err(Error::InvalidOptions(
                "large_value must be between 32 bytes and 1 MiB",
            ));
        }
        Ok(())
    }
}
