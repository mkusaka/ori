use crate::invalid;
use std::io;
use std::io::Read;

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

/// Trace after a successful write, never while preparing a request that
/// might still be discarded. Only parse the command portion, not its pack.
pub(crate) fn sent(mut bytes: &[u8]) {
    let Some(send) = fori_core::trace::packet_sink() else { return };
    while let Ok((packet, rest)) = parse(bytes) {
        send(true, packet.trace_bytes());
        bytes = rest;
    }
}

impl Packet<'_> {
    fn trace_bytes(&self) -> &[u8] {
        match self {
            Self::Data(bytes) => bytes,
            Self::Flush => b"0000",
            Self::Delimiter => b"0001",
            Self::ResponseEnd => b"0002",
        }
    }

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

fn read_part(input: &mut impl Read, mut remaining: &mut [u8], header: bool) -> io::Result<()> {
    let total = remaining.len();
    while !remaining.is_empty() {
        match input.read(remaining) {
            Ok(0) => {
                let message = if header {
                    format!("{} bytes of length header were received", total - remaining.len())
                } else {
                    format!("{} bytes of body are still expected", remaining.len())
                };
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, message));
            }
            Ok(n) => remaining = remaining.get_mut(n..).ok_or_else(short)?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The returned view expires on the next read. No intermediate packet buffer.
pub struct Reader<R> {
    input: R,
    storage: Vec<u8>,
}
impl<R: Read> Reader<R> {
    pub fn new(input: R) -> Self {
        Self { input, storage: Vec::new() }
    }
    pub fn into_inner(self) -> R {
        self.input
    }
    pub fn read(&mut self) -> io::Result<Packet<'_>> {
        self.read_packet(true, None::<fn(&[u8])>)
    }

    /// Archive arguments and sidebands can contain arbitrary private file contents.
    pub fn read_untraced(&mut self) -> io::Result<Packet<'_>> {
        self.read_packet(false, None::<fn(&[u8])>)
    }

    pub(crate) fn read_banded(&mut self, progress: impl FnMut(&[u8])) -> io::Result<Packet<'_>> {
        self.read_packet(true, Some(progress))
    }

    fn read_packet(&mut self, trace: bool, mut progress: Option<impl FnMut(&[u8])>) -> io::Result<Packet<'_>> {
        let n = loop {
            let mut prefix = [0; 4];
            read_part(&mut self.input, &mut prefix, true)?;
            let n = header(&prefix)?;
            let len = n.saturating_sub(4);
            // Header validation caps this at MAX_DATA. Most readers see only short metadata.
            if self.storage.len() < len {
                self.storage.resize(len, 0);
            }
            let body = &mut self.storage[..len];
            read_part(&mut self.input, body, false)?;
            if let Some(report) = &mut progress
                && n >= 4
            {
                match sideband(body)? {
                    Band::Progress(bytes) => {
                        report(bytes);
                        continue;
                    }
                    Band::Fatal(_) => return Err(invalid("remote fetch failed")),
                    Band::Pack(_) => (),
                }
            }
            break n;
        };
        let body = &self.storage[..n.saturating_sub(4)];
        if progress.is_some() && n >= 4 {
            // URI data is traced only after origin validation and path redaction.
            if trace
                && !body.windows(3).any(|w| w == b"://")
                && let Some(send) = fori_core::trace::packet_sink()
            {
                send(false, body);
            }
            return Ok(Packet::Data(&body[1..]));
        }
        let received = packet(n, body);
        if trace && let Some(send) = fori_core::trace::packet_sink() {
            send(
                false,
                if body.starts_with(b"promisor-remote=") {
                    b"promisor-remote=<redacted>"
                } else {
                    received.trace_bytes()
                },
            );
        }
        Ok(received)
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
    fn storage_follows_largest_valid_packet() -> io::Result<()> {
        let mut wire = b"00000005x".to_vec();
        Packet::Data(&vec![42; MAX_DATA]).encode(&mut wire)?;
        wire.extend_from_slice(b"0005yfff1");
        let mut reader = Reader::new(wire.as_slice());
        assert_eq!(reader.read()?, Packet::Flush);
        assert_eq!(reader.storage.capacity(), 0);
        assert_eq!(reader.read()?, Packet::Data(b"x"));
        assert_eq!(reader.storage.len(), 1);
        assert_eq!(reader.read()?, Packet::Data(&vec![42; MAX_DATA]));
        assert_eq!(reader.read()?, Packet::Data(b"y"));
        assert!(reader.read().is_err());
        assert_eq!(reader.storage.len(), MAX_DATA);
        Ok(())
    }

    #[test]
    fn boundaries() -> io::Result<()> {
        let data = vec![42; MAX_DATA + 1];
        let mut buf = Vec::new();
        assert!(Packet::Data(&data).encode(&mut buf).is_err());
        for p in [Packet::Flush, Packet::Delimiter, Packet::ResponseEnd, Packet::Data(b""), Packet::Data(&data[1..])] {
            buf.clear();
            p.encode(&mut buf)?;
            assert_eq!(parse(&buf)?, (p, &[][..]));
            assert_eq!(Reader::new(buf.as_slice()).read()?, p);
        }
        for bad in [b"0003", b"fff1", b"+005", b"0005"] {
            assert!(parse(bad).is_err());
        }
        Ok(())
    }
}
