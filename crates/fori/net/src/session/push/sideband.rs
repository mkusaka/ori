//! receive-pack carries the status packet stream on channel one. Hooks
//! may keep writing diagnostics on channel two after the inner flush.
use crate::{
    invalid,
    packet::{Packet, Reader},
};
use std::io::{self, Read, Write};

pub(super) struct Sideband<R, W> {
    packets: Reader<R>,
    pending: Vec<u8>,
    offset: usize,
    diagnostics: W,
    style: super::Diagnostics,
    continued: bool,
    done: bool,
}

impl<R: Read, W: Write> Sideband<R, W> {
    pub(super) fn new(input: R, diagnostics: W, style: super::Diagnostics) -> Self {
        Self {
            packets: Reader::new(input),
            pending: Vec::new(),
            offset: 0,
            diagnostics,
            style,
            continued: false,
            done: false,
        }
    }

    pub(super) fn finish(mut self) -> io::Result<()> {
        if self.read(&mut [0])? != 0 {
            return Err(invalid("data after push report"));
        }
        Ok(())
    }
}

// Git sideband.c:demultiplex_sideband. Prefix every physical line, not
// just every packet: a nested server error is not a client refusal.
pub(in crate::session) fn diagnostic(
    style: &super::Diagnostics,
    out: &mut impl Write,
    continued: &mut bool,
    data: &[u8],
) -> io::Result<()> {
    for part in data.split_inclusive(|b| matches!(b, b'\n' | b'\r')) {
        if !*continued {
            out.write_all(b"remote: ")?;
        }
        if let Some((&end, text)) = part.split_last()
            && matches!(end, b'\r' | b'\n')
        {
            style.render(out, text)?;
            if *continued || !text.is_empty() {
                out.write_all(b"        ")?;
            }
            out.write_all(&[end])?;
            *continued = false;
        } else {
            style.render(out, part)?;
            *continued = true;
        }
    }
    Ok(())
}

impl<R: Read, W: Write> Read for Sideband<R, W> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.done || out.is_empty() {
            return Ok(0);
        }
        while self.offset == self.pending.len() {
            match self.packets.read()? {
                Packet::Data([1, body @ ..]) => {
                    self.pending.clear();
                    self.pending.extend_from_slice(body);
                    self.offset = 0;
                }
                Packet::Data([2, body @ ..]) => {
                    diagnostic(&self.style, &mut self.diagnostics, &mut self.continued, body)?
                }
                Packet::Data([3, body @ ..]) => {
                    diagnostic(&self.style, &mut self.diagnostics, &mut self.continued, body)?;
                    if self.continued {
                        self.diagnostics.write_all(b"\n")?;
                    }
                    return Err(invalid("remote receive-pack failed"));
                }
                Packet::Flush => {
                    if self.continued {
                        self.diagnostics.write_all(b"\n")?;
                    }
                    self.done = true;
                    return Ok(0);
                }
                _ => return Err(invalid("invalid push sideband")),
            }
        }
        let mut body = self.pending.get(self.offset..).ok_or_else(|| invalid("push report offset"))?;
        let n = body.read(out)?;
        self.offset = self.pending.len() - body.len();
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_report_and_late_diagnostics() -> io::Result<()> {
        let mut wire = Vec::new();
        for data in
            [b"\x0100".as_slice(), b"\x02first\nfatal: not sup", b"\x0100", b"\x02ported by fori yet: nested\nlast"]
        {
            Packet::Data(data).encode(&mut wire)?;
        }
        Packet::Flush.encode(&mut wire)?;
        let mut err = Vec::new();
        let mut stream = Sideband::new(wire.as_slice(), &mut err, Default::default());
        let mut inner = [0; 4];
        stream.read_exact(&mut inner)?;
        assert_eq!(&inner, b"0000");
        stream.finish()?;
        assert_eq!(
            err,
            b"remote: first        \nremote: fatal: not supported by fori yet: nested        \nremote: last\n"
        );
        Ok(())
    }
}
