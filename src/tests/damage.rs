use super::*;
use crate::checksum::checksum;
use crate::compress::{pack, unpack};
use crate::entry::Slot;
use crate::files::{log_path, INDEX, PIECE, TABLE_PREFIX, VALUES};
use crate::index::Index;
use crate::log::{Log, HEADER, MARK};

const PACKED: u32 = 1 << 31;

/// The log is cut or damaged at every byte. A bad end is lost whole; anything before it is an error, and the file is
/// not touched.
#[test]
fn log_cut_or_damaged() {
    const BIG: usize = 1 << 20;
    let dir = TempDir::new("log");
    let (disk, memory, mut rng) = (open(&dir, BIG), Store::in_memory(), Rng(8));
    // Where each record ends, and what there is then
    let mut ends = vec![(0, everything(&memory))];
    for i in 0..6 {
        let batch: Batch = (0..8)
            .map(|_| {
                let key = vec![rng.below(9) as u8];
                let value = (rng.below(3) > 0).then(|| match i % 2 {
                    0 => vec![rng.below(250) as u8; 30],
                    _ => rng.bytes(9),
                });
                (key, value)
            })
            .collect();
        disk.write(batch.clone());
        memory.write(batch);
        disk.flush();
        let len = fs::metadata(log_path(&dir, 1)).unwrap().len() as usize;
        ends.push((len, everything(&memory)));
    }
    drop(disk);

    let good = fs::read(log_path(&dir, 1)).unwrap();
    assert_eq!(good.len(), ends[6].0);
    let packed: Vec<bool> = ends[..6]
        .iter()
        .map(|e| good[e.0 + HEADER + 3] & 0x80 != 0)
        .collect();
    assert_eq!(packed, [true, false, true, false, true, false]);
    let copy = TempDir::copy_of("log-copy", &dir);
    let log = log_path(&copy, 1);

    for cut in 0..=good.len() {
        fs::write(&log, &good[..cut]).unwrap();
        let found = everything(&open(&copy, BIG));
        let (end, expected) = ends.iter().rev().find(|e| e.0 <= cut).unwrap();
        assert!(found == *expected, "cut at {cut}");
        assert_eq!(fs::metadata(&log).unwrap().len() as usize, *end);
    }

    let last = ends[5].0;
    for at in 0..good.len() {
        for flip in [1u8, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[at] ^= flip;
            fs::write(&log, &bad).unwrap();
            let store = Store::open(&*copy, options(BIG));
            if at >= last {
                assert!(everything(&store.unwrap()) == ends[5].1, "damaged at {at}");
            } else {
                assert!(store.is_err(), "damage at {at} goes unnoticed");
                assert!(fs::read(&log).unwrap() == bad, "the file has been touched");
            }
        }
    }

    // The new length reached the disk and some piece of the last record did not: zeros
    for at in last..good.len() {
        for len in [1usize, 40, 999] {
            let mut bad = good.clone();
            let hole = &mut bad[at..(at + len).min(good.len())];
            if hole.iter().all(|b| *b == 0) {
                continue;
            }
            hole.fill(0);
            fs::write(&log, &bad).unwrap();
            assert!(everything(&open(&copy, BIG)) == ends[5].1, "zeros at {at}");
        }
    }

    // A whole record is missing, or the file
    let mut bad = good.clone();
    bad.drain(ends[2].0..ends[3].0);
    fs::write(&log, &bad).unwrap();
    assert!(Store::open(&*copy, options(BIG)).is_err());
    fs::remove_file(&log).unwrap();
    assert!(Store::open(&*copy, options(BIG)).is_err());
}

/// A changed byte in a table, in the index or in the large values is noticed on opening or on reading: the answer is
/// never a different one.
#[test]
fn files_damaged() {
    let dir = TempDir::new("table");
    let (store, mut rng) = (open(&dir, 2500), Rng(2));
    let tables = || store.disk().shared().view.read().unwrap().tables.clone();
    while tables().len() < 2 {
        let batch = (0..20)
            .map(|_| {
                (
                    vec![rng.below(250) as u8, 1],
                    Some(random_value(&mut rng, 50)),
                )
            })
            .collect();
        store.write(batch);
        store.flush();
        store.wait_idle();
    }
    store.write(
        (0..150)
            .map(|i| (vec![253, i], Some(rng.bytes(50))))
            .collect(),
    );
    store.flush();
    store.wait_idle();
    let kinds = tables()
        .iter()
        .map(|t| t.block_kinds())
        .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    assert!(
        kinds.0 > 0 && kinds.1 > 0,
        "it needs blocks of both kinds: {kinds:?}"
    );
    store.write(vec![
        (vec![251], Some((0..5100u32).map(|i| i as u8).collect())),
        (vec![252], Some(rng.bytes(5100))),
    ]);
    store.flush();
    let expected = everything(&store);
    drop(store);

    let copy = TempDir::copy_of("table-copy", &dir);
    for item in fs::read_dir(&*dir).unwrap() {
        let name = item.unwrap().file_name().into_string().unwrap();
        if name != INDEX && name != VALUES && !name.starts_with(TABLE_PREFIX) {
            continue;
        }
        let good = fs::read(dir.join(&name)).unwrap();
        for at in 0..=good.len() {
            // Among the values, the compressed one goes first and is short; of the other, one byte in seven
            if name == VALUES && at >= 400 && !at.is_multiple_of(7) && at != good.len() {
                continue;
            }
            let mut bad = good.clone();
            if at < good.len() {
                bad[at] ^= 1 << rng.below(8);
            } else {
                bad.pop();
            }
            fs::write(copy.join(&name), &bad).unwrap();
            let read = std::panic::catch_unwind(|| {
                Store::open(&*copy, options(1 << 20)).map(|store| everything(&store))
            });
            assert!(
                !matches!(read, Ok(Ok(_))),
                "{name}: damage at {at} goes unnoticed"
            );
        }
        fs::write(copy.join(&name), &good).unwrap();
    }
    assert!(everything(&open(&copy, 1 << 20)) == expected);
    fs::remove_file(copy.join(INDEX)).unwrap();
    assert!(Store::open(&*copy, options(1 << 20)).is_err());
}

/// What is compressed comes back the same, only what saves space is compressed, and what is wrong or claims to be
/// over the limit is neither decompressed nor given memory.
#[test]
fn compression() {
    let mut rng = Rng(4);
    const MAX: usize = 1 << 20;
    assert!(pack(&[], 99).is_none());
    for len in [1usize, 9, 40, 300, 4096, 16 << 10, 70_000, 600_000] {
        let regular: Vec<u8> = (0..len).map(|i| (i / 50) as u8).collect();
        assert!(pack(&rng.bytes(len), MAX).is_none(), "{len}");
        assert!(pack(&regular, len - 1).is_none());
        let Some(packed) = pack(&regular, MAX) else {
            assert!(len < 300, "{len}");
            continue;
        };
        assert!(packed.len() <= len - len / 8);
        assert!(unpack(&packed, len).unwrap() == regular);
        assert!(unpack(&packed, len - 1).is_none());
        for size in [0, len as u32 - 1, len as u32 + 1, u32::MAX] {
            let mut bad = packed.clone();
            bad[..4].copy_from_slice(&size.to_le_bytes());
            assert!(unpack(&bad, MAX).is_none(), "{len} {size}");
        }
        for at in 0..packed.len().min(400) {
            assert!(unpack(&packed[..at], MAX).is_none());
            let mut bad = packed.clone();
            bad[at] ^= 1 << rng.below(8);
            if let Some(out) = unpack(&bad, MAX) {
                assert!(out.len() <= MAX);
            }
        }
    }
}

/// A record with good checksums but with a piece that lies about its size, or that runs over the end: an error, and
/// the file is not touched.
#[test]
fn record_that_lies() {
    let dir = TempDir::new("lies");
    let index = Index::new();
    let good = pack(&[7; 5000], PIECE).unwrap();
    let piece = |stored_len: u32, size: u32| {
        [
            &stored_len.to_le_bytes()[..],
            &size.to_le_bytes(),
            &good[4..],
        ]
        .concat()
    };
    let len = good.len() as u32;
    for body in [
        piece(len | PACKED, u32::MAX),
        piece(len | PACKED, PIECE as u32 + 1),
        piece(len | PACKED, 4999),
        piece((len + 1) | PACKED, 5000),
        piece(len + 1, 5000),
        piece(1 | PACKED, 5000),
        vec![0; 3],
    ] {
        let mut record = MARK.to_vec();
        for n in [1, body.len() as u64, checksum(index.salt ^ 1, &body)] {
            record.extend(n.to_le_bytes());
        }
        record.extend(checksum(index.salt, &record).to_le_bytes());
        record.extend(&body);
        let path = log_path(&dir, 1);
        fs::write(&path, &record).unwrap();
        let ignore = |_: &[u8], _: Slot<&[u8]>| Ok(());
        let error = Log::open(&dir, &index, ignore).err().unwrap().to_string();
        assert!(error.contains("cannot be decompressed"), "{error}");
        assert!(fs::read(&path).unwrap() == record);
    }
}
