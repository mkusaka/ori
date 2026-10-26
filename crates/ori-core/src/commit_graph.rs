use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::ObjectId;
use crate::Result;
use crate::hash::HashKind;

#[derive(Clone, Debug)]
pub(crate) struct CommitGraphEntry {
    pub tree: ObjectId,
    pub parents: Vec<ObjectId>,
    pub generation: u32,
    pub committer_timestamp: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct CommitGraph {
    entries: HashMap<ObjectId, CommitGraphEntry>,
}

#[derive(Debug)]
struct RawEntry {
    oid: ObjectId,
    tree: ObjectId,
    parents: Vec<u32>,
    generation: u32,
    committer_timestamp: i64,
}

impl CommitGraph {
    pub(crate) fn load(objects: &Path, hash: HashKind) -> Result<Option<Self>> {
        let single = objects.join("info/commit-graph");
        if single.is_file() {
            return parse(&fs::read(single).map_err(|error| error.to_string())?, hash).map(Some);
        }
        let graph_dir = objects.join("info/commit-graphs");
        let chain_path = graph_dir.join("commit-graph-chain");
        if !chain_path.is_file() {
            return Ok(None);
        }
        let chain = fs::read_to_string(chain_path).map_err(|error| error.to_string())?;
        let mut raw_entries = Vec::new();
        for checksum in chain.lines().filter(|line| !line.is_empty()) {
            let path = graph_dir.join(format!("graph-{checksum}.graph"));
            let bytes = fs::read(path).map_err(|error| error.to_string())?;
            let layer = parse_raw(&bytes, hash)?;
            raw_entries.extend(layer);
        }
        Ok(Some(resolve(raw_entries)?))
    }

    pub(crate) fn get(&self, oid: &ObjectId) -> Option<&CommitGraphEntry> {
        self.entries.get(oid)
    }
}

fn parse(bytes: &[u8], hash: HashKind) -> Result<CommitGraph> {
    resolve(parse_raw(bytes, hash)?)
}

fn parse_raw(bytes: &[u8], hash: HashKind) -> Result<Vec<RawEntry>> {
    let hash_size = hash.size();
    if bytes.len() < 8 + 12 + hash_size || &bytes[..4] != b"CGPH" || bytes[4] != 1 {
        return Err("invalid commit-graph header".into());
    }
    let hash_version = match bytes[5] {
        1 => HashKind::Sha1,
        2 => HashKind::Sha256,
        _ => return Err("unsupported commit-graph hash version".into()),
    };
    if hash_version != hash {
        return Err("commit-graph hash kind mismatch".into());
    }
    let chunk_count = usize::from(bytes[6]);
    let table_end = 8_usize
        .checked_add(
            (chunk_count + 1)
                .checked_mul(12)
                .ok_or("commit-graph chunk table overflow")?,
        )
        .ok_or("commit-graph chunk table overflow")?;
    let trailer_start = bytes
        .len()
        .checked_sub(hash_size)
        .ok_or("truncated commit-graph")?;
    if table_end > trailer_start || hash.digest(&bytes[..trailer_start]) != bytes[trailer_start..] {
        return Err("commit-graph checksum mismatch or truncated chunk table".into());
    }
    let mut chunks = HashMap::<[u8; 4], (usize, usize)>::new();
    for row in 0..chunk_count {
        let position = 8 + row * 12;
        let id: [u8; 4] = bytes[position..position + 4]
            .try_into()
            .map_err(|_| "truncated commit-graph chunk table")?;
        let start = usize::try_from(u64::from_be_bytes(
            bytes[position + 4..position + 12]
                .try_into()
                .map_err(|_| "truncated commit-graph chunk offset")?,
        ))
        .map_err(|_| "commit-graph chunk offset overflow")?;
        let next_position = position + 12;
        let end = usize::try_from(u64::from_be_bytes(
            bytes[next_position + 4..next_position + 12]
                .try_into()
                .map_err(|_| "truncated commit-graph chunk offset")?,
        ))
        .map_err(|_| "commit-graph chunk offset overflow")?;
        if start < table_end || end < start || end > trailer_start {
            return Err("invalid commit-graph chunk boundaries".into());
        }
        if chunks.insert(id, (start, end)).is_some() {
            return Err("duplicate commit-graph chunk".into());
        }
    }
    let chunk = |name: &[u8; 4]| -> Result<&[u8]> {
        let (start, end) = chunks
            .get(name)
            .copied()
            .ok_or("missing commit-graph chunk")?;
        bytes
            .get(start..end)
            .ok_or_else(|| "invalid commit-graph chunk".into())
    };
    let fanout = chunk(b"OIDF")?;
    if fanout.len() != 256 * 4 {
        return Err("invalid commit-graph fanout chunk".into());
    }
    let count = read_u32(&fanout[255 * 4..256 * 4])? as usize;
    let oids = chunk(b"OIDL")?;
    if oids.len()
        != count
            .checked_mul(hash_size)
            .ok_or("commit-graph OID count overflow")?
    {
        return Err("invalid commit-graph OID lookup chunk".into());
    }
    let cdat = chunk(b"CDAT")?;
    let stride = hash_size + 16;
    if cdat.len()
        != count
            .checked_mul(stride)
            .ok_or("commit-graph data size overflow")?
    {
        return Err("invalid commit-graph data chunk".into());
    }
    let edge = chunks.get(b"EDGE").map(|(start, end)| &bytes[*start..*end]);
    let mut entries: Vec<RawEntry> = Vec::with_capacity(count);
    for index in 0..count {
        let oid_start = index * hash_size;
        let oid = ObjectId::from_bytes(hash, &oids[oid_start..oid_start + hash_size])?;
        if index > 0 && entries[index - 1].oid >= oid {
            return Err("commit-graph object IDs are not sorted".into());
        }
        let start = index * stride;
        let tree = ObjectId::from_bytes(hash, &cdat[start..start + hash_size])?;
        let p1 = read_u32(&cdat[start + hash_size..start + hash_size + 4])?;
        let p2 = read_u32(&cdat[start + hash_size + 4..start + hash_size + 8])?;
        let generation_time = read_u32(&cdat[start + hash_size + 8..start + hash_size + 12])?;
        let generation = generation_time >> 2;
        let timestamp_low = read_u32(&cdat[start + hash_size + 12..start + hash_size + 16])?;
        let committer_timestamp =
            ((((generation_time & 0x3) as u64) << 32) | u64::from(timestamp_low)) as i64;
        let mut parents = Vec::new();
        if p1 != 0x7000_0000 {
            parents.push(p1);
        }
        if p2 & 0x8000_0000 != 0 {
            let edge = edge.ok_or("missing commit-graph edge list")?;
            let mut position = (p2 & 0x7fff_ffff) as usize;
            loop {
                let byte_position = position
                    .checked_mul(4)
                    .ok_or("commit-graph edge offset overflow")?;
                let value = read_u32(
                    edge.get(byte_position..byte_position + 4)
                        .ok_or("commit-graph edge position out of range")?,
                )?;
                parents.push(value & 0x7fff_ffff);
                position += 1;
                if value & 0x8000_0000 != 0 {
                    break;
                }
            }
        } else if p2 != 0x7000_0000 {
            parents.push(p2);
        }
        entries.push(RawEntry {
            oid,
            tree,
            parents,
            generation,
            committer_timestamp,
        });
    }
    Ok(entries)
}

fn resolve(raw_entries: Vec<RawEntry>) -> Result<CommitGraph> {
    let ids = raw_entries
        .iter()
        .map(|entry| entry.oid)
        .collect::<Vec<_>>();
    let mut entries = HashMap::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let parents = raw
            .parents
            .into_iter()
            .map(|position| {
                ids.get(position as usize)
                    .copied()
                    .ok_or_else(|| "commit-graph parent position out of range".into())
            })
            .collect::<Result<Vec<_>>>()?;
        entries.insert(
            raw.oid,
            CommitGraphEntry {
                tree: raw.tree,
                parents,
                generation: raw.generation,
                committer_timestamp: raw.committer_timestamp,
            },
        );
    }
    Ok(CommitGraph { entries })
}

fn read_u32(bytes: &[u8]) -> Result<u32> {
    let bytes: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "truncated commit-graph integer")?;
    Ok(u32::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commit_graph_parents_tree_and_generation() {
        let hash = HashKind::Sha1;
        let first = ObjectId::null(hash);
        let second = ObjectId::from_hex(hash, "ffffffffffffffffffffffffffffffffffffffff").unwrap();
        let tree = ObjectId::from_hex(hash, "1111111111111111111111111111111111111111").unwrap();
        let mut fanout = Vec::with_capacity(256 * 4);
        for bucket in 0..256 {
            let count = if bucket < 255 { 1 } else { 2 };
            fanout.extend_from_slice(&(count_u32(count)).to_be_bytes());
        }
        let mut oid_lookup = Vec::new();
        oid_lookup.extend_from_slice(first.as_bytes());
        oid_lookup.extend_from_slice(second.as_bytes());
        let mut commit_data = Vec::new();
        for (parent, generation) in [(0x7000_0000_u32, 1_u32), (0, 2)] {
            commit_data.extend_from_slice(tree.as_bytes());
            commit_data.extend_from_slice(&parent.to_be_bytes());
            commit_data.extend_from_slice(&0x7000_0000_u32.to_be_bytes());
            commit_data.extend_from_slice(&(generation << 2).to_be_bytes());
            commit_data.extend_from_slice(&0_u32.to_be_bytes());
        }
        let bytes = encode_graph(
            hash,
            vec![
                (*b"CDAT", commit_data),
                (*b"OIDF", fanout),
                (*b"OIDL", oid_lookup),
            ],
        );
        let graph = parse(&bytes, hash).unwrap();
        assert_eq!(graph.get(&first).unwrap().tree, tree);
        assert!(graph.get(&first).unwrap().parents.is_empty());
        assert_eq!(graph.get(&second).unwrap().parents, vec![first]);
        assert_eq!(graph.get(&second).unwrap().generation, 2);
        assert_eq!(graph.get(&first).unwrap().committer_timestamp, 0);
    }

    fn count_u32(value: usize) -> u32 {
        u32::try_from(value).unwrap()
    }

    fn encode_graph(hash: HashKind, mut chunks: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
        chunks.sort_by_key(|(id, _)| *id);
        let mut output = vec![b'C', b'G', b'P', b'H', 1, 1, chunks.len() as u8, 0];
        let mut offset = 8 + (chunks.len() + 1) * 12;
        for (id, data) in &chunks {
            output.extend_from_slice(id);
            output.extend_from_slice(&(offset as u64).to_be_bytes());
            offset += data.len();
        }
        output.extend_from_slice(&[0; 4]);
        output.extend_from_slice(&(offset as u64).to_be_bytes());
        for (_, data) in chunks {
            output.extend_from_slice(&data);
        }
        output.extend_from_slice(&hash.digest(&output));
        output
    }
}
