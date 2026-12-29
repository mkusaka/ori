use crate::revision::number;
use fori_core::{Error, Result};

pub(super) struct Wrap {
    pub(super) start: usize,
    width: usize,
    first: usize,
    later: usize,
}

impl Wrap {
    pub(super) fn parse(start: usize, spec: &[u8]) -> Result<Self> {
        let mut fields = spec.split(|&c| c == b',');
        let mut next = || match fields.next() {
            None | Some(b"") => Ok(0),
            Some(s) => {
                number(s).and_then(|n| if n <= 16_384 { Ok(n) } else { Err(Error::invalid("excessive wrap width")) })
            }
        };
        Ok(Self { start, width: next()?, first: next()?, later: next()? })
    }

    pub(super) fn finish(self, out: &mut Vec<u8>) {
        if self.width == 0 && self.first == 0 && self.later == 0 {
            return;
        }
        let data = out.split_off(self.start.min(out.len()));
        let mut column = 0usize;
        let mut indent = self.first;
        let mut lines = data.split_inclusive(|&c| c == b'\n').peekable();
        while let Some(line) = lines.next() {
            let text = line.strip_suffix(b"\n").unwrap_or(line);
            if self.width == 0 {
                out.extend(std::iter::repeat_n(b' ', indent));
                out.extend_from_slice(line);
                indent = self.later;
                continue;
            }
            for word in text.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty()) {
                let len = std::str::from_utf8(word).map_or(word.len(), |s| s.chars().count());
                if column != 0 && column.saturating_add(len).saturating_add(1) > self.width {
                    out.push(b'\n');
                    column = 0;
                }
                if column == 0 {
                    out.extend(std::iter::repeat_n(b' ', indent));
                    column = indent;
                    indent = self.later;
                } else {
                    out.push(b' ');
                    column = column.saturating_add(1);
                }
                out.extend_from_slice(word);
                column = column.saturating_add(len);
            }
            if line.ends_with(b"\n")
                && (text.is_empty() || lines.peek().is_none_or(|s| s.first().is_some_and(u8::is_ascii_whitespace)))
            {
                out.push(b'\n');
                column = 0;
            }
        }
    }
}

enum Align {
    Left,
    Right,
    Centre,
    Steal,
}

fn columns(bytes: &[u8]) -> usize {
    std::str::from_utf8(bytes).map_or(bytes.len(), |s| s.chars().filter(|c| !c.is_control()).count())
}
pub(super) struct Padding<'a> {
    align: Align,
    width: usize,
    cut: &'a [u8],
}

pub(super) fn arguments(s: &[u8]) -> Result<(&[u8], &[u8])> {
    let s = s.strip_prefix(b"(").ok_or_else(|| Error::invalid("expected opening parenthesis"))?;
    let mut parts = s.splitn(2, |&c| c == b')');
    Ok((parts.next().unwrap_or_default(), parts.next().ok_or_else(|| Error::invalid("unterminated format field"))?))
}

impl<'a> Padding<'a> {
    pub(super) fn parse(first: u8, tail: &'a [u8], out: &[u8]) -> Result<(Self, &'a [u8])> {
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
        let mut width = if rest.starts_with(b"|")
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
        if rest.starts_with(b"|") {
            let line = out.rsplit(|&c| c == b'\n').next().unwrap_or_default();
            width = width.saturating_sub(columns(line));
        }
        let cut = fields.next().unwrap_or_default();
        if !matches!(cut, b"" | b"trunc" | b"mtrunc" | b"ltrunc") {
            return Err(Error::invalid("invalid truncation mode"));
        }
        Ok((Self { align, width, cut }, next))
    }

    pub(super) fn apply(&self, start: usize, out: &mut Vec<u8>) {
        let n = columns(out.get(start..).unwrap_or_default());
        let mut width = self.width;
        let mut start = start;
        if matches!(self.align, Align::Steal) && n > width {
            let spaces = out
                .get(..start)
                .unwrap_or_default()
                .iter()
                .rev()
                .take(n.saturating_sub(width))
                .take_while(|&&b| b == b' ')
                .count();
            let from = start.saturating_sub(spaces);
            out.drain(from..start);
            start = from;
            width = width.saturating_add(spaces);
        }
        if n > width && width >= 2 && !self.cut.is_empty() {
            let text = std::str::from_utf8(out.get(start..).unwrap_or_default()).ok();
            let keep = width.saturating_sub(2);
            let left = match self.cut {
                b"ltrunc" => 0,
                b"mtrunc" => keep / 2,
                _ => keep,
            };
            let right = n.saturating_sub(keep.saturating_sub(left));
            let at = |i| {
                text.map_or(i, |s| s.char_indices().filter(|(_, c)| !c.is_control()).nth(i).map_or(s.len(), |p| p.0))
            };
            let range = start.saturating_add(at(left))..start.saturating_add(at(right));
            out.splice(range, *b"..");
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
            _ => return Err(Error::invalid("unknown decoration field")),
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

pub(super) fn trailers(msg: &[u8], options: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let mut only_value = false;
    let mut only_key = false;
    let mut key = None;
    let mut separator = None;
    for arg in options.split(|&b| b == b',') {
        match arg {
            b"" | b"only" => (),
            b"valueonly" => only_value = true,
            b"keyonly" => only_key = true,
            _ if arg.starts_with(b"key=") => key = arg.strip_prefix(b"key="),
            _ if arg.starts_with(b"separator=") => separator = arg.strip_prefix(b"separator="),
            _ => return Err(Error::invalid("invalid trailer option")),
        }
    }
    let msg = msg.trim_ascii_end();
    let Some(at) = msg.windows(2).rposition(|w| w == b"\n\n") else { return Ok(()) };
    let block = msg.get(at.saturating_add(2)..).unwrap_or_default();
    let start = out.len();
    for line in block.split(|&c| c == b'\n') {
        let Some(colon) = line.iter().position(|&c| c == b':') else { continue };
        let (name, value) = line.split_at(colon);
        if name.is_empty()
            || !name.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
            || key.is_some_and(|k| !name.eq_ignore_ascii_case(k.strip_suffix(b":").unwrap_or(k)))
        {
            continue;
        }
        if out.len() != start
            && let Some(sep) = separator
        {
            literal(sep, out);
        }
        if !only_value {
            out.extend_from_slice(name);
        }
        if !only_key {
            if !only_value {
                out.extend_from_slice(b": ");
            }
            out.extend_from_slice(value.strip_prefix(b":").unwrap_or(value).trim_ascii());
        }
        if separator.is_none() {
            out.push(b'\n');
        }
    }
    Ok(())
}
