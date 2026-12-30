//! Only channel two carries progress. Never print a section body or a fatal packet.
use super::super::push::{Diagnostics, sideband::diagnostic};
use crate::packet::{MAX_DATA, Packet, Reader};
use std::io::{self, Read, Write};

pub(super) struct Metadata<'a, R> {
    pub(super) packets: Reader<R>,
    pub(super) banded: bool,
    style: Option<&'a Diagnostics>,
    line: Line,
}

impl<'a, R: Read> Metadata<'a, R> {
    pub(super) fn new(input: R, style: Option<&'a Diagnostics>) -> Self {
        Self { packets: Reader::new(input), banded: false, style, line: Line::default() }
    }

    pub(super) fn read(&mut self) -> io::Result<Packet<'_>> {
        if !self.banded {
            return self.packets.read();
        }
        let line = &mut self.line;
        let style = self.style;
        let result = self.packets.read_banded(|bytes| {
            if let Some(style) = style
                && !bytes.is_empty()
            {
                line.receive(style, &mut io::stderr().lock(), bytes);
            }
        });
        if !matches!(result, Ok(Packet::Data(_)))
            && let Some(style) = style
        {
            line.finish(style, &mut io::stderr().lock());
        }
        result
    }
}

// Buffer at most one packet's worth of a logical line. A URL or terminal
// escape may straddle packets, even with primary data between the fragments.
#[derive(Default)]
pub(super) struct Line {
    bytes: Vec<u8>,
    overflow: bool,
}

impl Line {
    pub(super) fn receive(&mut self, style: &Diagnostics, out: &mut impl Write, bytes: &[u8]) {
        for part in bytes.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            if part.len() > MAX_DATA - self.bytes.len() {
                self.overflow = true;
            } else if !self.overflow {
                self.bytes.extend_from_slice(part);
            }
            if matches!(part.last(), Some(b'\r' | b'\n')) {
                self.finish(style, out);
            }
        }
    }

    pub(super) fn finish(&mut self, style: &Diagnostics, out: &mut impl Write) {
        if self.overflow || self.bytes.windows(3).any(|w| w == b"://") {
            self.bytes.clear();
            self.bytes.extend_from_slice(b"<redacted>\n");
        }
        let mut continued = false;
        let _ = diagnostic(style, out, &mut continued, &self.bytes);
        if continued {
            let _ = out.write_all(b"\n");
        }
        self.bytes.clear();
        self.overflow = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments_are_sanitized_and_redacted_as_a_line() {
        let mut line = Line::default();
        let style = Diagnostics::default();
        let mut out = Vec::new();
        for data in [b"next \x1b[".as_slice(), b"2K\nsee https", b":", b"/", b"/hidden\nlast"] {
            line.receive(&style, &mut out, data);
        }
        line.finish(&style, &mut out);
        assert_eq!(out, b"remote: next ^[[2K        \nremote: <redacted>        \nremote: last\n");
    }

    #[test]
    fn excessive_line_does_not_grow_or_disclose_the_tail() {
        let mut line = Line::default();
        let style = Diagnostics::default();
        let mut out = Vec::new();
        let chunk = vec![b'x'; MAX_DATA];
        for _ in 0..8 {
            line.receive(&style, &mut out, &chunk);
            assert!(line.bytes.len() <= MAX_DATA);
            assert!(out.is_empty());
        }
        line.receive(&style, &mut out, b"tail\rnext\n");
        assert_eq!(out, b"remote: <redacted>        \nremote: next        \n");
    }
}
