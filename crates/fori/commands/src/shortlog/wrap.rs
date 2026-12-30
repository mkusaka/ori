use super::width::{DOUBLE_WIDTH, ZERO_WIDTH};
use fori_core::{Error, Result};
use std::io::{self, Write};

#[derive(Default, PartialEq)]
pub(crate) struct Wrap {
    pub width: usize,
    pub first: usize,
    pub later: usize,
}

impl Wrap {
    pub(super) fn parse(spec: &[u8]) -> Result<Self> {
        let mut fields = spec.split(|&b| b == b',');
        let mut field = |default| match fields.next() {
            Some(b"") | None => Ok(default),
            Some(value) => crate::revision::number(value),
        };
        let (width, first, later) = (field(76)?, field(6)?, field(9)?);
        if fields.next().is_some() || (width != 0 && first.max(later) >= width) || first.max(later) > 16384 {
            return Err(Error::unsupported("shortlog wrap dimensions"));
        }
        Ok(Self { width, first, later })
    }

    // Git utf8.c:strbuf_add_wrapped_text. Only the separator at a break is discarded.
    pub(crate) fn write(&self, out: &mut impl Write, text: &[u8]) -> io::Result<()> {
        self.write_after(out, text, 0)
    }

    // A mail header prefix already occupies columns, but is not part of the text to wrap.
    pub(crate) fn write_after(&self, out: &mut impl Write, text: &[u8], mut prefix: usize) -> io::Result<()> {
        let mut rest = text.split(|&b| b == 0).next().unwrap_or_default();
        let mut indent = self.first;
        if self.width == 0 {
            for line in rest.split_inclusive(|&b| b == b'\n') {
                write!(out, "{:width$}", "", width = indent)?;
                out.write_all(line)?;
                indent = self.later;
            }
            return Ok(());
        }
        // Invalid UTF-8 switches the entire input to byte widths.
        let utf8 = std::str::from_utf8(rest).is_ok();
        let mut column = 0usize;
        let mut gap = None;
        let space = |&b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
        while !rest.is_empty() || gap.is_some() {
            let end = rest.iter().position(space).unwrap_or(rest.len());
            let (word, tail) = rest.split_at(end);
            let size = columns(word, utf8);
            if let Some(separator) = gap {
                let after = if separator == b'\t' { column | 7 } else { column }.saturating_add(1);
                if after.saturating_add(size) > self.width {
                    out.write_all(b"\n")?;
                    if rest.is_empty() {
                        break;
                    }
                    gap = None;
                } else {
                    if separator != b'\n' {
                        out.write_all(&[separator])?;
                    }
                    column = after;
                }
            }
            if gap.is_none() {
                if prefix != 0 && prefix.saturating_add(size) > self.width {
                    out.write_all(b"\n")?;
                    indent = self.later;
                    prefix = 0;
                }
                write!(out, "{:width$}", "", width = indent)?;
                column = indent + prefix;
                prefix = 0;
                indent = self.later;
            }
            out.write_all(word)?;
            column = column.saturating_add(size);
            let Some((&separator, next)) = tail.split_first() else { break };
            rest = next;
            gap = Some(separator);
            if separator == b'\n' {
                if rest.first().is_some_and(u8::is_ascii_alphanumeric) {
                    // A folded newline contributes a space even if the next word wraps.
                    out.write_all(b" ")?;
                } else {
                    out.write_all(if rest.starts_with(b"\n") { b"\n\n" } else { b"\n" })?;
                    if let Some((c, next)) = rest.split_first()
                        && space(c)
                    {
                        rest = next;
                    }
                    gap = None;
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn colour_len(bytes: &[u8]) -> Option<usize> {
    let tail = bytes.strip_prefix(b"\x1b[")?;
    let end = tail.iter().position(|b| !b.is_ascii_digit() && *b != b';')?;
    (tail.get(end) == Some(&b'm')).then(|| end.saturating_add(3))
}

pub(crate) fn columns(word: &[u8], utf8: bool) -> usize {
    if (!utf8 || word.is_ascii()) && !word.contains(&0x1b) {
        return word.len();
    }
    let mut width = 0usize;
    let mut rest = word;
    while !rest.is_empty() {
        let (text, tail) = rest.split_at(memchr::memchr(0x1b, rest).unwrap_or(rest.len()));
        rest = tail.get(colour_len(tail).unwrap_or(1)..).unwrap_or_default();
        width += if !utf8 || text.is_ascii() {
            text.len()
        } else {
            std::str::from_utf8(text).map_or(text.len(), |s| s.chars().map(cell).sum())
        };
    }
    width
}

pub(crate) fn cell(c: char) -> usize {
    let inside = |bounds: &[u32]| bounds.partition_point(|&n| n <= u32::from(c)) % 2 == 1;
    if c.is_ascii() {
        1
    } else if inside(ZERO_WIDTH) {
        0
    } else if inside(DOUBLE_WIDTH) {
        2
    } else {
        1
    }
}
