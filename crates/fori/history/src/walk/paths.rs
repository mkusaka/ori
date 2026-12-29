use std::collections::{HashMap, HashSet};
use std::ops::Range;

use fori_core::{HashKind, Id, Result};
mod trie;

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
    trie: trie::Trie<H>,
    choices: HashMap<Position, Choice>,
    pub skipped: usize,
    bloom: Option<fori_core::trace::Bloom>,
    pub(super) rewritten: HashMap<Position, std::ops::Range<usize>>,
    pub(super) edges: Vec<Position>,
}

impl<H: HashKind> Paths<H> {
    pub(super) fn new(
        options: &Options,
        excluded: &HashSet<Position>,
        bottom: &[Id<H>],
        history: &mut History<'_, H>,
    ) -> Result<Self> {
        let mut paths = Self { bloom: fori_core::trace::bloom(), ..Default::default() };
        if history.decorated.is_some() || history.tree_filter.is_some() || !options.paths.is_empty() {
            paths.trie = trie::Trie::compile(&options.paths)?;
            paths.irrelevant.clone_from(excluded);
            // Range endpoints still matter when choosing which parent to simplify to.
            for &id in bottom {
                paths.irrelevant.remove(&history.position(id)?);
            }
        }
        Ok(paths)
    }

    fn probe(&mut self, history: &History<'_, H>, id: Id<H>, path: &[u8]) -> Option<bool> {
        if history.changed_paths == 0 || path.is_empty() {
            return None;
        }
        let filter = history
            .graph()?
            .filter(id)
            .filter(|f| history.changed_paths == -1 || i64::from(f.version()) == history.changed_paths);
        let result = filter.map(|filter| filter.maybe_changed(path));
        if result == Some(false) {
            self.skipped = self.skipped.saturating_add(1);
        }
        if let Some(stats) = &mut self.bloom {
            let counter = match result {
                None => &mut stats.missing,
                Some(false) => &mut stats.negative,
                Some(true) => &mut stats.maybe,
            };
            *counter = counter.saturating_add(1);
        }
        result
    }

    fn unchanged(&mut self, probe: Option<bool>) {
        if probe == Some(true)
            && let Some(stats) = &mut self.bloom
        {
            stats.false_positive = stats.false_positive.saturating_add(1);
        }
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
        // Commits outside the graph have no filter slot, not a missing slot.
        let probe_first = first && row.generation != u64::MAX;
        if let Some(names) = &history.decorated {
            if parent.is_none() || names.contains(&id) {
                return Ok(false);
            }
            if paths.is_empty() && history.tree_filter.is_none() {
                return Ok(true);
            }
        }
        let old = parent.map(|p| history.get(p).map(|r| r.tree)).transpose()?;
        if old == Some(tree) {
            return Ok(true);
        }
        if probe_first
            && !history.filter_prefixes.is_empty()
            && history.filter_prefixes.iter().all(|prefix| self.probe(history, id, prefix) == Some(false))
        {
            return Ok(true);
        }
        if let Some(changed) = &mut history.tree_filter {
            return changed(old, tree).map(|yes| !yes);
        }
        for (i, path) in paths.iter().enumerate() {
            if path.is_empty() {
                return Ok(old.is_none() && tree == fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?);
            }
            let probe = if probe_first { self.probe(history, id, path) } else { None };
            if probe == Some(false) {
                continue;
            }
            let before = match old {
                Some(t) => self.trie.item(history, t, i)?,
                None => None,
            };
            if before != self.trie.item(history, tree, i)? {
                return Ok(false);
            }
            self.unchanged(probe);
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
        if options.paths.is_empty() && history.tree_filter.is_none() && history.decorated.is_none() {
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

impl<H: HashKind> super::Walk<'_, '_, H> {
    /// A rename changes the literal path for the next commit, so probe it
    /// here rather than compiling one fixed path at the start of the walk.
    pub fn follow_change(
        &mut self,
        id: Id<H>,
        path: &mut Vec<u8>,
        compare: impl FnOnce(&mut Vec<u8>) -> Result<bool>,
    ) -> Result<bool> {
        let probe = self.paths.probe(self.history, id, path);
        if probe == Some(false) {
            return Ok(false);
        }
        let changed = compare(path)?;
        if !changed {
            self.paths.unchanged(probe);
        }
        Ok(changed)
    }
}
