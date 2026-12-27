use super::*;
use crate::compactor::pick_merge_by_size;
use crate::Error;
use std::sync::Arc;

/// On disk and in memory it always answers the same, also in the middle of a flush and after reopening.
#[test]
fn same_as_memory() {
    let dir = TempDir::new("memory");
    let (mut disk, memory, mut rng) = (open(&dir, 64 << 20), Store::in_memory(), Rng(3));
    for i in 0..400 {
        let batch: Batch = (0..rng.below(20))
            .map(|_| {
                let key = vec![rng.below(3) as u8, rng.below(40) as u8];
                let value = (rng.below(3) > 0).then(|| vec![rng.below(250) as u8; 5]);
                (key, value)
            })
            .collect();
        disk.write(batch.clone());
        memory.write(batch);

        // A flush that stops halfway, as readers would see it
        if rng.below(5) == 0 {
            let mut view = disk.disk().shared().view.write().unwrap();
            view.flushing = Arc::new(std::mem::take(&mut view.pending));
        }
        let from = vec![rng.below(3) as u8, rng.below(40) as u8];
        let to = vec![rng.below(3) as u8 + 1];
        let limit = rng.below(30) as usize;
        assert_eq!(disk.get(&from), memory.get(&from));
        assert_eq!(
            disk.range(&from, &to, limit),
            memory.range(&from, &to, limit)
        );
        assert_eq!(
            disk.range_prefix(&from, &to, limit, 2),
            memory.range_prefix(&from, &to, limit, 2)
        );
        // It was a pretence: put it back before flushing for real
        {
            let mut view = disk.disk().shared().view.write().unwrap();
            let mut layer = (*view.flushing).clone();
            layer.extend(std::mem::take(&mut view.pending));
            view.pending = layer;
            view.flushing = Default::default();
        }

        if rng.below(7) == 0 {
            disk.flush();
        }
        if i % 100 == 99 {
            disk.flush();
            drop(disk);
            disk = open(&dir, 64 << 20);
        }
        assert_eq!(everything(&disk), everything(&memory));
    }
}

/// The same with tables that are built and merged all the time while it is written, read and reopened.
#[test]
fn same_as_memory_with_tables() {
    let dir = TempDir::new("tables");
    let (mut disk, memory, mut rng) = (open(&dir, 3000), Store::in_memory(), Rng(11));
    let mut most_tables = 0;
    for i in 0..3000 {
        let batch = random_batch(&mut rng, 30);
        disk.write(batch.clone());
        memory.write(batch);
        if rng.below(3) == 0 {
            disk.flush();
        }

        let from = vec![rng.below(3) as u8, rng.below(200) as u8, 7];
        let to = vec![rng.below(3) as u8 + 1];
        let limit = rng.below(30) as usize;
        assert_eq!(disk.get(&from), memory.get(&from));
        assert_eq!(
            disk.range(&from, &to, limit),
            memory.range(&from, &to, limit)
        );
        assert_eq!(
            disk.range_prefix(&from, &to, limit, 9),
            memory.range_prefix(&from, &to, limit, 9)
        );
        if i % 50 == 0 {
            assert_eq!(everything(&disk), everything(&memory));
        }
        if i % 300 == 299 {
            disk.flush();
            drop(disk);
            disk = open(&dir, 3000);
        }
        let tables = disk.disk().shared().view.read().unwrap().tables.len();
        most_tables = most_tables.max(tables);
    }
    assert!(most_tables >= 3, "the test never had several tables");
}

#[test]
fn only_one_at_a_time() {
    let dir = TempDir::new("lock");
    let store = open(&dir, 3000);
    let second = Store::open(&*dir, options(3000));
    assert!(matches!(second, Err(Error::Locked { .. })), "{second:?}");
    drop(store);
    open(&dir, 3000);
}

/// Several threads flushing at once wait for each other: none hides what another one is still writing.
#[test]
fn flushes_at_once() {
    let dir = TempDir::new("at-once");
    let store = open(&dir, 20_000);
    std::thread::scope(|threads| {
        for t in 0..4u8 {
            let store = &store;
            threads.spawn(move || {
                for i in 0..60u8 {
                    store.write(vec![(vec![t, i], Some(vec![i; 6000]))]);
                    store.flush();
                    for j in 0..=i {
                        assert_eq!(store.get(&[t, j]), Some(vec![j; 6000]));
                    }
                }
            });
        }
    });
    drop(store);
    assert_eq!(everything(&open(&dir, 20_000)).len(), 240);
}

/// The same, one step at a time: while a flush is stuck, a second one hides nothing, and a third one with nothing to do
/// does not claim that everything is durable.
#[test]
fn flush_waits_for_the_previous_one() {
    let dir = TempDir::new("stuck");
    let store = open(&dir, 1 << 20);
    std::thread::scope(|threads| {
        let stuck = store.disk().hold_log();
        let mut flushes = vec![];
        for i in 0..3u8 {
            if i < 2 {
                store.write(vec![(vec![i], Some(vec![i]))]);
            }
            flushes.push(threads.spawn(|| store.flush()));
            std::thread::sleep(std::time::Duration::from_millis(50));
            for j in 0..=i.min(1) {
                assert_eq!(store.get(&[j]), Some(vec![j]));
            }
        }
        assert!(flushes.iter().all(|f| !f.is_finished()));
        drop(stuck);
    });
    drop(store);
    assert_eq!(everything(&open(&dir, 1 << 20)).len(), 2);
}

/// Whoever writes too much waits until another thread flushes, and goes on.
#[test]
fn memory_limit() {
    let dir = TempDir::new("limit");
    let limited = Options {
        memory_limit: 10_000,
        ..options(3000)
    };
    let store = Store::open(&*dir, limited).unwrap();
    std::thread::scope(|threads| {
        let writer = threads.spawn(|| {
            for i in 0..200u8 {
                store.write(vec![(vec![i], Some(vec![i; 1000]))]);
            }
        });
        while !writer.is_finished() {
            let pending = store.disk().shared().view.read().unwrap().pending_bytes;
            assert!(pending <= 10_000 + 1001, "{pending}");
            store.flush();
        }
    });
    assert_eq!(everything(&store).len(), 200);
}

/// If the background thread dies, nobody waits for it forever and nothing else is accepted.
#[test]
fn background_failure() {
    let dir = TempDir::new("background");
    let store = open(&dir, 1000);
    // The next table cannot be created
    for n in 1..100 {
        fs::create_dir(crate::files::table_path(&dir, n)).unwrap();
    }
    let flushes = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for i in 0..100u8 {
            store.write(vec![(vec![i], Some(vec![i; 900]))]);
            store.flush();
        }
    }));
    assert!(flushes.is_err());
    let also = |f: &dyn Fn()| std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err();
    assert!(also(&|| store.write(vec![(vec![1], None)])));
    assert!(also(&|| {
        store.flush();
    }));
    assert!(also(&|| store.wait_idle()));
    // What was durable is still read, now and after reopening
    assert_eq!(store.get(&[0]), Some(vec![0; 900]));
    drop(store);
    for n in 1..100 {
        fs::remove_dir(crate::files::table_path(&dir, n)).unwrap();
    }
    assert_eq!(open(&dir, 1000).get(&[0]), Some(vec![0; 900]));
}

/// If a flush fails, a later one does not pretend that nothing was lost.
#[test]
fn failed_flush() {
    let dir = TempDir::new("failed-flush");
    let store = open(&dir, 1 << 20);
    store.write(vec![(vec![1], Some(vec![1]))]);
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = crate::disk::FailGuard(store.disk().shared());
        panic!("as if the disk had failed");
    }));
    assert!(failure.is_err());
    let flush = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.flush()));
    assert!(flush.is_err());
    assert_eq!(store.get(&[1]), Some(vec![1]));
}

#[test]
fn odd_arguments() {
    let dir = TempDir::new("odd");
    for store in [Store::in_memory(), open(&dir, 3000)] {
        let longest = vec![7; 65_535];
        store.write(vec![
            (vec![], Some(vec![])),
            (longest.clone(), Some(vec![1])),
            (vec![5], Some(vec![1])),
            (vec![5], Some(vec![2])),
            (vec![6], None),
        ]);
        store.flush();
        store.wait_idle();
        assert_eq!(store.get(b""), Some(vec![]));
        assert_eq!(store.get(&longest), Some(vec![1]));
        assert_eq!(store.get(&[5]), Some(vec![2]));
        assert_eq!(store.get(&[6]), None);
        assert_eq!(store.range(&[9], &[1], 5), vec![]);
        assert_eq!(store.range(&[5], &[5], 5), vec![]);
        assert_eq!(store.range(&[], &[9], 0), vec![]);
        assert_eq!(store.range(&[], &[9], 9).len(), 3);
        let too_long = vec![(vec![1], Some(vec![1])), (vec![7; 65_536], None)];
        let write =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.write(too_long)));
        assert!(write.is_err());
        assert_eq!(
            store.get(&[1]),
            None,
            "a refused batch must not leave anything"
        );
    }
    for bad in [
        Options {
            table_bytes: 0,
            ..Default::default()
        },
        Options {
            large_value: 31,
            ..Default::default()
        },
        Options {
            large_value: (1 << 20) + 1,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            Store::open(&*dir, bad),
            Err(Error::InvalidOptions(_))
        ));
    }
    let not_a_directory = dir.join("file");
    fs::write(&not_a_directory, b"").unwrap();
    assert!(matches!(
        Store::open(&not_a_directory, options(9)),
        Err(Error::Io { .. })
    ));
}

#[test]
fn which_tables_to_merge() {
    let pick = |sizes: &[u64]| pick_merge_by_size(sizes, 100);
    assert_eq!(pick(&[]), None);
    assert_eq!(pick(&[100, 100, 100]), None);
    assert_eq!(pick(&[100, 90, 150, 10]), Some(0..4));
    assert_eq!(pick(&[100, 100, 500, 500, 500]), None);
    assert_eq!(pick(&[100, 500, 500, 500, 500]), Some(1..5));
    // A small one behind a large one counts as large
    assert_eq!(pick(&[500, 10, 10, 10]), Some(0..4));
    assert_eq!(pick_merge_by_size(&[u64::MAX; 4], u64::MAX), Some(0..4));
}
