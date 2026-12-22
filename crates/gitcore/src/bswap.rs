//! Reading integers in network byte order from mapped files. Ported from
//! compat/bswap.h.
//!
//! An access outside of `data` is a bug: check the sizes of a file when it is
//! opened.

pub fn get_be16(data: &[u8], pos: usize) -> u16 {
    u16::from_be_bytes([data[pos], data[pos + 1]])
}

pub fn get_be32(data: &[u8], pos: usize) -> u32 {
    u32::from_be_bytes(data[pos..pos + 4].try_into().expect("four bytes"))
}

pub fn get_be64(data: &[u8], pos: usize) -> u64 {
    u64::from_be_bytes(data[pos..pos + 8].try_into().expect("eight bytes"))
}
