//! Reader for Git's commit-graph files, used to avoid inflating every commit
//! merely to discover its parents and root tree during history walks.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use crate::config::{Config, is_true};
use crate::hash::HashKind;
use crate::repo::Repository;
use crate::{ObjectId, Result};

#[derive(Clone, Debug)]
pub(crate) struct GraphCommit {
    pub tree: ObjectId,
    pub parents: Vec<ObjectId>,
    pub committer_timestamp: i64,
    pub bloom: Option<BloomFilter>,
}

#[derive(Clone, Debug)]
pub(crate) struct BloomFilter {
    data: Arc<Vec<u8>>,
    start: usize,
    end: usize,
    version: u32,
    hashes: u32,
}

impl BloomFilter {
    pub fn might_contain(&self, path: &[u8]) -> bool {
        if self.version != 2 {
            return true;
        }
        let filter = &self.data[self.start..self.end];
        if filter.is_empty() {
            return false;
        }
        let bit_count = filter.len() * 8;
        let first = murmur3(path, 0x293a_e76f);
        let second = murmur3(path, 0x07e6_46e2);
        (0..self.hashes).all(|index| {
            let bit = first.wrapping_add(index.wrapping_mul(second)) as usize % bit_count;
            filter[bit / 8] & (1 << (bit % 8)) != 0
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CommitGraph {
    commits: HashMap<ObjectId, GraphCommit>,
}

impl CommitGraph {
    pub fn load(repo: &Repository) -> Option<Self> {
        if Config::read_all(Some(repo))
            .ok()?
            .value("core.commitgraph")
            .is_some_and(|value| !is_true(value))
            || shallow_or_replaced(repo)
        {
            return None;
        }
        let object_dirs = repo.object_directories().ok()?;
        for objects in object_dirs {
            let graph = load_from_dir(&objects, repo.hash);
            if let Some(graph) = graph {
                return Some(graph);
            }
        }
        None
    }

    pub fn get(&self, oid: &ObjectId) -> Option<&GraphCommit> {
        self.commits.get(oid)
    }
}

#[derive(Default)]
struct RawCommit {
    oid: Option<ObjectId>,
    tree: Option<ObjectId>,
    parents: Vec<usize>,
    committer_timestamp: Option<i64>,
    bloom: Option<BloomFilter>,
}

fn load_from_dir(objects: &Path, hash: HashKind) -> Option<CommitGraph> {
    let info = objects.join("info");
    let chain = info.join("commit-graphs/commit-graph-chain");
    let paths = if chain.is_file() {
        let content = fs::read_to_string(chain).ok()?;
        content
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                info.join("commit-graphs")
                    .join(format!("graph-{line}.graph"))
            })
            .collect::<Vec<_>>()
    } else {
        let single = info.join("commit-graph");
        single.is_file().then_some(single).into_iter().collect()
    };
    if paths.is_empty() {
        return None;
    }

    let mut raw = Vec::<RawCommit>::new();
    for (base_graphs, path) in paths.into_iter().enumerate() {
        let bytes = fs::read(path).ok()?;
        let parsed = parse_graph(&bytes, hash, raw.len(), base_graphs).ok()?;
        raw.extend(parsed);
    }
    let oids = raw
        .iter()
        .map(|commit| commit.oid)
        .collect::<Option<Vec<_>>>()?;
    let mut commits = HashMap::with_capacity(raw.len());
    for (position, commit) in raw.into_iter().enumerate() {
        let oid = oids[position];
        let tree = commit.tree?;
        let parents = commit
            .parents
            .into_iter()
            .map(|parent| oids.get(parent).copied())
            .collect::<Option<Vec<_>>>()?;
        commits.insert(
            oid,
            GraphCommit {
                tree,
                parents,
                committer_timestamp: commit.committer_timestamp?,
                bloom: commit.bloom,
            },
        );
    }
    Some(CommitGraph { commits })
}

fn parse_graph(
    bytes: &[u8],
    hash: HashKind,
    base_position: usize,
    base_graphs: usize,
) -> Result<Vec<RawCommit>> {
    let minimum = 8 + hash.size();
    if bytes.len() < minimum
        || &bytes[..4] != b"CGPH"
        || bytes[4] != 1
        || usize::from(bytes[7]) != base_graphs
    {
        return Err("invalid commit-graph header".into());
    }
    let expected_hash = match hash {
        HashKind::Sha1 => 1,
        HashKind::Sha256 => 2,
    };
    if bytes[5] != expected_hash {
        return Err("commit-graph hash algorithm mismatch".into());
    }
    let chunk_count = usize::from(bytes[6]);
    let lookup_start = 8usize;
    let lookup_end = lookup_start
        .checked_add(
            (chunk_count + 1)
                .checked_mul(12)
                .ok_or("chunk lookup overflow")?,
        )
        .ok_or("chunk lookup overflow")?;
    let lookup = bytes
        .get(lookup_start..lookup_end)
        .ok_or("truncated commit-graph chunk lookup")?;
    let trailer_start = bytes.len() - hash.size();
    if hash.digest(&bytes[..trailer_start]) != bytes[trailer_start..] {
        return Err("commit-graph checksum mismatch".into());
    }

    let mut entries = Vec::with_capacity(chunk_count);
    for index in 0..chunk_count {
        let start = index * 12;
        let id: [u8; 4] = lookup[start..start + 4]
            .try_into()
            .map_err(|_| "invalid commit-graph chunk id")?;
        let offset = usize::try_from(u64::from_be_bytes(
            lookup[start + 4..start + 12]
                .try_into()
                .map_err(|_| "invalid commit-graph chunk offset")?,
        ))
        .map_err(|_| "commit-graph chunk offset overflow")?;
        entries.push((id, offset));
    }
    entries.sort_unstable_by_key(|(_, offset)| *offset);
    let mut chunks = HashMap::new();
    for (index, (id, start)) in entries.iter().enumerate() {
        let end = entries
            .get(index + 1)
            .map_or(trailer_start, |(_, offset)| *offset);
        if *start > end || end > trailer_start {
            return Err("invalid commit-graph chunk bounds".into());
        }
        chunks.insert(*id, &bytes[*start..end]);
    }
    let fanout = chunks
        .get(b"OIDF")
        .ok_or("missing commit-graph OID fanout chunk")?;
    if fanout.len() != 256 * 4 {
        return Err("invalid commit-graph OID fanout chunk".into());
    }
    let count = read_u32(&fanout[255 * 4..256 * 4])? as usize;
    let oid_data = chunks
        .get(b"OIDL")
        .ok_or("missing commit-graph OID lookup chunk")?;
    let commit_data = chunks
        .get(b"CDAT")
        .ok_or("missing commit-graph commit data chunk")?;
    let oid_bytes = count.checked_mul(hash.size()).ok_or("OIDL size overflow")?;
    let row_size = hash.size().checked_add(16).ok_or("CDAT size overflow")?;
    if oid_data.len() != oid_bytes || commit_data.len() != count * row_size {
        return Err("invalid commit-graph data chunk size".into());
    }
    let edge_data = chunks.get(b"EDGE").copied().unwrap_or_default();
    let (edge_chunks, edge_remainder) = edge_data.as_chunks::<4>();
    if !edge_remainder.is_empty() {
        return Err("invalid commit-graph edge chunk size".into());
    }
    let edges = edge_chunks
        .iter()
        .map(|chunk| read_u32(chunk))
        .collect::<Result<Vec<_>>>()?;
    let blooms = parse_bloom_filters(&chunks, count);

    let mut commits = Vec::with_capacity(count);
    for index in 0..count {
        let oid_start = index * hash.size();
        let oid = ObjectId::from_bytes(hash, &oid_data[oid_start..oid_start + hash.size()])?;
        let row_start = index * row_size;
        let tree = ObjectId::from_bytes(hash, &commit_data[row_start..row_start + hash.size()])?;
        let parent_start = row_start + hash.size();
        let first = read_u32(&commit_data[parent_start..parent_start + 4])?;
        let second = read_u32(&commit_data[parent_start + 4..parent_start + 8])?;
        let date_high = read_u32(&commit_data[parent_start + 8..parent_start + 12])? & 0x3;
        let date_low = read_u32(&commit_data[parent_start + 12..parent_start + 16])?;
        let committer_timestamp = ((u64::from(date_high) << 32) | u64::from(date_low)) as i64;
        let mut parents = Vec::new();
        if first != 0x7000_0000 {
            parents.push(
                base_position
                    .checked_add(first as usize)
                    .ok_or("commit-graph parent position overflow")?,
            );
        }
        if second != 0x7000_0000 {
            if second & 0x8000_0000 == 0 {
                parents.push(
                    base_position
                        .checked_add(second as usize)
                        .ok_or("commit-graph parent position overflow")?,
                );
            } else {
                let mut edge_index = (second & 0x7fff_ffff) as usize;
                loop {
                    let edge = *edges
                        .get(edge_index)
                        .ok_or("commit-graph edge index out of bounds")?;
                    parents.push(
                        base_position
                            .checked_add((edge & 0x7fff_ffff) as usize)
                            .ok_or("commit-graph parent position overflow")?,
                    );
                    edge_index += 1;
                    if edge & 0x8000_0000 != 0 {
                        break;
                    }
                }
            }
        }
        commits.push(RawCommit {
            oid: Some(oid),
            tree: Some(tree),
            parents,
            committer_timestamp: Some(committer_timestamp),
            bloom: blooms
                .as_ref()
                .and_then(|filters| filters.get(index))
                .cloned()
                .flatten(),
        });
    }
    Ok(commits)
}

fn parse_bloom_filters(
    chunks: &HashMap<[u8; 4], &[u8]>,
    count: usize,
) -> Option<Vec<Option<BloomFilter>>> {
    let index = *chunks.get(b"BIDX")?;
    let data = *chunks.get(b"BDAT")?;
    let (index_chunks, index_remainder) = index.as_chunks::<4>();
    if !index_remainder.is_empty() || index_chunks.len() != count || data.len() < 12 {
        return None;
    }
    let version = read_u32(&data[..4]).ok()?;
    let hashes = read_u32(&data[4..8]).ok()?;
    let filter_data = Arc::new(data.to_vec());
    let data_end = data.len() - 12;
    let mut filters = Vec::with_capacity(count);
    let mut previous = 0usize;
    for item in index_chunks {
        let end = read_u32(&item[..]).ok()? as usize;
        if end < previous || end > data_end {
            return None;
        }
        filters.push(Some(BloomFilter {
            data: Arc::clone(&filter_data),
            start: 12 + previous,
            end: 12 + end,
            version,
            hashes,
        }));
        previous = end;
    }
    Some(filters)
}

fn murmur3(bytes: &[u8], seed: u32) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut hash = seed;
    let (chunks, tail) = bytes.as_chunks::<4>();
    for chunk in chunks {
        let mut key = u32::from_le_bytes(*chunk);
        key = key.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        hash ^= key;
        hash = hash
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    let mut key = 0u32;
    for (index, byte) in tail.iter().enumerate() {
        key |= u32::from(*byte) << (index * 8);
    }
    if !tail.is_empty() {
        key = key.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        hash ^= key;
    }
    hash ^= bytes.len() as u32;
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85eb_ca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2_ae35);
    hash ^ (hash >> 16)
}

fn read_u32(bytes: &[u8]) -> Result<u32> {
    let bytes: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "truncated commit-graph integer")?;
    Ok(u32::from_be_bytes(bytes))
}

fn shallow_or_replaced(repo: &Repository) -> bool {
    if repo.common_dir.join("shallow").is_file() || repo.common_dir.join("info/grafts").is_file() {
        return true;
    }
    if std::env::var("GIT_NO_REPLACE_OBJECTS").as_deref() == Ok("1") {
        return false;
    }
    if repo.common_dir.join("refs/replace").is_dir() {
        return true;
    }
    fs::read(repo.common_dir.join("packed-refs")).is_ok_and(|bytes| {
        bytes
            .split(|byte| *byte == b'\n')
            .any(|line| line.starts_with(b"refs/replace/"))
    })
}
