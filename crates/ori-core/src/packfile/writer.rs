use std::collections::{HashMap, HashSet};
use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;

use crate::Result;
use crate::hash::HashKind;
use crate::object::{MAX_OBJECT_SIZE, ObjectKind};
use crate::oid::ObjectId;
use crate::packfile::delta::DeltaIndex;

#[derive(Clone, Debug)]
pub struct PackInputObject {
    pub kind: ObjectKind,
    pub data: Vec<u8>,
    pub name_hash: u32,
    pub preferred_base: Option<ObjectId>,
}

impl PackInputObject {
    pub fn new(kind: ObjectKind, data: Vec<u8>) -> Self {
        Self {
            kind,
            data,
            name_hash: 0,
            preferred_base: None,
        }
    }

    pub fn with_name_hash(mut self, name_hash: u32) -> Self {
        self.name_hash = name_hash;
        self
    }

    pub fn with_preferred_base(mut self, base: ObjectId) -> Self {
        self.preferred_base = Some(base);
        self
    }

    pub fn oid(&self, hash: HashKind) -> Result<ObjectId> {
        object_id(hash, self.kind, &self.data)
    }
}

#[derive(Clone, Debug)]
pub struct PackWriteOptions {
    pub compression: u32,
    pub window: usize,
    pub depth: usize,
    pub delta_base_offset: bool,
}

impl Default for PackWriteOptions {
    fn default() -> Self {
        Self {
            compression: 6,
            window: 10,
            depth: 50,
            delta_base_offset: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenPack {
    pub bytes: Vec<u8>,
    pub checksum: ObjectId,
    pub object_ids: Vec<ObjectId>,
}

pub struct PackWriter {
    hash: HashKind,
    options: PackWriteOptions,
}

impl PackWriter {
    pub fn new(hash: HashKind, options: PackWriteOptions) -> Self {
        Self { hash, options }
    }

    pub fn write(&self, inputs: &[PackInputObject]) -> Result<WrittenPack> {
        if inputs.len() > u32::MAX as usize {
            return Err("too many objects for pack".into());
        }
        if self.options.compression > 9 {
            return Err("invalid pack compression level".into());
        }
        if self.options.depth > 4095 {
            return Err("pack delta depth exceeds 4095".into());
        }

        let mut objects = Vec::with_capacity(inputs.len());
        let mut seen = HashSet::with_capacity(inputs.len());
        for (original, input) in inputs.iter().enumerate() {
            if input.data.len() > MAX_OBJECT_SIZE {
                return Err("pack object exceeds safety limit".into());
            }
            if input
                .preferred_base
                .is_some_and(|base| base.kind() != self.hash)
            {
                return Err("preferred delta base hash kind mismatch".into());
            }
            let oid = input.oid(self.hash)?;
            if seen.insert(oid) {
                objects.push(OrderedObject {
                    original,
                    oid,
                    input,
                });
            }
        }
        objects.sort_by(|left, right| {
            kind_number(left.input.kind)
                .cmp(&kind_number(right.input.kind))
                .then_with(|| left.input.name_hash.cmp(&right.input.name_hash))
                .then_with(|| right.input.data.len().cmp(&left.input.data.len()))
                .then_with(|| left.oid.cmp(&right.oid))
                .then_with(|| left.original.cmp(&right.original))
        });

        let mut output = Vec::new();
        output.extend_from_slice(b"PACK");
        output.extend_from_slice(&2_u32.to_be_bytes());
        output.extend_from_slice(&(objects.len() as u32).to_be_bytes());
        let mut written: Vec<WrittenObject<'_>> = Vec::with_capacity(objects.len());
        let mut base_indexes = HashMap::new();
        for ordered in &objects {
            let full_compressed = compress(&ordered.input.data, self.options.compression)?;
            let full_header =
                encode_object_header(kind_number(ordered.input.kind), ordered.input.data.len());
            let full_size = full_header.len() + full_compressed.len();
            let start_offset = output.len() as u64;

            let best = self.find_delta(
                ordered,
                &written,
                &mut base_indexes,
                start_offset,
                full_size,
            )?;
            let depth = if let Some(candidate) = best {
                let entry_type = if self.options.delta_base_offset { 6 } else { 7 };
                let header = encode_object_header(entry_type, candidate.delta.len());
                output.extend_from_slice(&header);
                if self.options.delta_base_offset {
                    let distance = start_offset
                        .checked_sub(written[candidate.base_index].offset)
                        .ok_or("delta base is not before delta object")?;
                    output.extend_from_slice(&encode_ofs_distance(distance)?);
                } else {
                    output.extend_from_slice(written[candidate.base_index].oid.as_bytes());
                }
                output.extend_from_slice(&candidate.compressed);
                written[candidate.base_index].depth + 1
            } else {
                output.extend_from_slice(&full_header);
                output.extend_from_slice(&full_compressed);
                0
            };
            written.push(WrittenObject {
                oid: ordered.oid,
                offset: start_offset,
                depth,
                input: ordered.input,
            });
        }

        let checksum = ObjectId::from_bytes(self.hash, &self.hash.digest(&output))?;
        output.extend_from_slice(checksum.as_bytes());
        Ok(WrittenPack {
            bytes: output,
            checksum,
            object_ids: written.into_iter().map(|object| object.oid).collect(),
        })
    }

    fn find_delta<'a>(
        &self,
        object: &OrderedObject<'_>,
        written: &[WrittenObject<'a>],
        base_indexes: &mut HashMap<usize, DeltaIndex<'a>>,
        offset: u64,
        full_size: usize,
    ) -> Result<Option<DeltaCandidate>> {
        if self.options.window == 0 || self.options.depth == 0 || written.is_empty() {
            return Ok(None);
        }
        let first = written.len().saturating_sub(self.options.window);
        base_indexes.retain(|base_index, _| *base_index >= first);
        let mut best: Option<DeltaCandidate> = None;
        let mut best_size = full_size;
        let mut best_preferred = false;
        for base_index in (first..written.len()).rev() {
            let base_ref = &written[base_index];
            if base_ref.depth >= self.options.depth {
                continue;
            }
            let base = &base_ref.input;
            if base.kind != object.input.kind {
                continue;
            }
            let index = match base_indexes.entry(base_index) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(DeltaIndex::new(&base.data)?)
                }
            };
            let delta = index.encode(&object.input.data)?;
            let compressed = compress(&delta, self.options.compression)?;
            let delta_header = encode_object_header(
                if self.options.delta_base_offset { 6 } else { 7 },
                delta.len(),
            );
            let base_header_size = if self.options.delta_base_offset {
                let distance = offset
                    .checked_sub(base_ref.offset)
                    .ok_or("delta base is not before delta object")?;
                encode_ofs_distance(distance)?.len()
            } else {
                self.hash.size()
            };
            let size = delta_header.len() + base_header_size + compressed.len();
            let preferred = object.input.preferred_base == Some(base_ref.oid);
            let improves =
                (preferred && !best_preferred) || (preferred == best_preferred && size < best_size);
            if size + 2 <= full_size && improves {
                best_size = size;
                best_preferred = preferred;
                best = Some(DeltaCandidate {
                    base_index,
                    delta,
                    compressed,
                });
            }
        }
        Ok(best)
    }
}

#[derive(Clone, Copy)]
struct OrderedObject<'a> {
    original: usize,
    oid: ObjectId,
    input: &'a PackInputObject,
}

#[derive(Clone)]
struct WrittenObject<'a> {
    oid: ObjectId,
    offset: u64,
    depth: usize,
    input: &'a PackInputObject,
}

struct DeltaCandidate {
    base_index: usize,
    delta: Vec<u8>,
    compressed: Vec<u8>,
}

fn object_id(hash: HashKind, kind: ObjectKind, data: &[u8]) -> Result<ObjectId> {
    let mut encoded = format!("{} {}\0", kind.as_str(), data.len()).into_bytes();
    encoded.extend_from_slice(data);
    ObjectId::from_bytes(hash, &hash.digest(&encoded))
}

fn kind_number(kind: ObjectKind) -> u8 {
    match kind {
        ObjectKind::Commit => 1,
        ObjectKind::Tree => 2,
        ObjectKind::Blob => 3,
        ObjectKind::Tag => 4,
    }
}

fn encode_object_header(object_type: u8, mut size: usize) -> Vec<u8> {
    let mut first = (object_type << 4) | (size & 0x0f) as u8;
    size >>= 4;
    let mut output = Vec::new();
    if size != 0 {
        first |= 0x80;
    }
    output.push(first);
    while size != 0 {
        let mut byte = (size & 0x7f) as u8;
        size >>= 7;
        if size != 0 {
            byte |= 0x80;
        }
        output.push(byte);
    }
    output
}

fn encode_ofs_distance(mut distance: u64) -> Result<Vec<u8>> {
    if distance == 0 {
        return Err("invalid zero OFS_DELTA distance".into());
    }
    let mut bytes = vec![(distance & 0x7f) as u8];
    while distance > 0x7f {
        distance = (distance >> 7) - 1;
        bytes.push(((distance & 0x7f) as u8) | 0x80);
    }
    bytes.reverse();
    Ok(bytes)
}

fn compress(bytes: &[u8], level: u32) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(level));
    encoder
        .write_all(bytes)
        .map_err(|error| error.to_string())?;
    encoder.finish().map_err(|error| error.to_string().into())
}
