//! What is kept for a key, and how it is laid out in logs and tables.

use crate::bytes::Reader;

/// The first bytes of a large value are kept next to its key, for those who only want them.
pub const HEAD: usize = 32;
/// Largest value that can be kept next to its key.
pub const MAX_INLINE: usize = 1 << 20;
const POINTER: usize = 20 + HEAD;
const DELETED: u32 = u32::MAX;
const LARGE: u32 = u32::MAX - 1;

/// Where a large value is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pointer {
    pub pos: u64,
    /// Length in the file, as recorded by [`crate::compress::store`].
    pub len: u32,
    pub sum: u64,
    pub head: [u8; HEAD],
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Slot<T> {
    /// Kept only while an older table may still have the key.
    Deleted,
    Inline(T),
    Large(Pointer),
}

pub type Entry = (Vec<u8>, Slot<Vec<u8>>);

impl<T: AsRef<[u8]>> Slot<T> {
    pub fn is_live(&self) -> bool {
        !matches!(self, Slot::Deleted)
    }

    pub fn as_slice(&self) -> Slot<&[u8]> {
        match self {
            Slot::Deleted => Slot::Deleted,
            Slot::Inline(v) => Slot::Inline(v.as_ref()),
            Slot::Large(p) => Slot::Large(*p),
        }
    }

    pub fn to_owned(&self) -> Slot<Vec<u8>> {
        match self {
            Slot::Deleted => Slot::Deleted,
            Slot::Inline(v) => Slot::Inline(v.as_ref().to_vec()),
            Slot::Large(p) => Slot::Large(*p),
        }
    }

    /// Bytes it takes after its key.
    pub fn size(&self) -> usize {
        match self {
            Slot::Deleted => 0,
            Slot::Inline(v) => v.as_ref().len(),
            Slot::Large(_) => POINTER,
        }
    }
}

/// Bytes an entry takes once encoded.
pub fn encoded_size(key: &[u8], slot: &Slot<impl AsRef<[u8]>>) -> usize {
    6 + key.len() + slot.size()
}

/// Length of the key (2 bytes), length of the value or one of two marks (4 bytes), the key, the value.
pub fn encode(out: &mut Vec<u8>, key: &[u8], slot: Slot<&[u8]>) {
    out.extend((key.len() as u16).to_le_bytes());
    let len = match slot {
        Slot::Deleted => DELETED,
        Slot::Large(_) => LARGE,
        Slot::Inline(v) => v.len() as u32,
    };
    out.extend(len.to_le_bytes());
    out.extend(key);
    match slot {
        Slot::Deleted => {}
        Slot::Inline(v) => out.extend(v),
        Slot::Large(p) => {
            out.extend(p.pos.to_le_bytes());
            out.extend(p.len.to_le_bytes());
            out.extend(p.sum.to_le_bytes());
            out.extend(p.head);
        }
    }
}

/// The next entry, or `None` at the end. Only for data that has passed its checksum: it panics on anything else.
pub fn decode<'a>(data: &mut Reader<'a>) -> Option<(&'a [u8], Slot<&'a [u8]>)> {
    if data.is_empty() {
        return None;
    }
    Some(decode_one(data).expect("flowstone: malformed entry in checked data"))
}

fn decode_one<'a>(data: &mut Reader<'a>) -> Option<(&'a [u8], Slot<&'a [u8]>)> {
    let key_len = data.u16()?;
    let len = data.u32()?;
    let key = data.take(key_len.into())?;
    let slot = match len {
        DELETED => Slot::Deleted,
        LARGE => Slot::Large(Pointer {
            pos: data.u64()?,
            len: data.u32()?,
            sum: data.u64()?,
            head: data.array()?,
        }),
        len => Slot::Inline(data.take(len as usize)?),
    };
    Some((key, slot))
}
