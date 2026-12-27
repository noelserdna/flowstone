use super::*;
use crate::crash::recorder;
use crate::files::VALUES;
use crate::index::Index;

/// The power goes out after every step on disk, with everything written so far there or with only what was durable.
/// On opening, there is exactly the last flush that finished, or the one that was under way.
#[test]
fn crash_at_every_step() {
    let (dir, copies) = (TempDir::new("steps"), TempDir::new("copies"));
    let (disk, memory, mut rng) = (open(&dir, 1500), Store::in_memory(), Rng(5));
    let mut flushed = vec![everything(&memory)];
    recorder::start(&dir, &copies);
    for i in 1..=70 {
        for _ in 0..1 + rng.below(3) {
            let batch = random_batch(&mut rng, 20);
            disk.write(batch.clone());
            memory.write(batch);
        }
        flushed.push(everything(&memory));
        disk.flush();
        recorder::set_mark(&dir, i);
        disk.wait_idle();
    }
    drop(disk);

    let copies = recorder::finish(&dir);
    let mut under_way = 0;
    for copy in &copies {
        let store = open(&copy.dir, 1500);
        let found = everything(&store);
        let (last, next) = (&flushed[copy.mark], flushed.get(copy.mark + 1));
        let name = copy.dir.display();
        assert!(
            found == *last || next.is_some_and(|next| found == *next),
            "after {} flushes, {name} has neither that one nor the next",
            copy.mark
        );
        under_way += usize::from(found != *last);
        // And it goes on from there
        store.write(vec![(vec![9], Some(vec![9]))]);
        store.flush();
        drop(store);
        assert_eq!(open(&copy.dir, 1500).get(&[9]), Some(vec![9]));
    }
    assert!(copies.len() > 500, "only {} crashes", copies.len());
    assert!(under_way > 0, "no crash caught a flush already written");
}

/// While one thread writes large values, another one may change the index. It must only count those that are durable:
/// otherwise, after a crash, what it names would be missing.
#[test]
fn index_counts_only_durable_values() {
    let dir = TempDir::new("durable");
    let store = open(&dir, 1500);
    let path = dir.join(VALUES);
    let mut values = fs::File::options().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut values, &[1; 999]).unwrap(); // half written
    for i in 0..20u8 {
        store.write(
            (0..20u8)
                .map(|j| (vec![i, j], Some(vec![i ^ j; 30])))
                .collect(),
        );
        store.flush();
        store.wait_idle();
    }
    let expected = everything(&store);
    drop(store);
    let index = Index::read(&dir).unwrap().unwrap();
    assert!(!index.tables.is_empty());
    assert_eq!(index.values, 0);
    values.set_len(0).unwrap();
    assert!(everything(&open(&dir, 1500)) == expected);

    // And if the end of a value that only the log names is missing, opening says so
    let store = open(&dir, 1 << 20);
    store.write(vec![(vec![99], Some(vec![5; 9000]))]);
    store.flush();
    drop(store);
    assert_eq!(Index::read(&dir).unwrap().unwrap().values, 0);
    values
        .set_len(values.metadata().unwrap().len() - 1)
        .unwrap();
    assert!(Store::open(&*dir, options(1 << 20)).is_err());
}
