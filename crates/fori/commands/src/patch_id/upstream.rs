//! Compare two sides of a revision range. Only load the changed blobs when
//! both sides contain a patch with the same paths and mode transitions.
use super::Fingerprints;
use crate::revision;
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, History, Options, Walk};
use fori_odb::ObjectStore;
use std::collections::HashMap;

// Grafts name logical parents. Resolve replacements only when reading the comparison tree.
pub(crate) fn parent_tree<H: HashKind>(
    store: &ObjectStore<H>,
    overrides: &fori_history::Overrides<H>,
    id: Id<H>,
    commit: &Commit<'_, H>,
    scratch: &mut Vec<u8>,
) -> Result<Option<Id<H>>> {
    let parent = crate::pretty::display_parents(commit, overrides.parents(id)).next();
    parent.map(|p| revision::tree(store, overrides.resolve(p)?, scratch)).transpose()
}

type PatchTrees<H> = (Option<Id<H>>, Id<H>);

pub(crate) fn patch_trees<H: HashKind>(
    walk: &mut Walk<'_, '_, H>,
    id: Id<H>,
    parents: &mut Vec<Id<H>>,
) -> Result<Option<PatchTrees<H>>> {
    let tree = walk.commit_edges(id, parents)?;
    match parents.as_slice() {
        [] => Ok(Some((None, tree))),
        [parent] => Ok(Some((Some(walk.commit_tree(*parent)?), tree))),
        _ => Ok(None),
    }
}

struct Candidate<H: HashKind> {
    base: Option<Id<H>>,
    tree: Id<H>,
    digest: Option<Id<H>>,
}

pub(crate) struct Upstream<'a, H: HashKind> {
    entries: HashMap<Id<H>, Vec<Candidate<H>>>,
    fingerprints: Fingerprints<'a>,
    delta: super::trees::Delta<H>,
}

impl<'a, H: HashKind> Upstream<'a, H> {
    pub(crate) fn collect(
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        upstream: Id<H>,
        head: Id<H>,
    ) -> Result<Self> {
        Self::filtered(store, history, upstream, head, &[], None)
    }

    pub(crate) fn filtered(
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        upstream: Id<H>,
        head: Id<H>,
        paths: &[Vec<u8>],
        include: Option<super::trees::Include<'a>>,
    ) -> Result<Self> {
        let mut result =
            Self { entries: HashMap::new(), fingerprints: Fingerprints::default(), delta: Default::default() };
        result.fingerprints.include = include;
        let mut opts = Options { paths: paths.to_vec(), ..Default::default() };
        opts.parents.max = Some(1);
        let mut walk = history.excluding(&[upstream], &[head], opts)?;
        let mut parents = Vec::new();
        while let Some(id) = walk.next().transpose()? {
            if let Some((base, tree)) = patch_trees(&mut walk, id, &mut parents)? {
                let header = result.fingerprints.compute(store, base, tree, true)?;
                result.entries.entry(header).or_default().push(Candidate { base, tree, digest: None });
            }
        }
        Ok(result)
    }

    pub(crate) fn contains_commit(
        &mut self,
        store: &ObjectStore<H>,
        walk: &mut Walk<'_, '_, H>,
        id: Id<H>,
        parents: &mut Vec<Id<H>>,
    ) -> Result<bool> {
        if self.entries.is_empty() {
            return Ok(false);
        }
        match patch_trees(walk, id, parents)? {
            Some((base, tree)) => self.contains(store, base, tree),
            None => Ok(false),
        }
    }

    // Only a matching header can force cherry to read the corresponding blobs.
    pub(crate) fn cherry_blobs(
        &mut self,
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        head: Id<H>,
        excluded: &[Id<H>],
    ) -> Result<Vec<Id<H>>> {
        let mut opts = Options::default();
        opts.parents.max = Some(1);
        let mut walk = history.excluding(&[head], excluded, opts)?;
        let mut parents = Vec::new();
        let mut trees = std::collections::BTreeSet::new();
        while let Some(id) = walk.next().transpose()? {
            if let Some((base, tree)) = patch_trees(&mut walk, id, &mut parents)? {
                let header = self.fingerprints.compute(store, base, tree, true)?;
                if let Some(matches) = self.entries.get(&header) {
                    trees.insert((base, tree));
                    trees.extend(matches.iter().map(|c| (c.base, c.tree)));
                }
            }
        }
        let mut ids = Vec::new();
        for (base, tree) in trees {
            fori_diff::tree_to_tree(&crate::stage::Store(store), base, Some(tree), |change| {
                for item in change.before.into_iter().chain(change.after) {
                    if item.mode != 0o160000 {
                        ids.push(item.id);
                    }
                }
                Ok(())
            })?;
        }
        Ok(ids)
    }
    pub(crate) fn contains(&mut self, store: &ObjectStore<H>, base: Option<Id<H>>, tree: Id<H>) -> Result<bool> {
        if self.entries.is_empty() {
            return Ok(false);
        }
        let header = self.fingerprints.prepare(store, base, tree, &mut self.delta)?;
        let Some(matches) = self.entries.get_mut(&header) else { return Ok(false) };
        let digest = self.fingerprints.digest(store, &self.delta)?;
        for item in matches {
            if item.digest.is_none() {
                item.digest = Some(self.fingerprints.compute(store, item.base, item.tree, false)?);
            }
            if item.digest == Some(digest) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
