use fori_core::{Error, Result};

pub(super) fn bad() -> Error {
    Error::corrupt("malformed index")
}
#[inline]
pub(super) fn take<'a>(data: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    let (part, rest) = data.split_at_checked(size).ok_or_else(bad)?;
    *data = rest;
    Ok(part)
}
pub(super) fn word(data: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(take(data, 4)?.try_into().map_err(|_| bad())?))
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
