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
        || list.walk.until.is_some()
        || list.walk.ancestry_path
        || list.walk.parents != Default::default()
    {
        return Err(Error::unsupported("incremental connectivity walk options"));
    }
    // Do not let an accelerator stand in for a physically present commit.
    let mut overrides = ranges::replacements(ctx)?;
    ranges::read_grafts(ctx, &mut overrides)?;
    overrides.read_shallow(&ranges::optional(&ctx.repo.layout.common_dir.join("shallow"))?)?;
    let mut history = History::new(store, overrides);
    let mut range = ranges::Range::default();
    for &arg in &list.revs {
        range.add(ctx, store, &mut history, arg)?;
    }
    if range.negative.is_empty() {
        return Ok(None);
    }
    let opts = Options { order: Order::Topo, reverse: true, ..Default::default() };
    let commits = history.excluding(&range.tips, &range.negative, opts)?.collect::<Result<Vec<_>>>()?;
    let mut check = Check {
        reader: store.reader(),
        counts: Counts::default(),
        limit: usize::try_from(ctx.repo.config.integer("core.maxtreedepth", 2048)?)
            .map_err(|_| Error::invalid("exceeded maximum allowed tree depth"))?,
        trees: HashSet::new(),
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
            check.trees.insert(base);
            check.bases.push(base);
        }
        check.verify(tree)?;
    }
    Ok(Some(ExitStatus::Success))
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
    trees: HashSet<Id<H>>,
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
            if !self.trees.insert(id) {
                self.bases.truncate(start);
                continue;
            }
            if self.reader.read(&id, &mut self.current)? != ObjectKind::Tree {
                return Err(Error::corrupt("expected tree"));
            }
            self.counts.trees = self.counts.trees.saturating_add(1);
            // Borrow names from the current tree. Only changed directories
            // need the corresponding subtrees of their parent commits.
            let mut dirs = HashMap::new();
            let mut edges = Vec::new();
            for row in TreeIter::<H>::new(&self.current) {
                let row = row?;
                if row.item.mode == 0o040000 && !self.trees.contains(&row.item.id) {
                    dirs.insert(row.name, None);
                }
            }
            for base in self.bases.drain(start..) {
                if self.reader.read(&base, &mut self.previous)? != ObjectKind::Tree {
                    return Err(Error::corrupt("expected parent tree"));
                }
                self.counts.trees = self.counts.trees.saturating_add(1);
                for row in TreeIter::<H>::new(&self.previous) {
                    let row = row?;
                    match row.item.mode {
                        0o160000 => (),
                        0o040000 => {
                            self.trees.insert(row.item.id);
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
                    0o040000 if !self.trees.contains(&row.item.id) => {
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
                        if self.reader.header(&row.item.id)?.0 != ObjectKind::Blob {
                            return Err(Error::corrupt("expected blob"));
                        }
                    }
                    _ => (),
                }
            }
        }
        Ok(())
    }
}
