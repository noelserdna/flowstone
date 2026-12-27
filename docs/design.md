# How Flowstone works

Flowstone is an embedded, ordered key-value store with a narrow purpose: to hold the state of a program that already
has a journal of its own, which it secures on the same disk before it answers anybody, and replays after a crash. That
changes what is asked of the store:

- **It does not have to be durable at every write.** It is enough that, after a crash, it holds exactly the state at
  some earlier point. The owner replays from there.
- **It must not get in the way of the journal.** The journal is what the outside world waits for. A store that writes a
  lot, or in bursts, makes every `fsync` of the journal slower.
- **Most of the bytes are written once and rarely read:** history, notes of what happened. Rewriting them during
  compaction is a waste.

It is a log-structured merge tree with those three things in mind. There is no cache of its own: it reads through the
page cache of the operating system.

## In memory

From the newest to the oldest, which is the order in which a read looks:

| Layer | What it is | Durable |
|---|---|---|
| `pending` | what `write` leaves | no |
| `flushing` | what a flush is making durable right now | not yet |
| `recent` | flushed, not in a table yet | in the logs |
| `frozen` | the same, on its way to a table | in the logs |
| tables | files | yes |

Large values are kept in memory only until they are flushed; from then on, only where they are.

`flush` takes `pending` whole and moves it to `flushing`, so writes go on into a new layer. When it is durable it moves
to `recent` in small groups, so that no lock is held for long.

## On disk

A store is a directory.

| File | Contents |
|---|---|
| `lock` | empty; locked while the store is open |
| `index` | which logs and tables count |
| `log-N` | one record per flush |
| `table-N` | sorted entries, never modified |
| `values` | large values, one after another |

All integers are little-endian.

### Checksum

A 64-bit sum, eight bytes at a time, in which every step is reversible: changing one single word always changes the
result. It starts from a *salt* that ties the data to its place: the position in the file, the number of the table, or
the number of the record mixed with a random number chosen when the store was created. So good data in the wrong place
does not pass, and nobody can prepare a value that looks like a record of the log if it ends up inside one.

It detects accidents. It is not cryptographic: it does not protect from somebody who can write to the files.

### Pieces and compression

Data is compressed with zstd level 1 in independent pieces: a block of a table (4 KiB), 512 KiB of a log record, or a
whole large value. A piece is stored compressed only if that saves at least one eighth.

The length of a stored piece is a 32-bit number whose highest bit says whether it is compressed. If it is, the piece
begins with its original size (4 bytes). When reading:

1. The checksum, which is of what is stored, is verified **before** decompressing.
2. A piece that claims to take more than its limit once decompressed is refused before reserving memory: 1 MiB for a
   block, 512 KiB for a piece of a log, 256 MiB for a large value. Larger ones are written uncompressed.
3. The result must have exactly the size that was announced.

Blocks of 4 KiB are a compromise. With 16 KiB the files are a little smaller, but every single read has to decompress
four times as much, and with a load full of single reads that cost more processor than compressing everything.

### Entries

Logs and tables share the same layout: length of the key (2 bytes), length of the value (4), the key, the value. Two
lengths are reserved: `0xffffffff` is a deleted key, and `0xfffffffe` is a value that is in `values`. In that case
what follows is its position (8), its stored length (4), its checksum (8) and its first 32 bytes, which is enough for
those who only want the beginning.

### Logs

Each flush is a record: a header of 40 bytes and a body.

| Bytes | Header |
|---|---|
| 8 | `flowrec1` |
| 8 | number of the record, one more than the previous one |
| 8 | length of the body |
| 8 | checksum of the body |
| 8 | checksum of these 32 bytes |

The body is a sequence of pieces, each one after its length.

### Tables

Blocks of sorted entries, one after another; then the guide; then the size the table would have without
compression, and the position of the guide (8 bytes each).

The guide has the first key, position, length and checksum of each block, a Bloom filter (10 bits per key, 7 probes:
about one useless read for every hundred missing keys) and the number of keys. It is in memory while the table is in
use. The checksum of the guide is in the index, not in the table, so a complete table that is not the right one does
not pass either.

### Index

The mark `flowidx` (7 bytes) and the version of the format (1 byte). Then, 8 bytes each: a random salt, the first log
that counts, the first record of that log, how much of `values` is known to be durable, how many tables there are, and
the number, size and checksum of each one, from the newest to the oldest. At the end, the checksum of all that.

### Versions

There is only version 1. The number is in the index and is that of the whole store. It is the first thing that is
looked at: a store with any other one is refused with an error that says so, and nothing is touched.
`tests/fixtures/state-v1` is a store kept as it was written, so that nobody changes the format by accident.

## Order of the writes, and why a crash is harmless

Two rules hold everywhere: **nothing is named before it is durable, and nothing is removed while something durable
names it.**

**Flush.**

1. Large values are appended to `values`, and the file is synced.
2. The record is appended to the log, and the file is synced. This is the moment when the flush counts.

A crash before 2 leaves, at most, some bytes that nobody names at the end of `values`, and an incomplete record at the
end of the log. The first ones are ignored for ever; the second one is dropped on opening.

**Which records can be dropped.** Each record is durable before the next one is started, so only the very last one can
be incomplete. A bad record is dropped only if it is in the last log and nothing suggests that something came after it:
its own header, if it is good, must reach the end of the file, and there must not be another good header further on.
Anything else is damage, not a crash. Opening fails, and the file is left as it was for whoever wants to look into it.

One case cannot be told apart: damage inside the last record looks the same as a flush that did not finish, and is
treated as such. The store then opens at the previous flush.

**From memory to a table.**

1. A new log is created and synced. Later flushes go there.
2. The background thread writes the table and syncs it.
3. The new index is written to another file and synced; then it is renamed over the old one, and the directory is
   synced. From here on the table counts, and the old logs do not.
4. The old logs are removed.

A crash before 3 leaves a table that the index does not name, which is removed on opening, and all the logs. After 3,
it leaves logs that are not needed, which are removed too.

**Merging tables** is the same, with old tables instead of old logs.

`values` needs one more precaution: the background thread may save the index while a flush is appending to it. The
index records only how far the file has been synced, not how long it is.

On opening, the last log and `values` are synced before going on: after the death of the process without a power
failure, what has just been read could be only in the memory of the system.

## Merging

When `recent` goes over `table_bytes` (or the log over four times that, if the same keys change again and again), it is
frozen and becomes a table. Tables are grouped by size in steps of four, and when there are four or more in a row of the
same group they become one. A small table between large ones counts as large, so there are never more than three of each
group left, and each entry is rewritten about once each time the store grows by four.

Sizes are counted without compression, because that is how `table_bytes` counts. Otherwise tables that compress well
would stay in the first group and would be merged again and again.

A deletion is dropped as soon as no older table may have the key. If memory freezes again during a long merge, the new
table is written first, in the middle of the merge: otherwise flushes would end up waiting.

Large values do not take part in any of this. The price is that **their space is never recovered**, even if the key is
deleted or changed. That suits a program that keeps its history for ever, and is wrong for one that keeps replacing
large values.

## Pace

Writing fast in the background does not make anybody happier, and makes the journal wait. So:

- Everything is sent in pieces of 512 KiB. On Linux, each one is pushed to the disk with `sync_file_range` before the
  next one is written. That guarantees nothing by itself (the `fsync` at the end does); it only avoids that a lot of
  pending data piles up, which is what a later `fsync` of anybody would have to wait for. Elsewhere, `fsync` is used.
- Flushes go at 64 MB/s at most, and tables at 20 MB/s, counted after compression.
- If the disk or the pace cannot keep up, the limit for tables is lifted: while `recent` is over `table_bytes`, or while
  there are 24 tables or more.
- If that is not enough, a flush waits when `recent` reaches three times `table_bytes`, and `write` waits when what is
  not flushed goes over `memory_limit`. The owner slows down instead of running out of memory.

A gradual version, which sped up little by little as work piled up, was tried and dropped: the journal did not wait
less.

## Failures

The [crate documentation](../src/lib.rs) says what the owner sees. The reasons:

- **Panic instead of an error when reading.** Data does not change after it is written, so if its checksum fails,
  the disk or the memory is failing, or somebody has touched the files. The owner cannot trust its state any more, and
  the only sensible thing is to stop. An error that can be ignored would be an invitation to go on.
- **A failed `fsync` is not retried.** On several systems the next one succeeds without having written what the first
  one could not.
- **After a failure, `write` and `flush` are refused,** although reads still work. If a flush fails, its data is still
  visible in memory, but a later flush would leave a hole in the history.

## Limits

- Keys of up to 65,535 bytes, and values of less than 2 GiB.
- One process at a time. Unix only; `sync_file_range` only on Linux.
- No snapshots that last: a range is collected whole before it is returned.
- No transactions with reads. A batch is atomic, both for readers and for a crash; what is flushed is everything
  written so far.
- What is in `recent` is in memory, and it is read from the logs on opening: up to `table_bytes` in general, up to
  three times that if the disk was falling behind.
- The guide and the filter of every table are in memory: about 1.25 bytes per key, plus a key and 40 bytes for every
  block of 4 KiB.
- `range` reads at least one block of every table.

## What is tested, and what is not

- A crash after **every** step on disk of a long run, twice: with everything written so far there, and with only what
  was known to be durable. Each time the store must open at exactly the last flush or the one that was under way.
- Every byte of a log, a table and an index changed, and the log cut at every length. In `values`, every byte of a
  compressed value and one in seven of another one that is not.
- The same answers as a map in memory, with tables built and merged all the time.
- A store kept from the first version of the format still opens, with the same contents.
- `tests/mutants.sh` removes, one at a time, twenty things that the store cannot do without, and checks that the
  tests notice.

The crashes are simulated on copies of the files. That covers the order of the writes, but not a disk that lies about
having written, nor data that reaches it in an order that `fsync` allows within one single file: of that, only holes of
zeros in the last record are tested.
