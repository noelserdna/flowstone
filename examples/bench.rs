//! A synthetic load like the one Flowstone was made for: groups of small changes, a flush every second, and
//! somebody else's journal on the same disk, which is what should not suffer.
//!
//! Usage: cargo run --release --example bench [seconds] [changes per second] [directory]
//!
//! By default, 20 seconds at 5,000 changes per second. Up to some 300 MB of disk with the defaults; the
//! directory must not exist, and is removed at the end. The bytes that reach the disk are only known on Linux.

use flowstone::{Batch, Options, Store};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const GROUP_EVERY: Duration = Duration::from_millis(500);
const JOURNAL_ENTRY: usize = 200_000;
const JOURNAL_EVERY: Duration = Duration::from_millis(100);

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + 8);
        while out.len() < len {
            out.extend(self.next().to_le_bytes());
        }
        out.truncate(len);
        out
    }
}

fn record_key(number: u64) -> Vec<u8> {
    // Spread all over, as if they were hashes
    [b"r".to_vec(), Rng(number).bytes(64)].concat()
}

/// A record: a few numbers and somebody's identifier.
fn record(rng: &mut Rng) -> Vec<u8> {
    let mut value = vec![0; 100];
    value[..8].copy_from_slice(&(rng.next() % 1_000_000).to_le_bytes());
    value[40..72].copy_from_slice(&rng.bytes(32));
    value
}

/// Per change: two records read and written, two nodes of some tree that the program keeps, a note of what happened,
/// and its place in the history of the group, which is one large value.
fn group(rng: &mut Rng, store: &Store, number: u64, changes: usize, records: u64) -> Batch {
    let mut batch = vec![];
    let mut history = vec![];
    for _ in 0..changes {
        for _ in 0..2 {
            let key = record_key(rng.next() % records);
            std::hint::black_box(store.get(&key));
            batch.push((key, Some(record(rng))));
            let node: Vec<u8> = (0..4)
                .flat_map(|child| [vec![child; 40], rng.bytes(35)].concat())
                .collect();
            batch.push(([b"n".to_vec(), rng.bytes(4)].concat(), Some(node)));
        }
        let id = rng.bytes(32);
        history.extend(&id);
        history.extend(vec![1; 250]);
        let note = number.to_le_bytes().to_vec();
        batch.push(([b"d".to_vec(), id].concat(), Some(note)));
    }
    batch.push(([b"g", &number.to_be_bytes()[..]].concat(), Some(history)));
    batch.push((b"last".to_vec(), Some(number.to_le_bytes().to_vec())));
    batch
}

/// Bytes this process has sent to the disk.
fn sent_to_disk() -> Option<u64> {
    let io = std::fs::read_to_string("/proc/self/io").ok()?;
    let field = |name: &str| -> Option<u64> {
        io.lines()
            .find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
    };
    Some(field("write_bytes:")? - field("cancelled_write_bytes:")?)
}

fn size_of(dir: &Path) -> u64 {
    let items = std::fs::read_dir(dir).unwrap();
    items
        .map(|item| item.unwrap().metadata().map_or(0, |m| m.len()))
        .sum()
}

fn show(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |percent: usize| {
        let i = (times.len() * percent / 100).min(times.len().saturating_sub(1));
        times.get(i).map_or(0.0, |t| t.as_secs_f64() * 1e3)
    };
    println!(
        "{what}: {} times, median {:.1} ms, 99 % {:.1} ms, worst {:.1} ms",
        times.len(),
        at(50),
        at(99),
        at(100)
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |i: usize, default: u64| {
        args.get(i)
            .map_or(default, |a| a.parse().expect("not a number"))
    };
    let (seconds, rate) = (number(0, 20), number(1, 5000));
    let dir = args
        .get(2)
        .map_or_else(|| PathBuf::from("flowstone-bench"), PathBuf::from);
    std::fs::create_dir(&dir).expect("the directory must be a new one");

    let store = Store::open(dir.join("store"), Options::default()).unwrap();
    let before = sent_to_disk();
    let (groups, changes) = (seconds * 2, (rate / 2) as usize);
    let done = AtomicBool::new(false);
    let start = Instant::now();
    let (writes, flushes, journal, logical) = std::thread::scope(|threads| {
        let flusher = threads.spawn(|| {
            let (mut times, mut bytes) = (vec![], 0);
            loop {
                let last = done.load(Ordering::Relaxed);
                let start = Instant::now();
                bytes += store.flush() as u64;
                times.push(start.elapsed());
                if last {
                    return (times, bytes);
                }
                while start.elapsed() < Duration::from_secs(1) && !done.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        let journal = threads.spawn(|| {
            let mut file = std::fs::File::create(dir.join("journal")).unwrap();
            let (entry, mut times) = (vec![7; JOURNAL_ENTRY], vec![]);
            while !done.load(Ordering::Relaxed) {
                let start = Instant::now();
                file.write_all(&entry).unwrap();
                file.sync_data().unwrap();
                times.push(start.elapsed());
                std::thread::sleep(JOURNAL_EVERY.saturating_sub(start.elapsed()));
            }
            times
        });

        let (mut rng, mut writes) = (Rng(1), vec![]);
        for number in 0..groups {
            std::thread::sleep((GROUP_EVERY * number as u32).saturating_sub(start.elapsed()));
            let begin = Instant::now();
            store.write(group(&mut rng, &store, number, changes, 200_000));
            writes.push(begin.elapsed());
        }
        std::thread::sleep((GROUP_EVERY * groups as u32).saturating_sub(start.elapsed()));
        done.store(true, Ordering::Relaxed);
        let (flushes, logical) = flusher.join().unwrap();
        (writes, flushes, journal.join().unwrap(), logical)
    });
    let elapsed = start.elapsed().as_secs_f64();
    drop(store);

    let total = groups * changes as u64;
    println!(
        "{total} changes in {elapsed:.1} s, one group every {} ms",
        GROUP_EVERY.as_millis()
    );
    show("prepare and write a group", writes);
    show("flush", flushes);
    println!(
        "flushed: {} bytes of keys and values per change",
        logical / total
    );
    let own_journal = journal.len() * JOURNAL_ENTRY;
    match before.zip(sent_to_disk()) {
        Some((before, after)) => {
            let sent = (after - before) as f64 - own_journal as f64;
            let ratio = sent / logical as f64;
            println!(
                "sent to disk: {:.0} bytes per change, {ratio:.2} times that",
                sent / total as f64
            );
        }
        None => println!("sent to disk: only known on Linux"),
    }
    println!(
        "left on disk: {} bytes per change",
        size_of(&dir.join("store")) / total
    );
    show("journal of 200 KB on the same disk", journal);
    std::fs::remove_dir_all(&dir).unwrap();
}
