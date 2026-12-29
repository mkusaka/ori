//! Git sideband.c: allow SGR by default, not arbitrary terminal controls.
use std::io::{self, Write};

#[derive(Default)]
pub struct Diagnostics {
    pub keywords: Vec<(&'static [u8], Vec<u8>)>,
    pub controls: Controls,
}

#[derive(Default)]
pub enum Controls {
    #[default]
    Colour,
    Selected {
        colour: bool,
        cursor: bool,
        erase: bool,
    },
    All,
}

impl Controls {
    fn escape(&self, data: &[u8]) -> bool {
        let Some(rest) = data.strip_prefix(b"\x1b[") else { return false };
        let end = rest.iter().find(|b| !b.is_ascii_digit() && !matches!(b, b';' | b':'));
        match end {
            Some(b'm') => matches!(self, Self::Colour | Self::Selected { colour: true, .. }),
            Some(b'A'..=b'H' | b'f') => matches!(self, Self::Selected { cursor: true, .. }),
            Some(b'J' | b'K' | b'M' | b'P' | b'X') => matches!(self, Self::Selected { erase: true, .. }),
            _ => false,
        }
    }
}

impl Diagnostics {
    pub(super) fn render(&self, out: &mut impl Write, mut data: &[u8]) -> io::Result<()> {
        // Like Git, colour each fragment independently. The remote may
        // send the leading indentation in a separate packet.
        if !self.keywords.is_empty() {
            let text = data.trim_ascii_start();
            for (word, colour) in &self.keywords {
                if let Some((prefix, rest)) = text.split_at_checked(word.len())
                    && prefix.eq_ignore_ascii_case(word)
                    && !rest.first().is_some_and(u8::is_ascii_alphanumeric)
                {
                    let space = data.len() - text.len();
                    if let Some(indent) = data.get(..space) {
                        self.sanitized(out, indent)?;
                    }
                    out.write_all(colour)?;
                    out.write_all(prefix)?;
                    out.write_all(b"\x1b[m")?;
                    data = rest;
                    break;
                }
            }
        }
        self.sanitized(out, data)
    }

    fn sanitized(&self, out: &mut impl Write, mut data: &[u8]) -> io::Result<()> {
        if matches!(self.controls, Controls::All) {
            return out.write_all(data);
        }
        while let Some(i) = data.iter().position(|b| b.is_ascii_control() && *b != b'\t') {
            let Some((plain, tail)) = data.split_at_checked(i) else { break };
            out.write_all(plain)?;
            let Some((&control, rest)) = tail.split_first() else { return Ok(()) };
            if control == 0 {
                return Ok(());
            }
            if self.controls.escape(tail) {
                out.write_all(&[control])?;
            } else {
                out.write_all(&[b'^', control ^ 0x40])?;
            }
            data = rest;
        }
        out.write_all(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_keywords_and_controls() -> io::Result<()> {
        let d = Diagnostics { keywords: vec![(b"error", b"\x1b[31m".to_vec())], ..Default::default() };
        let mut out = Vec::new();
        d.render(&mut out, b"  ERROR: \x1b[1mmessage\x1b[m\x1b[2K\x07\x7f")?;
        assert_eq!(out, b"  \x1b[31mERROR\x1b[m: \x1b[1mmessage\x1b[m^[[2K^G^?");
        out.clear();
        d.render(&mut out, b"errors")?;
        assert_eq!(out, b"errors");
        Ok(())
    }
}
