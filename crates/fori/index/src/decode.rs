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
    super::varint::decode(data).ok_or_else(bad)
}
