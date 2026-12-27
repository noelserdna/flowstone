//! `tests/fixtures/state-v1` is a store left by a crash: the index names three tables and two logs, and there are a
//! table and an index left over. It notices changes of the format that nobody meant to make. If it has to be replaced
//! because of one that was meant, `index::VERSION` has to change too.

use super::*;
use crate::crash::recorder;
use crate::files::{log_path, table_path, LOG_PREFIX, NEW_INDEX, TABLE_PREFIX, VALUES};
use crate::index::{Index, VERSION};
use crate::Error;

const TABLE_BYTES: usize = 2500;
/// How many of the batches below had been flushed.
const FLUSHED: u64 = 21;

/// One flush of the fixture: random and repeated values of every size, and deletions.
fn fixture_batch(i: u64) -> Batch {
    let mut rng = Rng(1000 + i);
    (0..14)
        .map(|_| {
            let key = vec![rng.below(3) as u8, rng.below(90) as u8, 7];
            let value = (rng.below(4) > 0).then(|| {
                let len = match rng.below(40) {
                    0 => 4500,
                    1 => 6000,
                    _ => rng.below(90) as usize,
                };
                random_value(&mut rng, len)
            });
            (key, value)
        })
        .collect()
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/state-v1")
}

fn count(dir: &Path, prefix: &str) -> usize {
    let items = fs::read_dir(dir).unwrap().map(|item| item.unwrap());
    items
        .filter(|item| item.file_name().to_str().unwrap().starts_with(prefix))
        .filter(|item| item.metadata().unwrap().len() > 0)
        .count()
}

/// How the fixture was made: `cargo test --release write_fixture -- --ignored`, only if it does not exist.
#[test]
#[ignore]
fn write_fixture() {
    assert!(
        !fixture().exists(),
        "remove it first, if it must be replaced"
    );
    let (dir, copies) = (TempDir::new("fixture"), TempDir::new("fixture-copies"));
    let store = open(&dir, TABLE_BYTES);
    recorder::start(&dir, &copies);
    for i in 1..=FLUSHED {
        store.write(fixture_batch(i));
        store.flush();
        recorder::set_mark(&dir, i as usize);
        if i + 1 != FLUSHED {
            store.wait_idle(); // the last table but one is still being made during the last flush
        }
    }
    store.wait_idle();
    drop(store);

    let memory = Store::in_memory();
    for i in 1..=FLUSHED {
        memory.write(fixture_batch(i));
    }
    let copies = recorder::finish(&dir);
    let good = copies.iter().find(|copy| {
        let index = Index::read(&copy.dir).unwrap().unwrap();
        let tables = count(&copy.dir, TABLE_PREFIX);
        index.tables.len() == 3
            && tables == 4
            && count(&copy.dir, LOG_PREFIX) == 2
            && count(&copy.dir, VALUES) == 1
            && count(&copy.dir, NEW_INDEX) == 1
            && {
                let opened = TempDir::copy_of("fixture-opened", &copy.dir);
                everything(&open(&opened, TABLE_BYTES)) == everything(&memory)
            }
    });
    let good = good.expect("no crash left what was wanted: try again");
    fs::create_dir_all(fixture()).unwrap();
    for item in fs::read_dir(&good.dir).unwrap() {
        let item = item.unwrap();
        fs::copy(item.path(), fixture().join(item.file_name())).unwrap();
    }
}

#[test]
fn opens_the_fixture() {
    let memory = Store::in_memory();
    for i in 1..=FLUSHED {
        memory.write(fixture_batch(i));
    }
    let dir = TempDir::copy_of("fixture-copy", &fixture());
    let index = Index::read(&dir).unwrap().unwrap();
    let old: Vec<u64> = index.tables.iter().map(|t| t.number).collect();
    assert_eq!(old.len(), 3);
    assert!(log_path(&dir, index.first_log + 1).exists() && dir.join(NEW_INDEX).exists());
    assert_eq!(count(&dir, TABLE_PREFIX), 4);

    let mut store = open(&dir, TABLE_BYTES);
    assert!(!dir.join(NEW_INDEX).exists());
    assert!(everything(&store) == everything(&memory));
    for key in 0..90 {
        for zone in 0..3 {
            let key = [zone, key, 7];
            assert_eq!(store.get(&key), memory.get(&key));
        }
    }

    // It goes on from there, until merges have taken everything it had
    let is_left = |number: &u64| table_path(&dir, *number).exists();
    let mut i = FLUSHED;
    while old.iter().any(is_left) {
        i += 1;
        assert!(i < 300, "the old tables are never merged");
        let batch = fixture_batch(i);
        store.write(batch.clone());
        memory.write(batch);
        store.flush();
        if i.is_multiple_of(7) {
            drop(store);
            store = open(&dir, TABLE_BYTES);
        }
        store.wait_idle();
        assert!(everything(&store) == everything(&memory), "after {i}");
    }
    drop(store);
    assert!(everything(&open(&dir, TABLE_BYTES)) == everything(&memory));
}

/// Another version, or a file that is something else, is refused with a clear error and without touching anything.
#[test]
fn refuses_what_it_does_not_know() {
    let dir = TempDir::copy_of("unknown", &fixture());
    let path = dir.join(crate::files::INDEX);
    let good = fs::read(&path).unwrap();
    for version in [0, VERSION + 1, 255] {
        let mut other = good.clone();
        other[7] = version;
        fs::write(&path, &other).unwrap();
        let error = Store::open(&*dir, options(TABLE_BYTES)).unwrap_err();
        assert!(
            matches!(&error, Error::UnsupportedVersion { version: v, .. } if *v == version),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .contains(&format!("version {version} is not supported")),
            "{error}"
        );
        assert!(fs::read(&path).unwrap() == other && dir.join(NEW_INDEX).exists());
    }
    for other in [
        &b""[..],
        b"flow",
        b"flowidx",
        b"flowidx\x01",
        b"something else entirely",
    ] {
        fs::write(&path, other).unwrap();
        let store = Store::open(&*dir, options(TABLE_BYTES));
        assert!(matches!(store, Err(Error::Corrupt { .. })), "{other:?}");
    }
}
