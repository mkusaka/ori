use super::width::{DOUBLE_WIDTH, ZERO_WIDTH};
use fori_core::{Error, Result};
use std::io::{self, Write};

pub(super) struct Wrap {
    width: usize,
    first: usize,
    later: usize,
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

    pub(super) fn write(&self, out: &mut impl Write, text: &[u8]) -> io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        // Git retries the entire subject in byte mode on invalid UTF-8.
        let utf8 = std::str::from_utf8(text).is_ok();
        let mut column = self.first;
        write!(out, "{:width$}", "", width = self.first)?;
        let mut gap = None;
        for piece in text.split_inclusive(u8::is_ascii_whitespace) {
            let (word, space) = match piece.split_last() {
                Some((&last, word)) if last.is_ascii_whitespace() => (word, Some(last)),
                _ => (piece, None),
            };
            let size = columns(word, utf8);
            if let Some(separator) = gap {
                let after = if separator == b'\t' { column | 7 } else { column }.saturating_add(1);
                if self.width != 0 && after.saturating_add(size) > self.width {
                    write!(out, "\n{:width$}", "", width = self.later)?;
                    column = self.later;
                } else {
                    out.write_all(&[separator])?;
                    column = after;
                }
            }
            out.write_all(word)?;
            column = column.saturating_add(size);
            gap = space;
        }
        Ok(())
    }
}

pub(crate) fn columns(word: &[u8], utf8: bool) -> usize {
    if (!utf8 || word.is_ascii()) && !word.contains(&0x1b) {
        return word.len();
    }
    let mut width = 0usize;
    for (pos, part) in word.split(|&b| b == 0x1b).enumerate() {
        let text = if pos != 0
            && let Some(tail) = part.strip_prefix(b"[")
            && let Some(end) = tail.iter().position(|b| !b.is_ascii_digit() && *b != b';')
            && let Some(after) = tail.get(end..).and_then(|s| s.strip_prefix(b"m"))
        {
            after
        } else {
            part
        };
        width += if !utf8 || text.is_ascii() {
            text.len()
        } else {
            std::str::from_utf8(text).map_or(text.len(), |s| s.chars().map(cell).sum())
        };
    }
    width
}

fn cell(c: char) -> usize {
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
