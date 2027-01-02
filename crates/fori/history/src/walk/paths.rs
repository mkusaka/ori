use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ops::Range;

use fori_core::{HashKind, Id, Result};
mod trie;

use super::{History, Options, Position, WalkRow};
mod rewrite;

#[derive(Clone)]
pub(super) struct Choice {
    pub follow: Range<usize>,
    pub show: bool,
    pull: bool,
    simplified: bool,
}

impl Choice {
    // First-parent limits traversal, not the displayed edges of a visible merge.
    pub(super) fn keep_sides(&self, options: &Options) -> bool {
        self.show && options.first_parent && !options.simplify_merges && !options.ancestry_path
    }
}

#[derive(Default)]
pub(super) struct Paths<H: HashKind> {
    irrelevant: HashSet<Position>,
    bottoms: HashSet<Position>,
    covered: HashSet<Id<H>>,
    pending: BinaryHeap<(u64, Id<H>)>,
    trie: trie::Trie<H>,
    literal: trie::Trie<H>,
    choices: HashMap<Position, Choice>,
    simplified_edges: HashMap<Position, Position>,
    pub skipped: usize,
    pub(super) last_hidden: Option<Position>,
    bloom: Option<fori_core::trace::Bloom>,
    bloom_path: Option<Box<crate::graph::BloomPath>>,
    common: usize,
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
            // The same directory negative covers every sibling. A v1 graph
            // cannot establish this for non-ASCII leaves (writer signedness).
            let names = if history.tree_filter.is_some() { &history.filter_prefixes } else { &options.paths };
            if names.len() > 1 && names.iter().all(|p| p.is_ascii()) {
                let first = &names[0];
                let n = names[1..]
                    .iter()
                    .fold(first.len(), |n, p| first[..n].iter().zip(p).take_while(|(a, b)| a == b).count());
                paths.common = first[..n].iter().rposition(|&c| c == b'/').unwrap_or(0);
            }
            paths.irrelevant.clone_from(excluded);
            // Range endpoints still matter when choosing which parent to simplify to.
            for &id in bottom {
                let pos = history.position(id)?;
                paths.irrelevant.remove(&pos);
                if history.stops.is_some() {
                    paths.bottoms.insert(pos);
                }
            }
        }
        Ok(paths)
    }

    fn probe(&mut self, history: &History<'_, H>, id: Id<H>, pos: Option<Position>, path: &[u8]) -> Option<bool> {
        if history.changed_paths == 0 || path.is_empty() {
            return None;
        }
        let graph = history.graph()?;
        let filter = match pos {
            Some(pos) => history.filter_at(pos),
            None => graph.filter(id),
        }
        .filter(|f| history.changed_paths == -1 || i64::from(f.version()) == history.changed_paths);
        let result = filter.map(|filter| {
            // Retain just the first probed name, even across renames or many pathspecs.
            let fixed = self.bloom_path.get_or_insert_with(|| Box::new(crate::graph::BloomPath::new(path.to_vec())));
            filter.maybe_changed_path(path, Some(fixed))
        });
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
            if parent.is_some() && names.contains(&id) {
                return Ok(false);
            }
            if paths.is_empty() && history.tree_filter.is_none() {
                return Ok(parent.is_some() || tree == fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?);
            }
        }
        let old = parent.map(|p| history.get(p).map(|r| r.tree)).transpose()?;
        // A first-parent Bloom lookup precedes the tree comparison, even
        // for empty commits. Otherwise trace statistics miss those probes.
        if probe_first && self.common != 0 {
            let names = if history.tree_filter.is_some() { &history.filter_prefixes[..] } else { paths };
            let ancestor = &names[0][..self.common];
            if self.probe(history, id, Some(pos), ancestor) == Some(false) {
                return Ok(true);
            }
        }
        if probe_first
            && !history.filter_prefixes.is_empty()
            && history.filter_prefixes.iter().all(|prefix| self.probe(history, id, Some(pos), prefix) == Some(false))
        {
            return Ok(true);
        }
        if let Some(changed) = &mut history.tree_filter {
            return if old == Some(tree) { Ok(true) } else { changed(old, tree).map(|yes| !yes) };
        }
        for (i, path) in paths.iter().enumerate() {
            if path.is_empty() {
                return Ok(match old {
                    Some(parent_tree) => tree == parent_tree,
                    None => tree == fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?,
                });
            }
            let probe = if probe_first { self.probe(history, id, Some(pos), path) } else { None };
            if probe == Some(false) {
                continue;
            }
            if old == Some(tree) {
                self.unchanged(probe);
                return Ok(true);
            }
            // Expanding the child first can leave the parent in the delta-base cache.
            let after = self.trie.item(history, tree, i)?;
            let before = match old {
                Some(t) => self.trie.item(history, t, i)?,
                None => None,
            };
            if before != after {
                return Ok(false);
            }
            self.unchanged(probe);
        }
        Ok(true)
    }

    // Generation-ordered exploration marks the ancestry of uninteresting
    // merge parents too. Stay within the graph and stop at the requested
    // generation instead of reading through a promisor boundary.
    pub(super) fn cover_merge(&mut self, history: &mut History<'_, H>, row: WalkRow, choice: &Choice) -> Result<()> {
        if choice.simplified || !history.graph().is_some_and(crate::Graph::has_generations) {
            return Ok(());
        }
        for i in 0..row.parent_count() {
            let Some(&p) = row.parents(history)?.get(i) else { continue };
            if history.boundary(p)? == super::WalkBoundary::Packed {
                let id = history.id(p)?;
                if self.covered.insert(id) {
                    self.pending.push((history.get(p)?.generation, id));
                }
            }
        }
        Ok(())
    }

    pub(super) fn covered(&mut self, history: &History<'_, H>, pos: Position) -> Result<bool> {
        if self.covered.is_empty() {
            return Ok(false);
        }
        let id = history.id(pos)?;
        let Some(graph) = history.graph() else { return Ok(false) };
        let Some(row) = graph.find(id)? else { return Ok(false) };
        while self.pending.peek().is_some_and(|&(level, _)| level >= row.generation) {
            let Some((_, next)) = self.pending.pop() else { break };
            let Some(entry) = graph.find(next)? else { continue };
            for parent in graph.parents(&entry) {
                let parent = parent.ok_or_else(|| fori_core::Error::corrupt("graph parent"))?;
                if self.covered.insert(parent)
                    && let Some(row) = graph.find(parent)?
                {
                    self.pending.push((row.generation, parent));
                }
            }
        }
        Ok(self.covered.contains(&id))
    }

    pub(super) fn choose(&mut self, history: &mut History<'_, H>, options: &Options, row: WalkRow) -> Result<Choice> {
        let pos = row.pos;
        if let Some(choice) = self.choices.get(&pos) {
            return Ok(choice.clone());
        }
        let n = row.parent_count();
        let count = if options.first_parent { n.min(1) } else { n };
        let mut choice = Choice { follow: 0..count, show: true, pull: false, simplified: false };
        if options.paths.is_empty() && history.tree_filter.is_none() && history.decorated.is_none() {
            return Ok(choice);
        }
        // A sparse, single-parent walk needs the edge but not the parent
        // tree. In a partial clone the latter may not exist locally.
        if n == 1 && options.sparse && history.stops.is_some() {
            return Ok(choice);
        }
        if n == 0 {
            choice.show = !self.same(history, &options.paths, pos, None, true)?;
        } else {
            let mut relevant = 0;
            let mut changed = false;
            let mut other_change = false;
            for i in 0..count {
                let Some(&parent) = row.parents(history)?.get(i) else { continue };
                if history.stops.is_some() {
                    match history.boundary(parent)? {
                        super::WalkBoundary::Packed => {
                            // Explicit range bottoms stay relevant even when
                            // they also belong to an excluded pack.
                            if !self.bottoms.contains(&parent) {
                                self.irrelevant.insert(parent);
                            }
                        }
                        super::WalkBoundary::Missing => {
                            let id = history.id(pos)?;
                            let missing = history.id(parent)?;
                            eprintln!("error: Could not read {missing}");
                            return Err(fori_core::Error::invalid(format!(
                                "cannot simplify commit {id} (because of {missing})"
                            )));
                        }
                        super::WalkBoundary::Follow => (),
                    }
                }
                let same = self.same(history, &options.paths, pos, Some(parent), i == 0)?;
                if i == 0 {
                    choice.pull = options.show_pulls && count > 1 && !same;
                }
                if self.irrelevant.contains(&parent) {
                    other_change |= !same;
                    continue;
                }
                relevant += 1;
                if same && !options.full_history {
                    choice.follow = i..i.saturating_add(1);
                    choice.simplified = true;
                    changed = choice.pull;
                    break;
                }
                changed |= !same;
            }
            choice.show = if relevant > 0 { changed } else { other_change };
            // Count relevant merge edges before rewriting: two distinct
            // parents can simplify to the same ancestor.
            if history.stops.is_some() && options.rewrite_parents && options.full_history && relevant > 1 {
                choice.show = true;
            }
        }
        choice.show |= options.sparse;
        if n > 1 && choice.simplified {
            let parent = *row
                .parents(history)?
                .get(choice.follow.start)
                .ok_or_else(|| fori_core::Error::corrupt("invalid parent range"))?;
            if !options.rewrite_parents && options.show_pulls
                || history.stops.is_some() && (!options.rewrite_parents || options.sparse)
            {
                let start = self.edges.len();
                self.edges.push(parent);
                self.rewritten.insert(pos, start..self.edges.len());
            } else if !options.rewrite_parents {
                self.simplified_edges.insert(pos, parent);
            }
        }
        if options.order != super::Order::Default
            || history.stops.is_some() && (options.rewrite_parents || !self.bottoms.is_empty())
        {
            self.choices.insert(pos, choice.clone());
        }
        Ok(choice)
    }
}

impl<H: HashKind> super::Walk<'_, '_, H> {
    /// Boundaries keep the selected merge edge, even without parent rewriting.
    pub fn boundary_parents(&mut self, id: Id<H>, out: &mut Vec<Id<H>>) -> Result<bool> {
        if self.rewritten_parents(id, out)? {
            return Ok(true);
        }
        let pos = self.history.position(id)?;
        let Some(&parent) = self.paths.simplified_edges.get(&pos) else { return Ok(false) };
        out.push(self.history.id(parent)?);
        Ok(true)
    }

    /// A path-limited range can have visited commits but no visible changes.
    pub fn last_hidden(&self) -> Option<Position> {
        self.paths.last_hidden
    }

    /// Bisection weights use simplified edges, but a hidden predecessor still
    /// distinguishes a zero-weight chain from a root at the range boundary.
    pub fn path_parents(&mut self, id: Id<H>) -> Result<(Position, &[Position], bool)> {
        let pos = self.history.position(id)?;
        let range =
            self.paths.rewritten.get(&pos).ok_or_else(|| fori_core::Error::corrupt("missing path projection"))?;
        let parents =
            self.paths.edges.get(range.clone()).ok_or_else(|| fori_core::Error::corrupt("invalid parent range"))?;
        let hidden = self
            .history
            .get(pos)?
            .parents
            .first()
            .and_then(|p| self.paths.choices.get(p))
            .is_some_and(|choice| !choice.show);
        Ok((pos, parents, hidden))
    }

    /// A literal may change after a rename; cache its route only while it is current.
    pub fn literal_changed(&mut self, id: Id<H>, path: &[u8], before: Option<Id<H>>, after: Id<H>) -> Result<bool> {
        let probe = self.paths.probe(self.history, id, None, path);
        if probe == Some(false) {
            return Ok(false);
        }
        if path.is_empty() {
            return Ok(before != Some(after));
        }
        if before != Some(after) {
            let trie = &mut self.paths.literal;
            trie.set_literal(path);
            let new = trie.item(self.history, after, 0)?;
            let old = before.map(|tree| trie.item(self.history, tree, 0)).transpose()?.flatten();
            if old != new {
                return Ok(true);
            }
        }
        self.paths.unchanged(probe);
        Ok(false)
    }

    pub fn path_unchanged(&mut self, id: Id<H>, path: &[u8]) -> bool {
        self.paths.probe(self.history, id, None, path) == Some(false)
    }

    /// A rename changes the literal path for the next commit, so probe it
    /// here rather than compiling one fixed path at the start of the walk.
    pub fn follow_change(
        &mut self,
        id: Id<H>,
        path: &mut Vec<u8>,
        compare: impl FnOnce(&mut Vec<u8>) -> Result<bool>,
    ) -> Result<bool> {
        let probe = self.paths.probe(self.history, id, None, path);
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
