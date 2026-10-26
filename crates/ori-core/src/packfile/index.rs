use crate::Result;
use crate::hash::HashKind;
use crate::oid::ObjectId;
use crate::packfile::parser::ParsedPack;

const FANOUT_BYTES: usize = 256 * 4;
const V2_HEADER_BYTES: usize = 8 + FANOUT_BYTES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub oid: ObjectId,
    pub offset: u64,
    pub crc32: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackIndex {
    hash: HashKind,
    pack_checksum: ObjectId,
    entries: Vec<IndexEntry>,
}

impl PackIndex {
    pub fn new(
        hash: HashKind,
        pack_checksum: ObjectId,
        mut entries: Vec<IndexEntry>,
    ) -> Result<Self> {
        if pack_checksum.kind() != hash || entries.iter().any(|entry| entry.oid.kind() != hash) {
            return Err("pack index hash kind mismatch".into());
        }
        entries.sort_by_key(|entry| entry.oid);
        if entries.windows(2).any(|pair| pair[0].oid == pair[1].oid) {
            return Err("duplicate object id in pack index".into());
        }
        if entries.len() > u32::MAX as usize {
            return Err("too many objects for pack index".into());
        }
        Ok(Self {
            hash,
            pack_checksum,
            entries,
        })
    }

    pub fn from_pack(pack: &ParsedPack, hash: HashKind) -> Result<Self> {
        if pack.checksum.kind() != hash {
            return Err("pack index hash kind mismatch".into());
        }
        let entries = pack
            .objects
            .iter()
            .map(|object| IndexEntry {
                oid: object.oid,
                offset: object.offset,
                crc32: object.crc32,
            })
            .collect();
        Self::new(hash, pack.checksum, entries)
    }

    pub fn hash_kind(&self) -> HashKind {
        self.hash
    }

    pub fn pack_checksum(&self) -> ObjectId {
        self.pack_checksum
    }

    pub fn entries(&self) -> &[IndexEntry] {
        &self.entries
    }

    pub fn write_v1(&self) -> Result<Vec<u8>> {
        let mut output = Vec::with_capacity(
            FANOUT_BYTES + self.entries.len() * (4 + self.hash.size()) + 2 * self.hash.size(),
        );
        write_fanout(&self.entries, &mut output);
        for entry in &self.entries {
            let offset =
                u32::try_from(entry.offset).map_err(|_| "pack offset does not fit in IDX v1")?;
            output.extend_from_slice(&offset.to_be_bytes());
            output.extend_from_slice(entry.oid.as_bytes());
        }
        output.extend_from_slice(self.pack_checksum.as_bytes());
        append_checksum(&mut output, self.hash);
        Ok(output)
    }

    pub fn write_v2(&self) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        output.extend_from_slice(b"\xfftOc");
        output.extend_from_slice(&2_u32.to_be_bytes());
        write_fanout(&self.entries, &mut output);
        for entry in &self.entries {
            output.extend_from_slice(entry.oid.as_bytes());
        }
        for entry in &self.entries {
            output.extend_from_slice(&entry.crc32.to_be_bytes());
        }
        let mut large_offsets = Vec::new();
        for entry in &self.entries {
            if entry.offset > 0x7fff_ffff {
                let large_index = u32::try_from(large_offsets.len())
                    .map_err(|_| "too many large pack offsets")?;
                if large_index > 0x7fff_ffff {
                    return Err("too many large pack offsets".into());
                }
                output.extend_from_slice(&(0x8000_0000 | large_index).to_be_bytes());
                large_offsets.push(entry.offset);
            } else {
                output.extend_from_slice(&(entry.offset as u32).to_be_bytes());
            }
        }
        for offset in large_offsets {
            output.extend_from_slice(&offset.to_be_bytes());
        }
        output.extend_from_slice(self.pack_checksum.as_bytes());
        append_checksum(&mut output, self.hash);
        Ok(output)
    }

    pub fn parse(bytes: &[u8], hash: HashKind) -> Result<Self> {
        let minimum = FANOUT_BYTES + 2 * hash.size();
        if bytes.len() < minimum {
            return Err("truncated pack index".into());
        }
        verify_index_checksum(bytes, hash)?;
        if bytes.starts_with(b"\xfftOc") {
            parse_v2(bytes, hash)
        } else {
            parse_v1(bytes, hash)
        }
    }

    /// Parse index tables for object lookup without checking the trailing checksum.
    /// Git's object lookup also tolerates a stale checksum table; verification
    /// commands use `parse` to enforce the checksum.
    pub fn parse_for_lookup(bytes: &[u8], hash: HashKind) -> Result<Self> {
        let minimum = FANOUT_BYTES + 2 * hash.size();
        if bytes.len() < minimum {
            return Err("truncated pack index".into());
        }
        if bytes.starts_with(b"\xfftOc") {
            parse_v2(bytes, hash)
        } else {
            parse_v1(bytes, hash)
        }
    }
}

fn parse_v1(bytes: &[u8], hash: HashKind) -> Result<PackIndex> {
    let fanout = bytes.get(..FANOUT_BYTES).ok_or("truncated IDX v1 fanout")?;
    let count = read_u32(&fanout[255 * 4..])? as usize;
    let entry_size = 4_usize
        .checked_add(hash.size())
        .ok_or("pack index size overflow")?;
    let entries_size = count
        .checked_mul(entry_size)
        .ok_or("pack index size overflow")?;
    let expected_size = FANOUT_BYTES
        .checked_add(entries_size)
        .and_then(|size| size.checked_add(2 * hash.size()))
        .ok_or("pack index size overflow")?;
    if bytes.len() != expected_size {
        return Err("invalid IDX v1 length".into());
    }
    let mut entries = Vec::with_capacity(count);
    let mut position = FANOUT_BYTES;
    for _ in 0..count {
        let offset = u64::from(read_u32(&bytes[position..position + 4])?);
        position += 4;
        let oid = ObjectId::from_bytes(hash, &bytes[position..position + hash.size()])?;
        position += hash.size();
        entries.push(IndexEntry {
            oid,
            offset,
            crc32: 0,
        });
    }
    let pack_checksum = ObjectId::from_bytes(hash, &bytes[position..position + hash.size()])?;
    validate_fanout(fanout, &entries)?;
    validate_oid_order(&entries)?;
    PackIndex::new(hash, pack_checksum, entries)
}

fn parse_v2(bytes: &[u8], hash: HashKind) -> Result<PackIndex> {
    if bytes.len() < V2_HEADER_BYTES + 2 * hash.size() {
        return Err("truncated IDX v2 header".into());
    }
    if read_u32(&bytes[4..8])? != 2 {
        return Err("unsupported pack index version".into());
    }
    let fanout = &bytes[8..V2_HEADER_BYTES];
    let count = read_u32(&fanout[255 * 4..])? as usize;
    let oid_size = count
        .checked_mul(hash.size())
        .ok_or("pack index size overflow")?;
    let crc_size = count.checked_mul(4).ok_or("pack index size overflow")?;
    let offset_size = crc_size;
    let fixed_size = V2_HEADER_BYTES
        .checked_add(oid_size)
        .and_then(|size| size.checked_add(crc_size))
        .and_then(|size| size.checked_add(offset_size))
        .and_then(|size| size.checked_add(2 * hash.size()))
        .ok_or("pack index size overflow")?;
    if bytes.len() < fixed_size {
        return Err("truncated pack index tables".into());
    }
    let large_bytes = bytes.len() - fixed_size;
    if !large_bytes.is_multiple_of(8) {
        return Err("invalid IDX v2 large offset table length".into());
    }
    let large_count = large_bytes / 8;
    let oid_start = V2_HEADER_BYTES;
    let crc_start = oid_start + oid_size;
    let offset_start = crc_start + crc_size;
    let large_start = offset_start + offset_size;
    let pack_checksum_pos = large_start + large_bytes;

    let mut large_seen = vec![false; large_count];
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let oid_start = oid_start + index * hash.size();
        let oid = ObjectId::from_bytes(hash, &bytes[oid_start..oid_start + hash.size()])?;
        let crc_pos = crc_start + index * 4;
        let crc32 = read_u32(&bytes[crc_pos..crc_pos + 4])?;
        let offset_pos = offset_start + index * 4;
        let raw_offset = read_u32(&bytes[offset_pos..offset_pos + 4])?;
        let offset = if raw_offset & 0x8000_0000 != 0 {
            let large_index = (raw_offset & 0x7fff_ffff) as usize;
            if large_index >= large_count || large_seen[large_index] {
                return Err("invalid IDX v2 large offset index".into());
            }
            large_seen[large_index] = true;
            let large_pos = large_start + large_index * 8;
            let offset = read_u64(&bytes[large_pos..large_pos + 8])?;
            if offset <= 0x7fff_ffff {
                return Err("non-large value in IDX v2 large offset table".into());
            }
            offset
        } else {
            u64::from(raw_offset)
        };
        entries.push(IndexEntry { oid, offset, crc32 });
    }
    let pack_checksum = ObjectId::from_bytes(
        hash,
        &bytes[pack_checksum_pos..pack_checksum_pos + hash.size()],
    )?;
    validate_fanout(fanout, &entries)?;
    validate_oid_order(&entries)?;
    let index = PackIndex::new(hash, pack_checksum, entries)?;
    // Large offset slots are an ordered, dense table with no unreferenced rows.
    if large_count
        != index
            .entries
            .iter()
            .filter(|entry| entry.offset > 0x7fff_ffff)
            .count()
        || large_seen.iter().any(|seen| !seen)
    {
        return Err("invalid IDX v2 large offset table".into());
    }
    Ok(index)
}

fn validate_oid_order(entries: &[IndexEntry]) -> Result<()> {
    if entries.windows(2).any(|pair| pair[0].oid >= pair[1].oid) {
        return Err("pack index object names are not strictly sorted".into());
    }
    Ok(())
}

fn validate_fanout(fanout: &[u8], entries: &[IndexEntry]) -> Result<()> {
    let mut cumulative = 0_u32;
    let mut entry_index = 0;
    for bucket in 0..256 {
        while entry_index < entries.len()
            && usize::from(entries[entry_index].oid.as_bytes()[0]) <= bucket
        {
            cumulative = cumulative
                .checked_add(1)
                .ok_or("pack index fanout overflow")?;
            entry_index += 1;
        }
        let stored = read_u32(&fanout[bucket * 4..bucket * 4 + 4])?;
        if stored != cumulative {
            return Err("invalid pack index fanout table".into());
        }
    }
    Ok(())
}

fn write_fanout(entries: &[IndexEntry], output: &mut Vec<u8>) {
    let mut counts = [0_u32; 256];
    for entry in entries {
        counts[usize::from(entry.oid.as_bytes()[0])] += 1;
    }
    let mut cumulative = 0_u32;
    for count in counts {
        cumulative += count;
        output.extend_from_slice(&cumulative.to_be_bytes());
    }
}

fn verify_index_checksum(bytes: &[u8], hash: HashKind) -> Result<()> {
    let trailer_start = bytes
        .len()
        .checked_sub(hash.size())
        .ok_or("truncated pack index")?;
    let expected = &bytes[trailer_start..];
    if hash.digest(&bytes[..trailer_start]) != expected {
        return Err("pack index checksum mismatch".into());
    }
    Ok(())
}

fn append_checksum(output: &mut Vec<u8>, hash: HashKind) {
    let checksum = hash.digest(output);
    output.extend_from_slice(&checksum);
}

fn read_u32(bytes: &[u8]) -> Result<u32> {
    let raw: [u8; 4] = bytes.try_into().map_err(|_| "truncated pack index")?;
    Ok(u32::from_be_bytes(raw))
}

fn read_u64(bytes: &[u8]) -> Result<u64> {
    let raw: [u8; 8] = bytes.try_into().map_err(|_| "truncated pack index")?;
    Ok(u64::from_be_bytes(raw))
}
