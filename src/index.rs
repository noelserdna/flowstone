//! Which files count: the first log and the tables. It is replaced as a whole, at once.

use crate::bytes::{u64_at, Reader};
use crate::checksum::checksum;
use crate::crash::step;
use crate::error::{on, Error, Result};
use crate::files::{sync_dir, INDEX, NEW_INDEX};
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::Path;

/// How the file starts. After it comes the version of the format of the whole store, not only of the index.
const MARK: [u8; 7] = *b"flowidx";
/// The only version there is. Any change that older code would misread needs a new one.
pub const VERSION: u8 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct TableRef {
    pub number: u64,
    pub bytes: u64,
    pub sum: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Index {
    /// Random, chosen when the store is created: nobody can prepare a value that looks like a log record
    pub salt: u64,
    /// The first log that counts
    pub first_log: u64,
    /// The first record of that log
    pub first_record: u64,
    /// Up to where the file of large values is known to be durable
    pub values: u64,
    /// The newest first
    pub tables: Vec<TableRef>,
}

impl Index {
    pub fn new() -> Self {
        use std::hash::{BuildHasher, RandomState};
        Index {
            salt: RandomState::new().hash_one(0),
            first_log: 1,
            first_record: 1,
            values: 0,
            tables: vec![],
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = MARK.to_vec();
        out.push(VERSION);
        for n in [self.salt, self.first_log, self.first_record, self.values] {
            out.extend(n.to_le_bytes());
        }
        out.extend((self.tables.len() as u64).to_le_bytes());
        for t in &self.tables {
            for n in [t.number, t.bytes, t.sum] {
                out.extend(n.to_le_bytes());
            }
        }
        out
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let mut r = Reader(data);
        let index = Index {
            salt: r.u64()?,
            first_log: r.u64()?,
            first_record: r.u64()?,
            values: r.u64()?,
            tables: r.list(24, |r| {
                Some(TableRef {
                    number: r.u64()?,
                    bytes: r.u64()?,
                    sum: r.u64()?,
                })
            })?,
        };
        r.is_empty().then_some(index)
    }

    /// `None` if there is none yet.
    pub fn read(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(INDEX);
        let data = match std::fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(on(&path)(e)),
        };
        // The version goes first: a newer one may have changed even the checksum
        let Some((mark, rest)) = data.split_first_chunk::<7>() else {
            return Err(Error::corrupt(&path, "the index is damaged"));
        };
        if *mark != MARK || rest.is_empty() {
            return Err(Error::corrupt(&path, "this is not the index of a store"));
        }
        if rest[0] != VERSION {
            let version = rest[0];
            return Err(Error::UnsupportedVersion { path, version });
        }
        let len = data.len() - 8;
        if len < 8 || checksum(0, &data[..len]) != u64_at(&data, len) {
            return Err(Error::corrupt(&path, "the index is damaged"));
        }
        match Self::decode(&data[8..len]) {
            Some(index) => Ok(Some(index)),
            None => Err(Error::corrupt(&path, "the index is unreadable")),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let (new, path) = (dir.join(NEW_INDEX), dir.join(INDEX));
        let mut data = self.encode();
        data.extend(checksum(0, &data).to_le_bytes());

        // What the index names has to exist before it does
        sync_dir(dir)?;
        let mut file = File::create(&new).map_err(on(&new))?;
        file.write_all(&data).map_err(on(&new))?;
        step(&new, None);
        file.sync_all().map_err(on(&new))?;
        step(&new, Some(data.len() as u64));
        std::fs::rename(&new, &path).map_err(on(&path))?;
        step(&path, None);
        sync_dir(dir)
    }
}
