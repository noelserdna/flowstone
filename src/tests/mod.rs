//! They are inside the crate because they stop the store after each step on disk (`crash::recorder`) and forge files.
//! `tests/mutants.sh` checks that they notice when something important is missing.

mod behaviour;
mod compatibility;
mod crashes;
mod damage;

use crate::{Batch, Options, Store};
use std::fs;
use std::path::{Path, PathBuf};

/// SplitMix64: the same numbers everywhere, for tests that can be repeated.
struct Rng(u64);

impl Rng {
    fn below(&mut self, max: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % max
    }

    fn byte(&mut self) -> u8 {
        self.below(256) as u8
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.byte()).collect()
    }
}

/// A directory of its own for each test, removed at the end.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let name = format!("flowstone-test-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn copy_of(name: &str, from: &Path) -> Self {
        let dir = Self::new(name);
        for item in fs::read_dir(from).unwrap() {
            let item = item.unwrap();
            fs::copy(item.path(), dir.0.join(item.file_name())).unwrap();
        }
        dir
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Small tables, small "large" values and no pauses.
fn options(table_bytes: usize) -> Options {
    Options {
        table_bytes,
        large_value: 5000,
        flush_rate: 0,
        table_rate: 0,
        ..Default::default()
    }
}

fn open(dir: &Path, table_bytes: usize) -> Store {
    Store::open(dir, options(table_bytes)).unwrap_or_else(|e| panic!("{e}"))
}

fn everything(store: &Store) -> Vec<(Vec<u8>, Vec<u8>)> {
    store.range(b"", b"\xff\xff", usize::MAX)
}

/// Keys that are born, change and die; some value larger than a block and some that go to their own file. Half of the
/// values cannot be compressed.
fn random_batch(rng: &mut Rng, max: u64) -> Batch {
    (0..rng.below(max))
        .map(|_| {
            let key = vec![rng.below(3) as u8, rng.below(200) as u8, 7];
            let value = (rng.below(3) > 0).then(|| {
                let len = match rng.below(60) {
                    0 => 4500,
                    1 | 2 => 6000,
                    _ => rng.below(60) as usize,
                };
                random_value(rng, len)
            });
            (key, value)
        })
        .collect()
}

fn random_value(rng: &mut Rng, len: usize) -> Vec<u8> {
    let repeated = rng.below(2) == 0;
    let byte = rng.below(250) as u8;
    if repeated {
        vec![byte; len]
    } else {
        rng.bytes(len)
    }
}
