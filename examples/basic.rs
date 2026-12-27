//! The least a program needs: one thread writes, another one makes it durable.
//!
//! Usage: cargo run --example basic [directory]

use flowstone::{Error, Options, Store};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn main() -> Result<(), Error> {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "flowstone-example".into());
    let store = Store::open(&dir, Options::default())?;

    // Where the last run got to. A program with a journal would replay it from here.
    let start = store
        .get(b"last")
        .map_or(0, |v| u64::from_be_bytes(v.try_into().unwrap()));
    println!("starting after {start}");

    let done = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                store.flush();
            }
        });
        for number in start + 1..=start + 1000 {
            // All of it, or none of it, will be there after a crash
            store.write(vec![
                (
                    [b"event/", &number.to_be_bytes()[..]].concat(),
                    Some(vec![0; 200]),
                ),
                (b"last".to_vec(), Some(number.to_be_bytes().to_vec())),
            ]);
        }
        done.store(true, Ordering::Relaxed);
    });
    store.flush();

    let events = store.range(b"event/", b"event0", usize::MAX).len();
    println!("{events} events in {dir}");
    Ok(())
}
