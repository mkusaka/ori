//! Git list-objects-filter-options.c: split before decoding, once per combine level.
use fori_core::{Error, Result};
use std::borrow::Cow;

fn reserved(byte: u8) -> bool {
    byte <= b' ' || b"~`!@#$^&*()[]{}\\;'\",<>?".contains(&byte)
}

pub fn encode_filter_part(spec: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::new();
    for &b in spec {
        if reserved(b) || matches!(b, b'%' | b'+') || !b.is_ascii() {
            let _ = write!(encoded, "%{b:02x}");
        } else {
            encoded.push(char::from(b));
        }
    }
    encoded
}

fn decode(mut part: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(part.len());
    while let Some((&b, tail)) = part.split_first() {
        part = tail;
        if reserved(b) {
            return Err(Error::invalid(format!("must escape char in sub-filter-spec: '{}'", char::from(b))));
        }
        if b != b'%' {
            bytes.push(b);
            continue;
        }
        let Some((hex, tail)) = part.split_first_chunk::<2>() else {
            return Err(Error::invalid("invalid filter escape"));
        };
        let value = std::str::from_utf8(hex)
            .ok()
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .filter(|&n| n != 0)
            .ok_or_else(|| Error::invalid("invalid filter escape"))?;
        bytes.push(value);
        part = tail;
    }
    Ok(bytes)
}

// Local specifications can be much longer than a packet argument. Keep only
// the active path, not a list of every decoded predicate in a bundle header.
pub(super) fn specs(raw: &[u8], skip_empty: bool) -> impl Iterator<Item = Result<Cow<'_, [u8]>>> {
    let mut stack = Vec::<(Cow<'_, [u8]>, usize)>::new();
    let mut first = Some(Cow::Borrowed(raw));
    std::iter::from_fn(move || {
        loop {
            let spec = if let Some(spec) = first.take() {
                spec
            } else {
                let (parent, start) = stack.last_mut()?;
                let Some(rest) = parent.get(*start..) else {
                    stack.pop();
                    continue;
                };
                let end = rest.iter().position(|&b| b == b'+').unwrap_or(rest.len());
                *start += end + 1;
                if end == 0 && skip_empty {
                    continue;
                }
                match decode(&rest[..end]) {
                    Ok(bytes) => Cow::Owned(bytes),
                    Err(e) => return Some(Err(e)),
                }
            };
            if !spec.starts_with(b"combine:") {
                return Some(Ok(spec));
            }
            if stack.len() >= 32 {
                return Some(Err(Error::unsupported("filter nesting exceeds 32 levels")));
            }
            if spec.len() == b"combine:".len() {
                return Some(Err(Error::invalid("expected something after combine:")));
            }
            stack.push((spec, b"combine:".len()));
        }
    })
}

/// Local revision walks ignore empty separators, unlike strict bundle and wire validation.
pub fn each_filter(spec: &[u8], mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    for part in specs(spec, true) {
        visit(&part?)?;
    }
    Ok(())
}
