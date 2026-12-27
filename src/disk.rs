//! The store on disk: what is in memory at each moment, reads, writes and flushes.

use crate::compactor::{pick_merge, Compactor};
use crate::entry::Slot;
use crate::error::{on, or_panic, Error, Result};
use crate::files::{self, sync_dir, LOCK};
use crate::index::Index;
use crate::log::Log;
use crate::options::Options;
use crate::pace::Pace;
use crate::store::Batch;
use crate::table::{Merge, Table};
use crate::values::ValueFile;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

/// Changes that are not durable yet.
pub type Layer = BTreeMap<Vec<u8>, Option<Vec<u8>>>;
/// Durable changes that are not in a table yet. Large values are not kept in memory, only where they are.
pub type Recent = BTreeMap<Vec<u8>, Slot<Vec<u8>>>;

/// From the newest to the oldest. `flushing` is being made durable. `recent` already is, and `frozen` is on its way
/// to a table; both are still in the logs.
pub struct View {
    pub pending: Layer,
    pub pending_bytes: usize,
    pub flushing: Arc<Layer>,
    pub recent: Recent,
    pub recent_bytes: usize,
    pub frozen: Option<Arc<Recent>>,
    pub tables: Arc<Vec<Arc<Table>>>,
}

/// Which log will be the first one needed, and its first record, once what is frozen is in its table.
#[derive(Clone, Copy)]
pub struct Freeze {
    pub first_log: u64,
    pub first_record: u64,
}

/// What the background thread shares with the rest.
pub struct Shared {
    pub dir: PathBuf,
    pub options: Options,
    pub values: ValueFile,
    pub view: RwLock<View>,
    /// Signalled when `pending` has been emptied
    room: (Mutex<()>, Condvar),
    /// Set while there is something frozen. Signalled on every change, and to stop
    pub freeze: (Mutex<Option<Freeze>>, Condvar),
    pub stop: AtomicBool,
    /// A flush or the background thread panicked
    failed: AtomicBool,
}

impl Shared {
    fn check(&self) {
        assert!(
            !self.failed.load(Ordering::SeqCst),
            "flowstone: {}: unusable since an earlier failure",
            self.dir.display()
        );
    }
}

/// If the thread that holds it panics, the store stops accepting work and nobody is left waiting.
pub struct FailGuard<'a>(pub &'a Shared);

impl Drop for FailGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.failed.store(true, Ordering::SeqCst);
            // Taking each lock makes sure that who was about to wait is already waiting
            drop(self.0.room.0.lock());
            self.0.room.1.notify_all();
            drop(self.0.freeze.0.lock());
            self.0.freeze.1.notify_all();
        }
    }
}

pub struct DiskStore {
    shared: Arc<Shared>,
    log: Mutex<Log>,
    background: Option<JoinHandle<()>>,
    _lock: File,
}

impl DiskStore {
    pub fn open(dir: &Path, options: Options) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(on(dir))?;
        let lock = lock(dir)?;
        let found = file_names(dir)?;
        let index = match Index::read(dir)? {
            Some(index) => index,
            None => create(dir, &found)?,
        };

        let tables = index
            .tables
            .iter()
            .map(|t| Table::open(dir, t.number, t.bytes, t.sum).map(Arc::new))
            .collect::<Result<Vec<_>>>()?;
        let values = ValueFile::open(dir, index.values, false)?;
        let mut recent = Recent::new();
        let log = Log::open(dir, &index, |key, slot| {
            if let Slot::Large(p) = &slot {
                if !values.holds(p) {
                    return Err(Error::corrupt(
                        &dir.join(files::VALUES),
                        "the end of the large values is missing",
                    ));
                }
            }
            recent.insert(key.to_vec(), slot.to_owned());
            Ok(())
        })?;

        remove_leftovers(dir, &found, &index)?;

        let shared = Arc::new(Shared {
            dir: dir.into(),
            options,
            values,
            view: RwLock::new(View {
                pending: Layer::new(),
                pending_bytes: 0,
                flushing: Default::default(),
                recent_bytes: recent.iter().map(|(k, s)| k.len() + s.size()).sum(),
                recent,
                frozen: None,
                tables: Arc::new(tables),
            }),
            room: Default::default(),
            freeze: Default::default(),
            stop: false.into(),
            failed: false.into(),
        });
        let background = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("flowstone".into())
                .spawn(move || {
                    let _guard = FailGuard(&shared);
                    Compactor::new(&shared, index).run();
                })
                .map_err(on(dir))?
        };
        Ok(DiskStore {
            shared,
            log: Mutex::new(log),
            background: Some(background),
            _lock: lock,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.shared.dir
    }

    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let view = self.shared.view.read().unwrap();
        if let Some(value) = view.pending.get(key).or_else(|| view.flushing.get(key)) {
            return value.clone();
        }
        let recent = view
            .recent
            .get(key)
            .or_else(|| view.frozen.as_ref()?.get(key));
        let recent = recent.cloned();
        let tables = view.tables.clone();
        // Files do not change once written: they are read without stopping whoever writes
        drop(view);
        let slot = recent.or_else(|| tables.iter().find_map(|t| or_panic(t.get(key))))?;
        or_panic(self.shared.values.resolve(slot.as_slice(), usize::MAX))
    }

    /// `from` must be before `to`.
    pub fn range_prefix(
        &self,
        from: &[u8],
        to: &[u8],
        limit: usize,
        prefix: usize,
    ) -> Vec<(Vec<u8>, Vec<u8>)> {
        let (mut memory, tables) = {
            let view = self.shared.view.read().unwrap();
            let keys = || from.to_vec()..to.to_vec();
            let mut memory = Recent::new();
            for layer in view.frozen.as_deref().into_iter().chain([&view.recent]) {
                memory.extend(layer.range(keys()).map(|(k, s)| (k.clone(), s.clone())));
            }
            for layer in [&*view.flushing, &view.pending] {
                memory.extend(layer.range(keys()).map(|(k, v)| {
                    let slot = match v {
                        Some(v) => Slot::Inline(v[..v.len().min(prefix)].to_vec()),
                        None => Slot::Deleted,
                    };
                    (k.clone(), slot)
                }));
            }
            (memory, view.tables.clone())
        };

        let older: Vec<_> = Merge::from(&tables, from)
            .take_while(|(k, _)| &k[..] < to)
            .filter(|(k, slot)| slot.is_live() && !memory.contains_key(k))
            .take(limit)
            .collect();
        memory.extend(older);
        memory
            .into_iter()
            .filter(|(_, slot)| slot.is_live())
            .take(limit)
            .filter_map(|(k, slot)| {
                let value = or_panic(self.shared.values.resolve(slot.as_slice(), prefix))?;
                Some((k, value))
            })
            .collect()
    }

    pub fn write(&self, batch: Batch) {
        let mut turn = self.shared.room.0.lock().unwrap();
        self.shared.check();
        while self.shared.view.read().unwrap().pending_bytes > self.shared.options.memory_limit {
            turn = self.shared.room.1.wait(turn).unwrap();
            self.shared.check();
        }
        let mut view = self.shared.view.write().unwrap();
        for (key, value) in batch {
            view.pending_bytes += change_size(&key, &value);
            view.pending.insert(key, value);
        }
    }

    pub fn flush(&self) -> usize {
        let _guard = FailGuard(&self.shared);
        self.shared.check();
        // One flush at a time: `flushing` is in use until it ends
        let mut log = self.log.lock().unwrap();
        self.shared.check();
        let layer = {
            let mut view = self.shared.view.write().unwrap();
            if view.pending.is_empty() {
                return 0;
            }
            view.flushing = Arc::new(std::mem::take(&mut view.pending));
            view.pending_bytes = 0;
            view.flushing.clone()
        };
        drop(self.shared.room.0.lock().unwrap());
        self.shared.room.1.notify_all();

        let mut pace = Pace::new(self.shared.options.flush_rate);
        let mut spend = |bytes| pace.spend(bytes);
        let large = self.shared.options.large_value;
        // The log names the large values, so they have to be durable before it is written
        let entries = or_panic(self.shared.values.append(layer.iter(), large, &mut spend));
        or_panic(log.append(&entries, &mut spend));

        // Durable. It moves to `recent` a little at a time, not to stop whoever writes: `flushing` covers it meanwhile
        let mut entries = entries.into_iter().peekable();
        while entries.peek().is_some() {
            let mut view = self.shared.view.write().unwrap();
            for (key, slot) in entries.by_ref().take(256) {
                let key_len = key.len();
                view.recent_bytes += key_len + slot.size();
                if let Some(old) = view.recent.insert(key, slot) {
                    view.recent_bytes -= key_len + old.size();
                }
            }
        }
        self.shared.view.write().unwrap().flushing = Default::default();

        self.freeze_if_due(&mut log);
        layer.iter().map(|(k, v)| change_size(k, v)).sum()
    }

    /// When enough has gathered, hands it over to the background thread and starts a new log.
    fn freeze_if_due(&self, log: &mut Log) {
        let limit = self.shared.options.table_bytes;
        let recent_bytes = self.shared.view.read().unwrap().recent_bytes;
        let over = |times: usize| {
            recent_bytes > limit.saturating_mul(times)
                || log.len > (limit as u64).saturating_mul(4 * times as u64)
        };
        if !over(1) {
            return;
        }
        let mut freeze = self.shared.freeze.0.lock().unwrap();
        // If the previous table is not finished it goes on gathering, but not without limit. Waiting here ends up
        // slowing down whoever writes
        if over(3) {
            while freeze.is_some() {
                self.shared.check();
                freeze = self.shared.freeze.1.wait(freeze).unwrap();
            }
        }
        if freeze.is_some() {
            return;
        }
        let next = or_panic(Log::create(
            &self.shared.dir,
            log.salt,
            log.number + 1,
            log.next_record,
        ));
        *log = next;
        {
            let mut view = self.shared.view.write().unwrap();
            view.frozen = Some(Arc::new(std::mem::take(&mut view.recent)));
            view.recent_bytes = 0;
        }
        *freeze = Some(Freeze {
            first_log: log.number,
            first_record: log.next_record,
        });
        self.shared.freeze.1.notify_all();
    }

    pub fn wait_idle(&self) {
        loop {
            self.shared.check();
            let frozen = self.shared.freeze.0.lock().unwrap().is_some();
            let tables = self.shared.view.read().unwrap().tables.clone();
            if !frozen && pick_merge(&tables, self.shared.options.table_bytes as u64).is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// While it is held, flushes wait as they would for a slow disk.
    #[cfg(test)]
    pub fn hold_log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log.lock().unwrap()
    }

    #[cfg(test)]
    pub fn shared(&self) -> &Shared {
        &self.shared
    }
}

impl Drop for DiskStore {
    /// What was written and not flushed is lost. A table halfway through is abandoned: its data is still in the logs.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        drop(self.shared.freeze.0.lock());
        self.shared.freeze.1.notify_all();
        if let Some(background) = self.background.take() {
            let _ = background.join();
        }
    }
}

fn change_size(key: &[u8], value: &Option<Vec<u8>>) -> usize {
    key.len() + value.as_ref().map_or(0, Vec::len)
}

/// Two stores over the same files would destroy each other's work.
fn lock(dir: &Path) -> Result<File> {
    let path = dir.join(LOCK);
    let file = File::create(&path).map_err(on(&path))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(Error::Locked { path: dir.into() }),
        Err(std::fs::TryLockError::Error(e)) => Err(on(&path)(e)),
    }
}

fn file_names(dir: &Path) -> Result<Vec<String>> {
    let names = std::fs::read_dir(dir).map_err(on(dir))?;
    names
        .map(|item| {
            Ok(item
                .map_err(on(dir))?
                .file_name()
                .to_string_lossy()
                .into_owned())
        })
        .collect()
}

/// In a new directory, the index comes after the first log, still empty. Any other directory without an index is one
/// that has lost it.
fn create(dir: &Path, found: &[String]) -> Result<Index> {
    let has_data = |name: &String| {
        let not_empty = || std::fs::metadata(dir.join(name)).map_or(true, |m| m.len() > 0);
        name.starts_with(files::TABLE_PREFIX)
            || ((name.starts_with(files::LOG_PREFIX) || name == files::VALUES) && not_empty())
    };
    if found.iter().any(has_data) {
        return Err(Error::corrupt(
            dir,
            "there is data and the index is missing",
        ));
    }
    let index = Index::new();
    Log::create(dir, index.salt, index.first_log, index.first_record)?;
    ValueFile::open(dir, 0, true)?;
    index.save(dir)?;
    let parent = match dir.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => return Ok(index),
    };
    sync_dir(parent)?;
    Ok(index)
}

/// Files left halfway by a crash, or no longer needed.
fn remove_leftovers(dir: &Path, found: &[String], index: &Index) -> Result<()> {
    let number = |name: &str, prefix: &str| name.strip_prefix(prefix)?.parse::<u64>().ok();
    for name in found {
        let old_table = number(name, files::TABLE_PREFIX)
            .is_some_and(|n| index.tables.iter().all(|t| t.number != n));
        let old_log = number(name, files::LOG_PREFIX).is_some_and(|n| n < index.first_log);
        if old_table || old_log || name == files::NEW_INDEX {
            let path = dir.join(name);
            std::fs::remove_file(&path).map_err(on(&path))?;
        }
    }
    Ok(())
}
