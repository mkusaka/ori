use super::{Entry, Flags, StatData, Timestamp};
use fori_core::{Error, HashKind, Id, Result};

pub(super) fn bad() -> Error {
    Error::corrupt("malformed index")
}
pub(super) fn take<'a>(data: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    let (part, rest) = data.split_at_checked(size).ok_or_else(bad)?;
    *data = rest;
    Ok(part)
}
pub(super) fn word(data: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(take(data, 4)?.try_into().map_err(|_| bad())?))
}
fn short(data: &mut &[u8]) -> Result<u16> {
    Ok(u16::from_be_bytes(take(data, 2)?.try_into().map_err(|_| bad())?))
}
fn time(data: &mut &[u8]) -> Result<Timestamp> {
    Ok(Timestamp { sec: word(data)?, nsec: word(data)? })
}
pub(super) fn varint(data: &mut &[u8]) -> Result<usize> {
    let mut n = 0usize;
    loop {
        let (&byte, rest) = data.split_first().ok_or_else(bad)?;
        *data = rest;
        n = n.checked_mul(128).and_then(|v| v.checked_add(usize::from(byte & 127))).ok_or_else(bad)?;
        if byte < 128 {
            return Ok(n);
        }
        n = n.checked_add(1).ok_or_else(bad)?;
    }
}

pub(super) fn entry<'a, 'bytes: 'a, H: HashKind>(
    data: &mut &'bytes [u8],
    version: u32,
    scratch: &'a mut Vec<u8>,
) -> Result<Entry<'a, H>> {
    let start = data.len();
    let ctime = time(data)?;
    let mtime = time(data)?;
    let dev = word(data)?;
    let ino = word(data)?;
    let mode = word(data)?;
    let stat = StatData { ctime, mtime, dev, ino, uid: word(data)?, gid: word(data)?, size: word(data)? };
    let id = Id::from_bytes(take(data, H::LEN)?).ok_or_else(bad)?;
    let bits = short(data)?;
    let extra = if bits & 0x4000 != 0 { short(data)? } else { 0 };
    if extra & !0x6000 != 0 {
        return Err(Error::unsupported("index entry flags"));
    }
    let flags = Flags {
        assume_valid: bits & 0x8000 != 0,
        skip_worktree: extra & 0x4000 != 0,
        intent_to_add: extra & 0x2000 != 0,
        fsmonitor_valid: false,
    };
    let remove = if version == 4 { varint(data)? } else { 0 };
    let suffix = take(data, memchr::memchr(0, data).ok_or_else(bad)?)?;
    let path = if version == 4 {
        take(data, 1)?;
        scratch.truncate(scratch.len().checked_sub(remove).ok_or_else(bad)?);
        scratch.extend_from_slice(suffix);
        scratch.as_slice()
    } else {
        let padding = 8 - ((start - data.len()) % 8);
        if take(data, padding)?.iter().any(|&b| b != 0) {
            return Err(bad());
        }
        suffix
    };
    if path.len().min(4095) != usize::from(bits & 4095) {
        return Err(bad());
    }
    Ok(Entry { path, mode, stat, id, stage: ((bits >> 12) & 3) as u8, flags })
}
