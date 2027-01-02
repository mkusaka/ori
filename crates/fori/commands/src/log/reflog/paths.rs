//! Reflogs and explicit show objects are not ancestry ordered. Project edges on demand.
use crate::{pretty::display_parents, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{Commit, Overrides};
use fori_odb::ObjectStore;
use fori_repo::Pathspec;
use std::collections::{HashMap, HashSet};

type MatchPath<'a> = &'a mut dyn FnMut(&[u8], bool) -> Result<bool>;

pub(in crate::log) struct View<'a, H: HashKind> {
    pub(in crate::log) store: &'a ObjectStore<H>,
    pub(in crate::log) spec: &'a Pathspec,
    pub(in crate::log) first_parent: bool,
    pub(in crate::log) full_history: bool,
    pub(in crate::log) ancestry: &'a Overrides<H>,
    pub(in crate::log) parsed: Option<&'a mut HashSet<Id<H>>>,
    pub(in crate::log) attributes: Option<MatchPath<'a>>,
}

#[derive(Default)]
pub(in crate::log) struct Projection<H: HashKind> {
    pub(in crate::log) parents: Vec<Id<H>>,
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
        rewrite: bool,
    ) -> Result<Option<Id<H>>> {
        let mut changed = |old| {
            let mut hit = false;
            fori_diff::tree_to_tree(&crate::stage::Store(self.store), old, Some(commit.tree), |change| {
                if !hit {
                    hit = match &mut self.attributes {
                        Some(matches) => matches(change.path, change.gitlink())?,
                        None => self.spec.matches_entry(change.path, change.gitlink(), None)?,
                    };
                }
                Ok(())
            })?;
            Ok::<_, Error>(hit)
        };
        let mut parents = display_parents(commit, rewritten).peekable();
        if parents.peek().is_none() {
            return Ok((!changed(None)?).then(Id::null));
        }
        // Full history keeps branch points when rewriting, otherwise a change
        // against any parent suffices instead of requiring every comparison.
        let full_merge = self.full_history && !self.first_parent && display_parents(commit, rewritten).nth(1).is_some();
        if full_merge && rewrite {
            return Ok(None);
        }
        for parent in parents {
            if let Some(parsed) = &mut self.parsed {
                parsed.insert(parent);
            }
            let hit = changed(Some(revision::tree(self.store, self.ancestry.resolve(parent)?, tree)?))?;
            if full_merge && hit {
                return Ok(None);
            }
            if !full_merge && !hit {
                return Ok(Some(parent));
            }
            if self.first_parent {
                break;
            }
        }
        Ok(full_merge.then(Id::null))
    }
}

impl<H: HashKind> Projection<H> {
    pub(in crate::log) fn select(
        &mut self,
        view: &mut View<'_, H>,
        commit: &Commit<'_, H>,
        rewritten: Option<&[Id<H>]>,
        rewrite: bool,
    ) -> Result<bool> {
        if view.bypass(commit, rewritten, &mut self.tree, rewrite)?.is_some() {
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
            if i == 0 || !view.first_parent || self.nearest.contains_key(&id) {
                let next = loop {
                    if let Some(&cached) = self.nearest.get(&id) {
                        break cached;
                    }
                    if !self.seen.insert(id) {
                        return Err(Error::invalid("cycle in rewritten ancestry"));
                    }
                    self.chain.push(id);
                    view.store.read(&view.ancestry.resolve(id)?, &mut self.raw)?;
                    let row = Commit::parse(&self.raw)?;
                    let Some(parent) = view.bypass(&row, view.ancestry.parents(id), &mut self.tree, true)? else {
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
