//! Tables: sorted, immutable files. Blocks of entries, then a guide that says where each block starts and which keys
//! the table may have. The guide is kept in memory while the table is in use.

use crate::bytes::{u64_at, Reader};
use crate::checksum::checksum;
use crate::compress;
use crate::crash::step;
use crate::entry::{decode, encode, encoded_size, Entry, Slot};
use crate::error::{on, or_panic, Error, Result};
use crate::files::{table_path, write_out, PIECE};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What is read and compressed at once. An entry that does not fit takes a larger block of its own. With 16 KiB the
/// files are barely smaller, and every single read decompresses four times as much.
const BLOCK: usize = 4096;
/// What a block may take once decompressed.
const MAX_BLOCK: usize = 1 << 20;
/// Bits of filter per key and how many of them are looked at: one in a hundred missing keys costs a useless read.
const FILTER_BITS: u64 = 10;
const FILTER_PROBES: u64 = 7;
/// After the guide: the size of the table without compression, and the position of the guide.
const TRAILER: usize = 16;

struct Block {
    first_key: Vec<u8>,
    pos: u64,
    /// As recorded by [`compress::store`]
    len: u32,
    sum: u64,
}

#[derive(Default)]
struct Guide {
    blocks: Vec<Block>,
    filter: Vec<u64>,
    keys: u64,
}

impl Guide {
    fn with_room_for(keys: u64) -> Self {
        Guide {
            filter: vec![0; (keys * FILTER_BITS).div_ceil(64) as usize],
            ..Default::default()
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = vec![];
        out.extend((self.blocks.len() as u64).to_le_bytes());
        for b in &self.blocks {
            out.extend((b.first_key.len() as u64).to_le_bytes());
            out.extend(&b.first_key);
            out.extend(b.pos.to_le_bytes());
            out.extend(b.len.to_le_bytes());
            out.extend(b.sum.to_le_bytes());
        }
        out.extend((self.filter.len() as u64).to_le_bytes());
        for word in &self.filter {
            out.extend(word.to_le_bytes());
        }
        out.extend(self.keys.to_le_bytes());
        out
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let mut r = Reader(data);
        let guide = Guide {
            blocks: r.list(28, |r| {
                let key_len = usize::try_from(r.u64()?).ok()?;
                Some(Block {
                    first_key: r.take(key_len)?.to_vec(),
                    pos: r.u64()?,
                    len: r.u32()?,
                    sum: r.u64()?,
                })
            })?,
            filter: r.list(8, |r| r.u64())?,
            keys: r.u64()?,
        };
        r.is_empty().then_some(guide)
    }

    fn add_to_filter(&mut self, key: &[u8]) {
        for bit in probes(key, self.filter.len() as u64 * 64) {
            self.filter[bit as usize / 64] |= 1 << (bit % 64);
        }
    }

    fn may_have(&self, key: &[u8]) -> bool {
        let bits = self.filter.len() as u64 * 64;
        bits > 0 && probes(key, bits).all(|b| self.filter[b as usize / 64] >> (b % 64) & 1 == 1)
    }

    /// How many blocks start at or before `key`.
    fn blocks_up_to(&self, key: &[u8]) -> usize {
        self.blocks.partition_point(|b| &b.first_key[..] <= key)
    }
}

fn probes(key: &[u8], bits: u64) -> impl Iterator<Item = u64> {
    let first = checksum(0, key);
    let stride = first.rotate_left(32) | 1;
    (0..FILTER_PROBES).map(move |i| {
        let hash = first.wrapping_add(i.wrapping_mul(stride));
        ((hash as u128 * bits as u128) >> 64) as u64
    })
}

pub struct Table {
    pub number: u64,
    /// Size of the file
    pub bytes: u64,
    /// Checksum of the guide and what follows it, salted with the number
    pub sum: u64,
    /// What it would take without compression
    pub raw_bytes: u64,
    path: PathBuf,
    file: File,
    guide: Guide,
}

impl Table {
    /// The index says what `bytes` and `sum` must be, so not even a complete table that is not the right one passes.
    pub fn open(dir: &Path, number: u64, bytes: u64, sum: u64) -> Result<Self> {
        let path = table_path(dir, number);
        let file = File::open(&path).map_err(on(&path))?;
        let found = file.metadata().map_err(on(&path))?.len();
        if found != bytes || bytes < TRAILER as u64 {
            let detail = format!("it has {found} bytes and should have {bytes}");
            return Err(Error::corrupt(&path, detail));
        }

        let mut guide_pos = [0; 8];
        file.read_exact_at(&mut guide_pos, bytes - 8)
            .map_err(on(&path))?;
        let guide_pos = u64::from_le_bytes(guide_pos);
        if guide_pos > bytes - TRAILER as u64 {
            return Err(Error::corrupt(&path, "its last bytes are damaged"));
        }

        let mut tail = vec![0; (bytes - guide_pos) as usize];
        file.read_exact_at(&mut tail, guide_pos)
            .map_err(on(&path))?;
        if checksum(number, &tail) != sum {
            return Err(Error::corrupt(&path, "its guide is damaged"));
        }
        let guide_len = tail.len() - TRAILER;
        let guide = Guide::decode(&tail[..guide_len])
            .ok_or_else(|| Error::corrupt(&path, "its guide is unreadable"))?;
        let raw_bytes = u64_at(&tail, guide_len);
        Ok(Table {
            number,
            bytes,
            sum,
            raw_bytes,
            path,
            file,
            guide,
        })
    }

    pub fn keys(&self) -> u64 {
        self.guide.keys
    }

    /// If it says no, the key is not here. If it says yes, it almost always is.
    pub fn may_have(&self, key: &[u8]) -> bool {
        self.guide.may_have(key)
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Slot<Vec<u8>>>> {
        if !self.may_have(key) {
            return Ok(None);
        }
        let Some(i) = self.guide.blocks_up_to(key).checked_sub(1) else {
            return Ok(None);
        };
        let block = self.read_block(i)?;
        let mut entries = Reader(&block);
        while let Some((k, slot)) = decode(&mut entries) {
            if k >= key {
                return Ok((k == key).then(|| slot.to_owned()));
            }
        }
        Ok(None)
    }

    fn read_block(&self, i: usize) -> Result<Vec<u8>> {
        let block = &self.guide.blocks[i];
        let mut stored = vec![0; compress::stored_len(block.len)];
        self.file
            .read_exact_at(&mut stored, block.pos)
            .map_err(on(&self.path))?;
        if checksum(block.pos, &stored) != block.sum {
            let detail = format!("the block at byte {} is damaged", block.pos);
            return Err(Error::corrupt(&self.path, detail));
        }
        compress::load(stored, block.len, MAX_BLOCK).ok_or_else(|| {
            let detail = format!("the block at byte {} cannot be decompressed", block.pos);
            Error::corrupt(&self.path, detail)
        })
    }

    /// How many blocks are compressed and how many are not.
    #[cfg(test)]
    pub fn block_kinds(&self) -> (usize, usize) {
        let blocks = &self.guide.blocks;
        let packed = blocks.iter().filter(|b| compress::is_packed(b.len)).count();
        (packed, blocks.len() - packed)
    }
}

/// Walks the entries of one table in order.
struct Cursor {
    table: Arc<Table>,
    next_block: usize,
    block: Vec<u8>,
    at: usize,
}

impl Cursor {
    fn next(&mut self) -> Option<Entry> {
        loop {
            let mut rest = Reader(&self.block[self.at..]);
            if let Some((key, slot)) = decode(&mut rest) {
                let entry = (key.to_vec(), slot.to_owned());
                self.at = self.block.len() - rest.0.len();
                return Some(entry);
            }
            if self.next_block == self.table.guide.blocks.len() {
                return None;
            }
            self.block = or_panic(self.table.read_block(self.next_block));
            self.next_block += 1;
            self.at = 0;
        }
    }
}

/// Several tables as if they were one, in order from some key. The first ones are the newest, and win. Deleted keys
/// come out too. Panics on a damaged block.
pub struct Merge(Vec<(Cursor, Option<Entry>)>);

impl Merge {
    pub fn from(tables: &[Arc<Table>], start: &[u8]) -> Self {
        let sources = tables.iter().map(|table| {
            let mut cursor = Cursor {
                table: table.clone(),
                next_block: table.guide.blocks_up_to(start).saturating_sub(1),
                block: vec![],
                at: 0,
            };
            let mut head = cursor.next();
            while head.as_ref().is_some_and(|e| &e.0[..] < start) {
                head = cursor.next();
            }
            (cursor, head)
        });
        Merge(sources.collect())
    }
}

impl Iterator for Merge {
    type Item = Entry;

    fn next(&mut self) -> Option<Entry> {
        let heads = self.0.iter().enumerate();
        // On equal keys `min_by` keeps the first one, which is the newest
        let (newest, _) = heads
            .filter_map(|(i, (_, head))| Some((i, &head.as_ref()?.0)))
            .min_by(|a, b| a.1.cmp(b.1))?;
        let (cursor, head) = &mut self.0[newest];
        let entry = std::mem::replace(head, cursor.next())?;
        for (cursor, head) in &mut self.0 {
            if head.as_ref().is_some_and(|e| e.0 == entry.0) {
                *head = cursor.next();
            }
        }
        Some(entry)
    }
}

/// Writes entries that are already in order. `go_on` is called after each piece with its size, to wait or to do
/// something more urgent; if it says no, the table is abandoned. `None`: abandoned, or there was nothing to store.
pub fn write_table<K: AsRef<[u8]>, V: AsRef<[u8]>>(
    dir: &Path,
    number: u64,
    max_keys: u64,
    entries: impl Iterator<Item = (K, Slot<V>)>,
    go_on: &mut dyn FnMut(usize) -> bool,
) -> Result<Option<Table>> {
    let path = table_path(dir, number);
    let mut out = TableWriter {
        file: File::create(&path).map_err(on(&path))?,
        path: &path,
        go_on,
        ready: Vec::with_capacity(PIECE + BLOCK),
        written: 0,
        block: vec![],
        first_key: vec![],
        raw_bytes: 0,
        guide: Guide::with_room_for(max_keys),
    };

    for (key, slot) in entries {
        let key = key.as_ref();
        if !out.block.is_empty() && out.block.len() + encoded_size(key, &slot) > BLOCK {
            out.close_block();
            if out.ready.len() >= PIECE && !out.send()? {
                return Ok(None);
            }
        }
        if out.block.is_empty() {
            out.first_key = key.to_vec();
        }
        encode(&mut out.block, key, slot.as_slice());
        out.guide.keys += 1;
        out.guide.add_to_filter(key);
    }
    if !out.block.is_empty() {
        out.close_block();
    }
    if out.guide.keys == 0 {
        return Ok(None);
    }

    let guide_pos = out.end();
    let mut tail = out.guide.encode();
    out.raw_bytes += (tail.len() + TRAILER) as u64;
    tail.extend(out.raw_bytes.to_le_bytes());
    tail.extend(guide_pos.to_le_bytes());
    let sum = checksum(number, &tail);
    for piece in tail.chunks(PIECE) {
        out.ready.extend(piece);
        if out.ready.len() >= PIECE && !out.send()? {
            return Ok(None);
        }
    }
    if !out.ready.is_empty() && !out.send()? {
        return Ok(None);
    }

    let (bytes, raw_bytes, guide) = (out.written, out.raw_bytes, out.guide);
    out.file.sync_all().map_err(on(&path))?;
    step(&path, Some(bytes));
    Ok(Some(Table {
        number,
        bytes,
        sum,
        raw_bytes,
        file: File::open(&path).map_err(on(&path))?,
        guide,
        path,
    }))
}

struct TableWriter<'a> {
    file: File,
    path: &'a Path,
    go_on: &'a mut dyn FnMut(usize) -> bool,
    /// Closed blocks that have not been sent yet
    ready: Vec<u8>,
    written: u64,
    block: Vec<u8>,
    first_key: Vec<u8>,
    raw_bytes: u64,
    guide: Guide,
}

impl TableWriter<'_> {
    fn end(&self) -> u64 {
        self.written + self.ready.len() as u64
    }

    fn close_block(&mut self) {
        let pos = self.end();
        let (stored, len) = compress::store(&self.block, MAX_BLOCK);
        self.guide.blocks.push(Block {
            first_key: std::mem::take(&mut self.first_key),
            pos,
            len,
            sum: checksum(pos, &stored),
        });
        self.ready.extend(&*stored);
        self.raw_bytes += self.block.len() as u64;
        self.block.clear();
    }

    fn send(&mut self) -> Result<bool> {
        let len = self.ready.len();
        self.file.write_all(&self.ready).map_err(on(self.path))?;
        write_out(&self.file, self.path, self.written, len)?;
        step(self.path, None);
        self.written += len as u64;
        self.ready.clear();
        Ok((self.go_on)(len))
    }
}
