//! Overlay two omitted trees without exposing skipped leaves to checkout.
use super::{Error, HashKind, Id, ObjectKind, RepoPath, Result, Store, hash_object};
use fori_diff::{DIRECTORY, ReadTrees, TreeEntry, TreeIter, append_entry, base_name_compare};
use std::collections::BTreeMap;

pub(super) fn union<H: HashKind>(
    store: &Store<'_, H>,
    pending: &mut crate::apply::SparseTrees<'_, H>,
    old: Id<H>,
    source: Id<H>,
    checkout: bool,
    depth: u8,
    budget: &mut usize,
) -> Result<Id<H>> {
    if depth >= 100 {
        return Err(Error::unsupported("deep sparse overlay"));
    }
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut entries = BTreeMap::<&[u8], (fori_diff::Item<H>, bool)>::new();
    for (id, data, incoming) in [(old, &mut left, false), (source, &mut right, true)] {
        store.read_tree(id, data)?;
        if hash_object(ObjectKind::Tree, data)? != id {
            return Err(Error::corrupt("sparse overlay tree hash mismatch"));
        }
        for entry in TreeIter::<H>::new(data) {
            let TreeEntry { name, mut item } = entry?;
            *budget = budget
                .checked_sub(name.len().saturating_add(128))
                .ok_or_else(|| Error::unsupported("large sparse overlay"))?;
            RepoPath::new(name)?;
            if item.mode == 0o160000 {
                return Err(Error::unsupported("sparse overlay of gitlink"));
            }
            let expected = if item.mode == DIRECTORY { ObjectKind::Tree } else { ObjectKind::Blob };
            if store.0.header(&item.id)?.0 != expected {
                return Err(Error::corrupt("invalid sparse overlay entry"));
            }
            if let Some(&(prior, seen)) = entries.get(name) {
                if seen == incoming {
                    return Err(Error::corrupt("duplicate sparse overlay name"));
                }
                if !checkout && (prior.mode == DIRECTORY) != (item.mode == DIRECTORY) {
                    return Err(Error::unsupported("sparse overlay directory/file conflict"));
                }
                if item.mode == DIRECTORY && prior.mode == DIRECTORY && prior.id != item.id {
                    item.id = union(store, pending, prior.id, item.id, checkout, depth + 1, budget)?;
                }
            }
            entries.insert(name, (item, incoming));
        }
    }
    let mut sorted: Vec<_> = entries.into_iter().map(|(name, (item, _))| TreeEntry { name, item }).collect();
    sorted.sort_unstable_by(|a, b| base_name_compare(a.name, a.item.mode, b.name, b.item.mode));
    let mut result = Vec::new();
    for entry in sorted {
        append_entry(&mut result, entry)?;
    }
    if result == left {
        return Ok(old);
    }
    if result == right {
        return Ok(source);
    }
    pending.leaf(ObjectKind::Tree, &result)
}
