use crate::invalid;
use std::io;

pub const MAX_DATA: usize = 65520 - 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Packet<'a> {
    Flush,
    Delimiter,
    ResponseEnd,
    Data(&'a [u8]),
}

pub(crate) fn header(bytes: &[u8]) -> io::Result<usize> {
    let mut size = 0usize;
    for &b in bytes.first_chunk::<4>().ok_or_else(short)? {
        let digit = (b as char).to_digit(16).ok_or_else(|| invalid("packet length"))?;
        size = (size << 4) | digit as usize;
    }
    match size {
        3 | 65521.. => Err(invalid("packet length outside limits")),
        _ => Ok(size),
    }
}

pub(super) fn short() -> io::Error {
    io::ErrorKind::UnexpectedEof.into()
}

pub(super) fn packet(size: usize, bytes: &[u8]) -> Packet<'_> {
    match size {
        0 => Packet::Flush,
        1 => Packet::Delimiter,
        2 => Packet::ResponseEnd,
        _ => Packet::Data(bytes),
    }
}

pub fn parse(input: &[u8]) -> io::Result<(Packet<'_>, &[u8])> {
    let size = header(input)?;
    let (body, rest) = input.get(4..).and_then(|b| b.split_at_checked(size.saturating_sub(4))).ok_or_else(short)?;
    Ok((packet(size, body), rest))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Band<'a> {
    Pack(&'a [u8]),
    Progress(&'a [u8]),
    Fatal(&'a [u8]),
}
pub fn sideband(data: &[u8]) -> io::Result<Band<'_>> {
    match data {
        [1, body @ ..] => Ok(Band::Pack(body)),
        [2, body @ ..] => Ok(Band::Progress(body)),
        [3, body @ ..] => Ok(Band::Fatal(body)),
        _ => Err(invalid("bad sideband")),
    }
}
