<p align="center">
  <img src="assets/banner.jpg" alt="A drop of water falling on an amber flowstone made of thin layers, inside a dark blue cave" width="100%">
  <br><img src="assets/banner.svg" alt="Flowstone: writes settle in layers, nothing is edited in place" width="100%">
</p>

<p align="center">
  <img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-101B30">
  <img alt="Rust 1.92" src="https://img.shields.io/badge/rust-1.92-D9954A">
  <img alt="Status: research, not audited" src="https://img.shields.io/badge/status-research%2C%20not%20audited-3C6C94">
</p>

<p align="center">
  <b>Writes settle in layers. Nothing is edited in place.</b><br>
  <a href="README.es.md">Español</a> · <a href="docs/design.md">Design notes</a> · <a href="#name">Why “Flowstone”</a>
</p>

---

Many programs write two very different things to the same disk. Their **journal** has to be on disk before they can answer,
and each wait there is a wait for everybody else. Their **state** is far bigger, but it can lag a second behind, because
the journal can rebuild it. Most stores treat the second as if it were the first, and the journal pays for it.

**Flowstone** is a small embedded key-value store for that second job. It writes little, it writes in sequence, and it
writes at a limited pace, so that whoever shares the disk is not left waiting.

> **Status.** Version 0.1, research code. It has not been audited, it has not run for days in a row, and it has never been
> through a real power cut. Do not use it for data that you cannot rebuild from somewhere else.

## How it works

- **A log.** `flush` appends everything written since the last one as a single checksummed record. After a crash that
  record is there whole or it is not there at all.
- **Big values stay put.** Values of 16 KB or more are written once to their own file and are never copied again.
- **Tables.** When enough has piled up in memory, a background thread writes it out as a sorted, immutable table. What was
  born and died in between never gets there. Similar tables are merged four at a time.
- **An index** says which files count. It is replaced in one step, by renaming a new file over the old one.
- **Compression.** Log, big values and table blocks go through `zstd` level 1, each piece only if it saves at least an
  eighth. Checksums cover the stored bytes and are verified before anything is decompressed.
- **A pace.** Background writes are cut into small pieces and spread over time, which keeps other people's `fsync` short.

The file format, the order of the writes and why it survives a cut are in the [design notes](docs/design.md).

## What we measured

Measured on 27 December 2026 with a ledger-like workload, on one server with a shared virtual disk: 168,000 transactions,
60 seconds per run, one flush per second.

| | Before compression | Flowstone 0.1 | RocksDB, tuned | RocksDB, defaults |
|---|---|---|---|---|
| Written to disk per transaction | 10.0 KB | **4.3 KB** | 4.4 KB | 12.7 KB |

Read it with care:

- **RocksDB and Flowstone 0.1 were not run side by side.** Each was compared, in three alternating rounds, with the same
  uncompressed version. By the rule we had written beforehand, tuned RocksDB **beat** that uncompressed version. That is
  why compression was added. The table says that we caught up, not that we won.
- Compression costs CPU: between 1 % and 8 % more for the whole process than without it.
- The first compressed version **failed** our own bar, on CPU. This is the second one.
- Growing from empty to 4 GB of incompressible data, the uncompressed version wrote each byte 3.06 times, against 3.43 for
  tuned RocksDB. That was a single run, and it has not been repeated with compression.
- These figures were taken just before the code was packaged as this crate, with the same algorithm. They have not been
  repeated with the packaged version.
- It is one workload, ours. Yours will differ.

## What it does not do

- **One process at a time, on Unix.** There is no server, no SQL, no transactions beyond an atomic batch.
- **`write` is not durable until `flush` returns.** Between the two, a crash loses the batch. Keep your own journal.
- **Deleted big values do not give their space back.** This suits a ledger, which keeps its history. It is a bad fit for
  data that is overwritten a lot.
- **Recent data lives in memory** until it reaches a table: expect hundreds of megabytes under load.
- **Reading states much larger than RAM** has not been measured.

If you need a mature general-purpose store, use [RocksDB](https://rocksdb.org/).

## How it is tested

- Every answer is compared with an in-memory model while it writes, flushes, merges and reopens.
- The disk is cut at **every step** of every write, and the store has to reopen in a state that existed.
- **Every byte** of the log, the tables and the index is damaged in turn. It has to be noticed, never answered wrongly.
  In the file for big values, every byte of the compressed one and one in seven of the rest.
- Bugs are planted on purpose, and the tests have to catch them.

## Name

Flowstone is the rock that water leaves behind as it runs down a cave wall: sheet after sheet, each one laid over the last.
Nobody carves it. It only grows, and cutting it open shows its whole history in order. That is how this store treats a disk.

## License

Apache License 2.0. See [LICENSE](LICENSE).

## Acknowledgements

The ideas are not new, and these are the ones it leans on: log-structured merge trees,
[WiscKey](https://www.usenix.org/conference/fast16/technical-sessions/presentation/lu) (keep big values apart),
[SILK](https://www.usenix.org/conference/atc19/presentation/balmau) (keep background writes out of the way),
[RocksDB](https://rocksdb.org/) as the bar to reach, and [zstd](https://facebook.github.io/zstd/).
