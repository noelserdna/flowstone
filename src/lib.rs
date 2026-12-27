//! Flowstone is an embedded, ordered key-value store for programs that keep their own journal.
//!
//! Such a program secures its journal, usually on the same disk, before it answers anybody, and can replay it after a
//! crash. What it needs from the store that holds its state is different from what a general database offers:
//!
//! * [`Store::write`] only touches memory. [`Store::flush`] makes everything written so far durable, all or nothing.
//!   After a crash the store holds exactly some completed flush, and the owner replays its journal from there.
//! * Few bytes reach the disk: large values are written once, everything is compressed, and data is rewritten rarely.
//! * Background writes are paced and handed to the disk in small pieces, so that the
//!   journal does not wait behind them.
//!
//! ```
//! use flowstone::{Options, Store};
//!
//! # let dir = std::env::temp_dir().join(format!("flowstone-doc-{}", std::process::id()));
//! let store = Store::open(&dir, Options::default())?;
//! store.write(vec![
//!     (b"account/ann".to_vec(), Some(b"100".to_vec())),
//!     (b"account/bob".to_vec(), Some(b"250".to_vec())),
//!     (b"account/old".to_vec(), None), // delete
//! ]);
//! assert_eq!(store.get(b"account/ann"), Some(b"100".to_vec())); // visible at once
//! store.flush(); // durable from here on
//! assert_eq!(store.range(b"account/", b"account0", 10).len(), 2);
//! # drop(store);
//! # std::fs::remove_dir_all(&dir).unwrap();
//! # Ok::<(), flowstone::Error>(())
//! ```
//!
//! # Threads
//!
//! A [`Store`] is meant to be shared (`Arc<Store>`): one thread writes, another one calls [`Store::flush`] at its own
//! pace, any number of them read. The store runs one more thread of its own, which builds and merges tables.
//!
//! # Damage and disk failures
//!
//! Everything on disk carries a checksum, checked before the data is decompressed or used. What does not match is
//! never returned as data:
//!
//! * [`Store::open`] returns an [`Error`] and leaves the files as they were. The one exception is an incomplete record
//!   at the very end of the last log: a flush that never finished, which is dropped.
//! * Damage found later, while reading a table block or a large value, is a **panic**, and so is any failed write.
//!   There is no good way to go on: the owner should stop and rebuild the state from its journal or a copy.
//! * If a flush or the background thread fails, the store stops accepting work: every later [`Store::write`] and
//!   [`Store::flush`] panics too. A failed `fsync` is never retried.
//!
//! The checksum detects accidents, not attackers who can write to the files.
//!
//! The on-disk format and the reasons behind it are in `docs/design.md`.

#[cfg(not(unix))]
compile_error!(
    "flowstone needs a Unix system: it relies on positioned reads and on syncing directories"
);

mod bytes;
mod checksum;
mod compactor;
mod compress;
mod crash;
mod disk;
mod entry;
mod error;
mod files;
mod index;
mod log;
mod options;
mod pace;
mod store;
mod table;
mod values;

#[cfg(test)]
mod tests;

pub use error::Error;
pub use options::Options;
pub use store::{Batch, Store};
