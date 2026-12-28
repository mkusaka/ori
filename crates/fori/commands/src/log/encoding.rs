use fori_core::{Error, Result};
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Encoding {
    Utf8,
    Latin1,
    Original,
}
impl Encoding {
    pub(super) fn parse(value: &[u8]) -> Result<Self> {
        if value.eq_ignore_ascii_case(b"utf-8") || value.eq_ignore_ascii_case(b"utf8") {
            Ok(Self::Utf8)
        } else if value.eq_ignore_ascii_case(b"iso-8859-1")
            || value.eq_ignore_ascii_case(b"latin1")
            || value.eq_ignore_ascii_case(b"iso8859-1")
        {
            Ok(Self::Latin1)
        } else if value.eq_ignore_ascii_case(b"none") {
            Ok(Self::Original)
        } else {
            Err(Error::unsupported("log encoding"))
        }
    }
    pub(super) fn convert<'a>(self, source: Option<&[u8]>, raw: &'a [u8], buf: &'a mut Vec<u8>) -> Result<&'a [u8]> {
        if self == Self::Original {
            return Ok(raw);
        }
        let from = Self::parse(source.unwrap_or(b"UTF-8"))?;
        if self == from && (source.is_none() || self != Self::Utf8) {
            return Ok(raw);
        }
        buf.clear();
        let mut header = true;
        for line in raw.split_inclusive(|&b| b == b'\n') {
            if header && line.starts_with(b"encoding ") {
                continue;
            }
            if line == b"\n" {
                header = false;
            }
            if from == self || line.is_ascii() {
                buf.extend_from_slice(line);
            } else if self == Self::Utf8 {
                for &b in line {
                    buf.extend_from_slice(char::from(b).encode_utf8(&mut [0; 4]).as_bytes());
                }
            } else {
                let Ok(text) = std::str::from_utf8(line) else { return Ok(raw) };
                for c in text.chars() {
                    let Ok(b) = u8::try_from(c) else { return Ok(raw) };
                    buf.push(b);
                }
            }
        }
        Ok(buf)
    }
}
