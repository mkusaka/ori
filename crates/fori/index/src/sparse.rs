//! Sparse directory entries change slot numbering and invalidate extension
//! payloads. Only rebuild images whose extensions we can regenerate.
use super::{Entry, Index, decode::bad, encode};
use fori_core::{Error, HashKind, Result};
use std::marker::PhantomData;

pub struct SparseWriter<H: HashKind> {
    bytes: Vec<u8>,
    previous: Vec<u8>,
    count: u32,
    compressed: bool,
    undo: Option<Vec<u8>>,
    sparse: bool,
    extended: bool,
    kind: PhantomData<H>,
}

impl<H: HashKind> Index<H> {
    /// An sdir extension can also describe a fully populated index.
    pub fn has_sparse_directories(&self) -> bool {
        self.layout.sparse
    }

    pub(super) fn sparse_extensions(&self, discard_monitor: bool) -> bool {
        self.extensions.iter().all(|e| {
            matches!(&e.tag, b"TREE" | b"sdir" | b"IEOT" | b"EOIE" | b"REUC") || (discard_monitor && &e.tag == b"FSMN")
        })
    }

    pub fn sparse_writer(&self, sparse: bool) -> Result<SparseWriter<H>> {
        if !self.sparse_extensions(false) {
            return Err(Error::unsupported("index extension during sparse conversion"));
        }
        Ok(SparseWriter {
            bytes: b"DIRC\0\0\0\0\0\0\0\0".to_vec(),
            previous: Vec::new(),
            count: 0,
            compressed: self.version == 4,
            // Resolve-undo records name paths, not slot numbers.
            undo: self.extension(b"REUC").map(<[u8]>::to_vec),
            sparse,
            extended: false,
            kind: PhantomData,
        })
    }
}

impl<H: HashKind> Index<H> {
    /// Collapse whole skipped subtrees only. TREE counts refer to physical
    /// index rows: a collapsed node counts as one and has no cached children.
    pub fn collapse_sparse(self, outside: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        let _region = fori_core::trace::region("index", "convert_to_sparse");
        let mut cache = self.cache_tree()?.ok_or_else(|| Error::invalid("sparse conversion needs cache tree"))?;
        let mut cuts = Vec::new();
        self.collect_sparse(&mut cache, &mut Vec::new(), &outside, &mut cuts)?;
        cuts.sort_unstable_by_key(|(range, _, _)| range.start);
        let mut cursor = self.cursor();
        let mut writer = self.sparse_writer(true)?;
        for (range, len, id) in cuts {
            if cursor.position() > range.start {
                return Err(bad());
            }
            while cursor.position() < range.start {
                writer.push(cursor.advance()?.ok_or_else(bad)?)?;
            }
            let first = cursor.advance()?.ok_or_else(bad)?;
            writer.push(Entry {
                path: first.path.get(..len).ok_or_else(bad)?,
                mode: 0o040000,
                id,
                stat: Default::default(),
                ..first
            })?;
            cursor.seek(range.end)?;
        }
        while let Some(e) = cursor.advance()? {
            writer.push(e)?;
        }
        let mut tree = Vec::new();
        cache.encode(&mut tree)?;
        writer.finish(Some(&tree), self.checksum.is_null())
    }

    fn collect_sparse(
        &self,
        node: &mut crate::CacheTree<'_, H>,
        path: &mut Vec<u8>,
        outside: &impl Fn(&[u8]) -> bool,
        cuts: &mut Vec<(std::ops::Range<usize>, usize, fori_core::Id<H>)>,
    ) -> Result<usize> {
        // convert_to_sparse_rec copies an invalid child verbatim (e.g.
        // intent-to-add). An invalid root can still have valid siblings.
        if !path.is_empty() && node.valid.is_none() {
            return Ok(0);
        }
        if !path.is_empty()
            && outside(path)
            && let Some((count, id)) = node.valid
        {
            let mut cursor = self.cursor();
            let range = cursor.directory(path.strip_suffix(b"/").ok_or_else(bad)?)?;
            if range.len() != count || count == 0 {
                return Err(bad());
            }
            cursor.seek(range.start)?;
            let mut all = true;
            for _ in range.clone() {
                let e = cursor.advance()?.ok_or_else(bad)?;
                if e.stage != 0
                    || !e.flags.skip_worktree
                    || e.flags.assume_valid
                    || e.flags.intent_to_add
                    || e.mode == 0o160000
                {
                    all = false;
                    break;
                }
            }
            if all {
                node.children.clear();
                node.valid = Some((1, id));
                cuts.push((range, path.len(), id));
                return count.checked_sub(1).ok_or_else(bad);
            }
        }
        let mut removed = 0usize;
        let start = path.len();
        for child in &mut node.children {
            path.extend_from_slice(child.name);
            path.push(b'/');
            removed = removed.checked_add(self.collect_sparse(child, path, outside, cuts)?).ok_or_else(bad)?;
            path.truncate(start);
        }
        if let Some((count, id)) = node.valid {
            node.valid = Some((count.checked_sub(removed).ok_or_else(bad)?, id));
        }
        Ok(removed)
    }
}

impl<H: HashKind> SparseWriter<H> {
    pub fn push(&mut self, entry: Entry<'_, H>) -> Result<()> {
        if entry.flags.fsmonitor_valid || entry.stage != 0 && (entry.flags.skip_worktree || entry.flags.intent_to_add) {
            return Err(Error::unsupported("sparse conversion with skipped conflicts or fsmonitor"));
        }
        if entry.path.is_empty()
            || entry.path.contains(&0)
            || (entry.mode == 0o040000 && (!self.sparse || !entry.flags.skip_worktree || !entry.path.ends_with(b"/")))
        {
            return Err(bad());
        }
        self.count = self.count.checked_add(1).ok_or_else(bad)?;
        self.extended |= entry.flags.skip_worktree || entry.flags.intent_to_add;
        encode::entry(&mut self.bytes, entry, self.compressed, &self.previous)?;
        if self.compressed {
            self.previous.clear();
            self.previous.extend_from_slice(entry.path);
        }
        Ok(())
    }
    pub fn finish(mut self, tree: Option<&[u8]>, skip_hash: bool) -> Result<Vec<u8>> {
        let version: u32 = if self.compressed {
            4
        } else if self.extended {
            3
        } else {
            2
        };
        self.bytes.get_mut(4..8).ok_or_else(bad)?.copy_from_slice(&version.to_be_bytes());
        self.bytes.get_mut(8..12).ok_or_else(bad)?.copy_from_slice(&self.count.to_be_bytes());
        if let Some(tree) = tree {
            Index::<H>::decode_cache(tree, self.count as usize)?;
            self.bytes.extend_from_slice(b"TREE");
            self.bytes.extend_from_slice(&u32::try_from(tree.len()).map_err(|_| bad())?.to_be_bytes());
            self.bytes.extend_from_slice(tree);
        }
        if let Some(undo) = self.undo {
            self.bytes.extend_from_slice(b"REUC");
            self.bytes.extend_from_slice(&u32::try_from(undo.len()).map_err(|_| bad())?.to_be_bytes());
            self.bytes.extend_from_slice(&undo);
        }
        if self.sparse {
            self.bytes.extend_from_slice(b"sdir\0\0\0\0");
        }
        encode::finish::<H>(&mut self.bytes, 0, skip_hash)?;
        // Never publish an invalid order, a file/directory collision, or a
        // row below a collapsed directory, even for a malformed input tree.
        Ok(Index::<H>::parse(self.bytes)?.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Flags;
    use fori_core::{ObjectKind, Sha1, Sha256, hash_object};

    fn round_trip<H: HashKind>() -> Result<()> {
        let dir = Entry {
            path: b"outside/",
            mode: 0o040000,
            id: hash_object::<H>(ObjectKind::Tree, b"")?,
            stage: 0,
            flags: Flags { skip_worktree: true, ..Default::default() },
            stat: Default::default(),
        };
        let file =
            Entry { path: b"outside/file", mode: 0o100644, id: hash_object::<H>(ObjectKind::Blob, b"body")?, ..dir };
        let index = Index::<H>::empty();
        let mut writer = index.sparse_writer(true)?;
        writer.push(dir)?;
        let sparse = Index::<H>::parse(writer.finish(None, false)?)?;
        sparse.verify_checksum()?;
        assert_eq!(sparse.extension(b"sdir"), Some(b"".as_slice()));
        assert_eq!(sparse.cursor().advance()?, Some(dir));
        let mut full = sparse.sparse_writer(false)?;
        assert!(full.push(dir).is_err());
        full.push(file)?;
        let full = Index::<H>::parse(full.finish(None, false)?)?;
        assert!(full.extension(b"sdir").is_none());
        assert_eq!(full.cursor().advance()?, Some(file));
        let mut source = index.sparse_writer(false)?;
        source.push(file)?;
        let other = Entry { path: b"outside/other", ..file };
        source.push(other)?;
        let mut cache = Vec::new();
        crate::CacheTree {
            name: b"",
            valid: Some((2, dir.id)),
            children: vec![crate::CacheTree { name: b"outside", valid: Some((2, dir.id)), children: Vec::new() }],
        }
        .encode(&mut cache)?;
        let full = Index::<H>::parse(source.finish(Some(&cache), false)?)?;
        let bytes = full.collapse_sparse(|p| p == b"outside/")?;
        let image = crate::Image::<H>::open(bytes.clone(), Default::default(), false)?;
        assert_eq!(image.len(), 1);
        assert_eq!(image.cursor().advance()?, Some(dir));
        assert_eq!(image.cache_tree()?.and_then(|t| t.valid), Some((1, dir.id)));
        let replacement = Entry { id: hash_object::<H>(ObjectKind::Tree, b"other")?, ..dir };
        let mut changed = Vec::new();
        image.splice(&[crate::Edit::Put(replacement)], &Default::default())?.write(None, &mut changed)?;
        let changed = Index::<H>::parse(changed)?;
        assert_eq!(changed.cursor().advance()?, Some(replacement));
        let cache = changed.cache_tree()?.ok_or_else(bad)?;
        assert!(cache.valid.is_none() && cache.child(b"outside").is_some_and(|node| node.valid.is_none()));

        let leaf = Entry { path: b"inside/file", flags: Flags::default(), ..file };
        let stages = [1, 2, 3].map(|stage| crate::Edit::Put(Entry { stage, ..leaf }));
        let mut conflict = Vec::new();
        image.splice(&stages, &Default::default())?.write(None, &mut conflict)?;
        let conflicted = Index::<H>::parse(conflict)?;
        let cache = conflicted.cache_tree()?.ok_or_else(bad)?;
        assert!(cache.valid.is_none());
        assert_eq!(cache.child(b"outside").and_then(|node| node.valid), Some((1, dir.id)));
        let conflicted = Index::<H>::parse(conflicted.collapse_sparse(|_| false)?)?;
        let mut resolved = Vec::new();
        conflicted.splice(&[crate::Edit::Put(leaf)], &Default::default())?.write(None, &mut resolved)?;
        let resolved = Index::<H>::parse(resolved)?;
        let resolved = Index::<H>::parse(resolved.collapse_sparse(|_| false)?)?;
        let undo = resolved.resolve_undo().next().ok_or_else(bad)??;
        assert_eq!(undo.path, leaf.path);
        assert_eq!(undo.stages, [Some((leaf.mode, leaf.id)); 3]);
        assert!(
            resolved
                .splice(&[crate::Edit::Put(Entry { stage: 2, flags: Flags::default(), ..file })], &Default::default())
                .is_err()
        );
        let update = image.monitor_update(Some(b"old"))?;
        let mut monitored = Vec::new();
        image.splice(&[], &Default::default())?.with_monitor(&update)?.write(None, &mut monitored)?;
        let mut scan = crate::Image::<H>::open(monitored.clone(), Default::default(), false)?;
        assert!(scan.monitor().is_some());
        assert!(scan.sparse_writer(false).is_err());
        assert!(scan.prepare_sparse_scan());
        let scan = scan.expand_sparse(Default::default(), false, |_, out| out.push(file))?;
        assert_eq!(scan.original_bytes(), monitored);
        assert!(scan.monitor().is_none());
        assert!(scan.extension(b"FSMN").is_none());
        assert!(!scan.has_sparse_directories());
        scan.verify_checksum()?;

        let expanded = image.expand_sparse(Default::default(), false, |entry, out| {
            assert_eq!(entry, dir);
            out.push(file)?;
            out.push(other)
        })?;
        assert_eq!(expanded.len(), 2);
        assert_eq!(expanded.original_bytes(), bytes);
        expanded.verify_checksum()?;
        // Intent by itself needs version 3. No ordinary skipped entry is
        // present to force extended flags when this image is expanded.
        let mut writer = index.sparse_writer(true)?;
        let intent = Entry {
            path: b"new",
            id: hash_object::<H>(ObjectKind::Blob, b"")?,
            flags: Flags { intent_to_add: true, ..Default::default() },
            ..file
        };
        writer.push(intent)?;
        writer.push(file)?;
        let mut cache = Vec::new();
        crate::CacheTree {
            name: b"",
            valid: None,
            children: vec![crate::CacheTree { name: b"outside", valid: Some((1, dir.id)), children: Vec::new() }],
        }
        .encode(&mut cache)?;
        let full = Index::<H>::parse(writer.finish(Some(&cache), false)?)?;
        assert!(!full.has_sparse_directories());
        let sparse = Index::<H>::parse(full.collapse_sparse(|_| true)?)?;
        assert!(sparse.has_sparse_directories());
        let mut cursor = sparse.cursor();
        assert_eq!(cursor.advance()?, Some(intent));
        assert_eq!(cursor.advance()?, Some(dir));
        let mut writer = sparse.sparse_writer(false)?;
        writer.push(intent)?;
        let one = Index::<H>::parse(writer.finish(None, false)?)?;
        assert_eq!(one.version, 3);
        assert_eq!(one.cursor().advance()?, Some(intent));
        let mut overlap = index.sparse_writer(true)?;
        overlap.push(dir)?;
        overlap.push(file)?;
        assert!(overlap.finish(None, false).is_err());
        Ok(())
    }
    #[test]
    fn sparse_directory_boundary() -> Result<()> {
        round_trip::<Sha1>()?;
        round_trip::<Sha256>()
    }
}
