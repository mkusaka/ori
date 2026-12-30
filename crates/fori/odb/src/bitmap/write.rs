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

// Git sets type bits one by one, but converts reachability from whole
// words. An empty type has no words; an empty closure has one zero word.
fn type_row(out: &mut Vec<u8>, words: &[u64]) -> Result<()> {
    let Some(i) = words.iter().rposition(|&word| word != 0) else { return ewah(out, 0, &[]) };
    let used = words.get(..=i).ok_or_else(invalid)?;
    let high = 64 - used.last().ok_or_else(invalid)?.leading_zeros() as usize;
    ewah(out, i * 64 + high, used)
}

fn word_bits(words: &[u64]) -> usize {
    words.iter().rposition(|&word| word != 0).map_or(1, |i| i + 1) * 64
}

fn closure(out: &mut Vec<u8>, bits: usize, words: &[u64]) -> Result<()> {
    ewah(out, bits, words.get(..bits.div_ceil(64)).ok_or_else(invalid)?)
}

fn write_groups(
    out: &mut Vec<u8>,
    compact: bool,
    kinds: &[ObjectKind],
    groups: &[Vec<u32>],
    masks: &mut [u64],
    propagate: &mut impl FnMut(&[u32], &mut [u64]) -> Result<()>,
) -> Result<()> {
    let start = out.len();
    let mut entries = std::collections::BTreeMap::<u32, Vec<u64>>::new();
    let mut offsets = Vec::new();
    // Type rows describe just the suffix; both group bitmaps and the
    // reverse lookup table use physical positions across the entire chain.
    let total = masks.len();
    let base = total.checked_sub(kinds.len()).ok_or_else(invalid)?;
    let mut words = vec![0u64; total.div_ceil(64)];
    for batch in groups.chunks(64) {
        masks.fill(0);
        for (i, group) in batch.iter().enumerate() {
            for &pos in group {
                let local = (pos as usize).checked_sub(base).ok_or_else(invalid)?;
                if kinds.get(local) != Some(&ObjectKind::Commit) {
                    return Err(invalid());
                }
                *masks.get_mut(pos as usize).ok_or_else(invalid)? |= 1 << i;
            }
        }
        propagate(&[], masks)?;
        for (i, group) in batch.iter().enumerate() {
            let at = out.len() as u64;
            offsets.push(at);
            words.fill(0);
            for &pos in group {
                entries.entry(pos).or_default().push(at);
                *words.get_mut(pos as usize / 64).ok_or_else(invalid)? |= 1 << (pos % 64);
            }
            closure(out, if compact { word_bits(&words) } else { total }, &words)?;
            for (word, block) in words.iter_mut().zip(masks.chunks(64)) {
                *word = block.iter().rev().fold(0u64, |bits, &mask| bits << 1 | ((mask >> i) & 1));
            }
            closure(out, if compact { word_bits(&words) } else { total }, &words)?;
        }
    }
    let table = out.len();
    let mut extended = table as u64 + 12 * entries.len() as u64;
    for (pos, rows) in &entries {
        out.extend_from_slice(&pos.to_be_bytes());
        let at = if let [row] = rows.as_slice() {
            *row
        } else {
            let at = extended | (1 << 63);
            extended += 4 + 8 * rows.len() as u64;
            at
        };
        out.extend_from_slice(&at.to_be_bytes());
    }
    for rows in entries.values().filter(|rows| rows.len() > 1) {
        put(out, rows.len())?;
        for at in rows {
            out.extend_from_slice(&at.to_be_bytes());
        }
    }
    for at in offsets {
        out.extend_from_slice(&at.to_be_bytes());
    }
    put(out, groups.len())?;
    put(out, entries.len())?;
    out.extend_from_slice(&((table - start) as u64).to_be_bytes());
    out.extend_from_slice(&((out.len() - start + 8) as u64).to_be_bytes());
    Ok(())
}

/// Request closures in batches of at most 64 commits. The callback gets
/// one cleared word per object in bitmap order. Bit i marks membership in
/// the closure of batch[i], whose value is the commit's index position.
pub fn encode_bitmap<H: HashKind>(
    checksum: Id<H>,
    kinds: &[ObjectKind],
    commits: &[u32],
    lookup: bool,
    hashes: Option<&[u32]>,
    propagate: impl FnMut(&[u32], &mut [u64]) -> Result<()>,
) -> Result<Vec<u8>> {
    encode_bitmap_layer(checksum, 0, kinds, commits, lookup, hashes, propagate)
}

/// The new layer contributes type bits only for its suffix. Reachability
/// and commit positions span the concatenation of all layers.
pub fn encode_bitmap_layer<H: HashKind>(
    checksum: Id<H>,
    base: usize,
    kinds: &[ObjectKind],
    commits: &[u32],
    lookup: bool,
    hashes: Option<&[u32]>,
    propagate: impl FnMut(&[u32], &mut [u64]) -> Result<()>,
) -> Result<Vec<u8>> {
    encode_grouped_bitmap_layer(checksum, (base, &[]), kinds, commits, lookup, hashes, propagate)
}

/// Group members are physical commit positions. An empty callback batch
/// means the group masks are already seeded; propagate these in place.
pub fn encode_grouped_bitmap<H: HashKind>(
    checksum: Id<H>,
    groups: &[Vec<u32>],
    kinds: &[ObjectKind],
    commits: &[u32],
    lookup: bool,
    hashes: Option<&[u32]>,
    propagate: impl FnMut(&[u32], &mut [u64]) -> Result<()>,
) -> Result<Vec<u8>> {
    encode_grouped_bitmap_layer(checksum, (0, groups), kinds, commits, lookup, hashes, propagate)
}

/// Group parents must be commits in this layer, but their closure can reach
/// earlier layers. The layout pairs the prefix length with global group rows.
pub fn encode_grouped_bitmap_layer<H: HashKind>(
    checksum: Id<H>,
    (base, groups): (usize, &[Vec<u32>]),
    kinds: &[ObjectKind],
    commits: &[u32],
    lookup: bool,
    hashes: Option<&[u32]>,
    propagate: impl FnMut(&[u32], &mut [u64]) -> Result<()>,
) -> Result<Vec<u8>> {
    encode_bitmap_rows(checksum, (base, groups, BitmapEncoding::Full), kinds, commits, lookup, hashes, propagate)
}

/// Encode the physical row lengths used by Git for a detached MIDX bitmap.
pub fn encode_midx_bitmap_layer<H: HashKind>(
    checksum: Id<H>,
    (base, groups): (usize, &[Vec<u32>]),
    kinds: &[ObjectKind],
    commits: &[u32],
    lookup: bool,
    hashes: Option<&[u32]>,
    propagate: impl FnMut(&[u32], &mut [u64]) -> Result<()>,
) -> Result<Vec<u8>> {
    encode_bitmap_rows(checksum, (base, groups, BitmapEncoding::Layer), kinds, commits, lookup, hashes, propagate)
}

/// Reproduce older layouts only when matching an existing detached layer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BitmapEncoding {
    /// Full-length rows as used for standalone packs.
    Full,
    /// Compact rows with only the immediate predecessor eligible for XOR.
    SingleBaseLayer,
    /// Compact rows with Git's ten-entry XOR search.
    Layer,
}

/// Encode type and reachability rows, including any group and lookup tables.
pub fn encode_bitmap_rows<H: HashKind>(
    checksum: Id<H>,
    (base, groups, encoding): (usize, &[Vec<u32>], BitmapEncoding),
    kinds: &[ObjectKind],
    commits: &[u32],
    lookup: bool,
    hashes: Option<&[u32]>,
    mut propagate: impl FnMut(&[u32], &mut [u64]) -> Result<()>,
) -> Result<Vec<u8>> {
    let compact = encoding != BitmapEncoding::Full;
    let total = base.checked_add(kinds.len()).ok_or_else(invalid)?;
    if commits.len() > kinds.len() || u32::try_from(total).is_err() {
        return Err(invalid());
    }
    if hashes.is_some_and(|values| values.len() != kinds.len()) {
        return Err(invalid());
    }
    let options =
        1 | (u16::from(lookup) << 4) | (u16::from(hashes.is_some()) << 2) | (u16::from(!groups.is_empty()) << 5);
    let mut out = b"BITM\0\x01".to_vec();
    out.extend_from_slice(&options.to_be_bytes());
    let mut table = Vec::new();
    put(&mut out, commits.len())?;
    out.extend_from_slice(checksum.as_bytes());
    let mut words = Vec::with_capacity(total.div_ceil(64));
    for kind in [ObjectKind::Commit, ObjectKind::Tree, ObjectKind::Blob, ObjectKind::Tag] {
        words.clear();
        words.resize(total.div_ceil(64), 0u64);
        for (i, &k) in kinds.iter().enumerate() {
            if k == kind {
                *words.get_mut((base + i) / 64).ok_or_else(invalid)? |= 1 << ((base + i) % 64);
            }
        }
        if compact {
            type_row(&mut out, &words)?;
        } else {
            ewah(&mut out, total, &words)?;
        }
    }
    // Keep decoded closures (not deltas) across propagation batches. Reuse
    // the oldest allocation once the window fills, independent of tip count.
    let window = if encoding == BitmapEncoding::Layer { 10 } else { 1 };
    let mut previous = std::collections::VecDeque::<(u32, usize, Vec<u64>)>::with_capacity(window);
    let mut delta = Vec::new();
    let mut encoded = Vec::new();
    let mut masks = vec![0u64; total];
    for batch in commits.chunks(64) {
        if batch.iter().any(|&row| !(base..total).contains(&(row as usize))) {
            return Err(invalid());
        }
        masks.fill(0);
        propagate(batch, &mut masks)?;
        for (i, &row) in batch.iter().enumerate() {
            let offset = out.len();
            out.extend_from_slice(&row.to_be_bytes());
            let flags = out.len();
            out.extend_from_slice(&[0, u8::from(!compact)]);
            let start = out.len();
            words.clear();
            for block in masks.chunks(64) {
                words.push(block.iter().rev().fold(0u64, |bits, &mask| bits << 1 | ((mask >> i) & 1)));
            }
            let bits = if compact { word_bits(&words) } else { total };
            closure(&mut out, bits, &words)?;
            let mut chosen = None;
            // Strict improvement, nearest first: ties prefer the absolute
            // row, then the shortest reference distance among equal deltas.
            for (back, (id, prior_bits, prior)) in previous.iter().enumerate() {
                if out.len() - start == 20 {
                    break; // Three 32-bit fields and one 64-bit header.
                }
                delta.clear();
                delta.extend(words.iter().zip(prior).map(|(&a, &b)| a ^ b));
                encoded.clear();
                // XOR may have to clear bits beyond the end of the new row.
                closure(&mut encoded, bits.max(*prior_bits), &delta)?;
                if encoded.len() < out.len() - start {
                    *out.get_mut(flags).ok_or_else(invalid)? = (back + 1) as u8;
                    chosen = Some(*id);
                    out.truncate(start);
                    out.extend_from_slice(&encoded);
                }
            }
            if lookup {
                table.push((row, offset, chosen));
            }
            let spare = if previous.len() == window { previous.pop_back().ok_or_else(invalid)?.2 } else { Vec::new() };
            previous.push_front((row, bits, std::mem::replace(&mut words, spare)));
        }
    }
    if !groups.is_empty() {
        write_groups(&mut out, compact, kinds, groups, &mut masks, &mut propagate)?;
    }
    // The lookup index is sorted by commit OID position. Its XOR column
    // refers to a table row, not to a file offset or an object position.
    let trace = lookup.then(|| fori_core::trace::region("pack-bitmap-write", "writing_lookup_table"));
    table.sort_unstable_by_key(|entry| entry.0);
    for &(row, offset, base) in &table {
        let xor = match base {
            Some(pos) => table.binary_search_by_key(&pos, |entry| entry.0).map_err(|_| invalid())? as u32,
            None => u32::MAX,
        };
        out.extend_from_slice(&row.to_be_bytes());
        out.extend_from_slice(&(offset as u64).to_be_bytes());
        out.extend_from_slice(&xor.to_be_bytes());
    }
    drop(trace);
    if let Some(values) = hashes {
        for hash in values {
            out.extend_from_slice(&hash.to_be_bytes());
        }
    }
    let mut digest = H::File::default();
    digest.update(&out);
    out.extend_from_slice(digest.finish().as_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn group_parent_and_closure_span_different_layers() -> fori_core::Result<()> {
        use fori_core::{Id, ObjectKind, Sha1};
        let kinds = [ObjectKind::Blob, ObjectKind::Commit];
        let encode = |parent| {
            super::encode_grouped_bitmap_layer(
                Id::<Sha1>::null(),
                (64, &[vec![parent]]),
                &kinds,
                &[],
                false,
                None,
                |batch, masks| {
                    assert!(batch.is_empty());
                    assert_eq!(masks.len(), 66);
                    assert_eq!(masks[65], 1);
                    masks[0] = 1;
                    masks[64] = 1;
                    Ok(())
                },
            )
        };
        assert!(encode(63).is_err()); // prefix
        assert!(encode(64).is_err()); // blob
        assert!(encode(66).is_err()); // out of range
        let data = encode(65)?;
        let end = data.len() - 20;
        let start = end - u64::from_be_bytes(data[end - 8..end].try_into().unwrap()) as usize;
        let mut rows = Vec::new();
        super::ewah(&mut rows, 66, &[0, 2])?;
        super::ewah(&mut rows, 66, &[1, 3])?;
        let table = start + rows.len();
        assert_eq!(data.get(start..table), Some(rows.as_slice()));
        assert_eq!(data.get(table..table + 4), Some(65u32.to_be_bytes().as_slice()));
        Ok(())
    }

    #[test]
    fn xor_across_batches() -> fori_core::Result<()> {
        use fori_core::{Id, ObjectKind, Sha1};
        let kinds = [ObjectKind::Commit; 128];
        let commits = (0..65).collect::<Vec<_>>();
        let mut batches = Vec::new();
        let data = super::encode_bitmap(Id::<Sha1>::null(), &kinds, &commits, false, None, |batch, masks| {
            batches.push(batch.len());
            for mask in masks.iter_mut().step_by(2) {
                *mask = u64::MAX;
            }
            Ok(())
        })?;
        assert_eq!(batches, [64, 1]);
        // Four uniform type rows, then one literal closure. Every subsequent
        // closure equals its decoded predecessor, even in the final batch.
        let mut rows = data.get(32 + 4 * 20 + 6 + 36..).ok_or_else(super::invalid)?;
        for i in 1u32..65 {
            let (row, rest) = rows.split_at_checked(26).ok_or_else(super::invalid)?;
            let mut expected = i.to_be_bytes().to_vec();
            expected.extend_from_slice(&[1, 1]);
            super::ewah(&mut expected, 128, &[0, 0])?;
            assert_eq!(row, expected);
            rows = rest;
        }
        assert_eq!(rows.len(), 20);
        Ok(())
    }

    #[test]
    fn layer_xor_uses_nearest_decoded_base_across_batches() -> fori_core::Result<()> {
        use super::BitmapEncoding;
        use fori_core::{Id, ObjectKind, Sha1};
        let commits = (0..65u32).rev().collect::<Vec<_>>();
        let encode = |encoding| {
            super::encode_bitmap_rows(
                Id::<Sha1>::null(),
                (0, &[], encoding),
                &[ObjectKind::Commit; 192],
                &commits,
                true,
                None,
                |batch, masks| {
                    for (bit, &row) in batch.iter().enumerate() {
                        for mask in masks.iter_mut().skip(row as usize % 2).step_by(3) {
                            *mask |= 1 << bit;
                        }
                    }
                    Ok(())
                },
            )
        };
        let data = encode(BitmapEncoding::Layer)?;
        let single = encode(BitmapEncoding::SingleBaseLayer)?;
        // Each alternating literal row costs 44 bytes. Identical decoded
        // closures two positions back reduce that to one 20-byte zero run.
        assert_eq!(single.len() - data.len(), 63 * 24);
        let table = &data[data.len() - 20 - 16 * commits.len()..data.len() - 20];
        for (i, entry) in table.as_chunks::<16>().0.iter().enumerate() {
            let offset = u64::from_be_bytes(entry[4..12].try_into().unwrap()) as usize;
            let base = u32::from_be_bytes(entry[12..16].try_into().unwrap());
            assert_eq!(&data[offset..offset + 4], &(i as u32).to_be_bytes());
            if i >= 63 {
                assert_eq!((data[offset + 4], base), (0, u32::MAX));
            } else {
                assert_eq!((data[offset + 4], base), (2, i as u32 + 2));
            }
        }
        Ok(())
    }

    #[test]
    fn layer_rows_preserve_word_boundaries_and_xor_extent() -> fori_core::Result<()> {
        use fori_core::{Id, ObjectKind, Sha1};
        let kinds = [ObjectKind::Commit, ObjectKind::Commit, ObjectKind::Blob];
        let data = super::encode_midx_bitmap_layer(
            Id::<Sha1>::null(),
            (127, &[]),
            &kinds,
            &[128, 127],
            true,
            None,
            |_, masks| {
                masks[0] = 3;
                masks[64] = 3;
                masks[127] = 3;
                masks[128] = 1;
                Ok(())
            },
        )?;
        let mut rows = Vec::new();
        super::ewah(&mut rows, 129, &[0, 1 << 63, 1])?;
        super::ewah(&mut rows, 0, &[])?;
        super::ewah(&mut rows, 130, &[0, 0, 2])?;
        super::ewah(&mut rows, 0, &[])?;
        let first = 32 + rows.len();
        rows.extend_from_slice(&[0, 0, 0, 128, 0, 0]);
        super::ewah(&mut rows, 192, &[1, 1 | (1 << 63), 1])?;
        let second = 32 + rows.len();
        rows.extend_from_slice(&[0, 0, 0, 127, 1, 0]);
        super::ewah(&mut rows, 192, &[0, 0, 1])?;
        for (id, at, xor) in [(127u32, second, 1u32), (128, first, u32::MAX)] {
            rows.extend_from_slice(&id.to_be_bytes());
            rows.extend_from_slice(&(at as u64).to_be_bytes());
            rows.extend_from_slice(&xor.to_be_bytes());
        }
        assert_eq!(&data[32..data.len() - 20], rows);
        Ok(())
    }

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
