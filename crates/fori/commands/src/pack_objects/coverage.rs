//! Recognize a complete, bitmap-covered pack copied by the run writer.
//! Never authorize a new object from a sidecar: selection already checked
//! reachability and the writer reports only records it actually copied.
use fori_core::{FileDigest, HashKind, Id};
use fori_odb::ObjectStore;
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub(super) fn owners<H: HashKind>(
    store: &ObjectStore<H>,
    objects: &Path,
    ids: &[Id<H>],
    multi: bool,
) -> Option<HashMap<Id<H>, Id<H>>> {
    let dir = objects.join("pack");
    let midx = dir.join("multi-pack-index");
    let binding = trailer::<H>(&midx)?;
    let path = dir.join(format!("multi-pack-index-{binding}.bitmap"));
    if !path.is_file() {
        return None;
    }
    let wanted: HashSet<_> = ids.iter().collect();
    let mut owners = HashMap::new();
    let (checked, count) = store
        .visit_bitmap_sources(&dir, |id, pack, preferred| {
            if (multi || preferred) && wanted.contains(&id) {
                owners.insert(id, pack);
            }
        })
        .ok()?;
    (binding == checked && valid(&path, binding, count)? && !owners.is_empty()).then_some(owners)
}

pub(super) fn covered<H: HashKind>(store: &ObjectStore<H>, objects: &Path, pack: Id<H>, count: usize) -> bool {
    let dir = objects.join("pack");
    let direct = dir.join(format!("pack-{pack}.bitmap"));
    if valid(&direct, pack, count) == Some(true) {
        return true;
    }
    // A single-pack MIDX can use a different bitmap filename and binding.
    // Require the MIDX's checked offset map to cover exactly this source.
    let midx = dir.join("multi-pack-index");
    let Some(binding) = trailer::<H>(&midx) else { return false };
    let path = dir.join(format!("multi-pack-index-{binding}.bitmap"));
    if valid(&path, binding, count) != Some(true) {
        return false;
    }
    let mut rows = 0usize;
    let packs = store.visit_multi_pack_index(objects, |_, source| {
        if source == pack {
            rows = rows.saturating_add(1);
        }
    });
    rows == count && packs.is_ok_and(|packs| packs.as_slice() == [pack]) && trailer(&midx) == Some(binding)
}

fn trailer<H: HashKind>(path: &Path) -> Option<Id<H>> {
    let (mut file, _) = fori_odb::open_pack_file(path).ok()?;
    file.seek(SeekFrom::End(-i64::try_from(H::LEN).ok()?)).ok()?;
    let mut bytes = H::Bytes::default();
    file.read_exact(bytes.as_mut()).ok()?;
    Id::from_bytes(bytes.as_ref())
}

fn valid<H: HashKind>(path: &Path, binding: Id<H>, count: usize) -> Option<bool> {
    let (mut file, meta) = fori_odb::open_pack_file(path).ok()?;
    let len = meta.len().checked_sub(H::LEN as u64)?;
    let mut digest = H::File::default();
    let mut buf = [0; 32768];
    let mut body = (&mut file).take(len);
    loop {
        let n = body.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        digest.update(buf.get(..n)?);
    }
    let mut bytes = H::Bytes::default();
    file.read_exact(bytes.as_mut()).ok()?;
    if bytes.as_ref() != digest.finish().as_bytes() {
        return None;
    }
    file.rewind().ok()?;
    partition(&mut BufReader::new(file.take(len)), binding, count)
}

fn read<const N: usize>(input: &mut impl Read) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

// Require the four EWAH type maps to be disjoint and exhaustive. Their
// serialized sizes never control allocations; the run's actual length does.
fn partition<H: HashKind>(input: &mut impl Read, binding: Id<H>, count: usize) -> Option<bool> {
    if &read::<6>(input)? != b"BITM\0\x01" || u16::from_be_bytes(read(input)?) & 1 == 0 {
        return None;
    }
    if u32::from_be_bytes(read(input)?) as usize > count {
        return None;
    }
    let mut bytes = H::Bytes::default();
    input.read_exact(bytes.as_mut()).ok()?;
    if bytes.as_ref() != binding.as_bytes() {
        return None;
    }
    let mut seen = vec![0u64; count.div_ceil(64)];
    for _ in 0..4 {
        let bits = u32::from_be_bytes(read(input)?) as usize;
        let size = u32::from_be_bytes(read(input)?) as usize;
        if bits.div_ceil(64) > seen.len() || size > seen.len().saturating_mul(2).saturating_add(1) {
            return None;
        }
        let mut words = seen.get_mut(..bits.div_ceil(64))?.iter_mut();
        let mut last = None;
        let mut pos = 0;
        while pos < size {
            last = Some(pos);
            let header = u64::from_be_bytes(read(input)?);
            let run = ((header >> 1) & 0xffff_ffff) as usize;
            let literals = (header >> 33) as usize;
            pos = pos.checked_add(1)?.checked_add(literals)?;
            if pos > size || run.checked_add(literals)? > words.len() {
                return None;
            }
            for word in words.by_ref().take(run) {
                if header & 1 != 0 {
                    if *word != 0 {
                        return None;
                    }
                    *word = u64::MAX;
                }
            }
            for word in words.by_ref().take(literals) {
                let value = u64::from_be_bytes(read(input)?);
                if *word & value != 0 {
                    return None;
                }
                *word |= value;
            }
        }
        if words.len() != 0 || last? != u32::from_be_bytes(read(input)?) as usize {
            return None;
        }
    }
    Some(
        seen.iter().map(|word| word.count_ones() as usize).sum::<usize>() == count
            && (count.is_multiple_of(64) || seen.last()? >> (count % 64) == 0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{ObjectKind, Sha1, Sha256};
    fn check<H: HashKind>() -> fori_core::Result<()> {
        let id = Id::<H>::null();
        for n in [1, 63, 64, 65, 129, 1025] {
            let mut kinds = vec![ObjectKind::Blob; n];
            if let Some(first) = kinds.first_mut() {
                *first = ObjectKind::Commit;
            }
            let data = fori_odb::encode_bitmap(id, &kinds, &[], false, None, |_, _| Ok(()))?;
            assert_eq!(partition(&mut data.as_slice(), id, n), Some(true));
            assert_ne!(partition(&mut data.as_slice(), id, n + 1), Some(true));
            for end in 0..data.len().saturating_sub(H::LEN) {
                assert_ne!(partition(&mut &data[..end], id, n), Some(true));
            }
        }
        Ok(())
    }
    #[test]
    fn packed_type_partition() -> fori_core::Result<()> {
        check::<Sha1>()?;
        check::<Sha256>()
    }
}
