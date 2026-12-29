use super::parse::Patch;
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_odb::{BinaryPatch, ObjectStore};

fn bad() -> Error {
    Error::invalid("corrupt binary patch")
}
// Git base85.c:en85, in digit order.
pub(crate) const DIGITS: &[u8; 85] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";
const fn decoding() -> [u8; 256] {
    let mut table = [255; 256];
    let mut i = 0;
    while i < DIGITS.len() {
        table[DIGITS[i] as usize] = i as u8;
        i += 1;
    }
    table
}
const DECODE: [u8; 256] = decoding();
fn decode(line: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let (&prefix, text) = line.split_first().ok_or_else(bad)?;
    let mut n = usize::from(match prefix {
        b'A'..=b'Z' => prefix - b'A' + 1,
        b'a'..=b'z' => prefix - b'a' + 27,
        _ => return Err(bad()),
    });
    if text.len() != n.div_ceil(4) * 5 {
        return Err(bad());
    }
    for group in text.as_chunks::<5>().0 {
        let mut value = 0u32;
        for &c in group {
            let d = DECODE[usize::from(c)];
            if d >= 85 {
                return Err(bad());
            }
            value = value.checked_mul(85).and_then(|v| v.checked_add(u32::from(d))).ok_or_else(bad)?;
        }
        let take = n.min(4);
        out.extend_from_slice(value.to_be_bytes().get(..take).ok_or_else(bad)?);
        n -= take;
    }
    Ok(())
}
fn next<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = input.iter().position(|&b| b == b'\n').ok_or_else(bad)?;
    let (line, rest) = input.split_at(n);
    *input = rest.strip_prefix(b"\n").ok_or_else(bad)?;
    Ok(line)
}
fn block(input: &mut &[u8]) -> Result<BinaryPatch> {
    let header = next(input)?;
    let len = header.strip_prefix(b"literal ").or_else(|| header.strip_prefix(b"delta ")).ok_or_else(bad)?;
    if !len.iter().all(u8::is_ascii_digit) {
        return Err(bad());
    }
    let len = std::str::from_utf8(len).ok().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let mut compressed = Vec::new();
    loop {
        let s = next(input)?;
        if s.is_empty() {
            break;
        }
        decode(s, &mut compressed)?;
    }
    BinaryPatch::decode(&compressed, len, header.starts_with(b"delta "))
}
pub(super) struct Binary(Option<BinaryPatch>);
impl Binary {
    pub(super) fn parse(input: &mut &[u8], reverse: bool) -> Result<Self> {
        if next(input)? != b"GIT binary patch" {
            return Ok(Self(None));
        }
        let forward = block(input)?;
        let backward =
            if input.starts_with(b"literal ") || input.starts_with(b"delta ") { Some(block(input)?) } else { None };
        Ok(Self(if reverse { backward } else { Some(forward) }))
    }
    pub(super) fn apply<H: HashKind>(
        &self,
        store: Option<&ObjectStore<H>>,
        patch: &Patch<'_>,
        base: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let Some((before, after)) = patch.index else { return Ok(None) };
        let (Some(before), Some(after)) = (Id::<H>::from_hex(before), Id::<H>::from_hex(after)) else {
            return Ok(None);
        };
        if patch.old.is_some() && hash_object::<H>(ObjectKind::Blob, base)? != before {
            return Ok(None);
        }
        if after.is_null() {
            return Ok(patch.new.is_none().then(Vec::new));
        }
        let data = if let Some(body) = &self.0 {
            body.apply(base)?
        } else {
            let Some(store) = store else { return Ok(None) };
            let mut bytes = Vec::new();
            if !store.contains(&after)? || store.read(&after, &mut bytes)? != ObjectKind::Blob {
                return Ok(None);
            }
            bytes
        };
        Ok((hash_object::<H>(ObjectKind::Blob, &data)? == after).then_some(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn damaged_streams() {
        let fixture = b"GIT binary patch\nliteral 0\nHcmV?d00001\n\n";
        let mut seed = 877u32;
        for n in 0..3072 {
            let mut data = fixture.to_vec();
            for _ in 0..=n % 4 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if let Some(b) = data.get_mut(seed as usize % fixture.len()) {
                    *b = (seed >> 24) as u8;
                }
            }
            let _ = Binary::parse(&mut data.as_slice(), false);
        }
    }
}
