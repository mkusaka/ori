use crate::{Context, blame, output_error, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::text::{Edit, Workspace};
use fori_history::{Commit, Overrides};
use fori_odb::ObjectStore;
use std::{
    collections::{BTreeMap, HashMap},
    io::Write,
    ops::Range,
};

type Files = BTreeMap<Vec<u8>, Vec<Range<usize>>>;

pub(super) struct Trace<H: HashKind> {
    pending: HashMap<Id<H>, Files>,
    followed: Vec<Id<H>>,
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
            files.insert(path, spans);
        }
        Ok(Self {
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
    ) -> Result<HashMap<Id<H>, Vec<Id<H>>>> {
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
            let shown = self.step(store, id, &Commit::parse(&raw)?, walk.overrides(), first, &mut patch)?;
            edges.push((id, shown, std::mem::take(&mut self.followed)));
        }
        self.pending = initial;
        let mut skipped = HashMap::new();
        let mut visible = HashMap::new();
        for (id, shown, mut parents) in edges.into_iter().rev() {
            for parent in &mut parents {
                *parent = skipped.get(parent).copied().unwrap_or(*parent);
            }
            parents.dedup();
            if shown {
                visible.insert(id, parents);
            } else if let [parent] = parents.as_slice() {
                skipped.insert(id, *parent);
            }
        }
        Ok(visible)
    }

    pub(super) fn step(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        commit: &Commit<'_, H>,
        overrides: &Overrides<H>,
        first: bool,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        self.followed.clear();
        let Some(files) = self.pending.remove(&id) else { return Ok(false) };
        let graft = overrides.parents(id);
        let mut parents: Vec<_> =
            super::parents(commit, graft).take(if first { 1 } else { usize::MAX }).map(Some).collect();
        if parents.is_empty() {
            parents.push(None);
        }
        let mut next = Vec::new();
        let mut selected = false;
        let mut scratch = Vec::new();
        let mut reader = store.reader();
        for parent in parents {
            let base = parent.map(|p| revision::tree(store, overrides.resolve(p)?, &mut scratch)).transpose()?;
            let mut prior = Files::new();
            let mut patch = Vec::new();
            let mut touched = false;
            for (path, spans) in &files {
                let item = blame::lookup(&mut reader, overrides, commit.tree, path, &mut scratch)?
                    .ok_or_else(|| Error::corrupt("lost line history path"))?;
                let mut name = path.clone();
                let mut before = if let Some(tree) = base {
                    blame::lookup(&mut reader, overrides, tree, path, &mut scratch)?
                } else {
                    None
                };
                if before.is_some_and(|f| f.id == item.id) {
                    prior.entry(name).or_default().extend_from_slice(spans);
                    continue;
                }
                let new = blob(store, overrides, item.id)?;
                if before.is_none()
                    && let Some(tree) = base
                    && let Some((from, old)) = blame::renamed(store, overrides, tree, commit.tree, path, item.id, &new)?
                {
                    name = from.to_vec();
                    before = Some(fori_diff::Item { id: old, mode: item.mode });
                }
                let old = before.map(|f| blob(store, overrides, f.id)).transpose()?.unwrap_or_default();
                let (options, reverse) = self.diff.line_options();
                let edits = self.workspace.diff_without_context(&old, &new, options);
                let mut body = Vec::new();
                let old_lines: Vec<_> = old.split_inclusive(|&b| b == b'\n').collect();
                let new_lines: Vec<_> = new.split_inclusive(|&b| b == b'\n').collect();
                let context = spans.iter().map(Range::len).max().unwrap_or_default().max(3);
                for (i, span) in spans.iter().enumerate() {
                    let next = spans.get(i + 1).map(|s| s.start);
                    let mapped = project(span, next, edits, (&old_lines, &new_lines), context, reverse, &mut body)?;
                    if !mapped.is_empty() {
                        prior.entry(name.clone()).or_default().push(mapped);
                    }
                }
                if body.is_empty() {
                    continue;
                }
                touched = true;
                let change = fori_diff::Change { path, before, after: Some(item), unmerged: false };
                selected |= self.diff.clipped(store, self.minimum, change, &name, body, &mut patch)?;
            }
            if !touched {
                selected = false;
                next.clear();
                out.clear();
                next.push((parent, prior));
                break;
            }
            out.extend(patch);
            next.push((parent, prior));
        }
        // First-parent restricts tracing but does not turn a merge into a single-parent patch.
        if super::parents(commit, graft).nth(1).is_some() {
            out.clear();
        }
        for (parent, prior) in next {
            if let Some(parent) = parent
                && !prior.is_empty()
            {
                self.followed.push(parent);
                let files = self.pending.entry(parent).or_default();
                for (path, spans) in prior {
                    let dest = files.entry(path).or_default();
                    dest.extend(spans);
                    dest.sort_unstable_by_key(|r| r.start);
                    dest.dedup_by(|b, a| {
                        if b.start > a.end {
                            return false;
                        }
                        a.end = a.end.max(b.end);
                        true
                    });
                }
            }
        }
        Ok(selected)
    }
}

fn records(out: &mut Vec<u8>, prefix: u8, lines: &[&[u8]], range: Range<usize>) -> Result<()> {
    for line in lines.get(range).ok_or_else(|| Error::corrupt("invalid line history range"))? {
        out.push(prefix);
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.extend_from_slice(b"\n\\ No newline at end of file\n");
        }
    }
    Ok(())
}

// Map unchanged boundaries by the preceding edit's offset. A replacement
// touching the selected lines restores its entire deleted side in the parent.
fn project(
    span: &Range<usize>,
    next: Option<usize>,
    edits: &[Edit],
    (old, new): (&[&[u8]], &[&[u8]]),
    context: usize,
    reverse: bool,
    out: &mut Vec<u8>,
) -> Result<Range<usize>> {
    let first = edits.partition_point(|e| e.new.end <= span.start);
    // A replacement straddling the gap contributes its removals to the
    // preceding hunk when its additions reach the next selected range.
    let end = edits.partition_point(|e| {
        e.new.start < span.end || e.new.start == span.end && !e.old.is_empty() && next.is_some_and(|n| n < e.new.end)
    });
    let map = |line: usize, index: usize| {
        index
            .checked_sub(1)
            .and_then(|i| edits.get(i))
            .map_or(line, |e| e.old.end.saturating_add(line.saturating_sub(e.new.end)))
    };
    let hits = edits.get(first..end).ok_or_else(|| Error::corrupt("invalid line edits"))?;
    let start =
        hits.first().filter(|e| e.new.start < span.start).map_or_else(|| map(span.start, first), |e| e.old.start);
    let prior = start..map(span.end, end);
    if hits.is_empty() {
        return Ok(prior);
    }
    // A replacement starting before the selected lines still maps back to
    // the full old range, but its removals are outside the displayed hunk.
    let clipped = hits.first().filter(|e| e.new.start < span.start).map_or(start, |e| e.old.end);
    let left = (clipped + usize::from(!old.is_empty()), prior.end.saturating_sub(clipped));
    let right = (span.start + 1, span.len());
    let ((a, b), (c, d)) = if reverse { (right, left) } else { (left, right) };
    write!(out, "@@ -{a},{b} +{c},{d} @@").map_err(output_error)?;
    // Git clips an expanded unified hunk, retaining its original function label.
    let mut hunk = first;
    while let Some(i) = hunk.checked_sub(1) {
        let Some([prev, next]) = edits.get(i..=hunk) else { break };
        if next.old.start.saturating_sub(prev.old.end) > context.saturating_mul(2) {
            break;
        }
        hunk = i;
    }
    let heading = edits.get(hunk).map_or(0, |e| e.old.start.saturating_sub(context));
    if let Some(context) = old.get(..heading).and_then(|lines| {
        lines
            .iter()
            .rev()
            .find(|line| line.first().is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$')))
    }) {
        out.push(b' ');
        out.extend_from_slice(context.trim_ascii_end());
    }
    out.push(b'\n');
    let mut cursor = span.start;
    for edit in hits {
        records(out, b' ', new, cursor..edit.new.start.max(cursor))?;
        cursor = edit.new.end.min(span.end);
        let added = edit.new.start.max(span.start)..cursor;
        if reverse {
            records(out, b'-', new, added.clone())?;
        }
        if edit.new.start >= span.start {
            records(out, if reverse { b'+' } else { b'-' }, old, edit.old.clone())?;
        }
        if !reverse {
            records(out, b'+', new, added)?;
        }
    }
    records(out, b' ', new, cursor..span.end)?;
    Ok(prior)
}
