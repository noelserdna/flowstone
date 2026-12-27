//! The file of large values. Each one is written once and never moves; logs and tables only say where it is.

use crate::checksum::checksum;
use crate::compress;
use crate::crash::step;
use crate::entry::{Entry, Pointer, Slot, HEAD};
use crate::error::{on, Error, Result};
use crate::files::{write_out, PIECE, VALUES};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// What a value may take once decompressed. Larger ones are not compressed.
const MAX_VALUE: usize = 256 << 20;

pub struct ValueFile {
    path: PathBuf,
    file: File,
    /// Up to where the file is durable. It is not the length of the file: a flush may be halfway through writing.
    durable: AtomicU64,
}

impl ValueFile {
    /// `known`: how much of it the index knows to be durable. Anything after that is either named by the log or left
    /// over from a flush that did not finish.
    pub fn open(dir: &Path, known: u64, create: bool) -> Result<Self> {
        let path = dir.join(VALUES);
        let file = File::options()
            .read(true)
            .append(true)
            .create(create)
            .open(&path)
            .map_err(on(&path))?;
        if file.metadata().map_err(on(&path))?.len() < known {
            return Err(Error::corrupt(&path, "its end is missing"));
        }
        // What is about to be read could be only in the memory of the system
        file.sync_all().map_err(on(&path))?;
        let durable = file.metadata().map_err(on(&path))?.len().into();
        Ok(ValueFile {
            path,
            file,
            durable,
        })
    }

    pub fn durable(&self) -> u64 {
        self.durable.load(Ordering::Relaxed)
    }

    pub fn holds(&self, p: &Pointer) -> bool {
        p.pos
            .checked_add(compress::stored_len(p.len) as u64)
            .is_some_and(|end| end <= self.durable())
    }

    /// Writes the values of at least `large` bytes and returns every entry as it goes in the log, which must not be
    /// written until this returns. `pace` is called after each piece with its size.
    pub fn append<'a>(
        &self,
        batch: impl Iterator<Item = (&'a Vec<u8>, &'a Option<Vec<u8>>)>,
        large: usize,
        pace: &mut dyn FnMut(usize),
    ) -> Result<Vec<Entry>> {
        let start = self.durable();
        let mut pos = start;
        let mut entries = vec![];
        for (key, value) in batch {
            let slot = match value {
                None => Slot::Deleted,
                Some(v) if v.len() < large => Slot::Inline(v.clone()),
                Some(v) => {
                    let (stored, len) = compress::store(v, MAX_VALUE);
                    let pointer = Pointer {
                        pos,
                        len,
                        sum: checksum(pos, &stored),
                        head: v[..HEAD].try_into().unwrap(),
                    };
                    for piece in stored.chunks(PIECE) {
                        (&self.file).write_all(piece).map_err(on(&self.path))?;
                        write_out(&self.file, &self.path, pos, piece.len())?;
                        step(&self.path, None);
                        pos += piece.len() as u64;
                        pace(piece.len());
                    }
                    Slot::Large(pointer)
                }
            };
            entries.push((key.clone(), slot));
        }
        if pos > start {
            self.file.sync_data().map_err(on(&self.path))?;
            self.durable.store(pos, Ordering::Relaxed);
            step(&self.path, Some(pos));
        }
        Ok(entries)
    }

    /// The first `max` bytes of what is in `slot`, or `None` if it is deleted.
    pub fn resolve(&self, slot: Slot<&[u8]>, max: usize) -> Result<Option<Vec<u8>>> {
        Ok(match slot {
            Slot::Deleted => None,
            Slot::Inline(v) => Some(v[..v.len().min(max)].to_vec()),
            Slot::Large(p) if max <= HEAD => Some(p.head[..max].to_vec()),
            Slot::Large(p) => {
                let mut value = self.read(&p)?;
                value.truncate(max);
                Some(value)
            }
        })
    }

    fn read(&self, p: &Pointer) -> Result<Vec<u8>> {
        let mut stored = vec![0; compress::stored_len(p.len)];
        self.file
            .read_exact_at(&mut stored, p.pos)
            .map_err(on(&self.path))?;
        if checksum(p.pos, &stored) != p.sum {
            let detail = format!("the value at byte {} is damaged", p.pos);
            return Err(Error::corrupt(&self.path, detail));
        }
        compress::load(stored, p.len, MAX_VALUE).ok_or_else(|| {
            let detail = format!("the value at byte {} cannot be decompressed", p.pos);
            Error::corrupt(&self.path, detail)
        })
    }
}
