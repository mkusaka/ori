use crate::Result;
use crate::hash::HashKind;
use crate::packfile::index::PackIndex;

/// Write Git's `.rev` version-1 reverse index for a pack index.
pub fn write_reverse_index(index: &PackIndex) -> Result<Vec<u8>> {
    let count = index.entries().len();
    if count > u32::MAX as usize {
        return Err("too many objects for reverse index".into());
    }
    let mut positions: Vec<usize> = (0..count).collect();
    positions.sort_by_key(|&position| index.entries()[position].offset);
    if positions
        .windows(2)
        .any(|pair| index.entries()[pair[0]].offset == index.entries()[pair[1]].offset)
    {
        return Err("duplicate pack offsets in reverse index".into());
    }

    let mut output = Vec::with_capacity(12 + count * 4 + 2 * index.hash_kind().size());
    output.extend_from_slice(b"RIDX");
    output.extend_from_slice(&1_u32.to_be_bytes());
    let hash_id = match index.hash_kind() {
        HashKind::Sha1 => 1_u32,
        HashKind::Sha256 => 2_u32,
    };
    output.extend_from_slice(&hash_id.to_be_bytes());
    for position in positions {
        let position = u32::try_from(position).map_err(|_| "reverse index position overflow")?;
        output.extend_from_slice(&position.to_be_bytes());
    }
    output.extend_from_slice(index.pack_checksum().as_bytes());
    let checksum = index.hash_kind().digest(&output);
    output.extend_from_slice(&checksum);
    Ok(output)
}
