use std::collections::{HashMap, HashSet};
use std::ops::Range;

use fori_core::{Error, HashKind, Id, Result};
use fori_diff::Item;

use super::{History, Options, Position};
mod rewrite;

#[derive(Clone)]
pub(super) struct Choice {
    pub follow: Range<usize>,
    pub show: bool,
}

#[derive(Default)]
pub(super) struct Paths<H: HashKind> {
    irrelevant: HashSet<Position>,
    items: HashMap<(Id<H>, usize), Option<Item<H>>>,
    choices: HashMap<Position, Choice>,
    pub skipped: usize,
    pub(super) rewritten_counts: HashMap<Position, usize>,
}

impl<H: HashKind> Paths<H> {
    pub(super) fn new(
        options: &Options,
        excluded: &HashSet<Position>,
        bottom: &[Id<H>],
        history: &mut History<'_, H>,
    ) -> Result<Self> {
        let mut paths = Self::default();
        if !options.paths.is_empty() {
            for path in &options.paths {
                if path.contains(&0) || path.split(|&b| b == b'/').any(|part| matches!(part, b"" | b"." | b"..")) {
                    return Err(Error::invalid("expected a literal repository path"));
                }
            }
            paths.irrelevant.clone_from(excluded);
            // Range endpoints still matter when choosing which parent to simplify to.
            for &id in bottom {
                paths.irrelevant.remove(&history.position(id)?);
            }
        }
        Ok(paths)
    }

    fn item(&mut self, history: &mut History<'_, H>, tree: Id<H>, i: usize, path: &[u8]) -> Result<Option<Item<H>>> {
        if let Some(&item) = self.items.get(&(tree, i)) {
            return Ok(item);
        }
        let item = history.tree_item(tree, path)?;
        self.items.insert((tree, i), item);
        Ok(item)
    }

    fn same(
        &mut self,
        history: &mut History<'_, H>,
        paths: &[Vec<u8>],
        pos: Position,
        parent: Option<Position>,
        first: bool,
    ) -> Result<bool> {
        let row = history.get(pos)?;
        let (id, tree) = (row.id, row.tree);
        let old = parent.map(|p| history.get(p).map(|r| r.tree)).transpose()?;
        if old == Some(tree) {
            return Ok(true);
        }
        for (i, path) in paths.iter().enumerate() {
            if first && history.graph().and_then(|g| g.filter(id)).is_some_and(|f| !f.maybe_changed(path)) {
                self.skipped = self.skipped.saturating_add(1);
                continue;
            }
            let before = match old {
                Some(t) => self.item(history, t, i, path)?,
                None => None,
            };
            if before != self.item(history, tree, i, path)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn choose(&mut self, history: &mut History<'_, H>, options: &Options, pos: Position) -> Result<Choice> {
        if let Some(choice) = self.choices.get(&pos) {
            return Ok(choice.clone());
        }
        let n = history.get(pos)?.parents.len();
        let count = if options.first_parent { n.min(1) } else { n };
        let mut choice = Choice { follow: 0..count, show: true };
        if options.paths.is_empty() {
            return Ok(choice);
        }
        if n == 0 {
            choice.show = !self.same(history, &options.paths, pos, None, true)?;
        } else {
            let mut relevant = false;
            let mut changed = false;
            let mut other_change = false;
            for i in 0..count {
                let Some(&parent) = history.get(pos)?.parents.get(i) else { continue };
                let same = self.same(history, &options.paths, pos, Some(parent), i == 0)?;
                if self.irrelevant.contains(&parent) {
                    other_change |= !same;
                    continue;
                }
                relevant = true;
                if same && !options.full_history {
                    choice.follow = i..i.saturating_add(1);
                    changed = false;
                    break;
                }
                changed |= !same;
            }
            choice.show = if relevant { changed } else { other_change };
        }
        if options.order != super::Order::Default {
            self.choices.insert(pos, choice.clone());
        }
        Ok(choice)
    }
}
