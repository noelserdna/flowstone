//! Logs: append-only files with one record per flush. A record counts whole or not at all.

use crate::bytes::{u64_at, Reader};
use crate::checksum::checksum;
use crate::compress;
use crate::crash::step;
use crate::entry::{decode, encode, Entry, Slot};
use crate::error::{on, Error, Result};
use crate::files::{log_path, sync_dir, write_out, PIECE};
use crate::index::Index;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// How every record starts. The body goes in pieces, each one after its length as recorded by [`compress::store`].
pub const MARK: [u8; 8] = *b"flowrec1";
/// Mark, number of the record, length of the body, checksum of the body, checksum of these four.
pub const HEADER: usize = 40;

pub struct Log {
    pub number: u64,
    pub len: u64,
    /// Number of the next record
    pub next_record: u64,
    pub salt: u64,
    path: PathBuf,
    file: File,
}

struct Header {
    record: u64,
    body_len: u64,
    body_sum: u64,
}

impl Header {
    fn encode(&self, salt: u64) -> [u8; HEADER] {
        let mut out = [0; HEADER];
        out[..8].copy_from_slice(&MARK);
        out[8..16].copy_from_slice(&self.record.to_le_bytes());
        out[16..24].copy_from_slice(&self.body_len.to_le_bytes());
        out[24..32].copy_from_slice(&self.body_sum.to_le_bytes());
        let sum = checksum(salt, &out[..32]);
        out[32..].copy_from_slice(&sum.to_le_bytes());
        out
    }

    /// `None` if `data` does not start with a good header.
    fn decode(salt: u64, data: &[u8]) -> Option<Self> {
        if data.len() < HEADER
            || data[..8] != MARK
            || checksum(salt, &data[..32]) != u64_at(data, 32)
        {
            return None;
        }
        Some(Header {
            record: u64_at(data, 8),
            body_len: u64_at(data, 16),
            body_sum: u64_at(data, 24),
        })
    }
}

fn body_checksum(salt: u64, record: u64, body: &[u8]) -> u64 {
    checksum(salt ^ record, body)
}

/// What is at the start of `data`, the rest of a log.
enum Found<'a> {
    Record {
        number: u64,
        body: &'a [u8],
    },
    /// Not a complete record. `last`: nothing that was ever durable comes after it.
    Broken {
        last: bool,
    },
}

fn read_record(salt: u64, data: &[u8]) -> Found<'_> {
    let header = Header::decode(salt, data);
    if let Some(h) = &header {
        let rest = &data[HEADER..];
        if h.body_len <= rest.len() as u64 {
            let body = &rest[..h.body_len as usize];
            if body_checksum(salt, h.record, body) == h.body_sum {
                return Found::Record {
                    number: h.record,
                    body,
                };
            }
        }
    }
    // A good header says where its record ends: if there is something after it, it was not the last one
    let more = header.is_some_and(|h| h.body_len < (data.len() - HEADER) as u64);
    let another = (1..data.len().saturating_sub(7))
        .any(|i| data[i..i + 8] == MARK && Header::decode(salt, &data[i..]).is_some());
    Found::Broken {
        last: !more && !another,
    }
}

fn pack_body(entries: &[Entry]) -> Vec<u8> {
    let mut plain = vec![];
    for (key, slot) in entries {
        encode(&mut plain, key, slot.as_slice());
    }
    let mut body = vec![];
    for piece in plain.chunks(PIECE) {
        let (stored, len) = compress::store(piece, PIECE);
        body.extend(len.to_le_bytes());
        body.extend(&*stored);
    }
    body
}

fn unpack_body(body: &[u8]) -> Option<Vec<u8>> {
    let mut plain = vec![];
    let mut rest = Reader(body);
    while !rest.is_empty() {
        let len = rest.u32()?;
        let stored = rest.take(compress::stored_len(len))?;
        if compress::is_packed(len) {
            plain.extend(compress::unpack(stored, PIECE)?);
        } else {
            plain.extend(stored);
        }
    }
    Some(plain)
}

impl Log {
    pub fn create(dir: &Path, salt: u64, number: u64, next_record: u64) -> Result<Self> {
        let path = log_path(dir, number);
        let file = File::create(&path).map_err(on(&path))?;
        file.sync_all().map_err(on(&path))?;
        sync_dir(dir)?;
        step(&path, Some(0));
        Ok(Log {
            number,
            len: 0,
            next_record,
            salt,
            path,
            file,
        })
    }

    /// Makes a whole flush durable. Until it returns, a crash may leave it out; it cannot leave a part of it.
    pub fn append(&mut self, entries: &[Entry], pace: &mut dyn FnMut(usize)) -> Result<()> {
        let body = pack_body(entries);
        let header = Header {
            record: self.next_record,
            body_len: body.len() as u64,
            body_sum: body_checksum(self.salt, self.next_record, &body),
        };
        let mut record = Vec::with_capacity(HEADER + body.len());
        record.extend(header.encode(self.salt));
        record.extend(body);

        let mut pieces = record.chunks(PIECE).peekable();
        while let Some(piece) = pieces.next() {
            self.file.write_all(piece).map_err(on(&self.path))?;
            step(&self.path, None);
            if pieces.peek().is_some() {
                write_out(&self.file, &self.path, self.len, piece.len())?;
                pace(piece.len());
            }
            self.len += piece.len() as u64;
        }
        self.file.sync_data().map_err(on(&self.path))?;
        self.next_record += 1;
        step(&self.path, Some(self.len));
        Ok(())
    }

    /// Reads in order the logs that the index names, and leaves the last one open to go on with it. Each record was
    /// durable before the next one was started, so only the very last one can be incomplete, and it is dropped. If
    /// something good comes after a bad record, or it is not in the last file, that is damage and nothing is touched.
    pub fn open(
        dir: &Path,
        index: &Index,
        mut put: impl FnMut(&[u8], Slot<&[u8]>) -> Result<()>,
    ) -> Result<Self> {
        let salt = index.salt;
        let (mut number, mut next_record) = (index.first_log, index.first_record);
        loop {
            let path = log_path(dir, number);
            let is_last = !log_path(dir, number + 1).exists();
            let data = std::fs::read(&path).map_err(on(&path))?;
            let mut at = 0;
            while at < data.len() {
                let (found, body) = match read_record(salt, &data[at..]) {
                    Found::Record { number, body } => (number, body),
                    Found::Broken { last: true } if is_last => break,
                    Found::Broken { .. } => {
                        let detail =
                            format!("the record at byte {at} is damaged and is not the last one");
                        return Err(Error::corrupt(&path, detail));
                    }
                };
                if found != next_record {
                    let detail =
                        format!("record {next_record} is missing: byte {at} has record {found}");
                    return Err(Error::corrupt(&path, detail));
                }
                next_record += 1;

                let plain = unpack_body(body).ok_or_else(|| {
                    let detail = format!("the record at byte {at} cannot be decompressed");
                    Error::corrupt(&path, detail)
                })?;
                let mut entries = Reader(&plain);
                while let Some((key, slot)) = decode(&mut entries) {
                    put(key, slot)?;
                }
                at += HEADER + body.len();
            }

            if is_last {
                let file = File::options()
                    .append(true)
                    .open(&path)
                    .map_err(on(&path))?;
                if at < data.len() {
                    file.set_len(at as u64).map_err(on(&path))?;
                }
                // What was read could be only in the memory of the system
                file.sync_all().map_err(on(&path))?;
                return Ok(Log {
                    number,
                    len: at as u64,
                    next_record,
                    salt,
                    path,
                    file,
                });
            }
            number += 1;
        }
    }
}
