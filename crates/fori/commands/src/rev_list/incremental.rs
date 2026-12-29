//! Incoming commits are checked parent first. A boundary tree vouches for
//! its immediate entries, not for unrelated objects in the same pack.
use super::{Context, ExitStatus, Listing, Options, Order, ranges};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::History;
use fori_odb::{ObjectStore, Reader};
use std::collections::{HashMap, HashSet};

pub(super) fn verify<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    list: &Listing<'_>,
) -> Result<Option<ExitStatus>> {
    if !list.objects
        || list.count
        || list.sides
        || list.has_paths()
        || list.no_walk.is_some()
        || list.selection.is_some()
        || list.missing != super::objects::Missing::Error
        || list.walk.first_parent
        || list.walk.max_count.is_some()
        || list.walk.skip != 0
        || list.walk.since.is_some()
        || list.walk.since_as_filter.is_some()
        || list.walk.until.is_some()
        || list.walk.ancestry_path
        || list.walk.parents != Default::default()
    {
        return Err(Error::unsupported("incremental connectivity walk options"));
    }
    let mut history = physical_history(ctx, store)?;
    let mut range = ranges::Range::default();
    for &arg in &list.revs {
        range.add(ctx, store, &mut history, arg)?;
    }
    if range.negative.is_empty() {
        return Ok(None);
    }
    check_commits(ctx, store, history, range.tips, range.negative, usize::MAX)?;
    Ok(Some(ExitStatus::Success))
}

// Neither accelerators nor replacement objects can vouch for the physical links.
fn physical_history<'a, H: HashKind>(ctx: &Context<'_>, store: &'a ObjectStore<H>) -> Result<History<'a, H>> {
    let mut overrides = fori_history::Overrides::default();
    ranges::read_grafts(ctx, &mut overrides)?;
    overrides.read_shallow(&ranges::optional(&ctx.repo.layout.common_dir.join("shallow"))?)?;
    Ok(History::new(store, overrides))
}

pub(super) fn quiet<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    positive: Vec<Id<H>>,
    negative: Vec<Id<H>>,
    cutoff: usize,
) -> Result<()> {
    let mut scratch = Vec::new();
    let mut tips = Vec::new();
    let mut direct = Vec::new();
    for id in positive {
        let (id, kind) = fori_history::peel(store, id, fori_history::Peel::Tags, &mut scratch)?;
        if kind == ObjectKind::Commit {
            tips.push(id);
        } else {
            direct.push(id);
        }
    }
    if !direct.is_empty() {
        super::connectivity::walk(ctx, store, direct, Vec::new())?;
    }
    let mut boundary = Vec::new();
    for id in negative {
        let (id, kind) = fori_history::peel(store, id, fori_history::Peel::Tags, &mut scratch)?;
        if kind == ObjectKind::Commit {
            boundary.push(id);
        }
    }
    if boundary.is_empty() {
        return super::connectivity::walk(ctx, store, tips, boundary);
    }
    check_commits(ctx, store, physical_history(ctx, store)?, tips, boundary, cutoff)
}

fn check_commits<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    mut history: History<'_, H>,
    tips: Vec<Id<H>>,
    boundary: Vec<Id<H>>,
    cutoff: usize,
) -> Result<()> {
    let opts = Options { order: Order::Topo, reverse: true, ..Default::default() };
    let commits = history.excluding(&tips, &boundary, opts)?.collect::<Result<Vec<_>>>()?;
    if commits.len() > cutoff {
        return super::connectivity::walk(ctx, store, tips, boundary);
    }
    let mut check = Check {
        reader: store.reader(),
        counts: Counts::default(),
        limit: usize::try_from(ctx.repo.config.integer("core.maxtreedepth", 2048)?)
            .map_err(|_| Error::invalid("exceeded maximum allowed tree depth"))?,
        trees: HashMap::new(),
        blobs: HashSet::new(),
        pending: Vec::new(),
        bases: Vec::new(),
        current: Vec::new(),
        previous: Vec::new(),
    };
    let mut parents = Vec::new();
    for id in commits {
        let pos = history.position(id)?;
        let row = history.get(pos)?;
        let tree = row.tree;
        parents.clear();
        parents.extend_from_slice(row.parents);
        for &parent in &parents {
            let base = history.get(parent)?.tree;
            check.trees.entry(base).or_insert(false);
            check.bases.push(base);
        }
        check.verify(tree)?;
    }
    Ok(())
}

fn unreadable<H: HashKind>(id: Id<H>, kind: &str, err: Error) -> Error {
    let what = match err.reason() {
        fori_core::Reason::Missing(_) => "missing",
        fori_core::Reason::Unsupported(_) => return err,
        _ => "unable to read",
    };
    Error::invalid(format!("{what} {kind} object {id}"))
}

// Count reads, not unique IDs: the sets also contain trusted boundary
// entries which were never loaded or checked. Report partial work on errors.
#[derive(Default)]
struct Counts {
    trees: usize,
    blobs: usize,
}

impl Drop for Counts {
    fn drop(&mut self) {
        fori_core::trace::number("connectivity", "trees_loaded", self.trees);
        fori_core::trace::number("connectivity", "blobs_checked", self.blobs);
    }
}

struct Check<'a, H: HashKind> {
    reader: Reader<'a, H>,
    counts: Counts,
    limit: usize,
    // True once we have scanned the entries, not merely trusted the ID.
    trees: HashMap<Id<H>, bool>,
    blobs: HashSet<Id<H>>,
    // The top entry owns the suffix of bases beginning at its offset.
    pending: Vec<(Id<H>, usize, usize)>,
    bases: Vec<Id<H>>,
    current: Vec<u8>,
    previous: Vec<u8>,
}

impl<H: HashKind> Check<'_, H> {
    fn verify(&mut self, tree: Id<H>) -> Result<()> {
        self.pending.push((tree, 0, 0));
        while let Some((id, depth, start)) = self.pending.pop() {
            if depth > self.limit {
                return Err(Error::invalid("exceeded maximum allowed tree depth"));
            }
            if self.trees.contains_key(&id) {
                self.bases.truncate(start);
                continue;
            }
            self.trees.insert(id, true);
            let kind = self.reader.read(&id, &mut self.current).map_err(|err| unreadable(id, "tree", err))?;
            super::connectivity::require(id, kind, ObjectKind::Tree)?;
            self.counts.trees = self.counts.trees.saturating_add(1);
            // Borrow names from the current tree. Only changed directories
            // need the corresponding subtrees of their parent commits.
            let mut dirs = HashMap::new();
            let mut edges = Vec::new();
            for row in TreeIter::<H>::new(&self.current) {
                let row = row?;
                if row.item.mode == 0o040000 && !self.trees.contains_key(&row.item.id) {
                    dirs.insert(row.name, None);
                }
            }
            for base in self.bases.drain(start..) {
                // A scanned base already contributed all its immediate IDs.
                // Changed subdirectories can still need its name-to-ID mapping.
                if dirs.is_empty() && self.trees.get(&base) == Some(&true) {
                    continue;
                }
                let kind = self.reader.read(&base, &mut self.previous).map_err(|err| unreadable(base, "tree", err))?;
                super::connectivity::require(base, kind, ObjectKind::Tree)?;
                self.trees.insert(base, true);
                self.counts.trees = self.counts.trees.saturating_add(1);
                for row in TreeIter::<H>::new(&self.previous) {
                    let row = row?;
                    match row.item.mode {
                        0o160000 => (),
                        0o040000 => {
                            self.trees.entry(row.item.id).or_insert(false);
                            if let Some(head) = dirs.get_mut(row.name) {
                                edges.push((row.item.id, head.replace(edges.len())));
                            }
                        }
                        _ => {
                            self.blobs.insert(row.item.id);
                        }
                    }
                }
            }
            for row in TreeIter::<H>::new(&self.current) {
                let row = row?;
                match row.item.mode {
                    0o160000 => (),
                    0o040000 if !self.trees.contains_key(&row.item.id) => {
                        self.pending.push((row.item.id, depth.saturating_add(1), self.bases.len()));
                        let mut edge = dirs.get(row.name).copied().flatten();
                        while let Some(&(base, next)) = edge.and_then(|n| edges.get(n)) {
                            self.bases.push(base);
                            edge = next;
                        }
                    }
                    0o040000 => (),
                    _ if self.blobs.insert(row.item.id) => {
                        self.counts.blobs = self.counts.blobs.saturating_add(1);
                        let blob = row.item.id;
                        let kind = self.reader.header(&blob).map_err(|err| unreadable(blob, "blob", err))?.0;
                        super::connectivity::require(blob, kind, ObjectKind::Blob)?;
                    }
                    _ => (),
                }
            }
        }
        Ok(())
    }
}
