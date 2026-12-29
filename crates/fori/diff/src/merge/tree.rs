//! Open only contested directories. Keep their common entries packed, not
//! as owned paths. A one-sided directory is one change until rename search
//! needs to see its children.
use super::{Objects, Plan, Stages};
use crate::{DIRECTORY, Item, TreeEntry, TreeIter, append_entry, base_name_compare};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use std::collections::BTreeMap;

type Directory<H> = (Vec<u8>, [Option<Id<H>>; 3]);
pub(super) type Paths<H> = BTreeMap<Vec<u8>, Stages<H>>;
pub(super) type Entries<H> = BTreeMap<Vec<u8>, Item<H>>;

#[derive(Default)]
pub(super) struct Scan<H: HashKind> {
    pub max_depth: usize,
    pub pending: Paths<H>,
    pub ours: Entries<H>,
    pub(super) dirs: BTreeMap<Vec<u8>, [bool; 3]>,
    pub(super) deferred: std::collections::BTreeSet<Vec<u8>>,
    pub(super) common: BTreeMap<Vec<u8>, Vec<u8>>,
}

pub(super) fn trivial<T: Eq + Copy>([base, ours, theirs]: [T; 3]) -> Option<T> {
    if ours == theirs || base == theirs {
        Some(ours)
    } else if base == ours {
        Some(theirs)
    } else {
        None
    }
}

pub(super) fn split(path: &[u8]) -> (&[u8], &[u8]) {
    let mut parts = path.rsplitn(2, |&c| c == b'/');
    let name = parts.next().unwrap_or_default();
    (parts.next().unwrap_or_default(), name)
}

impl<H: HashKind> Scan<H> {
    pub(super) fn open(&mut self, store: &impl Objects<H>, path: &mut Vec<u8>, ids: [Option<Id<H>>; 3]) -> Result<()> {
        // All siblings are collected before rename resolution. A work list
        // avoids using the process stack for user-controlled tree depth.
        let mut pending = Vec::new();
        self.directory(store, path, ids, &mut pending)?;
        while let Some((mut child, roots)) = pending.pop() {
            self.directory(store, &mut child, roots, &mut pending)?;
        }
        Ok(())
    }

    fn directory(
        &mut self,
        store: &impl Objects<H>,
        path: &mut Vec<u8>,
        ids: [Option<Id<H>>; 3],
        pending: &mut Vec<Directory<H>>,
    ) -> Result<()> {
        if !path.is_empty() && path.iter().filter(|&&b| b == b'/').count() >= self.max_depth {
            return Err(Error::invalid("exceeded maximum allowed tree depth"));
        }
        self.dirs.insert(path.clone(), ids.map(|v| v.is_some()));
        let mut buffers = BTreeMap::new();
        for id in ids.into_iter().flatten() {
            if let std::collections::btree_map::Entry::Vacant(slot) = buffers.entry(id) {
                store.read_tree(id, slot.insert(Vec::new()))?;
            }
        }
        // Tree order can separate file x and directory x/ by x.c. Sort
        // borrowed names together before deciding which nodes to descend.
        let mut rows = Vec::new();
        for (side, id) in ids.iter().enumerate() {
            if let Some(bytes) = id.and_then(|key| buffers.get(&key)) {
                for entry in TreeIter::<H>::new(bytes) {
                    rows.push((side, entry?));
                }
            }
        }
        rows.sort_unstable_by_key(|(_, entry)| entry.name);
        let mut common = Vec::new();
        let prefix = path.len();
        for group in rows.chunk_by(|(_, a), (_, b)| a.name == b.name) {
            let name = group.first().ok_or_else(crate::bad)?.1.name;
            let mut stages = [None; 3];
            for &(i, entry) in group {
                if stages.get_mut(i).ok_or_else(crate::bad)?.replace(entry.item).is_some() {
                    if !path.is_empty() {
                        path.push(b'/');
                    }
                    path.extend_from_slice(name);
                    return Err(Error::corrupt(format!(
                        "tree has duplicate entries for '{}'",
                        String::from_utf8_lossy(path)
                    )));
                }
            }
            if stages[0] == stages[1] && stages[1] == stages[2] {
                common.push(TreeEntry { name, item: stages[1].ok_or_else(crate::bad)? });
                continue;
            }
            if prefix != 0 {
                path.push(b'/');
            }
            path.extend_from_slice(name);
            let dirs = stages.map(|s| s.filter(|v| v.mode == DIRECTORY).map(|v| v.id));
            let files = stages.map(|s| s.filter(|v| v.mode != DIRECTORY));
            let replaces_file = files[0].is_some() && (files[0] == files[1] || files[0] == files[2]);
            // Even identical sides can hide a source deleted on both sides
            // and renamed to different destinations elsewhere.
            let shared_deletions = dirs[0].is_some() && dirs[1] == dirs[2];
            if dirs != [None; 3]
                && !replaces_file
                && (files != [None; 3] || shared_deletions || trivial(dirs).is_none())
            {
                pending.push((path.clone(), dirs));
                if files != [None; 3] {
                    self.add(path, files);
                }
            } else {
                self.add(path, stages);
            }
            path.truncate(prefix);
        }
        common.sort_unstable_by(|a, b| base_name_compare(a.name, a.item.mode, b.name, b.item.mode));
        let mut packed = Vec::new();
        for entry in common {
            append_entry(&mut packed, entry)?;
        }
        self.common.insert(path.clone(), packed);
        Ok(())
    }

    pub(super) fn add(&mut self, path: &[u8], stages: Stages<H>) {
        if let Some(item) = stages[1] {
            self.ours.insert(path.to_vec(), item);
        }
        self.pending.insert(path.to_vec(), stages);
    }

    pub(super) fn finish(mut self, entries: Entries<H>, plan: &mut Plan<H>) -> Result<Id<H>> {
        for (path, &item) in &entries {
            if !self.ours.contains_key(path) {
                plan.checkout.insert(path.clone(), Some(item));
            }
        }
        for (path, before) in self.ours {
            if entries.get(&path) != Some(&before) {
                plan.checkout.insert(path.clone(), entries.get(&path).copied());
            } else {
                plan.checkout.remove(&path);
            }
        }
        let mut children = BTreeMap::<Vec<u8>, Entries<H>>::new();
        for (path, item) in entries {
            let (parent, name) = split(&path);
            children.entry(parent.to_vec()).or_default().insert(name.to_vec(), item);
        }
        while let Some((dir, bytes)) = self.common.pop_last() {
            let updates = children.remove(&dir).unwrap_or_default();
            let mut rows = TreeIter::<H>::new(&bytes).collect::<Result<Vec<_>>>()?;
            rows.extend(updates.iter().map(|(name, &item)| TreeEntry { name, item }));
            rows.sort_unstable_by(|a, b| base_name_compare(a.name, a.item.mode, b.name, b.item.mode));
            if !dir.is_empty() && rows.is_empty() {
                continue;
            }
            let mut data = Vec::with_capacity(bytes.len());
            for row in rows {
                append_entry(&mut data, row)?;
            }
            let id = hash_object(ObjectKind::Tree, &data)?;
            plan.trees.insert(id, data);
            if dir.is_empty() {
                if !children.is_empty() {
                    return Err(Error::invalid("missing parent directory"));
                }
                return Ok(id);
            }
            let (parent, name) = split(&dir);
            if children
                .entry(parent.to_vec())
                .or_default()
                .insert(name.to_vec(), Item { mode: DIRECTORY, id })
                .is_some()
            {
                return Err(Error::unsupported("unresolved file/directory collision"));
            }
        }
        Err(crate::bad())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReadTrees;
    use fori_core::Sha1;

    #[derive(Default)]
    struct Trees(BTreeMap<Id<Sha1>, Vec<u8>>);
    impl ReadTrees<Sha1> for Trees {
        fn read_tree(&self, id: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
            out.clone_from(self.0.get(&id).ok_or_else(crate::bad)?);
            Ok(())
        }
    }
    impl Objects<Sha1> for Trees {
        fn read_blob(&self, _: Id<Sha1>, _: &mut Vec<u8>) -> Result<()> {
            Err(crate::bad())
        }
    }
    #[test]
    fn contested_tree_depth_counts_directories_only() -> Result<()> {
        let mut trees = Trees::default();
        let mut roots = [None; 3];
        for (root, data) in roots.iter_mut().zip([b"a", b"b", b"c"]) {
            let mut item = Item { mode: 0o100644, id: hash_object(ObjectKind::Blob, data)? };
            for _ in 0..=160 {
                let mut bytes = Vec::new();
                append_entry(&mut bytes, TreeEntry { name: b"x", item })?;
                let id = hash_object(ObjectKind::Tree, &bytes)?;
                trees.0.insert(id, bytes);
                item = Item { mode: DIRECTORY, id };
            }
            *root = Some(item.id);
        }
        let mut scan = Scan { max_depth: 160, ..Scan::default() };
        scan.open(&trees, &mut Vec::new(), roots)?;
        assert_eq!(scan.pending.len(), 1);
        let mut scan = Scan { max_depth: 159, ..Scan::default() };
        assert!(scan.open(&trees, &mut Vec::new(), roots).is_err());
        Ok(())
    }
}
