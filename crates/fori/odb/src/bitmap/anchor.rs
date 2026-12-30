//! One candidate closure from an existing pack bitmap. This is a hint, not
//! evidence of connectivity: even a correctly checksummed row may be wrong.
use crate::PackIndex;
use fori_core::{HashKind, Id};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

fn read<const N: usize>(input: &mut impl Read) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

// Apply a single EWAH row (absolute or XOR) without allocating according to
// its declared size. Git may pad the bit count to a full word.
fn apply(input: &mut impl Read, words: &mut [u64]) -> Option<()> {
    let bits = u32::from_be_bytes(read(input)?) as usize;
    let mut left = u32::from_be_bytes(read(input)?) as usize;
    let mut dest = words.get_mut(..bits.div_ceil(64))?;
    let total = left;
    let mut last = None;
    while left != 0 {
        last = Some(total - left);
        let header = u64::from_be_bytes(read(input)?);
        let run = ((header >> 1) & 0xffff_ffff) as usize;
        let literals = (header >> 33) as usize;
        left = left.checked_sub(1 + literals)?;
        let (fill, rest) = dest.split_at_mut_checked(run)?;
        if header & 1 != 0 {
            for word in fill {
                *word = !*word;
            }
        }
        let (data, rest) = rest.split_at_mut_checked(literals)?;
        for word in data {
            *word ^= u64::from_be_bytes(read(input)?);
        }
        dest = rest;
    }
    (dest.is_empty() && last? == u32::from_be_bytes(read(input)?) as usize).then_some(())
}

fn decode(input: &mut (impl Read + Seek), count: usize, selected: usize) -> Option<(usize, Vec<u64>)> {
    // Older rows come first. Aim inside the older half so a common linear
    // history can use the anchor across multiple later propagation batches.
    let target = selected / 4;
    let mut rows = Vec::new();
    for i in 0..4 + target {
        if i >= 4 {
            let header = read::<6>(input)?;
            rows.push((input.stream_position().ok()?, header[4]));
        }
        let [_, _, _, _, a, b, c, d] = read(input)?;
        let n = u32::from_be_bytes([a, b, c, d]);
        input.seek(SeekFrom::Current(i64::from(n) * 8 + 4)).ok()?;
    }
    let [a, b, c, d, mut xor, _] = read(input)?;
    let commit = u32::from_be_bytes([a, b, c, d]) as usize;
    if commit >= count {
        return None;
    }
    let mut words = vec![0; count.div_ceil(64)];
    let mut row = target;
    // Walk backwards through the XOR chain. XOR is associative, so no
    // predecessor cache is required. Bound work even on malicious runs.
    for _ in 0..128 {
        apply(input, &mut words)?;
        if xor == 0 {
            return Some((commit, words));
        }
        row = row.checked_sub(usize::from(xor))?;
        let &(at, base) = rows.get(row)?;
        input.seek(SeekFrom::Start(at)).ok()?;
        xor = base;
    }
    None
}

impl<H: HashKind> PackIndex<H> {
    /// Map one old closure from physical pack order into caller positions.
    /// The caller must check file identities and independently prove this
    /// candidate against the new object DAG before using any of its bits.
    pub fn bitmap_anchor(
        &self,
        path: &Path,
        mut position: impl FnMut(Id<H>) -> Option<usize>,
        count: usize,
    ) -> Option<(usize, Vec<u8>)> {
        let (file, _) = crate::table::open_sidecar(path).ok()?;
        let mut input = BufReader::new(file);
        let header = read::<12>(&mut input)?;
        if !header.starts_with(b"BITM\0\x01") || header[6] != 0 || header[7] & !0x14 != 1 {
            return None;
        }
        let selected = u32::from_be_bytes(header[8..].try_into().ok()?) as usize;
        if selected < 128 || selected > self.count() || selected > 1_000_000 {
            return None;
        }
        let mut checksum = H::Bytes::default();
        input.read_exact(checksum.as_mut()).ok()?;
        if checksum.as_ref() != self.checksum().as_bytes() {
            return None;
        }
        super::verify_checksum::<H>(path).ok()?;
        let (commit, words) = decode(&mut input, self.count(), selected)?;
        let root = position(self.id(commit).ok()?)?;
        let reverse = self.reverse().ok()?;
        let mut members = vec![0; count];
        for (i, mut word) in words.into_iter().enumerate() {
            while word != 0 {
                let pos = i * 64 + word.trailing_zeros() as usize;
                let &(_, row) = reverse.get(pos)?;
                let mapped = position(self.id(row).ok()?)?;
                *members.get_mut(mapped)? = 1;
                word &= word - 1;
            }
        }
        Some((root, members))
    }
}

#[cfg(test)]
mod tests {
    use super::{apply, decode};
    use fori_core::{Id, ObjectKind, Sha1};
    use std::io::Cursor;

    #[test]
    fn xor_chain_and_truncation() -> fori_core::Result<()> {
        let rows = (0..128).collect::<Vec<_>>();
        let bytes =
            crate::encode_bitmap(Id::<Sha1>::null(), &[ObjectKind::Commit; 130], &rows, true, None, |_, masks| {
                for slot in masks.iter_mut().step_by(2) {
                    *slot = u64::MAX;
                }
                Ok(())
            })?;
        let body = &bytes[32..];
        let mut input = Cursor::new(body);
        let expected = 0x5555_5555_5555_5555;
        assert_eq!(decode(&mut input, 130, 128), Some((32, vec![expected, expected, 1])));
        for stop in [0, 1, 4, 8, 100, 400, 800] {
            assert!(decode(&mut Cursor::new(&body[..stop]), 130, 128).is_none());
        }
        Ok(())
    }

    #[test]
    fn reject_oversized_run_and_literals() {
        for header in [6u64, 3 << 33, u64::MAX] {
            let mut input = [128u32.to_be_bytes(), 1u32.to_be_bytes()].concat();
            input.extend_from_slice(&header.to_be_bytes());
            input.extend_from_slice(&[0; 4]);
            assert!(apply(&mut input.as_slice(), &mut [0; 2]).is_none());
        }
    }
}
