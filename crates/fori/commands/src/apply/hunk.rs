use fori_core::{Error, Result};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Common,
    Remove,
    Add,
}
#[derive(Clone, Copy)]
pub(super) struct Line<'a> {
    pub kind: Kind,
    pub bytes: &'a [u8],
}
pub(super) struct Hunk<'a> {
    pub raw: &'a [u8],
    pub old: usize,
    pub new: usize,
    pub leading: usize,
    pub trailing: usize,
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<Line<'a>>,
}
fn corrupt() -> Error {
    Error::invalid("corrupt patch")
}
fn number(s: &[u8]) -> Result<usize> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return Err(corrupt());
    }
    std::str::from_utf8(s).ok().and_then(|s| s.parse::<u32>().ok()).map(|n| n as usize).ok_or_else(corrupt)
}
fn range(s: &[u8]) -> Result<(usize, usize)> {
    let mut parts = s.splitn(2, |&c| c == b',');
    Ok((number(parts.next().ok_or_else(corrupt)?)?, parts.next().map(number).transpose()?.unwrap_or(1)))
}
fn next(input: &[u8]) -> Result<(&[u8], &[u8])> {
    let n = input.iter().position(|&c| c == b'\n').ok_or_else(corrupt)?;
    input.split_at_checked(n + 1).ok_or_else(corrupt)
}

// Counts validate the consumed lines, but never control allocation or a
// loop without input. Keep the original slice for byte-exact .rej files.
pub(super) fn parse<'a>(input: &mut &'a [u8], reverse: bool, recount: bool) -> Result<Hunk<'a>> {
    let original = *input;
    let (header, mut rest) = next(original)?;
    let mut parts = header.strip_prefix(b"@@ -").ok_or_else(corrupt)?.splitn(3, |&b| b == b' ');
    let (old, old_count) = range(parts.next().ok_or_else(corrupt)?)?;
    let (new, new_count) = range(parts.next().and_then(|s| s.strip_prefix(b"+")).ok_or_else(corrupt)?)?;
    if !parts.next().is_some_and(|s| s.starts_with(b"@@")) {
        return Err(corrupt());
    }
    let mut lines = Vec::new();
    let (mut before, mut after) = (0, 0);
    while !rest.is_empty() && (recount || (before, after) != (old_count, new_count)) {
        if recount && (rest.starts_with(b"-- \n") || !matches!(rest.first(), Some(b' ' | b'\n' | b'-' | b'+'))) {
            break;
        }
        // Retain the offending line for the caller's source:line diagnostic.
        *input = rest;
        let (line, tail) = next(rest)?;
        let (&prefix, mut bytes) = line.split_first().ok_or_else(corrupt)?;
        rest = tail;
        let kind = match prefix {
            b'-' => {
                before += 1;
                if reverse { Kind::Add } else { Kind::Remove }
            }
            b'+' => {
                after += 1;
                if reverse { Kind::Remove } else { Kind::Add }
            }
            b' ' | b'\n' => {
                before += 1;
                after += 1;
                if prefix == b'\n' {
                    bytes = line;
                }
                Kind::Common
            }
            _ => return Err(corrupt()),
        };
        if !recount && (before > old_count || after > new_count) {
            return Err(corrupt());
        }
        if rest.starts_with(b"\\ ") {
            let (marker, tail) = next(rest)?;
            if marker.len() < 12 {
                return Err(corrupt());
            }
            bytes = bytes.strip_suffix(b"\n").ok_or_else(corrupt)?;
            rest = tail;
        }
        lines.push(Line { kind, bytes });
    }
    let added = lines.iter().filter(|line| line.kind == Kind::Add).count();
    let removed = lines.iter().filter(|line| line.kind == Kind::Remove).count();
    if !recount && ((before, after) != (old_count, new_count) || added == 0 && removed == 0) {
        return Err(corrupt());
    }
    let leading = lines.iter().take_while(|line| line.kind == Kind::Common).count();
    let trailing = lines.iter().rev().take_while(|line| line.kind == Kind::Common).count();
    let (old, new) = if reverse { (new, old) } else { (old, new) };
    let raw = original.get(..original.len().saturating_sub(rest.len())).ok_or_else(corrupt)?;
    *input = rest;
    Ok(Hunk { raw, old, new, leading, trailing, added, removed, lines })
}
