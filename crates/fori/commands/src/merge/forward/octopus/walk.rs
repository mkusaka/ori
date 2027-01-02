use super::{BTreeMap, BTreeSet, DIRECTORY, HashKind, Id, Item, Result, Slot};
use fori_core::{Error, RepoPath};
use fori_diff::{PublishTrees, ReadTrees, TreeEntry, TreeIter, append_entry, base_name_compare};

const SIDES: usize = 8;
type Row<H> = [Slot<H>; SIDES];

// An index rebuild omits explicit empty subtrees, even below a populated
// directory. Reuse only trees known to survive that round trip.
pub(super) fn reusable<H: HashKind>(cache: &fori_index::CacheTree<'_, H>, ids: &mut BTreeSet<Id<H>>) -> bool {
    let mut complete = true;
    for child in &cache.children {
        complete &= reusable(child, ids);
    }
    if let Some((1.., id)) = cache.valid.filter(|_| complete) {
        ids.insert(id);
        true
    } else {
        false
    }
}

pub(super) struct Scan<'a, H: HashKind> {
    pub(super) common: BTreeMap<Vec<u8>, Item<H>>,
    pub(super) paths: BTreeMap<Vec<u8>, Row<H>>,
    reuse: Option<&'a BTreeSet<Id<H>>>,
}

impl<'a, H: HashKind> Scan<'a, H> {
    pub(super) fn trees(
        store: &impl ReadTrees<H>,
        roots: &[Id<H>],
        reuse: Option<&'a BTreeSet<Id<H>>>,
    ) -> Result<Self> {
        let mut scan = Self { common: BTreeMap::new(), paths: BTreeMap::new(), reuse };
        let trees: Vec<_> = roots.iter().map(|&id| Some(Some(id))).collect();
        scan.directory(store, &trees, &mut Vec::new(), 0)?;
        Ok(scan)
    }

    // Return which sides contain a leaf. An explicit empty tree is not a
    // directory/file obstruction in the flattened read-tree index.
    fn directory(
        &mut self,
        store: &impl ReadTrees<H>,
        trees: &[Option<Option<Id<H>>>],
        path: &mut Vec<u8>,
        depth: u8,
    ) -> Result<[bool; SIDES]> {
        if depth >= 128 {
            return Err(Error::unsupported("tree nesting exceeds 128 levels"));
        }
        let mut raw = BTreeMap::<_, (u8, Vec<u8>)>::new();
        for (side, tree) in trees.iter().enumerate() {
            let Some(id) = tree.flatten() else { continue };
            let (mask, bytes) = raw.entry(id).or_default();
            if *mask == 0 {
                store.read_tree(id, bytes)?;
            }
            *mask |= 1 << side;
        }
        // In tree order a file x and a directory x/ may be separated by x.c.
        let mut entries = Vec::new();
        for (mask, bytes) in raw.values() {
            for entry in TreeIter::<H>::new(bytes) {
                entries.push((*mask, entry?));
            }
        }
        entries.sort_unstable_by_key(|(_, entry)| entry.name);
        let mut populated = [false; SIDES];
        let prefix = path.len();
        let inherited = |side| (trees[side] == Some(None)).then_some(None);
        for group in entries.chunk_by(|(_, a), (_, b)| a.name == b.name) {
            let Some((_, first)) = group.first() else { continue };
            path.extend_from_slice(first.name);
            let mut items = [None; SIDES];
            for &(mut mask, entry) in group {
                while mask != 0 {
                    let side = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if items[side].replace(entry.item).is_some() {
                        return Err(Error::corrupt("tree has duplicate entries"));
                    }
                }
            }
            let is_dir = |item: Item<H>| item.mode == DIRECTORY;
            let dirs = items.map(|item| item.filter(|&item| is_dir(item)));
            let mut row: Row<H> = std::array::from_fn(|side| {
                items[side]
                    .filter(|&item| !is_dir(item))
                    .map(Some)
                    .or_else(|| if side < trees.len() { inherited(side) } else { None })
            });
            let count = trees.len();
            let common = items[..count].iter().all(|&item| item == Some(first.item));
            if common && is_dir(first.item) && self.reuse.is_some_and(|ids| ids.contains(&first.item.id)) {
                self.common.insert(path.clone(), first.item);
                populated[..count].fill(true);
            } else {
                let leaves = row.iter().any(|item| item.flatten().is_some());
                if leaves {
                    let checked = RepoPath::new(path)?;
                    if row.iter().any(|item| item.flatten().is_some_and(|item| item.mode == 0o120000)) {
                        checked.check_symlink(cfg!(target_os = "macos"), true)?;
                    }
                }
                for (side, item) in row.iter().enumerate() {
                    populated[side] |= item.flatten().is_some();
                }
                if dirs.iter().any(Option::is_some) {
                    let children: [Option<Option<Id<H>>>; SIDES] = std::array::from_fn(|side| {
                        dirs[side].map(|item| Some(item.id)).or_else(|| row[side].is_some().then_some(None))
                    });
                    let end = path.len();
                    path.push(b'/');
                    let below = self.directory(store, &children[..count], path, depth + 1)?;
                    path.truncate(end);
                    for (side, present) in below.into_iter().enumerate() {
                        if present {
                            populated[side] = true;
                            row[side] = Some(None);
                        }
                    }
                }
                if leaves {
                    if common {
                        self.common.insert(path.clone(), first.item);
                    } else {
                        self.paths.insert(path.clone(), row);
                    }
                }
            }
            path.truncate(prefix);
        }
        Ok(populated)
    }
}

fn split(path: &[u8]) -> (&[u8], &[u8]) {
    path.iter().rposition(|&b| b == b'/').map_or((&[], path), |i| (&path[..i], &path[i + 1..]))
}

/// Rebuild only the open directories, reusing their common subtrees by ID.
pub(super) fn build<H: HashKind>(
    store: &impl PublishTrees<H>,
    entries: BTreeMap<Vec<u8>, Item<H>>,
    reusable: &mut BTreeSet<Id<H>>,
) -> Result<Id<H>> {
    let mut dirs = BTreeMap::<Vec<u8>, BTreeMap<Vec<u8>, Item<H>>>::new();
    let mut verify = Vec::new();
    dirs.entry(Vec::new()).or_default();
    for (path, item) in entries {
        if item.mode != 0o160000 {
            verify.push(item.id);
            if verify.len() == 4096 {
                verify.sort_unstable();
                verify.dedup();
                store.verify(&verify)?;
                verify.clear();
            }
        }
        let (dir, name) = split(&path);
        dirs.entry(dir.to_vec()).or_default().insert(name.to_vec(), item);
    }
    verify.sort_unstable();
    verify.dedup();
    store.verify(&verify)?;
    while let Some((path, entries)) = dirs.pop_last() {
        let mut rows: Vec<_> = entries.iter().map(|(name, &item)| TreeEntry { name, item }).collect();
        rows.sort_unstable_by(|a, b| base_name_compare(a.name, a.item.mode, b.name, b.item.mode));
        let mut raw = Vec::new();
        for entry in rows {
            append_entry(&mut raw, entry)?;
        }
        let id = store.store(&raw)?;
        reusable.insert(id);
        if path.is_empty() {
            return Ok(id);
        }
        let (dir, name) = split(&path);
        if dirs.entry(dir.to_vec()).or_default().insert(name.to_vec(), Item { id, mode: DIRECTORY }).is_some() {
            return Err(Error::invalid("unresolved file/directory collision"));
        }
    }
    Err(Error::invalid("missing root tree"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{ObjectKind, Sha1, hash_object};

    #[test]
    fn skip_shared_subtree_but_keep_directory_file_slots() -> Result<()> {
        struct Trees(BTreeMap<Id<Sha1>, Vec<u8>>);
        impl ReadTrees<Sha1> for Trees {
            fn read_tree(&self, id: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
                out.extend_from_slice(self.0.get(&id).ok_or_else(|| id.missing())?);
                Ok(())
            }
        }
        let mut trees = BTreeMap::new();
        let mut tree = |entries: &[(&[u8], u32, Id<Sha1>)]| -> Result<_> {
            let mut raw = Vec::new();
            for &(name, mode, id) in entries {
                append_entry(&mut raw, TreeEntry { name, item: Item { mode, id } })?;
            }
            let id = hash_object(ObjectKind::Tree, &raw)?;
            trees.insert(id, raw);
            Ok(id)
        };
        let skipped = hash_object(ObjectKind::Tree, b"not opened")?;
        let blob = hash_object(ObjectKind::Blob, b"body")?;
        let dir = tree(&[(b"leaf", 0o100644, blob)])?;
        let ours = tree(&[(b"same", DIRECTORY, skipped), (b"x", 0o100644, blob), (b"x.c", 0o100644, blob)])?;
        let theirs = tree(&[(b"same", DIRECTORY, skipped), (b"x.c", 0o100644, blob), (b"x", DIRECTORY, dir)])?;
        let mut reuse = BTreeSet::new();
        let empty = hash_object(ObjectKind::Tree, b"")?;
        let cache = fori_index::CacheTree {
            name: b"",
            valid: Some((2, ours)),
            children: vec![
                fori_index::CacheTree { name: b"empty", valid: Some((0, empty)), children: vec![] },
                fori_index::CacheTree { name: b"same", valid: Some((1, skipped)), children: vec![] },
            ],
        };
        assert!(!reusable(&cache, &mut reuse));
        assert_eq!(reuse, BTreeSet::from([skipped]));
        let scan = Scan::trees(&Trees(trees), &[ours, theirs, ours], Some(&reuse))?;
        assert_eq!(scan.common[b"same".as_slice()].id, skipped);
        assert_eq!(scan.paths[b"x".as_slice()][1], Some(None));
        assert_eq!(scan.paths[b"x/leaf".as_slice()][0], Some(None));
        assert_eq!(scan.paths.len(), 2);
        Ok(())
    }
}
