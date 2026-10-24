use std::collections::HashMap;
use std::io::{BufRead, Read};

use flate2::bufread::ZlibDecoder;
use sha2::Digest;

use crate::Result;
use crate::hash::HashKind;
use crate::object::{MAX_OBJECT_SIZE, ObjectKind};
use crate::oid::ObjectId;
use crate::packfile::crc::{crc32_finish, crc32_start, crc32_update};
use crate::packfile::delta::apply_delta;

const MAX_DELTA_SIZE: usize = MAX_OBJECT_SIZE + MAX_OBJECT_SIZE / 64;
const MAX_DELTA_DEPTH: usize = 4095;
const STREAM_BUFFER_SIZE: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseObject {
    pub kind: ObjectKind,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedObject {
    pub oid: ObjectId,
    pub kind: ObjectKind,
    pub data: Vec<u8>,
    pub offset: u64,
    pub crc32: u32,
    pub is_delta: bool,
    pub delta_depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPack {
    pub version: u32,
    pub objects: Vec<ParsedObject>,
    pub checksum: ObjectId,
    pub pack_size: u64,
}

#[derive(Clone, Debug)]
enum BaseRef {
    Offset(u64),
    Object(ObjectId),
}

#[derive(Clone, Debug)]
enum EntryData {
    Full(BaseObject),
    Delta {
        base: BaseRef,
        instructions: Vec<u8>,
    },
}

#[derive(Clone, Debug)]
struct RawEntry {
    offset: u64,
    crc32: u32,
    data: EntryData,
}

/// Parses a pack from any `Read`, retaining decoded objects but not the packed
/// stream. The pack checksum and each entry's CRC are updated as bytes are
/// consumed, so callers can use this directly on a network stream.
pub struct PackParser {
    hash: HashKind,
}

impl PackParser {
    pub fn new(hash: HashKind) -> Self {
        Self { hash }
    }

    pub fn parse<R, F>(&self, reader: R, mut external_base: F) -> Result<ParsedPack>
    where
        R: Read,
        F: FnMut(&ObjectId) -> Result<Option<BaseObject>>,
    {
        let mut stream = PackStream::new(reader, self.hash);
        let mut signature = [0; 4];
        stream.read_exact(&mut signature)?;
        if &signature != b"PACK" {
            return Err("invalid pack signature".into());
        }
        let version = stream.read_u32()?;
        if version != 2 && version != 3 {
            return Err("unsupported pack version".into());
        }
        let count = stream.read_u32()? as usize;

        let mut raw_entries = Vec::new();
        let mut offsets = HashMap::new();
        for _ in 0..count {
            let start = stream.position();
            stream.start_crc();
            let (object_type, size) = read_object_header(&mut stream)?;
            let base = match object_type {
                1..=4 => None,
                6 => {
                    let distance = read_ofs_distance(&mut stream)?;
                    let offset = start
                        .checked_sub(distance)
                        .ok_or("invalid OFS_DELTA base offset")?;
                    if offset < 12 || offset >= start {
                        return Err("invalid OFS_DELTA base offset".into());
                    }
                    Some(BaseRef::Offset(offset))
                }
                7 => {
                    let mut raw_oid = vec![0; self.hash.size()];
                    stream.read_exact(&mut raw_oid)?;
                    Some(BaseRef::Object(ObjectId::from_bytes(self.hash, &raw_oid)?))
                }
                _ => return Err(format!("invalid packed object type {object_type}").into()),
            };

            let max_size = if base.is_some() {
                MAX_DELTA_SIZE
            } else {
                MAX_OBJECT_SIZE
            };
            if size > max_size {
                return Err("packed object exceeds safety limit".into());
            }
            let inflated = inflate_member(&mut stream, max_size)?;
            if inflated.len() != size {
                return Err("incorrect packed object uncompressed size".into());
            }
            let data = match base {
                None => EntryData::Full(BaseObject {
                    kind: object_kind(object_type)?,
                    data: inflated,
                }),
                Some(base) => EntryData::Delta {
                    base,
                    instructions: inflated,
                },
            };
            let crc32 = stream.finish_crc();
            if offsets.insert(start, raw_entries.len()).is_some() {
                return Err("duplicate pack entry offset".into());
            }
            raw_entries.push(RawEntry {
                offset: start,
                crc32,
                data,
            });
        }

        let pack_size = stream
            .position()
            .checked_add(self.hash.size() as u64)
            .ok_or("pack size overflow")?;
        let checksum = stream.stop_hash();
        let mut trailer = vec![0; self.hash.size()];
        stream.read_exact(&mut trailer)?;
        let expected_checksum = ObjectId::from_bytes(self.hash, &trailer)?;
        if checksum != expected_checksum {
            return Err("pack checksum mismatch".into());
        }

        let mut objects: Vec<Option<ParsedObject>> = vec![None; count];
        let mut oid_map = HashMap::new();
        for (index, entry) in raw_entries.iter().enumerate() {
            if let EntryData::Full(object) = &entry.data {
                let oid = object_id(self.hash, object)?;
                oid_map.entry(oid).or_insert(index);
                objects[index] = Some(ParsedObject {
                    oid,
                    kind: object.kind,
                    data: object.data.clone(),
                    offset: entry.offset,
                    crc32: entry.crc32,
                    is_delta: false,
                    delta_depth: 0,
                });
            }
        }

        let mut external_cache: HashMap<ObjectId, Option<BaseObject>> = HashMap::new();
        let mut states = vec![0_u8; count];
        let mut progress = true;
        while objects.iter().any(Option::is_none) && progress {
            progress = false;
            for index in 0..count {
                if objects[index].is_none()
                    && resolve_entry(
                        index,
                        &raw_entries,
                        &offsets,
                        &mut objects,
                        &mut oid_map,
                        &mut states,
                        &mut external_cache,
                        &mut external_base,
                        self.hash,
                    )?
                {
                    progress = true;
                }
            }
        }
        if objects.iter().any(Option::is_none) {
            return Err("delta chain cycle or missing REF_DELTA base".into());
        }
        let objects = objects.into_iter().map(Option::unwrap).collect();
        Ok(ParsedPack {
            version,
            objects,
            checksum: expected_checksum,
            pack_size,
        })
    }
}

struct PackStream<R> {
    reader: R,
    buffer: [u8; STREAM_BUFFER_SIZE],
    buffer_start: usize,
    buffer_end: usize,
    position: u64,
    hash: HashState,
    hash_active: bool,
    crc_active: bool,
    crc_state: u32,
}

impl<R: Read> PackStream<R> {
    fn new(reader: R, hash: HashKind) -> Self {
        Self {
            reader,
            buffer: [0; STREAM_BUFFER_SIZE],
            buffer_start: 0,
            buffer_end: 0,
            position: 0,
            hash: HashState::new(hash),
            hash_active: true,
            crc_active: false,
            crc_state: crc32_start(),
        }
    }

    fn position(&self) -> u64 {
        self.position
    }

    fn start_crc(&mut self) {
        self.crc_state = crc32_start();
        self.crc_active = true;
    }

    fn finish_crc(&mut self) -> u32 {
        self.crc_active = false;
        crc32_finish(self.crc_state)
    }

    fn stop_hash(&mut self) -> ObjectId {
        self.hash_active = false;
        self.hash.finish()
    }

    fn read_u32(&mut self) -> Result<u32> {
        let mut raw = [0; 4];
        self.read_exact(&mut raw)?;
        Ok(u32::from_be_bytes(raw))
    }
}

impl<R: Read> BufRead for PackStream<R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.buffer_start == self.buffer_end {
            self.buffer_start = 0;
            self.buffer_end = self.reader.read(&mut self.buffer)?;
        }
        Ok(&self.buffer[self.buffer_start..self.buffer_end])
    }

    fn consume(&mut self, amount: usize) {
        let amount = amount.min(self.buffer_end - self.buffer_start);
        let consumed = &self.buffer[self.buffer_start..self.buffer_start + amount];
        if self.hash_active {
            self.hash.update(consumed);
        }
        if self.crc_active {
            for &byte in consumed {
                self.crc_state = crc32_update(self.crc_state, byte);
            }
        }
        self.position = self.position.saturating_add(amount as u64);
        self.buffer_start += amount;
    }
}

impl<R: Read> Read for PackStream<R> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let available = self.fill_buf()?;
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

enum HashState {
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
}

impl HashState {
    fn new(kind: HashKind) -> Self {
        match kind {
            HashKind::Sha1 => Self::Sha1(sha1::Sha1::new()),
            HashKind::Sha256 => Self::Sha256(sha2::Sha256::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(hash) => hash.update(bytes),
            Self::Sha256(hash) => hash.update(bytes),
        }
    }

    fn finish(&self) -> ObjectId {
        let (kind, digest) = match self {
            Self::Sha1(hash) => (HashKind::Sha1, hash.clone().finalize().to_vec()),
            Self::Sha256(hash) => (HashKind::Sha256, hash.clone().finalize().to_vec()),
        };
        ObjectId::from_bytes(kind, &digest).expect("digest length matches hash kind")
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_entry<F>(
    index: usize,
    entries: &[RawEntry],
    offsets: &HashMap<u64, usize>,
    objects: &mut [Option<ParsedObject>],
    oid_map: &mut HashMap<ObjectId, usize>,
    states: &mut [u8],
    external_cache: &mut HashMap<ObjectId, Option<BaseObject>>,
    external_base: &mut F,
    hash: HashKind,
) -> Result<bool>
where
    F: FnMut(&ObjectId) -> Result<Option<BaseObject>>,
{
    if objects[index].is_some() {
        return Ok(true);
    }
    if states[index] == 1 {
        return Err("delta chain cycle detected".into());
    }
    states[index] = 1;
    match &entries[index].data {
        EntryData::Full(_) => unreachable!("full entries were resolved before deltas"),
        EntryData::Delta { base, instructions } => {
            let base_object = match base {
                BaseRef::Offset(offset) => {
                    let base_index = offsets
                        .get(offset)
                        .copied()
                        .ok_or("OFS_DELTA base does not point to a pack object")?;
                    if !resolve_entry(
                        base_index,
                        entries,
                        offsets,
                        objects,
                        oid_map,
                        states,
                        external_cache,
                        external_base,
                        hash,
                    )? {
                        states[index] = 0;
                        return Ok(false);
                    }
                    let object = objects[base_index].as_ref().unwrap();
                    (
                        BaseObject {
                            kind: object.kind,
                            data: object.data.clone(),
                        },
                        object.delta_depth,
                    )
                }
                BaseRef::Object(oid) => {
                    if let Some(base_index) = oid_map.get(oid).copied() {
                        if !resolve_entry(
                            base_index,
                            entries,
                            offsets,
                            objects,
                            oid_map,
                            states,
                            external_cache,
                            external_base,
                            hash,
                        )? {
                            states[index] = 0;
                            return Ok(false);
                        }
                        let object = objects[base_index].as_ref().unwrap();
                        (
                            BaseObject {
                                kind: object.kind,
                                data: object.data.clone(),
                            },
                            object.delta_depth,
                        )
                    } else {
                        if !external_cache.contains_key(oid) {
                            external_cache.insert(*oid, external_base(oid)?);
                        }
                        match external_cache.get(oid).and_then(Option::as_ref) {
                            Some(object) => {
                                if object_id(hash, object)? != *oid {
                                    return Err("external REF_DELTA base object id mismatch".into());
                                }
                                (object.clone(), 0)
                            }
                            None => {
                                states[index] = 0;
                                return Ok(false);
                            }
                        }
                    }
                }
            };
            let depth = base_object
                .1
                .checked_add(1)
                .ok_or("pack delta depth overflow")?;
            if depth > MAX_DELTA_DEPTH {
                return Err("pack delta depth limit exceeded".into());
            }
            let data = apply_delta(&base_object.0.data, instructions)?;
            let object = BaseObject {
                kind: base_object.0.kind,
                data,
            };
            let oid = object_id(hash, &object)?;
            objects[index] = Some(ParsedObject {
                oid,
                kind: object.kind,
                data: object.data,
                offset: entries[index].offset,
                crc32: entries[index].crc32,
                is_delta: true,
                delta_depth: depth,
            });
            oid_map.entry(oid).or_insert(index);
            states[index] = 2;
            Ok(true)
        }
    }
}

fn read_object_header<R: Read>(reader: &mut R) -> Result<(u8, usize)> {
    let mut raw = [0];
    reader.read_exact(&mut raw)?;
    let first = raw[0];
    let object_type = (first >> 4) & 7;
    let mut size = u64::from(first & 0x0f);
    let mut shift = 4_u32;
    let mut byte = first;
    while byte & 0x80 != 0 {
        reader.read_exact(&mut raw)?;
        byte = raw[0];
        let part = u64::from(byte & 0x7f);
        if shift >= 64 || part > (u64::MAX >> shift) {
            return Err("pack object size overflow".into());
        }
        size = size
            .checked_add(part << shift)
            .ok_or("pack object size overflow")?;
        shift = shift.checked_add(7).ok_or("pack object size overflow")?;
    }
    let size = usize::try_from(size).map_err(|_| "pack object size overflow")?;
    Ok((object_type, size))
}

fn read_ofs_distance<R: Read>(reader: &mut R) -> Result<u64> {
    let mut raw = [0];
    reader.read_exact(&mut raw)?;
    let mut byte = raw[0];
    let mut distance = u64::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        reader.read_exact(&mut raw)?;
        byte = raw[0];
        distance = distance
            .checked_add(1)
            .and_then(|value| value.checked_mul(128))
            .and_then(|value| value.checked_add(u64::from(byte & 0x7f)))
            .ok_or("OFS_DELTA base offset overflow")?;
    }
    if distance == 0 {
        return Err("invalid OFS_DELTA base distance".into());
    }
    Ok(distance)
}

fn inflate_member<R: BufRead>(reader: &mut R, limit: usize) -> Result<Vec<u8>> {
    let decoder = ZlibDecoder::new(reader);
    let mut output = Vec::new();
    decoder
        .take(limit as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|error| format!("zlib decompression failed: {error}"))?;
    if output.len() > limit {
        return Err("inflated pack object exceeds safety limit".into());
    }
    Ok(output)
}

fn object_kind(object_type: u8) -> Result<ObjectKind> {
    match object_type {
        1 => Ok(ObjectKind::Commit),
        2 => Ok(ObjectKind::Tree),
        3 => Ok(ObjectKind::Blob),
        4 => Ok(ObjectKind::Tag),
        _ => Err("invalid undeltified packed object type".into()),
    }
}

fn object_id(hash: HashKind, object: &BaseObject) -> Result<ObjectId> {
    let mut encoded = format!("{} {}\0", object.kind.as_str(), object.data.len()).into_bytes();
    encoded.extend_from_slice(&object.data);
    ObjectId::from_bytes(hash, &hash.digest(&encoded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_ref_delta_cycles() {
        let oid_a = ObjectId::from_bytes(HashKind::Sha1, &[1; 20]).unwrap();
        let oid_b = ObjectId::from_bytes(HashKind::Sha1, &[2; 20]).unwrap();
        let entries = vec![
            RawEntry {
                offset: 12,
                crc32: 0,
                data: EntryData::Delta {
                    base: BaseRef::Object(oid_b),
                    instructions: Vec::new(),
                },
            },
            RawEntry {
                offset: 20,
                crc32: 0,
                data: EntryData::Delta {
                    base: BaseRef::Object(oid_a),
                    instructions: Vec::new(),
                },
            },
        ];
        let offsets = HashMap::from([(12, 0), (20, 1)]);
        let mut objects = vec![None, None];
        let mut oid_map = HashMap::from([(oid_a, 0), (oid_b, 1)]);
        let mut states = vec![0; 2];
        let mut external_cache = HashMap::new();
        let mut lookup = |_: &ObjectId| -> Result<Option<BaseObject>> { Ok(None) };
        let error = resolve_entry(
            0,
            &entries,
            &offsets,
            &mut objects,
            &mut oid_map,
            &mut states,
            &mut external_cache,
            &mut lookup,
            HashKind::Sha1,
        )
        .unwrap_err();
        assert!(error.to_string().contains("cycle"));
    }
}
