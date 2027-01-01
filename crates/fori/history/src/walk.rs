use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

use fori_core::{Error, HashKind, Id, Result};

use crate::{History, Position, table::WalkRow};
mod children;
use children::{ChildEdges, ChildSlots};
mod limit;
mod topo;
use topo::GraphTopo;
mod page;
pub use page::{Need, Page};
mod paths;
use paths::Paths;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Parents {
    pub min: usize,
    pub max: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Order {
    #[default]
    Default,
    Date,
    AuthorDate,
    Topo,
}

pub struct ObjectEdge<H: HashKind> {
    pub id: Id<H>,
    pub tree: Option<Id<H>>,
}

/// Packed commits can supply an excluded tree. A promised hole has no row to load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WalkBoundary {
    Follow,
    Packed,
    Missing,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    pub order: Order,
    pub first_parent: bool,
    pub reverse: bool,
    pub max_count: Option<usize>,
    pub skip: usize,
    pub since: Option<u64>,
    /// Reject older rows after queuing parents, even across clock skew.
    pub since_as_filter: Option<u64>,
    pub until: Option<u64>,
    pub parents: Parents,
    /// Literal paths from the repository root, including directories.
    pub paths: Vec<Vec<u8>>,
    pub full_history: bool,
    pub show_pulls: bool,
    pub sparse: bool,
    pub rewrite_parents: bool,
    pub maximal_only: bool,
    pub exclude_first_parent: bool,
    pub simplify_merges: bool,
    pub ancestry_path: bool,
    pub ancestry_anchors: Vec<Position>,
    /// Input order of explicitly named revisions, including exclusions.
    pub start_order: Vec<Position>,
    /// Rev-list discards parent links of rows it emits during exploration.
    pub discard_parents: bool,
}

#[derive(Default)]
struct Visited {
    words: Vec<u64>,
    dense: usize,
    sparse: HashSet<Position>,
}

impl From<HashSet<Position>> for Visited {
    fn from(sparse: HashSet<Position>) -> Self {
        Self { sparse, ..Self::default() }
    }
}

impl Visited {
    fn insert(&mut self, pos: Position) -> bool {
        // Fresh histories intern positions densely. Freeze the prefix at the first gap
        // so a short walk in a reused history never allocates up to a distant tip.
        let index = pos.0 as usize / 64;
        if index == self.words.len() && self.sparse.is_empty() {
            self.words.push(0);
        }
        let Some(word) = self.words.get_mut(index) else { return self.sparse.insert(pos) };
        let bit = 1 << (pos.0 % 64);
        let fresh = *word & bit == 0;
        *word |= bit;
        self.dense += usize::from(fresh);
        fresh
    }

    fn contains(&self, pos: Position) -> bool {
        match self.words.get(pos.0 as usize / 64) {
            Some(word) => word & (1 << (pos.0 % 64)) != 0,
            None => self.sparse.contains(&pos),
        }
    }

    fn remove(&mut self, pos: Position) -> bool {
        let Some(word) = self.words.get_mut(pos.0 as usize / 64) else { return self.sparse.remove(&pos) };
        let bit = 1 << (pos.0 % 64);
        let present = *word & bit != 0;
        *word &= !bit;
        self.dense -= usize::from(present);
        present
    }

    fn len(&self) -> usize {
        self.dense + self.sparse.len()
    }
}

#[test]
fn dense_walk_marks_do_not_hash_or_allocate_across_gaps() {
    let mut seen = Visited::default();
    for i in 0..257 {
        assert!(seen.insert(Position(i)));
        assert!(!seen.insert(Position(i)));
    }
    assert_eq!(seen.words.len(), 5);
    assert_eq!(seen.sparse.capacity(), 0);
    assert!(seen.insert(Position(u32::MAX)));
    assert!(seen.insert(Position(320)));
    assert!(seen.insert(Position(319)));
    for i in [0, 63, 64, 256, 319, 320, u32::MAX] {
        assert!(!seen.insert(Position(i)));
    }
    assert_eq!(seen.words.len(), 5);
    assert_eq!(seen.len(), 260);

    let mut excluded = Visited::from(HashSet::from([Position(1), Position(64)]));
    assert!(excluded.insert(Position(0)));
    assert!(!excluded.insert(Position(1)));
    assert!(!excluded.insert(Position(64)));
    assert_eq!(excluded.len(), 3);
}

pub struct Walk<'h, 'a, H: HashKind> {
    history: &'h mut History<'a, H>,
    options: Options,
    tips_only: bool,
    limited: bool,
    paths: Paths<H>,
    seen: Visited,
    queue: BinaryHeap<(u64, Reverse<usize>, Position)>,
    children: ChildSlots,
    pending: BinaryHeap<(u64, Position)>,
    serial: usize,
    backwards: Vec<Id<H>>,
    finished: bool,
    deferred: Option<fori_core::Error>,
    retain: bool,
    saved: Vec<u8>,
    saved_id: Option<Id<H>>,
    missing: Option<Missing<H>>,
    crossed_promise: bool,
    child_edges: Option<ChildEdges>,
    sources: Option<HashMap<Position, Position>>,
    maximal: HashSet<Position>,
    graph_topo: Option<GraphTopo>,
}

impl<'a, H: HashKind> History<'a, H> {
    pub fn walk(&mut self, tips: &[Id<H>], options: Options) -> Result<Walk<'_, 'a, H>> {
        self.excluding(tips, &[], options)
    }

    /// `left...right`, excluding every best common ancestor.
    pub fn symmetric(&mut self, left: Id<H>, right: Id<H>, options: Options) -> Result<Walk<'_, 'a, H>> {
        let bases = self.merge_bases(left, &[right])?;
        self.excluding(&[left, right], &bases, options)
    }

    /// Classify commits before either queue tries to read their contents.
    pub fn stop_at(&mut self, allow_graph: bool, stop: impl Fn(Id<H>) -> Result<WalkBoundary> + Send + 'a) {
        self.stops = Some(Box::new(move |id, graph| {
            let boundary = stop(id)?;
            // Only a promised hole may use a graph row. A packed commit is
            // still uninteresting, and a physical check always needs the object.
            if allow_graph
                && boundary == WalkBoundary::Missing
                && let Some(graph) = graph
                && graph.find(id)?.is_some()
            {
                return Ok(WalkBoundary::Follow);
            }
            Ok(boundary)
        }));
    }

    fn boundary(&self, pos: Position) -> Result<WalkBoundary> {
        match &self.stops {
            Some(stop) => stop(self.id(pos)?, self.graph()),
            None => Ok(WalkBoundary::Follow),
        }
    }

    /// Object walks mark only the trees at edges crossing into excluded
    /// history. A tree reused from deeper in that history can still be new.
    pub fn object_edges(
        &mut self,
        tips: &[Id<H>],
        negative: &[Id<H>],
        options: &Options,
        explicit: &[Id<H>],
        immediate: bool,
    ) -> Result<Vec<ObjectEdge<H>>> {
        let selection = Options {
            // Edge discovery precedes output filters, limits and reversal.
            sparse: true,
            order: if immediate { Order::Default } else { options.order },
            since: options.since,
            // A limited revision list applies date filters before marking its edges.
            until: if immediate { None } else { options.until },
            since_as_filter: if immediate { None } else { options.since_as_filter },
            paths: options.paths.clone(),
            first_parent: options.first_parent,
            exclude_first_parent: options.exclude_first_parent,
            full_history: options.full_history,
            ..Options::default()
        };
        let mut excluded = self.exclusions(tips, negative, options.exclude_first_parent)?;
        let mut walk = self.start(tips, negative, selection, excluded.clone(), None)?;
        if immediate {
            walk.tips_only(true)?;
        }
        let mut edges = Vec::new();
        let mut packed = HashSet::new();
        while let Some((pos, follow)) = walk.advance_row()? {
            let row = walk.history.walk_row(pos)?;
            // First-parent limits traversal, but an excluded second parent
            // is still an edge unless path simplification removed it.
            let inspect = if options.first_parent && options.paths.is_empty() && walk.history.tree_filter.is_none() {
                0..row.parent_count()
            } else {
                follow
            };
            for i in inspect {
                let Some(&parent) = row.parents(walk.history)?.get(i) else { continue };
                let crossing = excluded.remove(&parent);
                if !crossing && walk.history.stops.is_none() {
                    continue;
                }
                let boundary = walk.history.boundary(parent)?;
                if boundary == WalkBoundary::Packed {
                    if !packed.insert(parent) {
                        continue;
                    }
                } else if !crossing || immediate && options.order == Order::Default {
                    continue;
                }
                // An unlimited walk sees unparsed parent stubs at edge time.
                let tree = if immediate && options.order == Order::Default || boundary == WalkBoundary::Missing {
                    None
                } else {
                    Some(walk.history.get(parent)?.tree)
                };
                edges.push(ObjectEdge { id: walk.history.id(parent)?, tree });
            }
        }
        for &id in explicit {
            let pos = walk.history.position(id)?;
            if excluded.remove(&pos) {
                edges.push(ObjectEdge { id, tree: Some(walk.history.get(pos)?.tree) });
            }
        }
        Ok(edges)
    }

    /// `a..b` is `tips = [b]`, `negative = [a]`, as is `b ^a`.
    pub fn excluding(&mut self, tips: &[Id<H>], negative: &[Id<H>], options: Options) -> Result<Walk<'_, 'a, H>> {
        if !negative.is_empty()
            && self.stops.is_none()
            && self.decorated.is_none()
            && self.tree_filter.is_none()
            && options.paths.is_empty()
            && !options.simplify_merges
            && !options.maximal_only
        {
            if options.order == Order::Default
                || options.ancestry_path
                || !self.graph().is_some_and(crate::Graph::has_generations)
            {
                let limited = self.limit(tips, negative, &[], &options)?;
                let options = Options { ancestry_path: false, ..options };
                let mut walk = self.start(&[], &[], options, limited.excluded, None)?;
                walk.limited = true;
                walk.queue = limited.rows.into_iter().enumerate().map(|(i, pos)| (0, Reverse(i), pos)).collect();
                return Ok(walk);
            }
            if options.first_parent {
                let topo = GraphTopo::new(self, tips, negative, &options)?;
                let mut walk = self.start(&[], &[], options, HashSet::new(), None)?;
                walk.graph_topo = Some(topo);
                return Ok(walk);
            }
        }
        self.excluding_full(tips, negative, options)
    }

    /// Walks that inspect physical missing edges need the full exclusion set.
    pub fn excluding_full(&mut self, tips: &[Id<H>], negative: &[Id<H>], options: Options) -> Result<Walk<'_, 'a, H>> {
        let seen = self.exclusions(tips, negative, options.exclude_first_parent)?;
        self.start(tips, negative, options, seen, None)
    }

    /// Ordered display walks discover gaps before applying limits. A full
    /// sort (including --children) can also select their IDs.
    pub fn ordered_with_gaps(
        &mut self,
        tips: &[Id<H>],
        negative: &[Id<H>],
        options: Options,
        children: bool,
    ) -> Result<Walk<'_, 'a, H>> {
        if options.order == Order::Default
            || !options.paths.is_empty()
            || self.tree_filter.is_some()
            || self.stops.is_some()
            || options.simplify_merges
            || options.ancestry_path
        {
            return Err(Error::unsupported("ordered missing walk with boundaries or path simplification"));
        }
        let seen = self.exclusions(tips, negative, options.exclude_first_parent)?;
        let missing = Missing {
            generations: !children && self.graph().is_some_and(crate::Graph::has_generations),
            ..Missing::default()
        };
        self.start(tips, negative, options, seen, Some(missing))
    }

    /// A no-walk compares explicit tips before suppressing packed commits.
    /// Only visible tips need their displayed parent chains simplified.
    pub fn tip_walk(&mut self, tips: &[Id<H>], mut options: Options, sorted: bool) -> Result<Walk<'_, 'a, H>> {
        // Git prepare_revision_walk returns before the topological sort for --no-walk.
        options.order = Order::Default;
        if self.stops.is_none() || options.paths.is_empty() && self.tree_filter.is_none() {
            let mut walk = self.walk(tips, options)?;
            walk.tips_only(sorted)?;
            return Ok(walk);
        }
        let mut walk = self.walk(&[], options)?;
        for &id in tips {
            let pos = walk.history.position(id)?;
            if walk.seen.insert(pos) {
                walk.queue.push((walk.history.get(pos)?.time, Reverse(walk.seen.len()), pos));
            }
        }
        walk.tips_only(sorted)?;
        Ok(walk)
    }

    fn exclusions(&mut self, tips: &[Id<H>], negative: &[Id<H>], first_parent: bool) -> Result<HashSet<Position>> {
        if self.stops.is_some() {
            // An explicitly named packed tip starts an uninteresting closure.
            // A packed parent reached later merely stops the positive queue.
            let mut stack = Vec::new();
            for &id in negative {
                stack.push(self.position(id)?);
            }
            for &id in tips {
                let pos = self.position(id)?;
                if self.boundary(pos)? == WalkBoundary::Packed {
                    stack.push(pos);
                }
            }
            let mut excluded = HashSet::new();
            let limit = if first_parent { 1 } else { usize::MAX };
            while let Some(pos) = stack.pop() {
                if !excluded.insert(pos) || self.boundary(pos)? == WalkBoundary::Missing {
                    continue;
                }
                stack.extend(self.get(pos)?.parents.iter().take(limit).copied());
            }
            return Ok(excluded);
        }
        if first_parent {
            let mut excluded = HashSet::new();
            for &id in negative {
                let mut pos = self.position(id)?;
                while excluded.insert(pos) {
                    let Some(&parent) = self.get(pos)?.parents.first() else { break };
                    pos = parent;
                }
            }
            Ok(excluded)
        } else {
            self.ancestors(negative, None)
        }
    }

    fn start(
        &mut self,
        tips: &[Id<H>],
        negative: &[Id<H>],
        mut options: Options,
        mut seen: HashSet<Position>,
        ordered_gaps: Option<Missing<H>>,
    ) -> Result<Walk<'_, 'a, H>> {
        self.collect_author = options.order == Order::AuthorDate;
        options.full_history |= options.simplify_merges || options.ancestry_path;
        if options.simplify_merges && options.order == Order::Default {
            options.order = Order::Topo;
        }
        let mut paths = Paths::new(&options, &seen, negative, self)?;
        paths.rewrite(self, tips, negative, &mut seen, &options)?;
        let mut walk = Walk {
            history: self,
            paths,
            options,
            tips_only: false,
            limited: false,
            seen: seen.into(),
            queue: BinaryHeap::new(),
            children: ChildSlots::default(),
            pending: BinaryHeap::new(),
            serial: 0,
            backwards: Vec::new(),
            finished: false,
            deferred: None,
            retain: false,
            saved: Vec::new(),
            saved_id: None,
            missing: None,
            crossed_promise: false,
            child_edges: None,
            sources: None,
            maximal: HashSet::new(),
            graph_topo: None,
        };
        for &id in tips {
            let pos = walk.history.position(id)?;
            if walk.options.maximal_only {
                walk.maximal.insert(pos);
            }
            walk.enqueue(pos)?;
        }
        // A single tip and its linear prefix have no ordering choices. In
        // particular, without generation numbers counting children here
        // would read the entire history before emitting even the first ID.
        if ordered_gaps.is_some() {
            walk.missing = ordered_gaps;
            if walk.options.order == Order::AuthorDate {
                for &id in negative {
                    let pos = walk.history.position(id)?;
                    walk.check_author(pos)?;
                }
            }
            walk.prepare_order()?;
        } else if walk.options.order != Order::Default && walk.options.max_count != Some(0) && walk.queue.len() > 1 {
            walk.prepare_order()?;
        }
        Ok(walk)
    }
}

#[derive(Default)]
struct Missing<H: HashKind> {
    graph_rows: bool,
    generations: bool,
    ordered: HashSet<Position>,
    pending: VecDeque<Position>,
    selected: Vec<Id<H>>,
}

impl<H: HashKind> Walk<'_, '_, H> {
    /// Seed named tips before selection, including tips hidden by path simplification.
    pub fn track_sources(&mut self, tips: impl Iterator<Item = Id<H>>) -> Result<()> {
        let mut sources = HashMap::new();
        for tip in tips {
            let pos = self.history.position(tip)?;
            sources.insert(pos, pos);
        }
        self.sources = Some(sources);
        Ok(())
    }

    pub fn source_tip(&self, id: Id<H>) -> Result<Id<H>> {
        if let Some(sources) = &self.sources
            && let Some(pos) = self.history.known_position(id)
            && let Some(&tip) = sources.get(&pos)
        {
            return self.history.id(tip);
        }
        Ok(id)
    }

    /// Use the walk's snapshot for object reads outside the traversal, including diffs.
    pub fn overrides(&self) -> &crate::Overrides<H> {
        &self.history.overrides
    }

    /// Graft and shallow parents apply before path simplification, including for diffs.
    pub fn graft_parents(&self, id: Id<H>) -> Option<&[Id<H>]> {
        self.history.overrides.parents(id)
    }

    pub fn discard_topo_parents(&mut self, id: Id<H>) {
        if let (Some(topo), Some(pos)) = (&mut self.graph_topo, self.history.known_position(id)) {
            topo.reported(pos);
        }
    }

    /// A first-parent walk can name an untouched side parent. Its prefix has
    /// no timestamp or parents, even when pretty fields later read its body.
    pub fn unparsed_boundary(&self, id: Id<H>) -> bool {
        self.options.first_parent
            && self.history.known_position(id).is_none_or(|pos| {
                self.graph_topo.as_ref().map_or_else(|| !self.history.loaded(pos), |topo| !topo.parsed(pos))
            })
    }

    /// Read a boundary's effective ancestry and sort key from the same walk.
    pub fn boundary_row(&mut self, id: Id<H>, out: &mut Vec<Id<H>>) -> Result<u64> {
        let pos = self.history.position(id)?;
        // A promised hole is still a named parent, but has no commit row.
        let boundary = self.history.boundary(pos)?;
        if boundary == WalkBoundary::Missing {
            out.clear();
            if self.options.order == Order::AuthorDate {
                return Err(Error::invalid(format!("cannot read commit object {id}")));
            }
            return Ok(0);
        }
        // A first-parent walk names untouched side parents without parsing
        // their ancestry. Reading an author date must not add dependencies.
        if self.unparsed_boundary(id) && !(self.crossed_promise && boundary == WalkBoundary::Packed) {
            out.clear();
            return if self.options.order == Order::AuthorDate { self.history.read_author(id) } else { Ok(0) };
        }
        self.rewritten_parents(id, out)?;
        match self.options.order {
            Order::AuthorDate => self.history.author_time(pos).map_err(|err| match err.reason() {
                fori_core::Reason::Missing(_) => Error::invalid(format!("cannot read commit object {id}")),
                _ => err,
            }),
            Order::Date => Ok(self.history.get(pos)?.time),
            _ => Ok(0),
        }
    }

    /// Get the parents used by the simplified walk, without changing
    /// the original bytes displayed by raw formats or used by diffs.
    pub fn rewritten_parents(&mut self, id: Id<H>, out: &mut Vec<Id<H>>) -> Result<bool> {
        out.clear();
        let pos = self.history.position(id)?;
        let Some(range) = self.paths.rewritten.get(&pos) else {
            if !self.options.rewrite_parents && self.history.stops.is_none() {
                return Ok(false);
            }
            let row = self.history.walk_row(pos)?;
            for &parent in row.parents(self.history)? {
                out.push(self.history.id(parent)?);
            }
            return Ok(true);
        };
        for &parent in self.paths.edges.get(range.clone()).ok_or_else(|| Error::corrupt("invalid parent range"))? {
            out.push(self.history.id(parent)?);
        }
        Ok(true)
    }

    /// Stop each branch at an absent parent, recording that edge instead
    /// of suppressing errors for unreadable or malformed objects.
    pub fn collect_missing_parents(&mut self, graph_rows: bool) -> Result<()> {
        if self.options.order != Order::Default || !self.options.paths.is_empty() || self.history.tree_filter.is_some()
        {
            return Err(Error::unsupported("missing parents in ordered or path-limited walks"));
        }
        self.missing = Some(Missing { graph_rows, ..Missing::default() });
        Ok(())
    }

    /// Get the row the walk used, without requiring the commit body.
    pub fn commit_row(&mut self, id: Id<H>) -> Result<crate::Parsed<'_, H>> {
        let pos = self.history.known_position(id).ok_or_else(|| Error::invalid("unknown walk commit"))?;
        self.history.get(pos)
    }

    pub fn take_validated_literal_trees(&mut self) -> HashSet<Id<H>> {
        std::mem::take(&mut self.history.validated_literal_trees)
    }

    pub fn commit_tree(&mut self, id: Id<H>) -> Result<Id<H>> {
        Ok(self.commit_row(id)?.tree)
    }

    /// Format a body emitted by this walk without parsing its header again
    /// when traversal had to read the commit outside the graph.
    pub fn display_commit<'r>(&self, id: Id<H>, raw: &'r [u8]) -> Result<crate::Commit<'r, H>> {
        self.history.display_commit(id, raw)
    }

    pub fn commit_edges(&mut self, id: Id<H>, out: &mut Vec<Id<H>>) -> Result<Id<H>> {
        let pos = self.history.known_position(id).ok_or_else(|| Error::invalid("unknown walk commit"))?;
        let row = self.history.walk_row(pos)?;
        out.clear();
        for &parent in row.parents(self.history)? {
            out.push(self.history.id(parent)?);
        }
        self.commit_tree(id)
    }

    fn gap(&self, pos: Position) -> bool {
        self.missing.as_ref().is_some_and(|m| m.ordered.contains(&pos))
    }

    pub fn ordered_gap(&self, id: Id<H>) -> bool {
        self.history.known_position(id).is_some_and(|pos| self.gap(pos))
    }

    pub fn missing_parents(&self) -> &[Id<H>] {
        self.missing.as_ref().map_or(&[], |m| m.selected.as_slice())
    }

    /// Collect direct edges before output limits and message filters. A later
    /// tip can add a child to an already visited commit, even with -n1.
    pub fn prepare_children(&mut self) -> Result<()> {
        if self.tips_only || self.options.max_count == Some(0) && self.missing.is_none() {
            return Ok(());
        }
        self.child_edges = Some(ChildEdges::default());
        let limit = self.options.max_count.take().unwrap_or(usize::MAX);
        while let Some(id) = self.advance()? {
            if self.backwards.len() < limit {
                self.backwards.push(id);
            }
        }
        self.finished = true;
        if !self.options.reverse {
            self.backwards.reverse();
        }
        Ok(())
    }

    pub fn child_ids(&self, id: Id<H>, out: &mut Vec<Id<H>>) -> Result<()> {
        out.clear();
        let Some(edges) = &self.child_edges else { return Ok(()) };
        let Some(parent) = self.history.known_position(id) else { return Ok(()) };
        edges.visit(parent, |child| {
            out.push(self.history.id(child)?);
            Ok(())
        })
    }

    pub fn bloom_skips(&self) -> usize {
        self.paths.skipped
    }

    /// Limit an initial date queue to its explicit tips. Equal priorities
    /// preserve the insertion ordinal for --no-walk=unsorted.
    pub fn tips_only(&mut self, sorted: bool) -> Result<()> {
        // Paths still decide whether each explicit tip is shown. Only
        // following its parents is disabled; ordered walks seed a different queue.
        if self.options.order != Order::Default || self.limited || self.graph_topo.is_some() {
            return Err(Error::refused("--no-walk with explicit commit ordering"));
        }
        self.tips_only = true;
        if !sorted {
            let mut tips = std::mem::take(&mut self.queue).into_vec();
            for item in &mut tips {
                item.0 = 0;
            }
            self.queue = BinaryHeap::from(tips);
        }
        Ok(())
    }

    fn discover(&mut self, pos: Position) -> Result<bool> {
        if !self.seen.insert(pos) {
            return Ok(false);
        }
        let boundary = self.history.boundary(pos)?;
        // Checking a missing positive parent parses the packed promises. An
        // absent ancestor below an exclusion doesn't expose those side rows.
        self.crossed_promise |= boundary == WalkBoundary::Missing;
        if boundary == WalkBoundary::Packed && self.options.first_parent && self.options.rewrite_parents {
            self.history.get(pos)?;
        }
        Ok(boundary == WalkBoundary::Follow)
    }

    // A graph row lacks the author date. Check at exploration time, not
    // when the last child releases the parent, to preserve partial output.
    fn check_author(&mut self, pos: Position) -> Result<()> {
        if self.options.order == Order::AuthorDate
            && (self.history.stops.is_some() || self.missing.is_some())
            && self.history.graph().is_some()
            && let Err(err) = self.history.author_time(pos)
        {
            return match err.reason() {
                fori_core::Reason::Missing(id) => Err(Error::invalid(format!("cannot read commit object {id}"))),
                _ => Err(err),
            };
        }
        Ok(())
    }

    fn enqueue(&mut self, pos: Position) -> Result<()> {
        if self.discover(pos)? {
            self.check_author(pos)?;
            let time = if let Some(missing) = &mut self.missing {
                let id = self.history.id(pos)?;
                let time = if !missing.graph_rows && self.history.graph().is_some() {
                    self.history.tip_kind(id).and_then(|_| self.history.get(pos).map(|row| row.time))
                } else {
                    self.history.get(pos).map(|row| row.time)
                };
                match time {
                    Ok(time) => time,
                    Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                        // Missing parents have date zero and still participate in skip and count limits.
                        if self.child_edges.is_some() {
                            missing.ordered.insert(pos);
                            missing.selected.push(id);
                        } else {
                            missing.pending.push_back(pos);
                        }
                        0
                    }
                    Err(e) => return Err(e),
                }
            } else {
                self.history.get(pos)?.time
            };
            self.queue.push((time, Reverse(self.seen.len()), pos));
        }
        Ok(())
    }

    fn promisor_paths(&self) -> bool {
        self.history.stops.is_some() && (!self.options.paths.is_empty() || self.history.tree_filter.is_some())
    }

    fn prepare_order(&mut self) -> Result<()> {
        let mut tips = Vec::new();
        while let Some((_, _, pos)) = self.queue.pop() {
            tips.push(pos);
        }
        let mut cutoff = u64::MAX;
        for &pos in &tips {
            // Check initial path comparisons in queue order before the
            // generation heap can reorder equal-generation failures.
            let row = self.history.walk_row(pos)?;
            if self.promisor_paths() {
                self.paths.choose(self.history, &self.options, row)?;
            }
            self.children.select(pos, 0);
            let generation = row.generation;
            cutoff = cutoff.min(generation);
            self.pending.push((generation, pos));
        }
        self.count_children(cutoff)?;
        // Topo order uses a stack, except that initial tips keep their date order.
        if self.options.order == Order::Topo {
            tips.reverse();
        }
        for pos in tips {
            if self.children.get(pos) == Some(0) {
                self.ready(pos)?;
            }
        }
        Ok(())
    }

    // Without generation numbers Git sorts the completed first-parent list.
    // Side parents already selected by another tip still constrain that sort.
    fn order_selected_parents(&self) -> bool {
        self.options.first_parent
            && self.history.graph().is_none()
            && self.options.paths.is_empty()
            && self.history.tree_filter.is_none()
    }

    // Below this generation no commit can still contribute a child to a ready tip.
    fn count_children(&mut self, cutoff: u64) -> Result<()> {
        let mut side_parents = Vec::new();
        while self.pending.peek().is_some_and(|&(level, _)| level >= cutoff) {
            let Some((_, pos)) = self.pending.pop() else { break };
            self.check_author(pos)?;
            let row = self.history.walk_row(pos)?;
            if self.options.since.is_some_and(|min| row.time < min) {
                continue;
            }
            if self.order_selected_parents() {
                side_parents.extend(row.parents(self.history)?.iter().skip(1).copied());
            }
            let choice = self.paths.choose(self.history, &self.options, row)?;
            for i in choice.follow {
                let Some(&parent) = row.parents(self.history)?.get(i) else { continue };
                if self.discover(parent)? {
                    match self.history.get(parent) {
                        Ok(row) => self.pending.push((row.generation, parent)),
                        Err(err) => {
                            let Some(missing) = &mut self.missing else { return Err(err) };
                            if !matches!(err.reason(), fori_core::Reason::Missing(_)) {
                                return Err(err);
                            }
                            let id = self.history.id(parent)?;
                            missing.selected.push(id);
                            // Git revision.c:indegree_walk_step skips unparsed parents.
                            if missing.generations {
                                continue;
                            }
                            if self.options.order == Order::AuthorDate {
                                return Err(Error::invalid(format!("cannot read commit object {id}")));
                            }
                            missing.ordered.insert(parent);
                        }
                    }
                    self.children.select(parent, 1);
                } else if let Some(n) = self.children.get_mut(parent) {
                    *n = n.saturating_add(1);
                }
            }
        }
        for parent in side_parents {
            if let Some(n) = self.children.get_mut(parent) {
                *n = n.saturating_add(1);
            }
        }
        Ok(())
    }

    fn ready(&mut self, pos: Position) -> Result<()> {
        let key = match self.options.order {
            Order::Topo => self.serial as u64,
            Order::AuthorDate => self.history.author_time(pos)?,
            Order::Date if self.gap(pos) => 0,
            Order::Date | Order::Default => self.history.get(pos)?.time,
        };
        self.queue.push((key, Reverse(self.serial), pos));
        self.serial = self.serial.saturating_add(1);
        Ok(())
    }

    fn advance(&mut self) -> Result<Option<Id<H>>> {
        self.advance_row()?.map(|(pos, _)| self.history.id(pos)).transpose()
    }

    fn select(&mut self, time: u64, count: usize) -> bool {
        let Parents { min, max } = self.options.parents;
        if count < min
            || max.is_some_and(|limit| count > limit)
            || self.options.since_as_filter.is_some_and(|min| time < min)
            || self.options.until.is_some_and(|max| time > max)
        {
            return false;
        }
        if self.options.skip != 0 {
            self.options.skip -= 1;
            return false;
        }
        if let Some(limit) = &mut self.options.max_count {
            *limit = limit.saturating_sub(1);
        }
        true
    }

    fn advance_row(&mut self) -> Result<Option<(Position, std::ops::Range<usize>)>> {
        while self.options.max_count != Some(0) {
            let (key, pos) = if let Some(topo) = &mut self.graph_topo {
                let Some(pos) = topo.next(self.history, &self.options)? else { break };
                (0, pos)
            } else {
                let Some((key, _, pos)) = self.queue.pop() else { break };
                (key, pos)
            };
            if self.limited && self.seen.contains(pos) {
                continue;
            }
            if self.gap(pos) {
                if self.options.since.unwrap_or(0) == 0 && self.select(0, 0) {
                    return Ok(Some((pos, 0..0)));
                }
                continue;
            }
            // Default-order ties retain discovery order, including real epoch-zero commits.
            if key == 0 && self.missing.as_ref().is_some_and(|m| m.pending.front() == Some(&pos)) {
                let selected = self.options.since.unwrap_or(0) == 0 && self.select(0, 0);
                if let Some(missing) = &mut self.missing {
                    missing.pending.pop_front();
                    if selected {
                        missing.selected.push(self.history.id(pos)?);
                    }
                }
                continue;
            }
            let row = self.history.walk_row(pos)?;
            let time = row.time;
            if self.options.since.is_some_and(|min| time < min) {
                continue;
            }
            let count = row.parent_count();
            if !self.limited
                && self.options.order != Order::Default
                && self.children.is_empty()
                && count > 1
                && !self.options.first_parent
            {
                // Seed the normal ordered walk at the fork, not at the original
                // tip. The already emitted prefix stays in `seen`.
                self.queue.push((time, Reverse(self.seen.len()), pos));
                self.prepare_order()?;
                continue;
            }
            if self.retain {
                let id = self.history.id(pos)?;
                self.saved_id = self.history.take_body(id, &mut self.saved).then_some(id);
            }
            let promisor_paths = self.promisor_paths();
            if promisor_paths && self.paths.covered(self.history, pos)? {
                continue;
            }
            let choice = self.paths.choose(self.history, &self.options, row)?;
            if promisor_paths {
                if self.tips_only && self.history.boundary(pos)? != WalkBoundary::Follow {
                    continue;
                }
                if count > 1 && self.options.order != Order::Default && self.child_edges.is_none() {
                    self.paths.cover_merge(self.history, row, &choice)?;
                }
                if choice.show && self.options.rewrite_parents && !self.options.sparse {
                    self.paths.rewrite_tip(self.history, &self.options, row, &choice)?;
                }
            }
            if let Some(edges) = &mut self.child_edges {
                // First-parent limits traversal, not the edges of a merge
                // whose other parents are also reached from explicit tips.
                let range =
                    if self.options.first_parent && self.options.paths.is_empty() && self.history.tree_filter.is_none()
                        || choice.keep_sides(&self.options) && self.paths.rewritten.contains_key(&pos)
                    {
                        0..count
                    } else {
                        choice.follow.clone()
                    };
                let parents =
                    row.parents(self.history)?.get(range).ok_or_else(|| Error::corrupt("invalid parent range"))?;
                for &parent in parents {
                    edges.prepend(parent, pos);
                }
            }
            // Git revision.c:process_parents assigns the first source before filtering or reversal.
            if let Some(sources) = &mut self.sources
                && !self.tips_only
                && let Some(&source) = sources.get(&pos)
            {
                let parents = row
                    .parents(self.history)?
                    .get(choice.follow.clone())
                    .ok_or_else(|| Error::corrupt("invalid parent range"))?;
                for &parent in parents {
                    sources.entry(parent).or_insert(source);
                }
            }
            let release = if !self.children.is_empty() && self.order_selected_parents() {
                0..count
            } else {
                choice.follow.clone()
            };
            for i in release {
                if self.tips_only || self.limited || self.graph_topo.is_some() {
                    break;
                }
                if let Some(&parent) = row.parents(self.history)?.get(i) {
                    // Git marks a parent when it visits the child, not before
                    // the walk. Equal-time tips can be emitted in either order.
                    if self.options.maximal_only {
                        self.maximal.remove(&parent);
                    }
                    if self.children.is_empty() {
                        self.enqueue(parent)?;
                        continue;
                    }
                    // Stopped and unselected side parents never entered the queue.
                    if !self.pending.is_empty() {
                        if self.children.get(parent).is_none() {
                            continue;
                        }
                        let cutoff = self.history.get(parent)?.generation;
                        self.count_children(cutoff)?;
                    }
                    if let Some(remaining) = self.children.get_mut(parent)
                        && *remaining != 0
                    {
                        *remaining -= 1;
                        if *remaining == 0 {
                            self.ready(parent)?;
                        }
                    }
                }
            }
            if !choice.show {
                self.paths.last_hidden = Some(pos);
                continue;
            }
            if self.options.maximal_only && !self.maximal.remove(&pos) {
                continue;
            }
            let count = self.paths.rewritten.get(&pos).map_or(count, ExactSizeIterator::len);
            if self.select(time, count) {
                if self.options.discard_parents
                    && let Some(topo) = &mut self.graph_topo
                {
                    topo.reported(pos);
                }
                return Ok(Some((pos, choice.follow)));
            }
        }
        Ok(None)
    }
}

impl<H: HashKind> Iterator for Walk<'_, '_, H> {
    type Item = Result<Id<H>>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(error) = self.deferred.take() {
            return Some(Err(error));
        }
        while !self.finished {
            match self.advance() {
                Ok(Some(id)) if self.options.reverse => self.backwards.push(id),
                Ok(Some(id)) => return Some(Ok(id)),
                Ok(None) => self.finished = true,
                Err(error) => {
                    self.finished = true;
                    self.backwards.clear();
                    return Some(Err(error));
                }
            }
        }
        self.backwards.pop().map(Ok)
    }
}
