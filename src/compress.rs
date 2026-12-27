//! Compression of one piece of data. Each piece is compressed alone, and only if that saves space.

use std::borrow::Cow;
use std::cell::RefCell;
use zstd::bulk::{Compressor, Decompressor};

/// Set in the stored length of a piece that is compressed. Such a piece starts with its original size (4 bytes).
const PACKED: u32 = 1 << 31;

/// zstd's fastest regular level.
const LEVEL: i32 = 1;

thread_local! {
    static ZSTD: RefCell<(Compressor<'static>, Decompressor<'static>)> = RefCell::new((
        Compressor::new(LEVEL).expect("zstd: no compression context"),
        Decompressor::new().expect("zstd: no decompression context"),
    ));
}

/// What goes to disk for `data`, and its length as it is recorded. Data over `limit` is stored as it is, because
/// [`load`] would refuse to decompress it.
pub fn store(data: &[u8], limit: usize) -> (Cow<'_, [u8]>, u32) {
    let (stored, flag) = match pack(data, limit) {
        Some(packed) => (Cow::Owned(packed), PACKED),
        None => (Cow::Borrowed(data), 0),
    };
    assert!(
        stored.len() < PACKED as usize,
        "flowstone: a value of 2 GiB or more"
    );
    let len = stored.len() as u32 | flag;
    (stored, len)
}

/// How many bytes a recorded length takes on disk.
pub fn stored_len(len: u32) -> usize {
    (len & !PACKED) as usize
}

pub fn is_packed(len: u32) -> bool {
    len & PACKED != 0
}

/// The original data. `stored` must have passed its checksum. `None` if it does not decompress to what it says.
pub fn load(stored: Vec<u8>, len: u32, limit: usize) -> Option<Vec<u8>> {
    if is_packed(len) {
        unpack(&stored, limit)
    } else {
        Some(stored)
    }
}

/// `None` unless it saves at least one eighth: less than that does not pay for decompressing it on every read.
pub fn pack(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let max = data.len() - data.len() / 8;
    if data.len() > limit || max <= 4 {
        return None;
    }
    let mut out = vec![0; max];
    out[..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    let written = ZSTD
        .with_borrow_mut(|z| z.0.compress_to_buffer(data, &mut out[4..]))
        .ok()?;
    out.truncate(4 + written);
    Some(out)
}

/// Never reserves nor writes more than `limit`, whatever the piece says about itself.
pub fn unpack(packed: &[u8], limit: usize) -> Option<Vec<u8>> {
    let (size, packed) = packed.split_first_chunk::<4>()?;
    let size = u32::from_le_bytes(*size) as usize;
    if size > limit {
        return None;
    }
    let mut out = vec![0; size];
    let written = ZSTD
        .with_borrow_mut(|z| z.1.decompress_to_buffer(packed, &mut out[..]))
        .ok()?;
    (written == size).then_some(out)
}
