//! Reflog entries are not ancestry ordered. Project each displayed edge on demand.
use crate::{pretty::display_parents, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{Commit, Overrides};
use fori_odb::ObjectStore;
use fori_repo::Pathspec;
use std::collections::{HashMap, HashSet};

pub(super) struct View<'a, H: HashKind> {
    pub(super) store: &'a ObjectStore<H>,
    pub(super) spec: &'a Pathspec,
    pub(super) first_parent: bool,
    pub(super) ancestry: &'a Overrides<H>,
    pub(super) parsed: Option<&'a mut HashSet<Id<H>>>,
}

#[derive(Default)]
pub(super) struct Projection<H: HashKind> {
    pub(super) parents: Vec<Id<H>>,
    nearest: HashMap<Id<H>, Option<Id<H>>>,
    chain: Vec<Id<H>>,
    seen: HashSet<Id<H>>,
    raw: Vec<u8>,
    tree: Vec<u8>,
}

impl<H: HashKind> View<'_, H> {
    // None keeps the commit; a matching parent bypasses it. An unchanged
    // root has no earlier matching commit, represented by the null id.
    fn bypass(
        &mut self,
        commit: &Commit<'_, H>,
        rewritten: Option<&[Id<H>]>,
        tree: &mut Vec<u8>,
    ) -> Result<Option<Id<H>>> {
        let changed = |old| {
            let mut hit = false;
            fori_diff::tree_to_tree(&crate::stage::Store(self.store), old, Some(commit.tree), |change| {
                hit = hit || self.spec.matches(change.path, None)?;
                Ok(())
            })?;
            Ok::<_, Error>(hit)
        };
        let mut parents = display_parents(commit, rewritten).peekable();
        if parents.peek().is_none() {
            return Ok((!changed(None)?).then(Id::null));
        }
        for parent in parents {
            if let Some(parsed) = &mut self.parsed {
                parsed.insert(parent);
            }
            if !changed(Some(revision::tree(self.store, parent, tree)?))? {
                return Ok(Some(parent));
            }
            if self.first_parent {
                break;
            }
        }
        Ok(None)
    }
}

impl<H: HashKind> Projection<H> {
    pub(super) fn select(
        &mut self,
        view: &mut View<'_, H>,
        commit: &Commit<'_, H>,
        rewritten: Option<&[Id<H>]>,
        rewrite: bool,
    ) -> Result<bool> {
        if view.bypass(commit, rewritten, &mut self.tree)?.is_some() {
            return Ok(false);
        }
        if !rewrite {
            return Ok(true);
        }
        // Git revision.c:rewrite_one_1 and rewrite_parents bypass unchanged
        // commits and collapse parents that reach the same visible ancestor.
        self.parents.clear();
        debug_assert!(self.seen.is_empty());
        for (i, mut id) in display_parents(commit, rewritten).enumerate() {
            if i == 0 || !view.first_parent {
                let next = loop {
                    if let Some(&cached) = self.nearest.get(&id) {
                        break cached;
                    }
                    if !self.seen.insert(id) {
                        return Err(Error::invalid("cycle in rewritten ancestry"));
                    }
                    self.chain.push(id);
                    view.store.read(&id, &mut self.raw)?;
                    let row = Commit::parse(&self.raw)?;
                    let Some(parent) = view.bypass(&row, view.ancestry.parents(id), &mut self.tree)? else {
                        break Some(id);
                    };
                    if parent.is_null() {
                        break None;
                    }
                    id = parent;
                };
                for visited in self.chain.drain(..) {
                    self.seen.remove(&visited);
                    self.nearest.insert(visited, next);
                }
                let Some(parent) = next else { continue };
                id = parent;
            }
            if self.seen.insert(id) {
                self.parents.push(id);
            }
        }
        for id in &self.parents {
            self.seen.remove(id);
        }
        Ok(true)
    }
}
