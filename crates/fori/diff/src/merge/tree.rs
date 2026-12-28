//! Open only contested directories. Keep their common entries packed, not
//! as owned paths. A one-sided directory is one change until rename search
//! needs to see its children.
use super::{Objects, Plan, Stages};
use crate::{DIRECTORY, Item, TreeEntry, TreeIter, append_entry, base_name_compare};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use std::collections::BTreeMap;

pub(super) type Paths<H> = BTreeMap<Vec<u8>, Stages<H>>;
pub(super) type Entries<H> = BTreeMap<Vec<u8>, Item<H>>;

#[derive(Default)]
pub(super) struct Scan<H: HashKind> {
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
        if path.iter().filter(|&&b| b == b'/').count() >= 127 {
            return Err(Error::unsupported("tree nesting exceeds 128 levels"));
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
                    return Err(crate::bad());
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
                self.open(store, path, dirs)?;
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
