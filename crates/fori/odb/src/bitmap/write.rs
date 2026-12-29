//! BITM v1. Type bits and reachability bits use pack order, whereas the
//! commit number in front of each bitmap uses lexicographic object order.
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};

fn invalid() -> Error {
    Error::invalid("invalid bitmap layout")
}
fn put(out: &mut Vec<u8>, n: usize) -> Result<()> {
    out.extend_from_slice(&u32::try_from(n).map_err(|_| invalid())?.to_be_bytes());
    Ok(())
}

fn ewah(out: &mut Vec<u8>, count: usize, words: &[u64]) -> Result<()> {
    put(out, count)?;
    let size = out.len();
    put(out, 0)?;
    let start = out.len();
    let mut last = 0;
    if words.is_empty() {
        out.extend_from_slice(&0u64.to_be_bytes());
    }
    let mut rest = words;
    while let Some(&word) = rest.first() {
        last = (out.len() - start) / 8;
        let fill = word == u64::MAX;
        let run = if fill || word == 0 { rest.iter().take_while(|&&value| value == word).count() } else { 0 };
        rest = rest.get(run..).ok_or_else(invalid)?;
        let literal = rest.iter().take_while(|&&v| v != 0 && v != u64::MAX).count();
        let header = u64::from(fill) | ((run as u64) << 1) | ((literal as u64) << 33);
        out.extend_from_slice(&header.to_be_bytes());
        let (values, tail) = rest.split_at(literal);
        for value in values {
            out.extend_from_slice(&value.to_be_bytes());
        }
        rest = tail;
    }
    let len = u32::try_from((out.len() - start) / 8).map_err(|_| invalid())?;
    out.get_mut(size..start).ok_or_else(invalid)?.copy_from_slice(&len.to_be_bytes());
    put(out, last)
}

/// The caller has traversed the full stored graph. Bit i of each mask
/// identifies membership in the closure of `commits[i]` (up to 64 tips).
pub fn encode_bitmap<H: HashKind>(
    checksum: Id<H>,
    kinds: &[ObjectKind],
    masks: &[u64],
    commits: &[u32],
) -> Result<Vec<u8>> {
    if kinds.len() != masks.len() || commits.len() > 64 || u32::try_from(kinds.len()).is_err() {
        return Err(invalid());
    }
    let mut out = b"BITM\0\x01\0\x01".to_vec();
    put(&mut out, commits.len())?;
    out.extend_from_slice(checksum.as_bytes());
    let mut words = Vec::with_capacity(kinds.len().div_ceil(64));
    for kind in [ObjectKind::Commit, ObjectKind::Tree, ObjectKind::Blob, ObjectKind::Tag] {
        words.clear();
        for block in kinds.chunks(64) {
            words.push(block.iter().rev().fold(0u64, |bits, &k| bits << 1 | u64::from(k == kind)));
        }
        ewah(&mut out, kinds.len(), &words)?;
    }
    for (i, &row) in commits.iter().enumerate() {
        if row as usize >= kinds.len() {
            return Err(invalid());
        }
        out.extend_from_slice(&row.to_be_bytes());
        out.extend_from_slice(&[0, 1]);
        words.clear();
        for block in masks.chunks(64) {
            words.push(block.iter().rev().fold(0u64, |bits, &mask| bits << 1 | ((mask >> i) & 1)));
        }
        ewah(&mut out, kinds.len(), &words)?;
    }
    let mut digest = H::File::default();
    digest.update(&out);
    out.extend_from_slice(digest.finish().as_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn mixed_runs() -> fori_core::Result<()> {
        let mut out = Vec::new();
        super::ewah(&mut out, 384, &[0, 0, 23, 45, u64::MAX, 0])?;
        let mut expected = 384u32.to_be_bytes().to_vec();
        expected.extend_from_slice(&5u32.to_be_bytes());
        for word in [(2u64 << 33) | 4, 23, 45, 3, 2] {
            expected.extend_from_slice(&word.to_be_bytes());
        }
        expected.extend_from_slice(&4u32.to_be_bytes());
        assert_eq!(out, expected);
        Ok(())
    }
}
