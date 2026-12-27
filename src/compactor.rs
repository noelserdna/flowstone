//! The background thread: it turns frozen data into tables and merges tables. Only it changes the index.

use crate::crash::step;
use crate::disk::{Freeze, Shared};
use crate::error::or_panic;
use crate::files::{log_path, table_path};
use crate::index::{Index, TableRef};
use crate::pace::Pace;
use crate::table::{write_table, Merge, Table};
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// How many tables of similar size are merged at once. Every piece of data is rewritten once for each time the store
/// grows by this factor.
const FANOUT: usize = 4;
/// With this many tables, merging stops being paced.
const TOO_MANY_TABLES: usize = 6 * FANOUT;

pub struct Compactor<'a> {
    shared: &'a Shared,
    index: Index,
    last_number: u64,
    pace: Pace,
}

impl<'a> Compactor<'a> {
    pub fn new(shared: &'a Shared, index: Index) -> Self {
        Compactor {
            shared,
            last_number: index.tables.iter().map(|t| t.number).max().unwrap_or(0),
            index,
            pace: Pace::new(shared.options.table_rate),
        }
    }

    pub fn run(mut self) {
        while !self.stopping() {
            if self.store_frozen() {
                continue;
            }
            let tables = self.tables();
            if let Some(which) = pick_merge(&tables, self.shared.options.table_bytes as u64) {
                self.merge(&tables, which);
                continue;
            }
            let freeze = self.shared.freeze.0.lock().unwrap();
            if freeze.is_none() && !self.stopping() {
                drop(self.shared.freeze.1.wait(freeze).unwrap());
            }
        }
    }

    fn stopping(&self) -> bool {
        self.shared.stop.load(Ordering::Relaxed)
    }

    fn tables(&self) -> Arc<Vec<Arc<Table>>> {
        self.shared.view.read().unwrap().tables.clone()
    }

    fn next_number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    /// What is frozen goes to a new table. Says whether there was anything.
    fn store_frozen(&mut self) -> bool {
        let Some(Freeze {
            first_log,
            first_record,
        }) = *self.shared.freeze.0.lock().unwrap()
        else {
            return false;
        };
        let (frozen, tables) = {
            let view = self.shared.view.read().unwrap();
            (view.frozen.clone().unwrap(), view.tables.clone())
        };
        // A deletion is only needed if there is something below to cover
        let entries = frozen
            .iter()
            .filter(|(k, slot)| slot.is_live() || tables.iter().any(|t| t.may_have(k)))
            .map(|(k, slot)| (k, slot.as_slice()));

        let number = self.next_number();
        let (shared, pace) = (self.shared, &mut self.pace);
        let mut go_on = |bytes| {
            if shared.view.read().unwrap().recent_bytes < shared.options.table_bytes {
                pace.spend(bytes);
            }
            !shared.stop.load(Ordering::Relaxed)
        };
        let keys = frozen.len() as u64;
        let table = or_panic(write_table(&shared.dir, number, keys, entries, &mut go_on));
        if table.is_none() && self.stopping() {
            return true;
        }

        let old_logs = self.index.first_log..first_log;
        self.index.first_log = first_log;
        self.index.first_record = first_record;
        self.install(0..0, number, table, true);
        for log in old_logs {
            let path = log_path(&self.shared.dir, log);
            let _ = std::fs::remove_file(&path);
            step(&path, None);
        }
        *self.shared.freeze.0.lock().unwrap() = None;
        self.shared.freeze.1.notify_all();
        true
    }

    /// Several tables in a row become one. If something is frozen meanwhile, it goes first: otherwise a flush would
    /// end up waiting.
    fn merge(&mut self, tables: &[Arc<Table>], which: Range<usize>) {
        let number = self.next_number();
        let older = &tables[which.end..];
        let entries = Merge::from(&tables[which.clone()], b"")
            .filter(|(k, slot)| slot.is_live() || older.iter().any(|t| t.may_have(k)));
        let keys = tables[which.clone()].iter().map(|t| t.keys()).sum();
        let dir = &self.shared.dir;
        let mut go_on = |bytes| {
            if self.index.tables.len() < TOO_MANY_TABLES {
                self.pace.spend(bytes);
            }
            self.store_frozen();
            !self.stopping()
        };
        let table = or_panic(write_table(dir, number, keys, entries, &mut go_on));
        if table.is_none() && self.stopping() {
            return;
        }
        // Those that arrived meanwhile are newer, so they are in front
        let newer = self.index.tables.len() - tables.len();
        self.install(which.start + newer..which.end + newer, number, table, false);
    }

    /// Replaces some tables by a new one, first on disk and then in sight of everybody.
    fn install(&mut self, replaced: Range<usize>, number: u64, table: Option<Table>, frozen: bool) {
        let dir = &self.shared.dir;
        if table.is_none() {
            let _ = std::fs::remove_file(table_path(dir, number));
        }
        let mut tables = (*self.tables()).clone();
        let removed: Vec<_> = tables.splice(replaced, table.map(Arc::new)).collect();

        self.index.values = self.shared.values.durable();
        self.index.tables = tables
            .iter()
            .map(|t| TableRef {
                number: t.number,
                bytes: t.bytes,
                sum: t.sum,
            })
            .collect();
        or_panic(self.index.save(dir));

        let stored = {
            let mut view = self.shared.view.write().unwrap();
            view.tables = Arc::new(tables);
            if frozen {
                view.frozen.take()
            } else {
                None
            }
        };
        drop(stored); // it may be large: not while holding the lock
        for table in removed {
            // Whoever is reading it still has it open
            let path = table_path(dir, table.number);
            let _ = std::fs::remove_file(&path);
            step(&path, None);
        }
    }
}

/// Which tables to merge, if it is time to. They are grouped by size, counted without compression as data is in
/// memory, and a small one between large ones counts as large. There are never more than three of each size left.
pub fn pick_merge(tables: &[Arc<Table>], table_bytes: u64) -> Option<Range<usize>> {
    let sizes: Vec<u64> = tables.iter().map(|t| t.raw_bytes).collect();
    pick_merge_by_size(&sizes, table_bytes)
}

pub fn pick_merge_by_size(sizes: &[u64], table_bytes: u64) -> Option<Range<usize>> {
    let smallest = table_bytes.saturating_add(table_bytes / 2);
    let mut class = 0;
    let classes: Vec<u32> = sizes
        .iter()
        .map(|size| {
            while *size > smallest.saturating_mul((FANOUT as u64).saturating_pow(class)) {
                class += 1;
            }
            class
        })
        .collect();
    let mut start = 0;
    for group in classes.chunk_by(|a, b| a == b) {
        if group.len() >= FANOUT {
            return Some(start..start + group.len());
        }
        start += group.len();
    }
    None
}
