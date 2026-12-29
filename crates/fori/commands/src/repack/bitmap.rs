use crate::{Context, fsck};
use fori_core::{Error, FileMode, HashKind, Id, ObjectKind, Result, TempFile};
use fori_history::{Commit, Peel, peel};
use fori_odb::{ObjectStore, PackIndex, encode_bitmap};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;

fn invalid() -> Error {
    Error::corrupt("incomplete bitmap object graph")
}

// pack.preferBitmapTips matches a hierarchy, not a literal ref, glob or
// unbounded byte prefix. Peel annotated tags before selecting the window.
fn preferred<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    positions: &HashMap<Id<H>, usize>,
) -> Result<HashSet<u32>> {
    let mut selected = HashSet::new();
    let mut scratch = Vec::new();
    for (_, key, value) in ctx.repo.config.entries() {
        if key != b"pack.preferbitmaptips" {
            continue;
        }
        let Some(value) = value else {
            eprintln!("error: missing value for 'pack.preferbitmaptips'");
            return Ok(HashSet::new());
        };
        let mut prefix = value.to_vec();
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        let refs = crate::revision::refs::<H>(&ctx.repo.layout)?;
        crate::ranges::ref_pages(refs.as_ref(), &prefix, |page| {
            for row in page.rows() {
                let (id, kind) = peel(store, row.id, Peel::Tags, &mut scratch)?;
                if kind == ObjectKind::Commit
                    && let Some(&pos) = positions.get(&id)
                {
                    selected.insert(pos as u32);
                }
            }
            Ok(())
        })?;
    }
    Ok(selected)
}

// The optional name cache is in OID order, independent of the bitmap
// traversal. Visit newer roots first; repeated objects keep their first
// path hint. Only the rolling hash, not an unbounded path, is stacked.
fn name_cache<H: HashKind>(
    store: &ObjectStore<H>,
    sorted: &[Id<H>],
    positions: &HashMap<Id<H>, usize>,
    roots: impl Iterator<Item = Result<u32>>,
) -> Result<Vec<u32>> {
    use crate::pack_objects::name_hash;
    let mut names = vec![0; sorted.len()];
    let mut seen = vec![false; sorted.len()];
    let mut stack = Vec::new();
    let mut reader = store.reader();
    let mut data = Vec::new();
    for root in roots {
        stack.push((root? as usize, 0, 0));
        while let Some((pos, hash, prefix)) = stack.pop() {
            let visited = seen.get_mut(pos).ok_or_else(invalid)?;
            if *visited {
                continue;
            }
            *visited = true;
            *names.get_mut(pos).ok_or_else(invalid)? = hash;
            if reader.read(sorted.get(pos).ok_or_else(invalid)?, &mut data)? != ObjectKind::Tree {
                return Err(invalid());
            }
            let start = stack.len();
            for entry in fori_diff::TreeIter::<H>::new(&data) {
                let entry = entry?;
                if entry.item.mode == 0o160000 {
                    continue;
                }
                let child = *positions.get(&entry.item.id).ok_or_else(invalid)?;
                let visited = seen.get_mut(child).ok_or_else(invalid)?;
                if *visited {
                    continue;
                }
                let hash = name_hash(prefix, entry.name);
                if entry.item.mode == 0o040000 {
                    stack.push((child, hash, name_hash(hash, b"/")));
                } else {
                    *visited = true;
                    *names.get_mut(child).ok_or_else(invalid)? = hash;
                }
            }
            stack.get_mut(start..).ok_or_else(invalid)?.reverse();
        }
    }
    Ok(names)
}

// MIDX construction inherits name hints, not reachability, from pack
// bitmaps. Both caches are indexed in their own lexicographic OID order.
fn inherited<H: HashKind>(packs: &[super::Pack<H>], positions: &HashMap<Id<H>, usize>) -> Result<Vec<u32>> {
    use std::io::{BufReader, Read, Seek, SeekFrom};
    let mut hashes = vec![0; positions.len()];
    for pack in packs {
        let path = pack.path.with_extension("bitmap");
        let Some(stamp) = super::Stamp::get(&path)? else { continue };
        let io = |e| Error::io("read bitmap cache", &path, e);
        let mut input = BufReader::new(std::fs::File::open(&path).map_err(io)?);
        let mut header = [0; 12];
        input.read_exact(&mut header).map_err(io)?;
        if !header.starts_with(b"BITM\0\x01") {
            return Err(invalid());
        }
        if header[7] & 4 == 0 {
            continue;
        }
        let mut id = H::Bytes::default();
        input.read_exact(id.as_mut()).map_err(io)?;
        if id.as_ref() != pack.catalog.checksum().as_bytes() {
            return Err(invalid());
        }
        fori_odb::verify_bitmap_checksum::<H>(&path)?;
        let bytes = (pack.catalog.count() as u64).checked_mul(4).ok_or_else(invalid)?;
        let start = stamp.len.checked_sub(H::LEN as u64).and_then(|end| end.checked_sub(bytes)).ok_or_else(invalid)?;
        if start < (12 + H::LEN) as u64 {
            return Err(invalid());
        }
        input.seek(SeekFrom::Start(start)).map_err(io)?;
        for pos in 0..pack.catalog.count() {
            let mut raw = [0; 4];
            input.read_exact(&mut raw).map_err(io)?;
            let row = *positions.get(&pack.catalog.id(pos)?).ok_or_else(invalid)?;
            let hash = hashes.get_mut(row).ok_or_else(invalid)?;
            if *hash == 0 {
                *hash = u32::from_be_bytes(raw);
            }
        }
        if !stamp.matches(&path) || !pack.unchanged() {
            return Err(Error::invalid("bitmap source changed"));
        }
    }
    Ok(hashes)
}

/// Retain the graph in topological order, not the closures. Each batch
/// replays the same edge ranges using one word of scratch per object.
pub(crate) struct Bitmaps {
    kinds: Vec<ObjectKind>,
    ends: Vec<usize>,
    edges: Vec<u32>,
    traversal: Vec<u32>,
    commits: Vec<u32>,
    lookup: bool,
    hashes: Option<Vec<u32>>,
}
impl Bitmaps {
    pub(crate) fn prepare<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, ids: &[Id<H>]) -> Result<Self> {
        Self::build(ctx, store, ids, None)?.ok_or_else(invalid)
    }

    pub(crate) fn for_midx<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        ids: &[Id<H>],
        packs: &[super::Pack<H>],
    ) -> Result<Option<Self>> {
        Self::build(ctx, store, ids, Some(packs))
    }

    fn build<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        ids: &[Id<H>],
        packs: Option<&[super::Pack<H>]>,
    ) -> Result<Option<Self>> {
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        let positions = sorted.iter().copied().enumerate().map(|(i, id)| (id, i)).collect::<HashMap<_, _>>();
        if positions.len() != ids.len() || u32::try_from(ids.len()).is_err() {
            return Err(invalid());
        }
        let mut incoming = vec![0usize; ids.len()];
        let mut ends = Vec::with_capacity(ids.len());
        let mut kinds = Vec::with_capacity(ids.len());
        let mut edges = Vec::new();
        let mut reader = store.reader();
        let mut scratch = Vec::new();
        let mut candidates = Vec::new();
        for (pos, id) in sorted.iter().enumerate() {
            let (kind, _) = reader.header(id)?;
            kinds.push(kind);
            if kind != ObjectKind::Blob {
                reader.read(id, &mut scratch)?;
                if kind == ObjectKind::Commit {
                    let commit = Commit::<H>::parse(&scratch)?;
                    candidates.push((commit.time, pos as u32, commit.parents().nth(1).is_some()));
                }
                let mut missing = None;
                let mut parent = None;
                fsck::links(kind, &scratch, false, |child, child_kind| {
                    if let Some(&pos) = positions.get(&child)
                        && let Some(n) = incoming.get_mut(pos)
                    {
                        *n += 1;
                        edges.push(pos as u32);
                    } else {
                        missing.get_or_insert(child);
                        if child_kind == ObjectKind::Commit {
                            parent.get_or_insert(child);
                        }
                    }
                })?;
                // Git walks commit ancestry before traversing the trees.
                if let Some(child) = parent.or(missing) {
                    eprintln!(
                        "warning: Failed to write bitmap index. Packfile doesn't have full closure (object {child} is missing)"
                    );
                    return Ok(None);
                }
            }
            ends.push(edges.len());
        }
        drop(reader);
        drop(scratch);
        let preferred = preferred(ctx, store, &positions)?;
        candidates.sort_unstable_by_key(|&(time, pos, _)| (std::cmp::Reverse(time), pos));
        let hashes = if !ctx.repo.config.boolean("pack.writebitmaphashcache", true)? {
            None
        } else if let Some(packs) = packs {
            Some(inherited(packs, &positions)?)
        } else {
            let roots = candidates.iter().map(|&(_, pos, _)| {
                let start = pos.checked_sub(1).and_then(|i| ends.get(i as usize)).copied().unwrap_or_default();
                edges.get(start).copied().ok_or_else(invalid)
            });
            Some(name_cache(store, &sorted, &positions, roots)?)
        };
        drop(positions);
        drop(sorted);
        let mut commits = Vec::new();
        let mut start = 0usize;
        while start < candidates.len() {
            let skip =
                if start <= 20_000 { start.saturating_sub(100).min(100) } else { (start - 20_000).clamp(100, 5000) };
            let Some(window) = candidates.get(start..=start + skip) else { break };
            let chosen = window
                .iter()
                .find(|row| preferred.contains(&row.1))
                .or_else(|| window.iter().rfind(|row| row.2))
                .or_else(|| window.last())
                .ok_or_else(invalid)?;
            commits.push(chosen.1);
            start += skip + 1;
        }
        // Selection scans from newest to oldest, but the bitmap stream
        // starts at the oldest selected commit for backward XOR references.
        commits.reverse();
        drop(candidates);
        let mut ready = incoming.iter().enumerate().filter_map(|(i, &n)| (n == 0).then_some(i)).collect::<Vec<_>>();
        let mut traversal = Vec::with_capacity(ids.len());
        while let Some(pos) = ready.pop() {
            traversal.push(pos as u32);
            let start = pos.checked_sub(1).and_then(|i| ends.get(i)).copied().unwrap_or_default();
            let end = *ends.get(pos).ok_or_else(invalid)?;
            for &child in edges.get(start..end).ok_or_else(invalid)? {
                let child = child as usize;
                let count = incoming.get_mut(child).ok_or_else(invalid)?;
                *count = count.checked_sub(1).ok_or_else(invalid)?;
                if *count == 0 {
                    ready.push(child);
                }
            }
        }
        if traversal.len() != ids.len() {
            return Err(invalid());
        }
        let lookup = ctx.repo.config.boolean("pack.writebitmaplookuptable", false)?;
        Ok(Some(Self { kinds, ends, edges, traversal, commits, lookup, hashes }))
    }

    pub(crate) fn encode<H: HashKind>(&self, sum: Id<H>, order: impl Iterator<Item = usize>) -> Result<Vec<u8>> {
        let mut kinds = Vec::with_capacity(self.kinds.len());
        let mut offsets = vec![u32::MAX; self.kinds.len()];
        for pos in order {
            let slot = offsets.get_mut(pos).ok_or_else(invalid)?;
            if *slot != u32::MAX {
                return Err(invalid());
            }
            *slot = kinds.len() as u32;
            kinds.push(*self.kinds.get(pos).ok_or_else(invalid)?);
        }
        if kinds.len() != self.kinds.len() {
            return Err(invalid());
        }
        let offset = |row: u32| offsets.get(row as usize).map(|&n| n as usize).ok_or_else(invalid);
        encode_bitmap(sum, &kinds, &self.commits, self.lookup, self.hashes.as_deref(), |batch, masks| {
            for (bit, &row) in batch.iter().enumerate() {
                *masks.get_mut(offset(row)?).ok_or_else(invalid)? = 1 << bit;
            }
            for &row in &self.traversal {
                let mask = *masks.get(offset(row)?).ok_or_else(invalid)?;
                if mask == 0 {
                    continue;
                }
                let pos = row as usize;
                let start = pos.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or_default();
                let end = *self.ends.get(pos).ok_or_else(invalid)?;
                for &child in self.edges.get(start..end).ok_or_else(invalid)? {
                    *masks.get_mut(offset(child)?).ok_or_else(invalid)? |= mask;
                }
            }
            Ok(())
        })
    }

    pub(super) fn publish<H: HashKind>(
        &self,
        dir: &Path,
        index: &PackIndex<H>,
        sync: bool,
        prior: Option<super::Stamp>,
    ) -> Result<()> {
        let sum = index.checksum();
        let bytes = self.encode(sum, index.reverse()?.iter().map(|&(_, row)| row))?;
        let path = dir.join(format!("pack-{sum}.bitmap"));
        match prior {
            Some(stamp) => replace(&path, &bytes, sync, stamp),
            None => install(&path, &bytes, sync),
        }
    }
}

pub(crate) fn install(path: &Path, bytes: &[u8], sync: bool) -> Result<()> {
    stage(path, bytes, sync)?.persist_new(path)
}

pub(crate) fn replace(path: &Path, bytes: &[u8], sync: bool, stamp: super::Stamp) -> Result<()> {
    let staged = stage(path, bytes, sync)?;
    if !stamp.matches(path) {
        return Err(Error::invalid("bitmap changed"));
    }
    staged.persist(path)
}

fn stage(path: &Path, bytes: &[u8], sync: bool) -> Result<TempFile> {
    let mut file = TempFile::new(path.parent().ok_or_else(invalid)?, FileMode::ReadOnly)?;
    file.write_all(bytes).map_err(|e| Error::io("write bitmap", path, e))?;
    if sync {
        fori_core::fsync(file.file()).map_err(|e| Error::io("sync bitmap", path, e))?;
    }
    Ok(file)
}
