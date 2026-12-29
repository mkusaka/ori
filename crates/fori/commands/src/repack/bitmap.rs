use crate::{Context, fsck};
use fori_core::{Error, FileMode, HashKind, Id, ObjectKind, Result, TempFile};
use fori_history::{Peel, peel};
use fori_odb::{ObjectStore, PackIndex, encode_bitmap};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

fn invalid() -> Error {
    Error::corrupt("incomplete bitmap object graph")
}

/// Store all selected closures transposed. A single topological pass
/// propagates up to 64 tips, with one machine-word OR per stored link.
pub(crate) struct Bitmaps {
    kinds: Vec<ObjectKind>,
    masks: Vec<u64>,
    commits: Vec<u32>,
}
impl Bitmaps {
    pub(crate) fn prepare<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, ids: &[Id<H>]) -> Result<Self> {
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
        for id in &sorted {
            let (kind, _) = reader.header(id)?;
            kinds.push(kind);
            if kind != ObjectKind::Blob {
                reader.read(id, &mut scratch)?;
                let mut missing = false;
                fsck::links(kind, &scratch, false, |child, _| {
                    if let Some(&pos) = positions.get(&child)
                        && let Some(n) = incoming.get_mut(pos)
                    {
                        *n += 1;
                        edges.push(pos as u32);
                    } else {
                        missing = true;
                    }
                })?;
                if missing {
                    return Err(invalid());
                }
            }
            ends.push(edges.len());
        }
        let mut masks = vec![0u64; ids.len()];
        let mut commits = Vec::new();
        let dirs = fsck::worktrees(&ctx.repo.layout)?;
        let mut tips = Vec::new();
        fsck::reference_roots(ctx, &dirs, false, |id, _| tips.push(id))?;
        for tip in tips {
            if commits.len() == 64 {
                break;
            }
            let (id, kind) = peel(store, tip, Peel::Tags, &mut scratch)?;
            if kind == ObjectKind::Commit
                && let Some(&pos) = positions.get(&id)
                && let Some(mask) = masks.get_mut(pos)
                && *mask == 0
            {
                *mask = 1 << commits.len();
                commits.push(pos as u32);
            }
        }
        drop(positions);
        for (pos, kind) in kinds.iter().enumerate() {
            if commits.len() == 64 {
                break;
            }
            if *kind == ObjectKind::Commit
                && let Some(mask) = masks.get_mut(pos)
                && *mask == 0
            {
                *mask = 1 << commits.len();
                commits.push(pos as u32);
            }
        }
        let mut ready = incoming.iter().enumerate().filter_map(|(i, &n)| (n == 0).then_some(i)).collect::<Vec<_>>();
        let mut visited = 0;
        while let Some(pos) = ready.pop() {
            visited += 1;
            let mask = *masks.get(pos).ok_or_else(invalid)?;
            let start = pos.checked_sub(1).and_then(|i| ends.get(i)).copied().unwrap_or_default();
            let end = *ends.get(pos).ok_or_else(invalid)?;
            for &child in edges.get(start..end).ok_or_else(invalid)? {
                let child = child as usize;
                *masks.get_mut(child).ok_or_else(invalid)? |= mask;
                let count = incoming.get_mut(child).ok_or_else(invalid)?;
                *count = count.checked_sub(1).ok_or_else(invalid)?;
                if *count == 0 {
                    ready.push(child);
                }
            }
        }
        if visited != ids.len() {
            return Err(invalid());
        }
        Ok(Self { kinds, masks, commits })
    }

    pub(crate) fn encode<H: HashKind>(&self, sum: Id<H>, order: impl Iterator<Item = usize>) -> Result<Vec<u8>> {
        let mut kinds = Vec::with_capacity(self.kinds.len());
        let mut masks = Vec::with_capacity(self.masks.len());
        for pos in order {
            kinds.push(*self.kinds.get(pos).ok_or_else(invalid)?);
            masks.push(*self.masks.get(pos).ok_or_else(invalid)?);
        }
        if kinds.len() != self.kinds.len() {
            return Err(invalid());
        }
        encode_bitmap(sum, &kinds, &masks, &self.commits)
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
