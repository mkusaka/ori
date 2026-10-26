use std::collections::{BTreeMap, HashMap};

use crate::Result;
use crate::hash::HashKind;
use crate::oid::ObjectId;
use crate::packfile::index::PackIndex;

const HEADER_SIZE: usize = 12;
const FANOUT_SIZE: usize = 256 * 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackLocation {
    pub pack_id: u32,
    pub pack_name: Vec<u8>,
    pub offset: u64,
    pub oid: ObjectId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObjectLocation {
    oid: ObjectId,
    pack_id: u32,
    offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiPackIndex {
    pub version: u8,
    pub hash: HashKind,
    pub pack_names: Vec<Vec<u8>>,
    fanout: [u32; 256],
    objects: Vec<ObjectLocation>,
    reverse_index: Option<Vec<u32>>,
}

#[derive(Clone, Debug)]
pub struct MidxPack {
    /// The basename of the pack's `.idx` file, as stored in the PNAM chunk.
    pub name: Vec<u8>,
    pub index: PackIndex,
}

impl MidxPack {
    pub fn new(name: Vec<u8>, index: PackIndex) -> Self {
        Self { name, index }
    }
}

impl MultiPackIndex {
    /// Write a classic MIDX v1. Duplicate object IDs are attributed to the
    /// lexicographically first pack name.
    pub fn write(hash: HashKind, packs: &[MidxPack]) -> Result<Vec<u8>> {
        Self::write_internal(hash, packs, None, false)
    }

    /// Write a MIDX with the RIDX chunk required to interpret bitmap order.
    pub fn write_with_reverse_index(hash: HashKind, packs: &[MidxPack]) -> Result<Vec<u8>> {
        Self::write_internal(hash, packs, None, true)
    }

    /// Write a MIDX that prefers a named pack for duplicate objects.
    pub fn write_with_preferred_pack(
        hash: HashKind,
        packs: &[MidxPack],
        preferred_pack: Option<&[u8]>,
        include_reverse_index: bool,
    ) -> Result<Vec<u8>> {
        Self::write_internal(hash, packs, preferred_pack, include_reverse_index)
    }

    fn write_internal(
        hash: HashKind,
        packs: &[MidxPack],
        preferred_pack: Option<&[u8]>,
        include_reverse_index: bool,
    ) -> Result<Vec<u8>> {
        if packs.len() > u32::MAX as usize {
            return Err("too many packs for multi-pack-index".into());
        }
        let mut sorted_packs: Vec<&MidxPack> = packs.iter().collect();
        sorted_packs.sort_by(|left, right| left.name.cmp(&right.name));
        if sorted_packs
            .windows(2)
            .any(|pair| pair[0].name == pair[1].name)
        {
            return Err("duplicate pack name in multi-pack-index".into());
        }
        for pack in &sorted_packs {
            if pack.index.hash_kind() != hash || pack.name.is_empty() || pack.name.contains(&0) {
                return Err("invalid pack in multi-pack-index".into());
            }
        }

        let preferred_pack_id = preferred_pack
            .map(|name| {
                sorted_packs
                    .iter()
                    .position(|pack| pack.name == name)
                    .ok_or("preferred pack is not in the multi-pack-index")
            })
            .transpose()?;
        let mut pack_priority: Vec<usize> = (0..sorted_packs.len()).collect();
        if let Some(preferred) = preferred_pack_id {
            pack_priority.retain(|pack_id| *pack_id != preferred);
            pack_priority.insert(0, preferred);
        }
        let mut object_locations = BTreeMap::new();
        for pack_id in pack_priority {
            let pack_id_u32 = u32::try_from(pack_id).map_err(|_| "MIDX pack id overflow")?;
            for entry in sorted_packs[pack_id].index.entries() {
                object_locations
                    .entry(entry.oid)
                    .or_insert((pack_id_u32, entry.offset));
            }
        }
        if object_locations.len() > u32::MAX as usize {
            return Err("too many objects for multi-pack-index".into());
        }

        let mut pnam = Vec::new();
        for pack in &sorted_packs {
            pnam.extend_from_slice(&pack.name);
            pnam.push(0);
        }
        while !pnam.len().is_multiple_of(4) {
            pnam.push(0);
        }

        let objects: Vec<_> = object_locations
            .iter()
            .map(|(&oid, &(pack_id, offset))| ObjectLocation {
                oid,
                pack_id,
                offset,
            })
            .collect();
        let mut fanout = [0_u32; 256];
        for object in &objects {
            fanout[usize::from(object.oid.as_bytes()[0])] += 1;
        }
        let mut oidf = Vec::with_capacity(FANOUT_SIZE);
        let mut cumulative = 0_u32;
        for count in fanout {
            cumulative += count;
            oidf.extend_from_slice(&cumulative.to_be_bytes());
        }
        let mut oidl = Vec::with_capacity(objects.len() * hash.size());
        for object in &objects {
            oidl.extend_from_slice(object.oid.as_bytes());
        }

        let has_large_offsets = objects.iter().any(|object| object.offset > u32::MAX as u64);
        let mut ooff = Vec::with_capacity(objects.len() * 8);
        let mut loff = Vec::new();
        for object in &objects {
            ooff.extend_from_slice(&object.pack_id.to_be_bytes());
            if has_large_offsets && object.offset > 0x7fff_ffff {
                let large_index =
                    u32::try_from(loff.len() / 8).map_err(|_| "too many MIDX large offsets")?;
                if large_index > 0x7fff_ffff {
                    return Err("too many MIDX large offsets".into());
                }
                ooff.extend_from_slice(&(0x8000_0000 | large_index).to_be_bytes());
                loff.extend_from_slice(&object.offset.to_be_bytes());
            } else {
                let offset = u32::try_from(object.offset)
                    .map_err(|_| "MIDX offset requires large-offset chunk")?;
                ooff.extend_from_slice(&offset.to_be_bytes());
            }
        }

        let mut chunks = vec![
            (*b"PNAM", pnam),
            (*b"OIDF", oidf),
            (*b"OIDL", oidl),
            (*b"OOFF", ooff),
        ];
        if include_reverse_index {
            let mut pseudo_pack_positions: Vec<usize> = (0..objects.len()).collect();
            pseudo_pack_positions.sort_by(|left, right| {
                let left_object = &objects[*left];
                let right_object = &objects[*right];
                let left_preferred = preferred_pack_id == Some(left_object.pack_id as usize);
                let right_preferred = preferred_pack_id == Some(right_object.pack_id as usize);
                right_preferred
                    .cmp(&left_preferred)
                    .then_with(|| right_object.pack_id.cmp(&left_object.pack_id))
                    .then_with(|| left_object.offset.cmp(&right_object.offset))
            });
            let mut ridx = Vec::with_capacity(objects.len() * 4);
            for position in pseudo_pack_positions {
                let position =
                    u32::try_from(position).map_err(|_| "MIDX reverse index overflow")?;
                ridx.extend_from_slice(&position.to_be_bytes());
            }
            chunks.push((*b"RIDX", ridx));
        }
        if has_large_offsets {
            chunks.push((*b"LOFF", loff));
        }
        let chunk_count = u8::try_from(chunks.len()).map_err(|_| "too many MIDX chunks")?;
        let first_chunk = HEADER_SIZE
            .checked_add((chunks.len() + 1) * 12)
            .ok_or("MIDX chunk table size overflow")?;
        let mut offsets = Vec::with_capacity(chunks.len());
        let mut next_offset = first_chunk;
        for (_, data) in &chunks {
            offsets.push(next_offset);
            next_offset = next_offset
                .checked_add(data.len())
                .ok_or("MIDX file size overflow")?;
        }

        let mut output = Vec::with_capacity(next_offset + hash.size());
        output.extend_from_slice(b"MIDX");
        output.push(1); // MIDX v1 pack names are sorted lexicographically.
        output.push(match hash {
            HashKind::Sha1 => 1,
            HashKind::Sha256 => 2,
        });
        output.push(chunk_count);
        output.push(0); // no incremental MIDX base files
        output.extend_from_slice(&(sorted_packs.len() as u32).to_be_bytes());
        for ((id, _), offset) in chunks.iter().zip(&offsets) {
            output.extend_from_slice(id);
            output.extend_from_slice(&(*offset as u64).to_be_bytes());
        }
        output.extend_from_slice(&[0; 4]);
        output.extend_from_slice(&(next_offset as u64).to_be_bytes());
        for (_, data) in chunks.drain(..) {
            output.extend_from_slice(&data);
        }
        let checksum = hash.digest(&output);
        output.extend_from_slice(&checksum);
        Ok(output)
    }

    pub fn parse(bytes: &[u8], expected_hash: HashKind) -> Result<Self> {
        let hash_size = expected_hash.size();
        if bytes.len() < HEADER_SIZE + 12 + hash_size {
            return Err("truncated multi-pack-index".into());
        }
        let trailer_start = bytes.len() - hash_size;
        if expected_hash.digest(&bytes[..trailer_start]) != bytes[trailer_start..] {
            return Err("multi-pack-index checksum mismatch".into());
        }
        if &bytes[..4] != b"MIDX" {
            return Err("invalid multi-pack-index signature".into());
        }
        let version = bytes[4];
        if version != 1 && version != 2 {
            return Err("unsupported multi-pack-index version".into());
        }
        let hash = match bytes[5] {
            1 => HashKind::Sha1,
            2 => HashKind::Sha256,
            _ => return Err("invalid multi-pack-index hash identifier".into()),
        };
        if hash != expected_hash {
            return Err("multi-pack-index hash kind mismatch".into());
        }
        let chunk_count = usize::from(bytes[6]);
        if bytes[7] != 0 {
            return Err("incremental multi-pack-index is not supported".into());
        }
        let pack_count = read_u32(&bytes[8..12])? as usize;
        let table_rows = chunk_count
            .checked_add(1)
            .ok_or("MIDX chunk count overflow")?;
        let table_size = table_rows
            .checked_mul(12)
            .ok_or("MIDX chunk table size overflow")?;
        let table_end = HEADER_SIZE
            .checked_add(table_size)
            .ok_or("MIDX chunk table size overflow")?;
        if table_end > trailer_start {
            return Err("truncated multi-pack-index chunk table".into());
        }

        let mut chunks: HashMap<[u8; 4], (usize, usize)> = HashMap::with_capacity(chunk_count);
        let mut chunk_rows = Vec::with_capacity(chunk_count);
        let mut previous_offset = table_end as u64;
        for row in 0..table_rows {
            let position = HEADER_SIZE + row * 12;
            let id: [u8; 4] = bytes[position..position + 4].try_into().unwrap();
            let offset = read_u64(&bytes[position + 4..position + 12])?;
            if row == chunk_count {
                if id != [0; 4] || offset != trailer_start as u64 {
                    return Err("invalid multi-pack-index chunk terminator".into());
                }
                continue;
            }
            if id == [0; 4] {
                return Err("premature multi-pack-index chunk terminator".into());
            }
            if offset < previous_offset || offset > trailer_start as u64 {
                return Err("invalid multi-pack-index chunk offset".into());
            }
            let offset_usize = usize::try_from(offset).map_err(|_| "MIDX offset overflow")?;
            chunk_rows.push((id, offset_usize));
            previous_offset = offset;
        }
        for row in 0..chunk_rows.len() {
            let (id, start) = chunk_rows[row];
            let end = chunk_rows
                .get(row + 1)
                .map_or(trailer_start, |(_, next)| *next);
            if start > end || chunks.insert(id, (start, end)).is_some() {
                return Err("invalid or duplicate multi-pack-index chunk".into());
            }
        }

        let pnam = chunk(bytes, &chunks, *b"PNAM")?;
        let pack_names = parse_pack_names(pnam)?;
        if pack_names.len() != pack_count {
            return Err("multi-pack-index pack count mismatch".into());
        }
        if version == 1 && pack_names.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err("version 1 MIDX pack names are not sorted".into());
        }

        let fanout_bytes = chunk(bytes, &chunks, *b"OIDF")?;
        if fanout_bytes.len() != FANOUT_SIZE {
            return Err("invalid multi-pack-index fanout length".into());
        }
        let mut fanout = [0_u32; 256];
        for index in 0..256 {
            fanout[index] = read_u32(&fanout_bytes[index * 4..index * 4 + 4])?;
            if index > 0 && fanout[index] < fanout[index - 1] {
                return Err("invalid multi-pack-index fanout table".into());
            }
        }
        let object_count = fanout[255] as usize;
        let oid_bytes = chunk(bytes, &chunks, *b"OIDL")?;
        if oid_bytes.len()
            != object_count
                .checked_mul(hash_size)
                .ok_or("MIDX object count overflow")?
        {
            return Err("invalid multi-pack-index OID table length".into());
        }
        let offsets_bytes = chunk(bytes, &chunks, *b"OOFF")?;
        if offsets_bytes.len()
            != object_count
                .checked_mul(8)
                .ok_or("MIDX offset table overflow")?
        {
            return Err("invalid multi-pack-index object offset table length".into());
        }
        let large_offsets = chunks.get(b"LOFF").map(|&(start, end)| &bytes[start..end]);
        if let Some(large) = large_offsets
            && !large.len().is_multiple_of(8)
        {
            return Err("invalid multi-pack-index large offset table length".into());
        }

        let mut objects: Vec<ObjectLocation> = Vec::with_capacity(object_count);
        let mut expected_fanout = [0_u32; 256];
        let mut large_seen = large_offsets.map(|bytes| vec![false; bytes.len() / 8]);
        for index in 0..object_count {
            let oid_start = index * hash_size;
            let oid = ObjectId::from_bytes(hash, &oid_bytes[oid_start..oid_start + hash_size])?;
            if index > 0 && objects[index - 1].oid >= oid {
                return Err("multi-pack-index object names are not strictly sorted".into());
            }
            expected_fanout[usize::from(oid.as_bytes()[0])] += 1;
            let offset_start = index * 8;
            let pack_id = read_u32(&offsets_bytes[offset_start..offset_start + 4])?;
            if pack_id as usize >= pack_count {
                return Err("multi-pack-index pack id out of range".into());
            }
            let raw_offset = read_u32(&offsets_bytes[offset_start + 4..offset_start + 8])?;
            let offset = if let Some(large) = large_offsets {
                if raw_offset & 0x8000_0000 != 0 {
                    let large_index = (raw_offset & 0x7fff_ffff) as usize;
                    let position = large_index
                        .checked_mul(8)
                        .ok_or("MIDX large offset overflow")?;
                    let seen = large_seen.as_mut().unwrap();
                    if large_index >= seen.len() || seen[large_index] {
                        return Err("invalid MIDX large offset reference".into());
                    }
                    seen[large_index] = true;
                    read_u64(
                        large
                            .get(position..position + 8)
                            .ok_or("MIDX large offset index out of range")?,
                    )?
                } else {
                    u64::from(raw_offset)
                }
            } else {
                u64::from(raw_offset)
            };
            objects.push(ObjectLocation {
                oid,
                pack_id,
                offset,
            });
        }
        let mut cumulative = 0_u32;
        for (index, value) in expected_fanout.iter_mut().enumerate() {
            cumulative = cumulative
                .checked_add(*value)
                .ok_or("MIDX fanout overflow")?;
            *value = cumulative;
            if fanout[index] != cumulative {
                return Err("invalid multi-pack-index fanout table".into());
            }
        }
        if large_seen.is_some_and(|seen| seen.iter().any(|used| !used)) {
            return Err("unused MIDX large offset entry".into());
        }
        let mut reverse_index = None;
        if let Some(reverse) = chunks.get(b"RIDX") {
            let ridx = &bytes[reverse.0..reverse.1];
            if ridx.len()
                != object_count
                    .checked_mul(4)
                    .ok_or("MIDX reverse index overflow")?
            {
                return Err("invalid multi-pack-index reverse index length".into());
            }
            let mut seen = vec![false; object_count];
            let mut positions = Vec::with_capacity(object_count);
            for row in ridx.as_chunks::<4>().0 {
                let position = read_u32(row)? as usize;
                if position >= object_count || seen[position] {
                    return Err("invalid multi-pack-index reverse index".into());
                }
                seen[position] = true;
                positions.push(position as u32);
            }
            reverse_index = Some(positions);
        }

        Ok(Self {
            version,
            hash,
            pack_names,
            fanout,
            objects,
            reverse_index,
        })
    }

    /// MIDX-index positions in pseudo-pack order, suitable for the RIDX data.
    pub fn bitmap_positions(&self) -> Vec<u32> {
        self.bitmap_positions_for_preferred_pack(None)
    }

    /// Return pseudo-pack positions while prioritizing an optional pack name.
    pub fn bitmap_positions_for_preferred_pack(&self, preferred_pack: Option<&[u8]>) -> Vec<u32> {
        if preferred_pack.is_none()
            && let Some(reverse_index) = &self.reverse_index
        {
            return reverse_index.clone();
        }
        let preferred_pack_id = preferred_pack.and_then(|name| {
            self.pack_names
                .iter()
                .position(|pack_name| pack_name == name)
        });
        let mut positions: Vec<usize> = (0..self.objects.len()).collect();
        positions.sort_by(|left, right| {
            let left_object = &self.objects[*left];
            let right_object = &self.objects[*right];
            let left_preferred = preferred_pack_id == Some(left_object.pack_id as usize);
            let right_preferred = preferred_pack_id == Some(right_object.pack_id as usize);
            right_preferred
                .cmp(&left_preferred)
                .then_with(|| right_object.pack_id.cmp(&left_object.pack_id))
                .then_with(|| left_object.offset.cmp(&right_object.offset))
        });
        positions
            .into_iter()
            .map(|position| position as u32)
            .collect()
    }

    /// Object IDs in the MIDX pseudo-pack order used by reachability bitmaps.
    pub fn bitmap_order(&self) -> Vec<ObjectId> {
        self.bitmap_order_for_preferred_pack(None)
    }

    pub fn bitmap_order_for_preferred_pack(&self, preferred_pack: Option<&[u8]>) -> Vec<ObjectId> {
        self.bitmap_positions_for_preferred_pack(preferred_pack)
            .into_iter()
            .map(|position| self.objects[position as usize].oid)
            .collect()
    }

    pub fn bitmap_order_from_positions(&self, positions: &[u32]) -> Result<Vec<ObjectId>> {
        if positions.len() != self.objects.len() {
            return Err("MIDX reverse index length does not match object count".into());
        }
        positions
            .iter()
            .map(|position| {
                self.objects
                    .get(*position as usize)
                    .map(|object| object.oid)
                    .ok_or_else(|| "MIDX reverse index position is out of range".into())
            })
            .collect()
    }

    pub fn lookup(&self, oid: &ObjectId) -> Option<PackLocation> {
        if oid.kind() != self.hash {
            return None;
        }
        let bytes = oid.as_bytes();
        let bucket = usize::from(bytes[0]);
        let low = if bucket == 0 {
            0
        } else {
            self.fanout[bucket - 1] as usize
        };
        let high = self.fanout[bucket] as usize;
        let index = self.objects[low..high]
            .binary_search_by(|object| object.oid.cmp(oid))
            .ok()?;
        let object = &self.objects[low + index];
        Some(PackLocation {
            pack_id: object.pack_id,
            pack_name: self.pack_names[object.pack_id as usize].clone(),
            offset: object.offset,
            oid: object.oid,
        })
    }
}

fn chunk<'a>(
    bytes: &'a [u8],
    chunks: &HashMap<[u8; 4], (usize, usize)>,
    id: [u8; 4],
) -> Result<&'a [u8]> {
    let (start, end) = chunks
        .get(&id)
        .copied()
        .ok_or("missing multi-pack-index chunk")?;
    bytes
        .get(start..end)
        .ok_or_else(|| "invalid multi-pack-index chunk range".into())
}

fn parse_pack_names(bytes: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut data = bytes;
    while data.last() == Some(&0) {
        data = &data[..data.len() - 1];
    }
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for name in data.split(|byte| *byte == 0) {
        if name.is_empty() {
            return Err("empty name in MIDX pack-name table".into());
        }
        names.push(name.to_vec());
    }
    Ok(names)
}

fn read_u32(bytes: &[u8]) -> Result<u32> {
    let raw: [u8; 4] = bytes.try_into().map_err(|_| "truncated multi-pack-index")?;
    Ok(u32::from_be_bytes(raw))
}

fn read_u64(bytes: &[u8]) -> Result<u64> {
    let raw: [u8; 8] = bytes.try_into().map_err(|_| "truncated multi-pack-index")?;
    Ok(u64::from_be_bytes(raw))
}
