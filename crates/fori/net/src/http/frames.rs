//! Delimit one HTTP entity, independently of the pkt-lines and flushes in it.
use crate::invalid;
use std::io::{self, Read, Write};

const CHUNK: usize = 65536;

pub struct Frames<T>(pub T);
impl<T: Write> Frames<T> {
    pub fn end(mut self) -> io::Result<()> {
        self.0.write_all(&[0; 4])?;
        self.0.flush()
    }
}
impl<T: Write> Write for Frames<T> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let data = data.get(..CHUNK).unwrap_or(data);
        let n = u32::try_from(data.len()).map_err(|_| invalid("oversized HTTP frame"))?;
        self.0.write_all(&n.to_be_bytes())?;
        self.0.write_all(data)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub struct Entity<R> {
    reader: R,
    left: usize,
    done: bool,
}
impl<R: Read> Entity<R> {
    pub fn new(reader: R) -> Self {
        Self { reader, left: 0, done: false }
    }
    pub fn inner_mut(&mut self) -> &mut R {
        &mut self.reader
    }
    pub fn into_inner(self) -> R {
        self.reader
    }
    pub fn next_response(&mut self) -> io::Result<()> {
        if self.read(&mut [0])? != 0 {
            return Err(invalid("unexpected data after HTTP response"));
        }
        self.done = false;
        Ok(())
    }
}
impl<R: Read> Read for Entity<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.done {
            return Ok(0);
        }
        if self.left == 0 {
            let mut header = [0; 4];
            self.reader.read_exact(&mut header)?;
            self.left = u32::from_be_bytes(header) as usize;
            if self.left > CHUNK {
                return Err(invalid("oversized HTTP frame"));
            }
            if self.left == 0 {
                self.done = true;
                return Ok(0);
            }
        }
        let len = out.len().min(self.left);
        let n = self.reader.read(out.get_mut(..len).ok_or_else(|| invalid("short HTTP buffer"))?)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left = self.left.checked_sub(n).ok_or_else(|| invalid("short HTTP frame"))?;
        Ok(n)
    }
}

/// Parse the helper's control prefix before handing the entity to Git's
/// packet reader. The prefix is repeated for each stateless exchange.
pub(crate) fn start_response(
    mut input: impl Read,
    mut output: impl Write,
    login: &mut Option<Box<dyn crate::http_settings::Credentials>>,
) -> io::Result<()> {
    for _ in 0..=64 {
        let mut marker = [0];
        input.read_exact(&mut marker)?;
        if marker == [0] {
            return Ok(());
        }
        if marker == [4] {
            let mut bytes = [0; 8];
            input.read_exact(&mut bytes)?;
            fori_core::trace::number("http", "http/429-retry-after", i64::from_be_bytes(bytes));
            input.read_exact(&mut bytes)?;
            let delay = u64::from_be_bytes(bytes);
            if delay > 0 {
                fori_core::trace::number("http", "http/retry-sleep-seconds", delay);
            }
            continue;
        }
        let handler = login.as_mut().ok_or_else(|| invalid("missing credential handler"))?;
        match marker {
            [1] => {
                let mut challenge = Vec::new();
                Entity::new(&mut input).take(65537).read_to_end(&mut challenge)?;
                if challenge.len() > 65536 {
                    return Err(invalid("HTTP challenge too large"));
                }
                let credentials = handler.fill(&challenge)?;
                let more = handler.continues();
                if credentials.len() > 65536 - usize::from(more) {
                    return Err(invalid("HTTP credentials too large"));
                }
                let mut frame = Frames(&mut output);
                if more {
                    // NUL is never legal in an Authorization field value.
                    frame.write_all(&[0])?;
                }
                frame.write_all(&credentials)?;
                frame.end()?;
            }
            [2] | [3] => handler.finish(marker == [2])?,
            _ => return Err(invalid("invalid HTTP control message")),
        }
    }
    Err(invalid("too many HTTP control messages"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_prefix() -> io::Result<()> {
        let mut wire = b"\0\0\0\0\x01x\0\0\0\0".as_slice();
        start_response(&mut wire, io::sink(), &mut None)?;
        let mut body = Vec::new();
        Entity::new(wire).read_to_end(&mut body)?;
        assert_eq!(body, b"x");
        let mut retry = [0; 18];
        retry[0] = 4;
        start_response(&retry[..], io::sink(), &mut None)?;
        for bad in [b"".as_slice(), b"\x01", b"\x02", b"\x03", b"\x04", b"\xff"] {
            assert!(start_response(bad, io::sink(), &mut None).is_err());
        }
        Ok(())
    }

    #[test]
    fn isolated_entities() -> io::Result<()> {
        let mut bytes = Vec::new();
        for size in [0, 3, CHUNK * 2 + 1] {
            let mut out = Frames(&mut bytes);
            out.write_all(&vec![1; size])?;
            out.end()?;
        }
        let mut input = Entity::new(bytes.as_slice());
        for size in [0, 3, CHUNK * 2 + 1] {
            let mut body = Vec::new();
            input.read_to_end(&mut body)?;
            assert_eq!(body, vec![1; size]);
            input.next_response()?;
        }
        assert!(input.read(&mut [0]).is_err());
        assert!(Entity::new(&[0xff; 4][..]).read(&mut [0]).is_err());
        Ok(())
    }
}
