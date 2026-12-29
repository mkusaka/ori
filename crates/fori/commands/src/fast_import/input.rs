//! Command lines are bounded; blob bodies are never command lines, even in a here-document.
use fori_core::{Error, Result};
use std::io::{self, BufRead, Read};

fn input_error(e: io::Error) -> Error {
    Error::io("read fast-import stream", "stdin", e)
}

pub(super) fn decimal(bytes: &[u8]) -> Result<u64> {
    let bad = || Error::invalid("expected unsigned decimal integer");
    if bytes.is_empty() {
        return Err(bad());
    }
    bytes.iter().try_fold(0u64, |value, &b| {
        let digit = b.checked_sub(b'0').filter(|&n| n < 10).ok_or_else(bad)?;
        value.checked_mul(10).and_then(|v| v.checked_add(u64::from(digit))).ok_or_else(bad)
    })
}

pub(super) struct Input<R> {
    reader: R,
    line: Vec<u8>,
    spare: Vec<u8>,
    pending: bool,
}

impl<R: BufRead> Input<R> {
    pub(super) fn new(reader: R) -> Self {
        Self { reader, line: Vec::new(), spare: Vec::new(), pending: false }
    }

    /// An inline file edit needs its path even while reading the next data command.
    pub(super) fn with_line<T>(&mut self, f: impl FnOnce(&mut Self, &[u8]) -> Result<T>) -> Result<T> {
        let line = std::mem::replace(&mut self.line, std::mem::take(&mut self.spare));
        let result = f(self, &line);
        self.spare = line;
        result
    }

    pub(super) fn unread(&mut self) {
        self.pending = true;
    }

    pub(super) fn next(&mut self) -> Result<Option<&[u8]>> {
        if std::mem::take(&mut self.pending) {
            return Ok(Some(&self.line));
        }
        loop {
            self.line.clear();
            let n = (&mut self.reader).take(1 << 20).read_until(b'\n', &mut self.line).map_err(input_error)?;
            if n == 0 {
                return Ok(None);
            }
            if self.line.pop() != Some(b'\n') {
                return Err(Error::invalid("truncated or oversized fast-import command"));
            }
            if self.line.contains(&0) {
                return Err(Error::invalid("NUL in fast-import command"));
            }
            if !self.line.starts_with(b"#") {
                return Ok(Some(&self.line));
            }
        }
    }

    pub(super) fn required(&mut self) -> Result<&[u8]> {
        self.next()?.ok_or_else(|| Error::invalid("unexpected EOF in fast-import command"))
    }

    /// The consumer must exhaust its reader, but cannot consume the next command.
    pub(super) fn data<T>(&mut self, consume: impl FnOnce(Option<u64>, &mut dyn Read) -> Result<T>) -> Result<T> {
        let spec = self.required()?.strip_prefix(b"data ").ok_or_else(|| Error::invalid("expected data command"))?;
        let result = if let Some(marker) = spec.strip_prefix(b"<<") {
            let mut term = marker.to_vec();
            term.push(b'\n');
            let mut body =
                Delimited { reader: &mut self.reader, term, matched: 0, sent: 0, copying: false, done: false };
            let value = consume(None, &mut body)?;
            if !body.done {
                return Err(Error::invalid("unconsumed here-document"));
            }
            value
        } else {
            let size = decimal(spec)?;
            let mut body = (&mut self.reader).take(size);
            let value = consume(Some(size), &mut body)?;
            if body.limit() != 0 {
                return Err(Error::invalid(format!("EOF in data ({} bytes remaining)", body.limit())));
            }
            value
        };
        self.optional_lf()?;
        Ok(result)
    }

    /// Consume at most one separator byte, never a command or comment.
    pub(super) fn optional_lf(&mut self) -> Result<()> {
        if self.reader.fill_buf().map_err(input_error)?.first() == Some(&b'\n') {
            self.reader.consume(1);
        }
        Ok(())
    }
}

// At a line start withhold only the bytes matching the marker. On a mismatch
// replay that prefix from the marker itself, then copy through the newline.
struct Delimited<'a, R> {
    reader: &'a mut R,
    term: Vec<u8>,
    matched: usize,
    sent: usize,
    copying: bool,
    done: bool,
}

impl<R: BufRead> Read for Delimited<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while !self.done && !out.is_empty() {
            if self.copying && self.sent < self.matched {
                let mut prefix = self.term.get(self.sent..self.matched).ok_or(io::ErrorKind::InvalidData)?;
                let n = prefix.read(out)?;
                self.sent += n;
                return Ok(n);
            }
            let input = self.reader.fill_buf()?;
            if input.is_empty() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF in data: terminator not found"));
            }
            if self.copying {
                let n = input.len().min(out.len());
                let bytes = input.get(..n).ok_or(io::ErrorKind::InvalidData)?;
                let len = if let Some(i) = bytes.iter().position(|&b| b == b'\n') {
                    self.copying = false;
                    self.matched = 0;
                    self.sent = 0;
                    i + 1
                } else {
                    n
                };
                let mut part = bytes.get(..len).ok_or(io::ErrorKind::InvalidData)?;
                let n = part.read(out)?;
                self.reader.consume(n);
                return Ok(n);
            }
            let rest = self.term.get(self.matched..).ok_or(io::ErrorKind::InvalidData)?;
            let common = input.iter().zip(rest).take_while(|(a, b)| a == b).count();
            self.copying = common < input.len() && common < rest.len();
            self.matched += common;
            self.done = self.matched == self.term.len();
            self.reader.consume(common);
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    fn collect(_: Option<u64>, body: &mut dyn Read) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        body.read_to_end(&mut data).map_err(input_error)?;
        Ok(data)
    }

    #[test]
    fn fragmented() -> Result<()> {
        let bytes = b"# comment\ndata <<END\nEN\nENDx\nE\0D\n\nEND\n\ndata 4\n\0\n#x\ndone\n";
        for n in 1..=bytes.len() {
            let mut input = Input::new(BufReader::with_capacity(n, &bytes[..]));
            assert_eq!(input.data(collect)?, b"EN\nENDx\nE\0D\n\n");
            assert_eq!(input.data(collect)?, b"\0\n#x");
            assert_eq!(input.required()?, b"done");
            assert!(input.next()?.is_none());
        }
        Ok(())
    }

    #[test]
    fn inline_path_survives_next_command() -> Result<()> {
        let data = b"M 100644 inline x\ndata <<LONGER_THAN_THE_ORIGINAL_BUFFER\nvalue\nLONGER_THAN_THE_ORIGINAL_BUFFER\nD old\ndone\n";
        let mut input = Input::new(BufReader::with_capacity(2, &data[..]));
        assert_eq!(input.required()?, b"M 100644 inline x");
        input.with_line(|input, line| {
            assert_eq!(input.data(collect)?, b"value\n");
            assert_eq!(line, b"M 100644 inline x");
            Ok(())
        })?;
        assert_eq!(input.required()?, b"D old");
        input.with_line(|_, line| {
            assert_eq!(line, b"D old");
            Ok(())
        })?;
        assert_eq!(input.required()?, b"done");
        Ok(())
    }

    #[test]
    fn truncated() {
        for bytes in [b"data <<x\nxx\nx".as_slice(), b"data 42\nshort", b"data 18446744073709551616\n", b"data -1\n"] {
            assert!(Input::new(bytes).data(collect).is_err());
        }
    }
}
