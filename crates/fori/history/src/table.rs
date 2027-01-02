use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

use crate::{Commit, Graph};

mod rows;
use rows::Rows;

/// Dense address within one History. Naming a parent doesn't read its object.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Position(pub(crate) u32);

#[derive(Clone, Default)]
pub struct Overrides<H: HashKind> {
    replacements: HashMap<Id<H>, Id<H>>,
    grafts: HashMap<Id<H>, Option<Vec<Id<H>>>>,
    single_shallow: Option<Id<H>>,
    shallow_file: bool,
    pub keep_true_parents: bool,
}

impl<H: HashKind> Overrides<H> {
    pub fn replace(&mut self, original: Id<H>, replacement: Id<H>) {
        self.replacements.insert(original, replacement);
    }

    pub fn graft(&mut self, id: Id<H>, parents: Vec<Id<H>>) {
        if self.single_shallow != Some(id) {
            self.grafts.entry(id).or_insert(Some(parents));
        }
    }

    pub fn parents(&self, id: Id<H>) -> Option<&[Id<H>]> {
        self.override_for(id).map(Option::unwrap_or_default)
    }

    // Shallow boundaries suppress true parents even when ordinary grafts append.
    fn override_for(&self, id: Id<H>) -> Option<Option<&[Id<H>]>> {
        if self.single_shallow == Some(id) { Some(None) } else { self.grafts.get(&id).map(Option::as_deref) }
    }

    pub fn shallow(&mut self, id: Id<H>) {
        // One boundary is common. Avoid a map allocation and hashing every commit.
        if self.grafts.is_empty() && self.single_shallow.is_none_or(|first| first == id) {
            self.single_shallow = Some(id);
        } else {
            if let Some(first) = self.single_shallow.take() {
                self.grafts.insert(first, None);
            }
            self.grafts.insert(id, None);
        }
    }

    /// Report malformed or duplicate lines to the driver; retain the first valid graft.
    pub fn read_grafts(&mut self, data: &[u8], mut invalid: impl FnMut(&[u8])) {
        for line in data.split(|&b| b == b'\n') {
            let line = line.trim_ascii_end();
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            let mut tokens = line.split(u8::is_ascii_whitespace);
            let Some(id) = tokens.next().and_then(Id::from_hex) else {
                invalid(line);
                continue;
            };
            let Some(parents) = tokens.map(Id::from_hex).collect::<Option<Vec<_>>>() else {
                invalid(line);
                continue;
            };
            if self.override_for(id).is_some() {
                invalid(line);
                continue;
            }
            self.graft(id, parents);
        }
    }

    /// Even an empty shallow file disables the commit graph.
    pub fn read_shallow(&mut self, data: &[u8]) -> Result<()> {
        self.shallow_file = true;
        for line in data.split_inclusive(|&b| b == b'\n') {
            for fragment in line.chunks(1023) {
                let id = fragment
                    .get(..2 * H::LEN)
                    .and_then(Id::from_hex)
                    .ok_or_else(|| Error::corrupt("bad shallow line"))?;
                self.shallow(id);
            }
        }
        Ok(())
    }

    pub fn allows_graph(&self) -> bool {
        !self.shallow_file && self.single_shallow.is_none() && self.replacements.is_empty() && self.grafts.is_empty()
    }

    pub fn has_replacements(&self) -> bool {
        !self.replacements.is_empty()
    }

    /// Resolve a replacement chain, preserving the caller's logical name separately.
    pub fn resolve(&self, mut id: Id<H>) -> Result<Id<H>> {
        for _ in 0..5 {
            let Some(next) = self.replacements.get(&id) else { return Ok(id) };
            id = *next;
        }
        Err(Error::corrupt("replace depth too high"))
    }
}

#[derive(Clone, Debug)]
struct Row<H: HashKind> {
    tree: Id<H>,
    time: u64,
    author: Option<u64>,
    generation: u64,
    edges: Range<u32>,
    display_offset: Option<std::num::NonZeroU32>,
    graph_position: Option<std::num::NonZeroU32>,
}

// A walk can load more rows between parent visits. Published edges never
// move logically, but a borrowed slice cannot survive a vector reallocation.
#[derive(Clone, Copy)]
pub(crate) struct WalkRow {
    pub(crate) pos: Position,
    pub(crate) time: u64,
    pub(crate) generation: u64,
    start: u32,
    end: u32,
}

impl WalkRow {
    pub(crate) fn parent_count(self) -> usize {
        (self.end - self.start) as usize
    }

    pub(crate) fn parents<'a, H: HashKind>(&self, history: &'a History<'_, H>) -> Result<&'a [Position]> {
        history.edges.get(self.start as usize..self.end as usize).ok_or_else(|| Error::invalid("missing history edges"))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Parsed<'a, H: HashKind> {
    pub id: Id<H>,
    pub tree: Id<H>,
    pub time: u64,
    /// Uncovered commits sort before the graph in a descending generation queue.
    pub generation: u64,
    pub parents: &'a [Position],
}

#[derive(Default)]
struct Names<H: HashKind> {
    ids: Vec<Id<H>>,
    positions: HashMap<Id<H>, Position>,
}

fn narrow(n: usize) -> Result<u32> {
    u32::try_from(n).map_err(|_| Error::unsupported("history table exceeds 32-bit positions"))
}

impl<H: HashKind> Names<H> {
    fn intern(&mut self, id: Id<H>) -> Result<Position> {
        match self.positions.entry(id) {
            std::collections::hash_map::Entry::Occupied(entry) => Ok(*entry.get()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let pos = Position(narrow(self.ids.len())?);
                self.ids.push(id);
                Ok(*entry.insert(pos))
            }
        }
    }
}

// In a short count the pending frontier is just a suffix of the seen IDs.
// Bound linear searches even on histories with many duplicate parents.
const INLINE_COUNT: usize = 4;

enum CountQueue<H: HashKind> {
    Short { ids: [Id<H>; INLINE_COUNT], head: usize, len: usize },
    Long { seen: HashSet<Id<H>>, next: Option<Id<H>>, rest: VecDeque<Id<H>> },
}

impl<H: HashKind> Default for CountQueue<H> {
    fn default() -> Self {
        Self::Short { ids: [Id::null(); INLINE_COUNT], head: 0, len: 0 }
    }
}

impl<H: HashKind> CountQueue<H> {
    fn len(&self) -> usize {
        match self {
            Self::Short { len, .. } => *len,
            Self::Long { seen, .. } => seen.len(),
        }
    }

    fn push(&mut self, id: Id<H>) -> Result<()> {
        match self {
            Self::Short { ids, head, len } => {
                if ids[..*len].contains(&id) {
                    return Ok(());
                }
                if let Some(slot) = ids.get_mut(*len) {
                    *slot = id;
                    *len += 1;
                    return Ok(());
                }
                // Retain even drained exclusions, but enqueue only unread names.
                // Reserve beyond the initial handful to avoid repeated rehashes.
                let mut seen = HashSet::with_capacity(16);
                seen.extend(ids.iter().copied().chain([id]));
                let mut pending = ids[*head..].iter().copied().chain([id]);
                *self = Self::Long { seen, next: pending.next(), rest: pending.collect() };
            }
            Self::Long { seen, next, rest } => {
                if !seen.insert(id) {
                    return Ok(());
                }
                narrow(seen.len() - 1)?;
                if next.is_none() {
                    *next = Some(id);
                } else {
                    rest.push_back(id);
                }
            }
        }
        Ok(())
    }

    fn pop(&mut self) -> Option<Id<H>> {
        match self {
            Self::Short { ids, head, len } => {
                let id = *ids[..*len].get(*head)?;
                *head += 1;
                Some(id)
            }
            Self::Long { next, rest, .. } => {
                let id = next.take()?;
                *next = rest.pop_front();
                Some(id)
            }
        }
    }

    #[cfg(test)]
    fn overflow_capacity(&self) -> usize {
        match self {
            Self::Short { .. } => 0,
            Self::Long { rest, .. } => rest.capacity(),
        }
    }
}

#[cfg(test)]
mod count_tests;

#[test]
fn count_queue_keeps_only_pending_names_in_order() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let name = |i: u16| {
            let mut bytes = H::Bytes::default();
            bytes.as_mut()[H::LEN - 2..].copy_from_slice(&i.to_be_bytes());
            Id::<H>::from_bytes(bytes.as_ref()).ok_or_else(|| Error::invalid("bad test id"))
        };
        let mut queue = CountQueue::default();
        let mut old = Names::default();
        for i in 0..129 {
            let id = name(i)?;
            old.intern(id)?;
            queue.push(id)?;
            queue.push(id)?;
            assert_eq!(queue.pop(), Some(id));
            assert_eq!(queue.pop(), None);
            assert_eq!(queue.overflow_capacity(), 0);
        }
        assert_eq!(queue.len(), old.ids.len());
        eprintln!(
            "{} linear: interned ID capacity {}, pending overflow capacity {}",
            H::FORMAT.name(),
            old.ids.capacity(),
            queue.overflow_capacity()
        );
        // Two overlapping frontiers wrap the deque and revisit already
        // emitted IDs. A name stays excluded even after the queue drains.
        for i in 120..145 {
            queue.push(name(i)?)?;
        }
        for i in 129..141 {
            assert_eq!(queue.pop(), Some(name(i)?));
        }
        for i in 130..157 {
            queue.push(name(i)?)?;
        }
        for i in 141..157 {
            assert_eq!(queue.pop(), Some(name(i)?));
        }
        for i in 0..157 {
            queue.push(name(i)?)?;
        }
        assert_eq!(queue.pop(), None);
        assert_eq!(queue.len(), 157);
        Ok(())
    }
    check::<fori_core::Sha1>()?;
    check::<fori_core::Sha256>()
}

#[test]
fn one_shallow_boundary_stays_inline_until_another_arrives() -> Result<()> {
    use fori_core::Sha1;
    let a = Id::<Sha1>::parse(&[b'a'; 40])?;
    let b = Id::<Sha1>::parse(&[b'b'; 40])?;
    let mut overrides = Overrides::default();
    assert!(overrides.allows_graph());
    overrides.shallow(a);
    assert!(!overrides.allows_graph());
    overrides.read_shallow(format!("{a}\n").as_bytes())?;
    overrides.graft(a, vec![b]);
    let mut duplicates = 0;
    overrides.read_grafts(format!("{a} {b}\n").as_bytes(), |_| duplicates += 1);
    assert_eq!(duplicates, 1);
    assert_eq!(overrides.grafts.capacity(), 0);
    assert_eq!(overrides.parents(a), Some([].as_slice()));
    assert_eq!(overrides.parents(b), None);
    overrides.graft(b, vec![a]);
    assert_eq!(overrides.parents(b), Some([a].as_slice()));
    overrides.shallow(b);
    assert_eq!(overrides.single_shallow, None);
    assert_eq!(overrides.grafts.len(), 2);
    for id in [a, b] {
        assert_eq!(overrides.override_for(id), Some(None));
    }
    assert!(overrides.read_shallow(b"bad\n").is_err());
    Ok(())
}

#[test]
fn repeated_names_keep_dense_positions() -> Result<()> {
    let mut names = Names::<fori_core::Sha1>::default();
    let id = Id::null();
    assert_eq!(names.intern(id)?, Position(0));
    assert_eq!(names.intern(id)?, Position(0));
    assert_eq!(names.ids, [id]);
    Ok(())
}

type Stop<'a, H> = dyn Fn(Id<H>, Option<&Graph<H>>) -> Result<crate::WalkBoundary> + Send + 'a;
type TreeFilter<'a, H> = dyn FnMut(Option<Id<H>>, Id<H>) -> Result<bool> + Send + 'a;
type MissingParent<H> = fn(Id<H>, Id<H>) -> Error;

pub struct History<'a, H: HashKind> {
    pub(crate) tree_filter: Option<Box<TreeFilter<'a, H>>>,
    pub(crate) filter_prefixes: Vec<Vec<u8>>,
    pub(crate) decorated: Option<std::collections::HashSet<Id<H>>>,
    pub(crate) stops: Option<Box<Stop<'a, H>>>,
    reader: fori_odb::Reader<'a, H>,
    pub(crate) display_only: bool,
    pub(crate) collect_author: bool,
    pub(crate) overrides: Overrides<H>,
    graph: Option<Graph<H>>,
    pub(crate) changed_paths: i64,
    missing_parent: Option<MissingParent<H>>,
    names: Names<H>,
    rows: Rows<H>,
    edges: Vec<Position>,
    buffer: Vec<u8>,
    tree_buffer: Vec<u8>,
    pub(crate) validated_literal_trees: HashSet<Id<H>>,
    buffered_commit: Option<Id<H>>,
    reads: usize,
}

fn read_body<H: HashKind>(
    reader: &mut fori_odb::Reader<'_, H>,
    display: bool,
    id: &Id<H>,
    out: &mut Vec<u8>,
) -> Result<ObjectKind> {
    if !display {
        return reader.read(id, out);
    }
    reader.read_display(id, out)
}

impl<H: HashKind> fori_odb::Connectivity<H> for History<'_, H> {
    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        // An external pack link must exist as stored. A replacement or a
        // commit-graph entry is not evidence that the named object exists.
        // A partial clone lacks most blobs. Do not list the packs again for
        // each: probe does so only after they changed. Ask twice, since an
        // object may move from loose to a new pack during the first answer.
        if expected == ObjectKind::Blob {
            let mut present = Vec::new();
            for _ in 0..2 {
                self.reader.store().probe(&[*id], &mut present)?;
                if present == [true] {
                    break;
                }
            }
            if present != [true] {
                return Err(fori_core::Reason::Missing(id.to_string()).into());
            }
        }
        if self.reader.stored_header(id)?.0 != expected {
            return Err(Error::corrupt("wrong object type in pack link"));
        }
        Ok(())
    }
}

impl<'a, H: HashKind> History<'a, H> {
    pub fn new(store: &'a ObjectStore<H>, overrides: Overrides<H>) -> Self {
        Self {
            reader: store.reader(),
            display_only: false,
            collect_author: true,
            tree_filter: None,
            stops: None,
            filter_prefixes: Vec::new(),
            decorated: None,
            overrides,
            graph: None,
            changed_paths: -1,
            missing_parent: None,
            names: Names::default(),
            rows: Rows::default(),
            edges: Vec::new(),
            buffer: Vec::new(),
            tree_buffer: Vec::new(),
            validated_literal_trees: HashSet::new(),
            buffered_commit: None,
            reads: 0,
        }
    }

    pub fn with_graph(store: &'a ObjectStore<H>, overrides: Overrides<H>, graph: Option<Graph<H>>) -> Self {
        let mut history = Self::new(store, overrides);
        if history.overrides.allows_graph() {
            history.graph = graph;
        }
        history
    }

    pub fn allows_bitmap(&self) -> bool {
        self.overrides.allows_graph()
    }

    /// Pack bitmaps describe the stored history, not ordinary grafts.
    pub fn allows_pack_bitmap(&self) -> bool {
        !self.overrides.shallow_file
            && self.overrides.single_shallow.is_none()
            && self.overrides.grafts.values().all(Option::is_some)
            && !self.overrides.has_replacements()
    }

    /// Only for rendering history, never for reachability decisions used
    /// by repack, deletion or verification. Loose objects remain checked.
    pub fn for_display(mut self) -> Self {
        self.display_only = true;
        self
    }

    /// Compare whole trees under the caller's selection rules.
    pub fn filter_trees(&mut self, changed: impl FnMut(Option<Id<H>>, Id<H>) -> Result<bool> + Send + 'a) {
        self.filter_trees_with_prefixes(None, changed);
    }

    /// The prefixes, when supplied, must cover every possible match of the selection.
    pub fn filter_trees_with_prefixes(
        &mut self,
        prefixes: Option<Vec<Vec<u8>>>,
        changed: impl FnMut(Option<Id<H>>, Id<H>) -> Result<bool> + Send + 'a,
    ) {
        self.filter_prefixes = prefixes.unwrap_or_default();
        self.tree_filter = Some(Box::new(changed));
    }

    /// Opt in before walking: double-check graph parent existence in the
    /// physical store. The caller supplies the command-specific diagnostic.
    pub fn check_graph_parents(&mut self, missing: fn(Id<H>, Id<H>) -> Error) {
        self.missing_parent = Some(missing);
    }

    /// -1 accepts the stored version, 0 disables, 1/2 select a specific version.
    pub fn set_changed_paths(&mut self, version: i64) {
        self.changed_paths = version;
    }

    /// Exclude parent names interned without reading the corresponding commits.
    pub fn loaded_ids(&self) -> impl Iterator<Item = Id<H>> + '_ {
        (0..).zip(&self.names.ids).filter_map(|(i, &id)| self.loaded(Position(i)).then_some(id))
    }

    /// Use the same replacement snapshot for related object reads outside the walk.
    pub fn overrides(&self) -> &Overrides<H> {
        &self.overrides
    }

    /// Keep the ancestry snapshot when switching from a graph walk to physical log order.
    pub fn into_overrides(self) -> Overrides<H> {
        self.overrides
    }

    pub fn graft_ids(&self) -> impl Iterator<Item = Id<H>> + '_ {
        self.overrides.single_shallow.into_iter().chain(self.overrides.grafts.keys().copied())
    }

    pub fn graph(&self) -> Option<&Graph<H>> {
        self.graph.as_ref()
    }

    pub(crate) fn filter_at(&self, pos: Position) -> Option<crate::graph::Filter<'_>> {
        let offset = self.rows.get(pos)?.graph_position?.get() - 1;
        self.graph()?.filter_at(offset as usize)
    }

    /// A display walk can stay in graph positions until it needs an object.
    pub fn is_ancestor_for_display(&mut self, ancestor: Id<H>, tip: Id<H>) -> Result<bool> {
        if self.stops.is_none()
            && self.missing_parent.is_none()
            && let Some(graph) = self.graph().filter(|graph| graph.has_generations())
            && let Some(found) = graph.is_ancestor(ancestor, tip)
        {
            return Ok(found);
        }
        self.is_ancestor(ancestor, tip)
    }

    pub fn author_time(&mut self, pos: Position) -> Result<u64> {
        let (id, row) = self.row(pos)?;
        if let Some(time) = row.author {
            return Ok(time);
        }
        let time = self.read_author(id)?;
        let row = self.rows.get_mut(pos).ok_or_else(|| Error::invalid("missing history row"))?;
        row.author = Some(time);
        Ok(time)
    }

    pub(crate) fn read_author(&mut self, id: Id<H>) -> Result<u64> {
        if self.buffered_commit != Some(id) {
            let original = self.overrides.resolve(id)?;
            self.reads = self.reads.saturating_add(1);
            self.buffered_commit = None;
            if read_body(&mut self.reader, self.display_only, &original, &mut self.buffer)? != ObjectKind::Commit {
                return Err(Error::invalid("expected commit"));
            }
            self.buffered_commit = Some(id);
        }
        Ok(Commit::<H>::parse(&self.buffer)?.author_time())
    }

    pub(crate) fn tree_member(&mut self, tree: Id<H>, name: &[u8]) -> Result<Option<fori_diff::Item<H>>> {
        let physical = self.overrides.resolve(tree)?;
        let validated = self.validated_literal_trees.contains(&physical);
        let hit = self.load_tree(physical)?.member(name, validated)?;
        if !validated {
            self.validated_literal_trees.insert(physical);
        }
        Ok(hit)
    }

    pub(crate) fn tree_members(
        &mut self,
        tree: Id<H>,
        last: Option<&[u8]>,
        mut visit: impl FnMut(fori_diff::TreeEntry<'_, H>) -> Result<()>,
    ) -> Result<()> {
        let physical = self.overrides.resolve(tree)?;
        let validated = self.validated_literal_trees.contains(&physical);
        for row in self.load_tree(physical)? {
            let row = row?;
            if validated
                && last.is_some_and(|name| {
                    fori_diff::base_name_compare(row.name, row.item.mode, name, fori_diff::DIRECTORY).is_gt()
                })
            {
                break;
            }
            visit(row)?;
        }
        if !validated {
            self.validated_literal_trees.insert(physical);
        }
        Ok(())
    }

    fn load_tree(&mut self, physical: Id<H>) -> Result<fori_diff::TreeIter<'_, H>> {
        self.reads = self.reads.saturating_add(1);
        // Path comparisons run after loading the next parent. Keep its body for read_page.
        if read_body(&mut self.reader, self.display_only, &physical, &mut self.tree_buffer)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        Ok(fori_diff::TreeIter::new(&self.tree_buffer))
    }

    // A linear walk reads the parent before returning the child. Keep the child's
    // bytes across that lookup without retaining a body per queued commit.
    pub(crate) fn take_body(&mut self, id: Id<H>, into: &mut Vec<u8>) -> bool {
        if self.buffered_commit != Some(id) {
            return false;
        }
        self.buffered_commit = None;
        std::mem::swap(&mut self.buffer, into);
        true
    }

    /// Hand a replay planner the last verified body, never display or replacement bytes.
    pub fn into_verified_commit(self, id: Id<H>) -> Option<Vec<u8>> {
        (self.buffered_commit == Some(id) && !self.display_only && !self.overrides.replacements.contains_key(&id))
            .then_some(self.buffer)
    }

    pub(crate) fn display_commit<'r>(&self, id: Id<H>, raw: &'r [u8]) -> Result<Commit<'r, H>> {
        if let Some(row) = self.known_position(id).and_then(|pos| self.rows.get(pos))
            && let Some(offset) = row.display_offset
            && let Some(commit) = Commit::from_walk(raw, row.tree, row.time, offset)
        {
            return Ok(commit);
        }
        Commit::parse(raw)
    }

    pub(crate) fn load_body(&mut self, id: Id<H>, into: &mut Vec<u8>) -> Result<()> {
        if !self.take_body(id, into) {
            self.reads = self.reads.saturating_add(1);
            if read_body(&mut self.reader, self.display_only, &self.overrides.resolve(id)?, into)? != ObjectKind::Commit
            {
                return Err(Error::invalid("expected commit"));
            }
        }
        Ok(())
    }

    /// Keep named commits and roots when simplifying by decoration. The
    /// ordinary merge rewrite selects the necessary joining commits.
    pub fn simplify_by_decoration(&mut self, names: impl Iterator<Item = Id<H>>) {
        self.decorated = Some(names.collect());
    }

    /// Classify a starting point without opening a second pack window for
    /// the header. The walk will usually consume its body immediately.
    pub fn tip_kind(&mut self, id: Id<H>) -> Result<ObjectKind> {
        self.reader.header(&id).map(|(kind, _)| kind)
    }

    pub fn object_reads(&self) -> usize {
        self.reads
    }

    /// Look up a previously interned object without retaining untrusted
    /// candidate IDs from an annotation stream.
    pub fn known_position(&self, id: Id<H>) -> Option<Position> {
        self.names.positions.get(&id).copied()
    }

    pub fn position(&mut self, id: Id<H>) -> Result<Position> {
        self.names.intern(id)
    }

    pub fn id(&self, pos: Position) -> Result<Id<H>> {
        self.names.ids.get(pos.0 as usize).copied().ok_or_else(|| Error::invalid("unknown history position"))
    }

    /// A revision like tip~N has already populated the first-parent chain.
    /// Prove ancestry from those rows without starting another traversal.
    /// Stop on a cache miss; a graft cycle cannot outlive the row bound.
    pub(crate) fn cached_ancestor(&self, ancestor: Id<H>, tip: Id<H>) -> bool {
        let (Some(goal), Some(&start)) = (self.names.positions.get(&ancestor), self.names.positions.get(&tip)) else {
            return false;
        };
        let mut pos = start;
        for _ in 0..self.rows.loaded {
            let Some(row) = self.rows.get(pos) else {
                break;
            };
            let Some(edge) = row.edges.clone().next() else {
                break;
            };
            let Some(parent) = self.edges.get(edge as usize) else {
                break;
            };
            if parent == goal {
                return true;
            }
            pos = *parent;
        }
        false
    }

    fn read_row(&mut self, id: Id<H>, mut count: Option<&mut CountQueue<H>>) -> Result<Row<H>> {
        let start = narrow(self.edges.len())?;
        let dated = count.is_none();
        let mut link = |parent| -> Result<()> {
            if let Some(queue) = &mut count {
                return queue.push(parent);
            }
            self.edges.push(self.names.intern(parent)?);
            Ok(())
        };
        if let Some(graph) = &self.graph
            && let Some(entry) = graph.find(id)?
        {
            for parent in graph.parents(&entry) {
                let parent = parent.ok_or_else(|| Error::corrupt("graph parent"))?;
                if let Some(missing) = self.missing_parent
                    && let Err(err) = self.reader.header(&parent)
                {
                    return Err(match err.reason() {
                        fori_core::Reason::Missing(_) => missing(id, parent),
                        _ => err,
                    });
                }
                link(parent)?;
            }
            let generation = if entry.generation == 0 { u64::MAX } else { entry.generation };
            return Ok(Row {
                tree: entry.tree,
                time: entry.time,
                author: None,
                generation,
                edges: start..narrow(self.edges.len())?,
                display_offset: None,
                graph_position: u32::try_from(entry.position)
                    .ok()
                    .and_then(|pos| pos.checked_add(1))
                    .and_then(std::num::NonZeroU32::new),
            });
        }
        let original = self.overrides.resolve(id)?;
        self.reads = self.reads.saturating_add(1);
        self.buffered_commit = None;
        if read_body(&mut self.reader, self.display_only, &original, &mut self.buffer)? != ObjectKind::Commit {
            return Err(Error::invalid(format!("object {original} is not a commit")));
        }
        self.buffered_commit = Some(id);
        let graft = self.overrides.override_for(id);
        let keep = graft.is_none() || (self.overrides.keep_true_parents && matches!(graft, Some(Some(_))));
        let commit = Commit::collect(&self.buffer, dated, |parent| {
            if keep {
                link(parent)?;
            }
            Ok(())
        })?;
        if let Some(Some(parents)) = graft {
            for &parent in parents {
                link(parent)?;
            }
        }
        Ok(Row {
            tree: commit.tree,
            time: commit.time,
            author: (dated && self.collect_author).then(|| commit.author_time()),
            generation: u64::MAX,
            edges: start..narrow(self.edges.len())?,
            display_offset: if self.display_only && dated { commit.metadata_offset() } else { None },
            graph_position: None,
        })
    }

    /// Count an unrestricted set difference. Finish the negative closure
    /// first so its names stay excluded even after leaving the queue.
    pub fn count_reachable(mut self, tips: &[Id<H>], negative: &[Id<H>]) -> Result<usize> {
        // Resolving a range may already have interned unrelated positions.
        if !self.names.ids.is_empty() || self.stops.is_some() {
            return self.excluding(tips, negative, Default::default())?.try_fold(0, |n, id| id.map(|_| n + 1));
        }
        if self.display_only
            && self.missing_parent.is_none()
            && negative.is_empty()
            && let Some(graph) = self.graph.take()
        {
            if let Some(total) = self.count_with_graph(tips, &graph)? {
                return Ok(total);
            }
            self.graph = Some(graph);
        }
        let mut queue = CountQueue::default();
        let mut excluded = 0;
        for roots in [negative, tips] {
            excluded = queue.len();
            for &id in roots {
                queue.push(id)?;
            }
            while let Some(id) = queue.pop() {
                self.read_row(id, Some(&mut queue))?;
            }
        }
        Ok(queue.len() - excluded)
    }

    fn count_with_graph(&mut self, tips: &[Id<H>], graph: &Graph<H>) -> Result<Option<usize>> {
        let mut queue = CountQueue::default();
        for &id in tips {
            queue.push(id)?;
        }
        let mut count = 0;
        let mut graph_rows = 0;
        let mut seen = Vec::new();
        let mut stack = Vec::new();
        while let Some(id) = queue.pop() {
            if let Some(entry) = graph.find(id)? {
                let Some(rows) = graph.count_from(entry.position, &mut seen, &mut stack) else {
                    return Ok(None);
                };
                graph_rows += rows;
            } else {
                self.read_row(id, Some(&mut queue))?;
                count += 1;
            }
        }
        fori_core::trace::number("commit-graph", "count/graph_rows", graph_rows);
        fori_core::trace::number("commit-graph", "count/object_rows", count);
        Ok(Some(count + graph_rows))
    }

    pub(crate) fn loaded(&self, pos: Position) -> bool {
        self.rows.get(pos).is_some()
    }

    fn row(&mut self, pos: Position) -> Result<(Id<H>, &Row<H>)> {
        let id = self.id(pos)?;
        if !self.loaded(pos) {
            let checkpoint = self.edges.len();
            let row = self.read_row(id, None).inspect_err(|_| self.edges.truncate(checkpoint))?;
            self.rows.insert(pos, row);
        }
        let row = self.rows.get(pos).ok_or_else(|| Error::invalid("missing history row"))?;
        Ok((id, row))
    }

    pub(crate) fn walk_row(&mut self, pos: Position) -> Result<WalkRow> {
        let (_, row) = self.row(pos)?;
        let view =
            WalkRow { pos, time: row.time, generation: row.generation, start: row.edges.start, end: row.edges.end };
        view.parents(self)?;
        Ok(view)
    }

    pub fn get(&mut self, pos: Position) -> Result<Parsed<'_, H>> {
        let (id, row) = self.row(pos)?;
        let (tree, time, generation) = (row.tree, row.time, row.generation);
        let edges = row.edges.start as usize..row.edges.end as usize;
        let parents = self.edges.get(edges).ok_or_else(|| Error::invalid("missing history edges"))?;
        Ok(Parsed { id, tree, time, generation, parents })
    }
}
