use crate::invalid;
use smol::io::{AsyncRead, AsyncReadExt};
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

fn short() -> io::Error {
    io::ErrorKind::UnexpectedEof.into()
}

fn packet(size: usize, bytes: &[u8]) -> Packet<'_> {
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

impl Packet<'_> {
    pub fn encode(self, out: &mut Vec<u8>) -> io::Result<()> {
        use std::io::Write;
        out.extend_from_slice(match self {
            Self::Flush => b"0000",
            Self::Delimiter => b"0001",
            Self::ResponseEnd => b"0002",
            Self::Data(bytes) => {
                if bytes.len() > MAX_DATA {
                    return Err(invalid("packet too large"));
                }
                write!(out, "{:04x}", bytes.len() + 4)?;
                out.extend_from_slice(bytes);
                return Ok(());
            }
        });
        Ok(())
    }
}

/// The returned view expires on the next read. No intermediate packet buffer.
pub struct Reader<R> {
    input: R,
    storage: Vec<u8>,
}
impl<R: AsyncRead + Unpin> Reader<R> {
    pub fn new(input: R) -> Self {
        Self { input, storage: vec![0; MAX_DATA] }
    }
    pub fn into_inner(self) -> R {
        self.input
    }
    pub async fn read(&mut self) -> io::Result<Packet<'_>> {
        let mut prefix = [0; 4];
        self.input.read_exact(&mut prefix).await?;
        let n = header(&prefix)?;
        let body = self.storage.get_mut(..n.saturating_sub(4)).ok_or_else(short)?;
        self.input.read_exact(body).await?;
        Ok(packet(n, body))
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries() -> io::Result<()> {
        let data = vec![42; MAX_DATA + 1];
        let mut buf = Vec::new();
        assert!(Packet::Data(&data).encode(&mut buf).is_err());
        for p in [Packet::Flush, Packet::Delimiter, Packet::ResponseEnd, Packet::Data(b""), Packet::Data(&data[1..])] {
            buf.clear();
            p.encode(&mut buf)?;
            assert_eq!(parse(&buf)?, (p, &[][..]));
            assert_eq!(smol::block_on(Reader::new(buf.as_slice()).read())?, p);
        }
        for bad in [b"0003", b"fff1", b"+005", b"0005"] {
            assert!(parse(bad).is_err());
        }
        Ok(())
    }
}
