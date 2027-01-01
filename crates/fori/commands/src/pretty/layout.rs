use crate::revision::number;
use fori_core::{Error, Result};

#[derive(Default)]
pub(super) struct Wrap {
    pub(super) start: usize,
    pub(super) format: crate::shortlog::wrap::Wrap,
}

impl Wrap {
    pub(super) fn parse(spec: &[u8]) -> Result<Self> {
        let mut fields = spec.split(|&c| c == b',');
        let mut next = || match fields.next() {
            None | Some(b"") => Ok(0),
            Some(s) => {
                number(s).and_then(|n| if n <= 16_384 { Ok(n) } else { Err(Error::invalid("excessive wrap width")) })
            }
        };
        let format = crate::shortlog::wrap::Wrap { width: next()?, first: next()?, later: next()? };
        if fields.next().is_some() {
            return Err(Error::invalid("extra wrap argument"));
        }
        Ok(Self { start: 0, format })
    }

    pub(super) fn finish(self, out: &mut Vec<u8>) -> Result<()> {
        if self.format == Default::default() || self.start >= out.len() {
            return Ok(());
        }
        let data = out.split_off(self.start);
        self.format.write(out, &data).map_err(crate::output_error)
    }
}

enum Align {
    Left,
    Right,
    Centre,
    Steal,
}

// Git utf8.c:utf8_strnwidth and strbuf_utf8_replace count display cells,
// preserving zero-width marks, control bytes and colour sequences during cuts.
fn glyphs(mut text: &str) -> impl Iterator<Item = (&str, usize)> {
    std::iter::from_fn(move || {
        let c = text.chars().next()?;
        let (len, width) = if let Some(len) = crate::shortlog::wrap::colour_len(text.as_bytes()) {
            (len, 0)
        } else {
            (c.len_utf8(), if c.is_control() { 0 } else { crate::shortlog::wrap::cell(c) })
        };
        let (glyph, rest) = text.split_at(len);
        text = rest;
        Some((glyph, width))
    })
}

fn columns(bytes: &[u8]) -> usize {
    if bytes.iter().all(u8::is_ascii_graphic) {
        return bytes.len();
    }
    std::str::from_utf8(bytes).map_or(bytes.len(), |s| glyphs(s).map(|(_, width)| width).sum())
}
pub(super) struct Padding<'a> {
    align: Align,
    width: usize,
    cut: &'a [u8],
    /// For `|(n)`: `width` is a column, measured where the field begins.
    column: Option<usize>,
}

pub(super) fn arguments(s: &[u8]) -> Result<(&[u8], &[u8])> {
    let s = s.strip_prefix(b"(").ok_or_else(|| Error::invalid("expected opening parenthesis"))?;
    let mut parts = s.splitn(2, |&c| c == b')');
    Ok((parts.next().unwrap_or_default(), parts.next().ok_or_else(|| Error::invalid("unterminated format field"))?))
}

impl<'a> Padding<'a> {
    pub(super) fn parse(first: u8, tail: &'a [u8], margin: usize) -> Result<(Self, &'a [u8])> {
        let (align, rest) = if first == b'<' {
            (Align::Left, tail)
        } else if let Some(rest) = tail.strip_prefix(b"<") {
            (Align::Centre, rest)
        } else if let Some(rest) = tail.strip_prefix(b">") {
            (Align::Steal, rest)
        } else {
            (Align::Right, tail)
        };
        let (spec, next) = arguments(rest.strip_prefix(b"|").unwrap_or(rest))?;
        let mut fields = spec.split(|&c| c == b',');
        let value = fields.next().unwrap_or_default();
        let width = if rest.starts_with(b"|")
            && let Some(offset) = value.strip_prefix(b"-")
        {
            let terminal =
                std::env::var("COLUMNS").ok().and_then(|s| s.parse::<usize>().ok()).filter(|&n| n > 0).unwrap_or(80);
            terminal.saturating_sub(number(offset)?)
        } else {
            number(value)?
        };
        if width > 16_384 {
            return Err(Error::invalid("excessive pretty field width"));
        }
        let column = rest.starts_with(b"|").then_some(margin);
        let cut = fields.next().unwrap_or_default();
        if !matches!(cut, b"" | b"trunc" | b"mtrunc" | b"ltrunc") {
            return Err(Error::invalid("invalid truncation mode"));
        }
        Ok((Self { align, width, cut, column }, next))
    }

    pub(super) fn apply(&self, entry: usize, start: usize, out: &mut Vec<u8>) {
        let n = columns(out.get(start..).unwrap_or_default());
        let mut width = self.width;
        if let Some(margin) = self.column {
            let line = out.get(entry..start).unwrap_or_default().rsplit(|&c| c == b'\n').next().unwrap_or_default();
            width = width.saturating_sub(columns(line)).saturating_sub(margin);
        }
        let mut start = start;
        if matches!(self.align, Align::Steal) && n > width {
            // Git pretty.c:format_and_pad_commit looks through short SGR sequences.
            let mut from = start;
            let mut kept = start;
            while from.saturating_sub(entry) > 1 && width < n {
                let Some(prefix) = out.get(entry..from) else { return };
                if prefix.ends_with(b" ") {
                    width = width.saturating_add(1);
                    from -= 1;
                } else if prefix.ends_with(b"m")
                    && let Some(distance) = prefix.iter().rev().take(11).position(|&b| b == 0x1b)
                    && let Some(seq) = prefix.get(prefix.len().saturating_sub(distance + 1)..)
                    && crate::shortlog::wrap::colour_len(seq) == Some(seq.len())
                {
                    let escape = from.saturating_sub(seq.len());
                    kept = kept.saturating_sub(seq.len());
                    out.copy_within(escape..from, kept);
                    from = escape;
                } else {
                    break;
                }
            }
            out.drain(from..kept);
            start = from;
        }
        if n > width && !self.cut.is_empty() {
            let Some(field) = out.get(start..) else { return };
            let Ok(text) = std::str::from_utf8(field) else { return };
            let keep = width.saturating_sub(2);
            let left = match self.cut {
                b"ltrunc" => 0,
                b"mtrunc" => keep / 2,
                _ => keep,
            };
            let right = n.saturating_sub(keep.saturating_sub(left));
            let mut result = Vec::with_capacity(field.len());
            let mut column = 0usize;
            let mut replaced = false;
            for (glyph, size) in glyphs(text) {
                if size == 0 || !(left..right).contains(&column) {
                    result.extend_from_slice(glyph.as_bytes());
                } else if !replaced {
                    result.extend_from_slice(b"..");
                    replaced = true;
                }
                column = column.saturating_add(size);
            }
            out.truncate(start);
            out.extend_from_slice(&result);
        } else if n < width {
            let extra = width.saturating_sub(n);
            let before = match self.align {
                Align::Left => 0,
                Align::Right | Align::Steal => extra,
                Align::Centre => extra / 2,
            };
            out.extend(std::iter::repeat_n(b' ', extra));
            if before != 0
                && let Some(field) = out.get_mut(start..)
            {
                field.rotate_right(before);
            }
        }
    }
}

fn literal(mut input: &[u8], out: &mut Vec<u8>) {
    while let Some((&c, rest)) = input.split_first() {
        input = rest;
        if c == b'%'
            && let Some((hex, tail)) = rest.strip_prefix(b"x").and_then(|s| s.split_at_checked(2))
            && let Some(byte) = std::str::from_utf8(hex).ok().and_then(|s| u8::from_str_radix(s, 16).ok())
        {
            out.push(byte);
            input = tail;
        } else {
            out.push(c);
        }
    }
}

pub(super) fn decorations(mut refs: &[u8], options: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let mut prefix = b" (".as_slice();
    let mut suffix = b")".as_slice();
    let mut separator = b", ".as_slice();
    let mut pointer = b" -> ".as_slice();
    let mut tag = b"tag: ".as_slice();
    for pair in options.split(|&c| c == b',') {
        let mut fields = pair.splitn(2, |&c| c == b'=');
        let field = match fields.next() {
            Some(b"prefix") => &mut prefix,
            Some(b"suffix") => &mut suffix,
            Some(b"separator") => &mut separator,
            Some(b"pointer") => &mut pointer,
            Some(b"tag") => &mut tag,
            _ => {
                out.extend_from_slice(b"%(decorate:");
                literal(options, out);
                out.push(b')');
                return Ok(());
            }
        };
        *field = fields.next().ok_or_else(|| Error::invalid("missing decoration value"))?;
    }
    if refs.is_empty() {
        return Ok(());
    }
    literal(prefix, out);
    // Spaces are forbidden in reference names, so punctuation with a
    // space cannot collide with a substring of an actual name.
    while let Some((&c, rest)) = refs.split_first() {
        if let Some(tail) = refs.strip_prefix(b", ") {
            literal(separator, out);
            refs = tail;
        } else if let Some(tail) = refs.strip_prefix(b" -> ") {
            literal(pointer, out);
            refs = tail;
        } else if let Some(tail) = refs.strip_prefix(b"tag: ") {
            literal(tag, out);
            refs = tail;
        } else {
            out.push(c);
            refs = rest;
        }
    }
    literal(suffix, out);
    Ok(())
}

pub(crate) mod trailers;
