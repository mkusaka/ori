use crate::{Context, blame, diff_tree::Queue, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::text::{Edit, Options, Workspace};
use fori_history::{Commit, Overrides, Walk};
use fori_odb::ObjectStore;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    ops::Range,
};

/// Sorted and disjoint, as zero-based half-open line numbers.
type Ranges = Vec<Range<usize>>;
/// In Git's order: by the path each file had at the start of the walk.
type Files = Vec<(Vec<u8>, Ranges)>;
/// The shown commits in walk order, and the parents of each.
type Rewritten<H> = (Vec<Id<H>>, HashMap<Id<H>, Vec<Id<H>>>);
type Mapped<H> = (Files, Queue<H>, HashMap<usize, Ranges>);

pub(super) struct Selection {
    pub patch: bool,
    pub show: bool,
}

pub(super) struct Trace<'s, H: HashKind> {
    trees: crate::show::Trees<'s, H>,
    pending: HashMap<Id<H>, Files>,
    followed: Vec<Id<H>>,
    workspace: Workspace,
    minimum: usize,
    diff: super::LogDiff,
}

struct Trees<'a, 's, H: HashKind>(&'a crate::show::Trees<'s, H>, &'a Overrides<H>);

impl<H: HashKind> fori_diff::ReadTrees<H> for Trees<'_, '_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if self.0.read(&self.1.resolve(id)?, out)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        Ok(())
    }
}

fn blob<H: HashKind>(trees: &Trees<'_, '_, H>, id: Id<H>) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    if trees.0.read(&trees.1.resolve(id)?, &mut data)? != ObjectKind::Blob {
        return Err(Error::corrupt("expected line history blob"));
    }
    Ok(data)
}

/// The patch names the original blobs but shows what replaces them.
fn remember_replaced<H: HashKind>(trees: &Trees<'_, '_, H>, queue: &mut Queue<H>) -> Result<()> {
    if !trees.1.has_replacements() {
        return Ok(());
    }
    let ids: Vec<_> = queue
        .pairs
        .iter()
        .flat_map(|p| [p.old, p.new])
        .filter(|item| matches!(item.mode & 0o170000, 0o100000 | 0o120000))
        .map(|item| item.id)
        .collect();
    for id in ids {
        if trees.1.resolve(id)? != id {
            queue.remember(id, &blob(trees, id)?);
        }
    }
    Ok(())
}

impl<'s, H: HashKind> Trace<'s, H> {
    pub(super) fn start(
        ctx: &Context<'_>,
        store: &'s ObjectStore<H>,
        overrides: &Overrides<H>,
        (tip, tree): (Id<H>, Id<H>),
        specs: Vec<Vec<u8>>,
        minimum: usize,
        diff: super::LogDiff,
    ) -> Result<Self> {
        let mut grouped = BTreeMap::<_, Vec<_>>::new();
        for spec in specs {
            let mut parts = spec.rsplitn(2, |&b| b == b':');
            let name = parts.next().unwrap_or_default();
            let range = parts
                .next()
                .filter(|s| !s.is_empty() && !name.is_empty())
                .ok_or_else(|| Error::invalid("-L argument not 'start,end:file' or ':funcname:file'"))?;
            let path = revision::prefix_path(&ctx.repo.layout.prefix, name)?;
            grouped.entry(path).or_default().push(range.to_vec());
        }
        let mut scratch = Vec::new();
        let mut trees = crate::show::Trees::new(store);
        trees.display_only = true;
        let mut files = Files::new();
        for (path, ranges) in grouped {
            let item = blame::lookup(&mut store.reader(), overrides, tree, &path, &mut scratch)?.ok_or_else(|| {
                Error::invalid(format!("There is no path {} in the commit", String::from_utf8_lossy(&path)))
            })?;
            let spans = blame::line_ranges(ctx, store, &path, ranges, &blob(&Trees(&trees, overrides), item.id)?)?;
            files.push((path, spans));
        }
        Ok(Self {
            trees,
            pending: HashMap::from([(tip, files)]),
            followed: Vec::new(),
            workspace: Workspace::default(),
            minimum,
            diff,
        })
    }

    // Only --parents needs a lookahead. Keep edges, not rendered patches.
    pub(super) fn parents(
        &mut self,
        store: &ObjectStore<H>,
        mut walk: fori_history::Walk<'_, '_, H>,
        first: bool,
    ) -> Result<Rewritten<H>> {
        let initial = self.pending.clone();
        let mut edges = Vec::new();
        let mut parents = Vec::new();
        while let Some(id) = walk.next().transpose()? {
            if self.pending.contains_key(&id) {
                let touched = self.step_walk(store, &mut walk, id, first, &mut parents, None)?.is_some();
                edges.push((id, touched, std::mem::take(&mut self.followed)));
            }
        }
        self.pending = initial;
        // An untouched commit stands for its parent, or for none when it is a root.
        let mut skipped = HashMap::new();
        let mut order = Vec::new();
        let mut visible = HashMap::new();
        for (id, touched, mut parents) in edges.into_iter().rev() {
            parents = parents.iter().filter_map(|p| skipped.get(p).copied().unwrap_or(Some(*p))).collect();
            parents.dedup();
            if touched {
                order.push(id);
                visible.insert(id, parents);
            } else if parents.len() <= 1 {
                skipped.insert(id, parents.first().copied());
            }
        }
        order.reverse();
        Ok((order, visible))
    }

    pub(super) fn step_walk(
        &mut self,
        store: &ObjectStore<H>,
        walk: &mut Walk<'_, '_, H>,
        id: Id<H>,
        first: bool,
        parents: &mut Vec<Id<H>>,
        out: Option<&mut Vec<u8>>,
    ) -> Result<Option<Selection>> {
        let Some(files) = self.pending.get(&id) else { return Ok(None) };
        let tree = walk.commit_edges(id, parents)?;
        let unchanged = if files.iter().all(|(_, ranges)| ranges.is_empty()) {
            true
        } else if let Some(&parent) = parents.first() {
            if let [(path, _)] = files.as_slice() {
                let old = walk.commit_tree(parent)?;
                !walk.literal_changed(id, path, Some(old), tree)?
            } else {
                files.iter().all(|(path, _)| walk.path_unchanged(id, path))
            }
        } else {
            false
        };
        self.step(store, id, parents, first, unchanged, out, |trace, parent, files| {
            let base = parent.map(|p| walk.commit_tree(p)).transpose()?;
            trace.map_parent(store, walk.overrides(), base, tree, files)
        })
    }

    pub(super) fn step_commit(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        commit: &Commit<'_, H>,
        overrides: &Overrides<H>,
        first: bool,
        out: &mut Vec<u8>,
    ) -> Result<Option<Selection>> {
        let parents: Vec<_> = super::parents(commit, overrides.parents(id)).collect();
        let mut scratch = Vec::new();
        self.step(store, id, &parents, first, false, Some(out), |trace, parent, files| {
            let base = parent.map(|p| revision::tree(store, overrides.resolve(p)?, &mut scratch)).transpose()?;
            trace.map_parent(store, overrides, base, commit.tree, files)
        })
    }

    // A range touch qualifies for --skip even when the diff filter hides it.
    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        parents: &[Id<H>],
        first: bool,
        unchanged: bool,
        out: Option<&mut Vec<u8>>,
        mut compare: impl FnMut(&mut Self, Option<Id<H>>, &Files) -> Result<Mapped<H>>,
    ) -> Result<Option<Selection>> {
        self.followed.clear();
        let Some(files) = self.pending.remove(&id) else { return Ok(None) };
        // A negative changed-path filter is relative to the first parent.
        if unchanged || files.iter().all(|(_, ranges)| ranges.is_empty()) {
            if let Some(&parent) = parents.first() {
                self.follow(parent, files);
            }
            return Ok(None);
        }
        let merge = parents.len() > 1;
        let root = parents.is_empty();
        let parents = parents.iter().copied().take(if first { 1 } else { usize::MAX }).map(Some);
        let mut next = Vec::new();
        let mut shown = (Queue::default(), HashMap::new());
        let mut touched = true;
        for parent in parents.chain(root.then_some(None)) {
            let (prior, queue, lines) = compare(self, parent, &files)?;
            if lines.is_empty() {
                // A parent that explains every line takes them all.
                touched = false;
                next.clear();
                next.push((parent, prior));
                break;
            }
            shown = (queue, lines);
            next.push((parent, prior));
        }
        let mut selected = None;
        if touched {
            let (queue, lines) = shown;
            // A merge shows no diff, whatever the diff options.
            let diff = if let Some(out) = out.filter(|_| !merge) {
                self.diff.ranges(store, self.minimum, queue, lines, out)?
            } else {
                false
            };
            selected = Some(Selection { patch: diff, show: diff || !self.diff.selects() });
        }
        for (parent, prior) in next {
            if let Some(parent) = parent {
                self.follow(parent, prior);
            }
        }
        Ok(selected)
    }

    /// Git's line_log_data_merge.
    fn follow(&mut self, parent: Id<H>, files: Files) {
        self.followed.push(parent);
        let Some(known) = self.pending.remove(&parent) else {
            self.pending.insert(parent, files);
            return;
        };
        let (mut a, mut b) = (known.into_iter().peekable(), files.into_iter().peekable());
        let mut merged = Files::new();
        loop {
            let order = match (a.peek(), b.peek()) {
                (Some(x), Some(y)) => x.0.cmp(&y.0),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => break,
            };
            let item = match order {
                Ordering::Less => a.next(),
                Ordering::Greater => b.next(),
                Ordering::Equal => a.next().zip(b.next()).map(|((path, mut x), (_, y))| {
                    x.extend(y);
                    (path, union(x))
                }),
            };
            merged.extend(item);
        }
        self.pending.insert(parent, merged);
    }

    /// The parent's ranges, and the pairs that change some of them with their ranges here.
    fn map_parent(
        &mut self,
        store: &ObjectStore<H>,
        overrides: &Overrides<H>,
        base: Option<Id<H>>,
        tree: Id<H>,
        files: &Files,
    ) -> Result<Mapped<H>> {
        if base == Some(tree) {
            return Ok((files.clone(), Queue::default(), HashMap::new()));
        }
        let trees = Trees(&self.trees, overrides);
        let reverse = self.diff.reverse();
        let mut queue = Queue::default();
        let mut created = false;
        let mut changes = vec![(None, None); files.len()];
        fori_diff::tree_to_tree_bounded(
            &trees,
            base,
            Some(tree),
            files.iter().map(|(p, _)| p.len()).max().unwrap_or_default(),
            |dir| files.iter().any(|(p, _)| p.strip_prefix(dir).is_some_and(|tail| tail.starts_with(b"/"))),
            |change| {
                for ((path, _), pair) in files.iter().zip(&mut changes) {
                    if *path == change.path {
                        let file = |item: &fori_diff::Item<H>| matches!(item.mode & 0o170000, 0o100000 | 0o120000);
                        pair.0 = pair.0.or(change.before.filter(file));
                        pair.1 = pair.1.or(change.after.filter(file));
                    }
                }
                Ok(())
            },
        )?;
        for ((path, _), (before, after)) in files.iter().zip(changes) {
            // Reversed ranges are lines of the parent's file, so one that only the commit has is skipped.
            if after.is_some() && !(reverse && before.is_none()) {
                created |= before.is_none() && base.is_some();
                queue.add(fori_diff::Change { path, before, after, unmerged: false }, reverse);
            }
        }
        if created && self.diff.detects_renames() {
            fori_diff::tree_to_tree(&trees, base, Some(tree), |change| {
                if change.after.is_none() {
                    queue.add(change, false);
                }
                Ok(())
            })?;
            let paths = &queue.paths;
            queue.pairs.sort_by(|a, b| paths.get(a.path.clone()).cmp(&paths.get(b.path.clone())));
            remember_replaced(&trees, &mut queue)?;
            self.diff.detect(store, &mut queue)?;
        } else {
            remember_replaced(&trees, &mut queue)?;
        }
        let mut prior = Files::new();
        let mut lines = HashMap::new();
        let mut touched = Vec::new();
        for (path, ranges) in files {
            let name = |span: &Range<usize>| queue.paths.get(span.clone()).unwrap_or_default();
            let Some(pair) = queue.pairs.iter().find(|p| p.status != b'D' && name(&p.path) == path) else {
                prior.push((path.clone(), ranges.clone()));
                continue;
            };
            let side = |item: fori_diff::Item<H>| {
                if item.mode == 0 { Ok(Vec::new()) } else { blob(&trees, item.id) }
            };
            let (old, new) = (side(pair.old)?, side(pair.new)?);
            // Git maps with a plain Myers diff, whatever the output options.
            let options = Options { indent_heuristic: false, ..Options::default() };
            let (mapped, hit) = map(ranges, self.workspace.diff_without_context(&old, &new, options));
            prior.push((pair.from.as_ref().map_or_else(|| path.clone(), |from| name(from).to_vec()), mapped));
            if hit {
                lines.insert(pair.path.start, ranges.clone());
                let mut pair = pair.clone();
                // Git's copy of the pair forgets it was a rename.
                if matches!(pair.status, b'R' | b'C') {
                    let changed = pair.old.mode & 0o170000 != pair.new.mode & 0o170000;
                    (pair.status, pair.score) = (if changed { b'T' } else { b'M' }, 0);
                }
                touched.push(pair);
            }
        }
        queue.pairs = touched;
        Ok((prior, queue, lines))
    }
}

/// Git's range_set_union: sorted, without empty ranges, adjacent ones joined.
fn union(mut ranges: Ranges) -> Ranges {
    ranges.retain(|r| !r.is_empty());
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    ranges.dedup_by(|next, last| {
        let joined = next.start <= last.end;
        if joined {
            last.end = last.end.max(next.end);
        }
        joined
    });
    ranges
}

/// Git's range_set_map_across_diff, also telling whether an edit touched a range.
fn map(ranges: &[Range<usize>], edits: &[Edit]) -> (Ranges, bool) {
    let mut at = 0;
    let touched: Vec<_> = edits
        .iter()
        .filter(|edit| {
            while ranges.get(at).is_some_and(|r| edit.new.start >= r.end) {
                at += 1;
            }
            ranges.get(at).is_some_and(|r| edit.new.end > r.start && r.end > edit.new.start)
        })
        .collect();
    // What is left of each range, moved by the edits before it.
    let mut parent = Ranges::new();
    let (mut hit, mut edit, mut added, mut removed) = (0, 0, 0usize, 0usize);
    let mut keep = |range: Range<usize>| {
        while let Some(e) = edits.get(edit)
            && range.start >= e.new.start
        {
            added += e.old.len();
            removed += e.new.len();
            edit += 1;
        }
        let shift = |line: usize| line.saturating_add(added).saturating_sub(removed);
        parent.push(shift(range.start)..shift(range.end));
    };
    for range in ranges {
        let mut start = range.start;
        while start < range.end {
            while touched.get(hit).is_some_and(|e| start >= e.new.end) {
                hit += 1;
            }
            let Some(e) = touched.get(hit).filter(|e| range.end > e.new.start) else {
                keep(start..range.end);
                break;
            };
            if start < e.new.start {
                keep(start..e.new.start);
            }
            start = e.new.end;
        }
    }
    parent.extend(touched.iter().map(|e| e.old.clone()));
    (union(parent), !touched.is_empty())
}

#[test]
fn maps_ranges_across_edits() {
    let edit = |old, new| Edit { old, new, ignorable: false };
    // Two lines added above, and one replaced inside the second range.
    let edits = [edit(0..0, 0..2), edit(6..7, 8..9)];
    assert_eq!(map(&[2..4, 7..12], &edits), (vec![0..2, 5..10], true));
    assert_eq!(map(std::slice::from_ref(&(2..4)), &edits), (std::iter::once(0..2).collect(), false));
}
