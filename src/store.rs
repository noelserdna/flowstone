use crate::disk::DiskStore;
use crate::error::Result;
use crate::options::Options;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::RwLock;

/// Changes to apply together: each key with its new value, or `None` to delete it. If a key appears more than once,
/// the last change counts.
pub type Batch = Vec<(Vec<u8>, Option<Vec<u8>>)>;

/// Longest key, in bytes.
pub(crate) const MAX_KEY: usize = u16::MAX as usize;

/// An ordered key-value store, on disk or in memory. See the [crate documentation](crate).
pub struct Store(Kind);

enum Kind {
    Memory(RwLock<BTreeMap<Vec<u8>, Vec<u8>>>),
    Disk(DiskStore),
}

impl Store {
    /// Opens the store in the directory `path`, or creates it if there is none. The directory is for the store alone,
    /// and only one `Store` can have it open.
    ///
    /// All the flushes that were completed are there, and nothing written after them, except that the flush that was
    /// under way during a crash may be there too, whole.
    pub fn open(path: impl AsRef<Path>, options: Options) -> Result<Self> {
        options.check()?;
        Ok(Store(Kind::Disk(DiskStore::open(path.as_ref(), options)?)))
    }

    /// A store without files, that answers the same. For tests.
    pub fn in_memory() -> Self {
        Store(Kind::Memory(Default::default()))
    }

    /// The value of `key`.
    ///
    /// # Panics
    ///
    /// If what is on disk is damaged.
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match &self.0 {
            Kind::Memory(map) => map.read().unwrap().get(key).cloned(),
            Kind::Disk(disk) => disk.get(key),
        }
    }

    /// Up to `limit` keys from `from` (included) to `to` (excluded) with their values, in order.
    ///
    /// # Panics
    ///
    /// If what is on disk is damaged.
    pub fn range(&self, from: &[u8], to: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.range_prefix(from, to, limit, usize::MAX)
    }

    /// Like [`Store::range`], but only the first `prefix` bytes of each value. Up to 32 bytes, large values are not
    /// even read.
    ///
    /// # Panics
    ///
    /// If what is on disk is damaged.
    pub fn range_prefix(
        &self,
        from: &[u8],
        to: &[u8],
        limit: usize,
        prefix: usize,
    ) -> Vec<(Vec<u8>, Vec<u8>)> {
        if from >= to {
            return vec![];
        }
        match &self.0 {
            Kind::Memory(map) => map
                .read()
                .unwrap()
                .range(from.to_vec()..to.to_vec())
                .take(limit)
                .map(|(k, v)| (k.clone(), v[..v.len().min(prefix)].to_vec()))
                .collect(),
            Kind::Disk(disk) => disk.range_prefix(from, to, limit, prefix),
        }
    }

    /// Applies a batch in memory, all of it at once for whoever reads. It will be durable after the next
    /// [`Store::flush`], together with everything written before it.
    ///
    /// Once more than [`Options::memory_limit`] bytes are waiting, it blocks until **another thread** begins a flush.
    ///
    /// # Panics
    ///
    /// If a key is longer than 65,535 bytes or a value takes 2 GiB or more, before changing anything; or if an
    /// earlier flush or the background thread failed.
    pub fn write(&self, batch: Batch) {
        for (key, value) in &batch {
            assert!(
                key.len() <= MAX_KEY,
                "flowstone: a key of more than 65,535 bytes"
            );
            let len = value.as_ref().map_or(0, Vec::len);
            assert!(len < 1 << 31, "flowstone: a value of 2 GiB or more");
        }
        match &self.0 {
            Kind::Memory(map) => {
                let mut map = map.write().unwrap();
                for (key, value) in batch {
                    match value {
                        Some(value) => map.insert(key, value),
                        None => map.remove(&key),
                    };
                }
            }
            Kind::Disk(disk) => disk.write(batch),
        }
    }

    /// Makes everything written so far durable, all or nothing, and returns how many bytes of keys and values that
    /// was. Writes and reads go on in the meantime. In memory it does nothing and returns 0.
    ///
    /// # Panics
    ///
    /// If the disk fails. What was not durable is still not, and the store no longer accepts writes.
    pub fn flush(&self) -> usize {
        match &self.0 {
            Kind::Memory(_) => 0,
            Kind::Disk(disk) => disk.flush(),
        }
    }

    /// Waits until the background thread has nothing left to do. For tests and measurements.
    ///
    /// # Panics
    ///
    /// If the background thread failed.
    pub fn wait_idle(&self) {
        if let Kind::Disk(disk) = &self.0 {
            disk.wait_idle();
        }
    }

    #[cfg(test)]
    pub(crate) fn disk(&self) -> &DiskStore {
        match &self.0 {
            Kind::Disk(disk) => disk,
            Kind::Memory(_) => panic!("not on disk"),
        }
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Kind::Memory(_) => f.write_str("Store(in memory)"),
            Kind::Disk(disk) => write!(f, "Store({})", disk.dir().display()),
        }
    }
}
