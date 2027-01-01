use crate::{Context, blame, diff_tree::Queue, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::text::{Edit, Options, Workspace};
use fori_history::{Commit, Overrides};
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

pub(super) struct Trace<H: HashKind> {
    pending: HashMap<Id<H>, Files>,
    followed: Vec<Id<H>>,
    touched: bool,
    workspace: Workspace,
    minimum: usize,
    diff: super::LogDiff,
}

fn blob<H: HashKind>(store: &ObjectStore<H>, overrides: &Overrides<H>, id: Id<H>) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    if store.read(&overrides.resolve(id)?, &mut data)? != ObjectKind::Blob {
        return Err(Error::corrupt("expected line history blob"));
    }
    Ok(data)
}

impl<H: HashKind> Trace<H> {
    pub(super) fn start(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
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
        let mut files = Files::new();
        for (path, ranges) in grouped {
            let item = blame::lookup(&mut store.reader(), overrides, tree, &path, &mut scratch)?.ok_or_else(|| {
                Error::invalid(format!("There is no path {} in the commit", String::from_utf8_lossy(&path)))
            })?;
            let spans = blame::line_ranges(ctx, store, &path, ranges, &blob(store, overrides, item.id)?)?;
            files.push((path, spans));
        }
        Ok(Self {
            pending: HashMap::from([(tip, files)]),
            followed: Vec::new(),
            touched: false,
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
        let mut raw = Vec::new();
        let mut patch = Vec::new();
        while let Some(id) = walk.next().transpose()? {
            if !self.pending.contains_key(&id) {
                continue;
            }
            store.read(&walk.overrides().resolve(id)?, &mut raw)?;
            patch.clear();
            self.step(store, id, &Commit::parse(&raw)?, walk.overrides(), first, &mut patch)?;
            edges.push((id, self.touched, std::mem::take(&mut self.followed)));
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

    /// Map the ranges of one commit to its parents, and write what changed in them.
    /// None hides the commit; true says that a diff follows its header.
    pub(super) fn step(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        commit: &Commit<'_, H>,
        overrides: &Overrides<H>,
        first: bool,
        out: &mut Vec<u8>,
    ) -> Result<Option<bool>> {
        self.followed.clear();
        self.touched = false;
        let Some(files) = self.pending.remove(&id) else { return Ok(None) };
        let graft = overrides.parents(id);
        let merge = super::parents(commit, graft).nth(1).is_some();
        let mut parents: Vec<_> =
            super::parents(commit, graft).take(if first { 1 } else { usize::MAX }).map(Some).collect();
        // Without lines left, the first parent takes everything and nothing shows.
        if files.iter().all(|(_, ranges)| ranges.is_empty()) {
            if let Some(&Some(parent)) = parents.first() {
                self.follow(parent, files);
            }
            return Ok(None);
        }
        if parents.is_empty() {
            parents.push(None);
        }
        let mut next = Vec::new();
        let mut shown = (Queue::default(), HashMap::new());
        self.touched = true;
        for parent in parents {
            let (prior, queue, lines) = self.map_parent(store, overrides, parent, commit.tree, &files)?;
            if lines.is_empty() {
                // A parent that explains every line takes them all.
                self.touched = false;
                next.clear();
                next.push((parent, prior));
                break;
            }
            shown = (queue, lines);
            next.push((parent, prior));
        }
        let mut selected = None;
        if self.touched {
            let (queue, lines) = shown;
            // A merge shows no diff, whatever the diff options.
            let diff = !merge && self.diff.ranges(store, self.minimum, queue, lines, out)?;
            selected = (diff || !self.diff.selects()).then_some(diff);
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
        parent: Option<Id<H>>,
        tree: Id<H>,
        files: &Files,
    ) -> Result<(Files, Queue<H>, HashMap<usize, Ranges>)> {
        let mut scratch = Vec::new();
        let base = parent.map(|p| revision::tree(store, overrides.resolve(p)?, &mut scratch)).transpose()?;
        let reverse = self.diff.reverse();
        let mut reader = store.reader();
        let mut queue = Queue::default();
        let mut created = false;
        for (path, _) in files {
            let mut find = |tree| {
                let item = blame::lookup(&mut reader, overrides, tree, path, &mut scratch)?;
                Ok::<_, Error>(item.filter(|item| item.mode != fori_diff::DIRECTORY))
            };
            let after = find(tree)?;
            let before = base.map(&mut find).transpose()?.flatten();
            // Reversed ranges are lines of the parent's file, so one that only the commit has is skipped.
            if after.is_some() && before != after && !(reverse && before.is_none()) {
                created |= before.is_none() && base.is_some();
                queue.add(fori_diff::Change { path, before, after, unmerged: false }, reverse);
            }
        }
        if created && self.diff.detects_renames() {
            fori_diff::tree_to_tree(&blame::Trees(store, overrides), base, Some(tree), |change| {
                if change.after.is_none() {
                    queue.add(change, false);
                }
                Ok(())
            })?;
            let paths = &queue.paths;
            queue.pairs.sort_by(|a, b| paths.get(a.path.clone()).cmp(&paths.get(b.path.clone())));
            self.diff.detect(store, &mut queue)?;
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
                if item.mode == 0 { Ok(Vec::new()) } else { blob(store, overrides, item.id) }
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
