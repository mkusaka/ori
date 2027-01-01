mod staged;

use super::{
    Options,
    spans::{self, Span},
};
use crate::stage::Store;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{
    DIRECTORY, TreeIter,
    text::{self, Workspace, rename},
    tree_to_tree,
};
use fori_history::{History, Overrides, Position};
use fori_odb::{ObjectStore, Reader};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct Origin<H: HashKind> {
    pub position: Position,
    pub blob: Id<H>,
    pub mode: u32,
    pub path: Rc<[u8]>,
}

struct Job<H: HashKind> {
    origin: Origin<H>,
    lines: Vec<Span>,
    data: Option<Vec<u8>>,
    time: u64,
}

// The priority queue is over commits, not files. Within one commit Git
// visits newly discovered origins first, retaining source order per path.
fn enqueue<H: HashKind>(queue: &mut Vec<Job<H>>, job: Job<H>) {
    let mut at = queue.partition_point(|j| j.time < job.time);
    if let Some(last) = queue.iter().rposition(|j| j.origin.position == job.origin.position) {
        // As in Git, a file of a commit is visited once, with all of its
        // lines in source order, however many ways led to it.
        if let Some(prior) =
            queue.iter_mut().find(|j| j.origin.position == job.origin.position && j.origin.path == job.origin.path)
        {
            prior.lines.extend(job.lines);
            prior.lines.sort_by_key(|s| s.source.start);
            return;
        }
        at = last.saturating_add(1);
    }
    queue.insert(at, job);
}

pub(super) type OriginName<H> = (Id<H>, Rc<[u8]>);
pub(super) type Origins<H> = HashMap<OriginName<H>, OriginName<H>>;

pub(super) struct Credit<H: HashKind> {
    pub id: Id<H>,
    pub path: Rc<[u8]>,
    pub boundary: bool,
    pub previous: Option<OriginName<H>>,
    pub span: Span,
}

// Resolve at read time: rename and copy detection still compare logical IDs.
pub(crate) struct Trees<'a, H: HashKind>(pub &'a ObjectStore<H>, pub &'a Overrides<H>);

impl<H: HashKind> fori_diff::ReadTrees<H> for Trees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        Store(self.0).read_tree(self.1.resolve(id)?, out)
    }
}

fn read<H: HashKind>(store: &mut Reader<'_, H>, id: Id<H>, kind: ObjectKind, data: &mut Vec<u8>) -> Result<()> {
    data.clear();
    if store.read(&id, data)? != kind {
        return Err(Error::corrupt("wrong blame object type"));
    }
    Ok(())
}

// A historical blame needs only the blobs reached by live intervals. Fetch
// on an actual miss, not for every path in a commit or every ancestor.
pub(super) type Promisor<'a, 'c, 's, H> = (&'a crate::Context<'c>, &'s ObjectStore<H>);

pub(super) fn blob<'s, H: HashKind>(
    reader: &mut Reader<'s, H>,
    lazy: Option<Promisor<'_, '_, 's, H>>,
    overrides: &Overrides<H>,
    id: Id<H>,
    data: &mut Vec<u8>,
) -> Result<()> {
    let id = overrides.resolve(id)?;
    match read(reader, id, ObjectKind::Blob, data) {
        Err(error) if matches!(error.reason(), fori_core::Reason::Missing(_)) => {
            let Some((ctx, store)) = lazy else { return Err(error) };
            if !crate::submodule::children::partial(&ctx.repo)
                || !crate::transfer::promisor::ensure(ctx, store, vec![id])?
            {
                return Err(error);
            }
            *reader = store.reader();
            read(reader, id, ObjectKind::Blob, data)
        }
        result => result,
    }
}

pub(crate) fn lookup<H: HashKind>(
    store: &mut Reader<'_, H>,
    overrides: &Overrides<H>,
    mut tree: Id<H>,
    path: &[u8],
    data: &mut Vec<u8>,
) -> Result<Option<fori_diff::Item<H>>> {
    let mut parts = path.split(|&b| b == b'/').peekable();
    while let Some(part) = parts.next() {
        read(store, overrides.resolve(tree)?, ObjectKind::Tree, data)?;
        let mut matched = None;
        for entry in TreeIter::<H>::new(data) {
            let entry = entry?;
            if entry.name == part {
                matched = Some(entry.item);
                break;
            }
        }
        let Some(item) = matched else { return Ok(None) };
        if parts.peek().is_none() {
            return Ok(matches!(item.mode & 0o170000, 0o100000 | 0o120000).then_some(item));
        }
        if item.mode != DIRECTORY {
            return Ok(None);
        }
        tree = item.id;
    }
    Ok(None)
}

pub(super) struct Base<H: HashKind> {
    position: Position,
    pub blob: Id<H>,
    pub mode: u32,
    pub data: Option<Vec<u8>>,
    renamed: Option<Rc<[u8]>>,
}

pub(super) fn start<'s, H: HashKind>(
    store: &mut Reader<'s, H>,
    lazy: Option<Promisor<'_, '_, 's, H>>,
    overrides: &Overrides<H>,
    position: Position,
    tree: Id<H>,
    path: &[u8],
) -> Result<Option<Base<H>>> {
    let mut data = Vec::new();
    let Some(item) = lookup(store, overrides, tree, path, &mut data)? else { return Ok(None) };
    blob(store, lazy, overrides, item.id, &mut data)?;
    Ok(Some(Base { position, blob: item.id, mode: item.mode, data: Some(data), renamed: None }))
}

type Renamed<H> = (Rc<[u8]>, Id<H>);

pub(crate) fn renamed<H: HashKind>(
    store: &ObjectStore<H>,
    overrides: &Overrides<H>,
    old: Id<H>,
    new: Id<H>,
    path: &[u8],
    blob: Id<H>,
    data: &[u8],
) -> Result<Option<Renamed<H>>> {
    let mut deleted = Vec::new();
    tree_to_tree(&Trees(store, overrides), Some(old), Some(new), |change| {
        if let (Some(file), None) = (change.before, change.after)
            && file.mode & 0o170000 == 0o100000
        {
            deleted.push((change.path.to_vec(), file));
        }
        Ok(())
    })?;
    select_rename(store, overrides, &deleted, path, blob, data)
}

fn select_rename<H: HashKind>(
    store: &ObjectStore<H>,
    overrides: &Overrides<H>,
    deleted: &[(Vec<u8>, fori_diff::Item<H>)],
    path: &[u8],
    target_id: Id<H>,
    data: &[u8],
) -> Result<Option<Renamed<H>>> {
    if deleted.is_empty() {
        return Ok(None);
    }
    let sources: Vec<_> =
        deleted.iter().map(|(path, file)| rename::File { path, id: file.id, mode: file.mode }).collect();
    let dest = [rename::File { path, id: target_id, mode: 0o100644 }];
    let mut scratch = Vec::new();
    let mut reader = store.reader();
    let mut signature = None;
    let mut error = None;
    let matches = rename::select(&sources, &dest, 0, 1000, |i, _| {
        let Some(file) = sources.get(i) else { return 0 };
        if let Err(e) = blob(&mut reader, None, overrides, file.id, &mut scratch) {
            error = Some(e);
            return 0;
        }
        let target = signature.get_or_insert_with(|| rename::Signature::new(data, text::is_binary(data)));
        rename::Signature::new(&scratch, text::is_binary(&scratch)).score(target)
    });
    if let Some(e) = error {
        return Err(e);
    }
    Ok(matches.pairs.first().and_then(|pair| sources.get(pair.source)).map(|src| (Rc::from(src.path), src.id)))
}

pub(super) struct Reverse {
    start: Position,
    children: HashMap<Position, Vec<Position>>,
}

impl Reverse {
    pub(super) fn next(&self, position: Position) -> &[Position] {
        self.children.get(&position).map_or(&[], Vec::as_slice)
    }

    pub(super) fn build<H: HashKind>(
        history: &mut History<'_, H>,
        start: Position,
        tip: Id<H>,
        first: bool,
    ) -> Result<Self> {
        let mut children = HashMap::<Position, Vec<Position>>::new();
        let mut seen = HashSet::new();
        let mut todo = vec![history.position(tip)?];
        while let Some(pos) = todo.pop() {
            if !seen.insert(pos) || pos == start {
                continue;
            }
            let parents = history.get(pos)?.parents;
            for &parent in parents.iter().take(if first { 1 } else { parents.len() }) {
                children.entry(parent).or_default().push(pos);
                todo.push(parent);
            }
        }
        if !seen.contains(&start) {
            return Err(Error::invalid("reverse blame range is disconnected"));
        }
        // revision.c `set_children` prepends while going from new to old: the
        // oldest child is offered the lines first.
        for list in children.values_mut().filter(|list| list.len() > 1) {
            let mut dated = Vec::with_capacity(list.len());
            for &pos in list.iter() {
                dated.push((history.get(pos)?.time, pos));
            }
            dated.sort_by_key(|&(time, _)| time);
            *list = dated.into_iter().map(|(_, pos)| pos).collect();
        }
        Ok(Self { start, children })
    }
}

#[derive(Default)]
pub(super) struct Stats {
    pub blobs: usize,
    pub patches: usize,
    pub commits: usize,
    pub unloaded_tip: bool,
}

pub(super) struct Trace<'a, H: HashKind> {
    pub store: &'a ObjectStore<H>,
    pub reader: Reader<'a, H>,
    pub history: History<'a, H>,
    pub reverse: Option<Reverse>,
    pub excluded: HashSet<Position>,
    pub ignored: HashSet<Id<H>>,
    pub opts: &'a Options,
    pub origins: Origins<H>,
    pub stats: Option<Stats>,
}

impl<'s, H: HashKind> Trace<'s, H> {
    fn parents(&mut self, origin: &Origin<H>, data: &[u8], scratch: &mut Vec<u8>) -> Result<(bool, Vec<Origin<H>>)> {
        let commit = self.history.get(origin.position)?;
        if self.reverse.is_none() {
            if self.excluded.contains(&origin.position) || self.opts.since.is_some_and(|cut| commit.time < cut) {
                return Ok((true, Vec::new()));
            }
            if commit.parents.is_empty() {
                return Ok((!self.opts.show_root, Vec::new()));
            }
        }
        let tree = commit.tree;
        let id = commit.id;
        let boundary = self.reverse.as_ref().is_some_and(|range| range.start == origin.position);
        let parents = if let Some(range) = &self.reverse {
            range.next(origin.position).to_vec()
        } else if self.opts.first {
            commit.parents.first().copied().into_iter().collect()
        } else {
            commit.parents.to_vec()
        };
        if self.reverse.is_none()
            && let Some(&position) = parents.first()
            && self.history.graph().and_then(|graph| graph.filter(id)).is_some_and(|b| !b.maybe_changed(&origin.path))
        {
            return Ok((false, vec![Origin { position, ..origin.clone() }]));
        }
        let has_parents = !parents.is_empty();
        let mut candidates = Vec::new();
        let mut missing = Vec::new();
        for position in parents {
            let old = self.history.get(position)?.tree;
            if old == tree {
                return Ok((false, vec![Origin { position, ..origin.clone() }]));
            }
            if let Some(item) = lookup(&mut self.reader, self.history.overrides(), old, &origin.path, scratch)? {
                if item.mode & 0o170000 != origin.mode & 0o170000 {
                    continue;
                }
                let next = Origin { position, blob: item.id, mode: item.mode, path: origin.path.clone() };
                if item.id == origin.blob {
                    return Ok((false, vec![next]));
                }
                candidates.push(next);
            } else {
                missing.push((position, old));
            }
        }
        for (position, old) in missing {
            if let Some((path, blob)) =
                renamed(self.store, self.history.overrides(), old, tree, &origin.path, origin.blob, data)?
            {
                let next = Origin { position, path, blob, mode: origin.mode };
                if blob == origin.blob {
                    return Ok((false, vec![next]));
                }
                candidates.push(next);
            }
        }
        if let Some(stats) = &mut self.stats {
            stats.commits += usize::from(has_parents);
            let mut blobs = HashSet::new();
            candidates.retain(|parent| blobs.insert(parent.blob));
        }
        Ok((boundary, candidates))
    }

    fn enqueue_copy(&mut self, queue: &mut Vec<Job<H>>, origin: Origin<H>, span: Span) -> Result<()> {
        let time = self.history.get(origin.position)?.time;
        let mut bytes = Vec::new();
        blob(&mut self.reader, None, self.history.overrides(), origin.blob, &mut bytes)?;
        self.opts.convert(&origin.path, &mut bytes, origin.mode, origin.blob)?;
        enqueue(queue, Job { origin, lines: vec![span], data: Some(bytes), time });
        Ok(())
    }

    pub(super) fn run(
        &mut self,
        lazy: Option<Promisor<'_, '_, 's, H>>,
        bases: Vec<Base<H>>,
        staged: &[Origin<H>],
        data: &[u8],
        mut lines: Vec<Span>,
        image: Option<&super::copies::Lines<'_>>,
    ) -> Result<Vec<Credit<H>>> {
        let mut result = Vec::new();
        let mut queue = Vec::new();
        let mut workspace = Workspace::default();
        let mut scratch = Vec::new();
        let diff = self.opts.diff();
        let path: Rc<[u8]> = Rc::from(self.opts.path.as_slice());
        // The uncommitted image is a synthetic merge. Pass the remaining
        // intervals to each parent before crediting any conflict markers.
        let mut previous = None;
        // Git blame.c:pass_blame transfers an identical working blob before
        // comparing its bytes with any replacement content.
        let image_id = (self.history.overrides().has_replacements() && bases.iter().any(|b| b.data.is_some()))
            .then(|| fori_core::hash_object(ObjectKind::Blob, data))
            .transpose()?;
        let exact = bases
            .iter()
            .position(|base| Some(base.blob) == image_id)
            .or_else(|| bases.iter().position(|base| base.data.as_deref().is_none_or(|body| body == data)));
        if let Some(stats) = &mut self.stats {
            stats.commits += usize::from(exact.is_none() && !lines.is_empty());
        }
        for base in bases.into_iter().skip(exact.unwrap_or(0)) {
            if lines.is_empty() {
                break;
            }
            let position = base.position;
            let path = base.renamed.unwrap_or_else(|| path.clone());
            if previous.is_none() {
                previous = Some((self.history.id(position)?, path.clone()));
            }
            let (passed, body) = match base.data {
                Some(body) if exact.is_none() => {
                    if let Some(stats) = &mut self.stats {
                        stats.blobs += 1;
                        stats.patches += 1;
                    }
                    let edits = workspace.diff_without_context(&body, data, diff);
                    (spans::pass(&mut lines, edits)?, Some(body))
                }
                _ => (std::mem::take(&mut lines), None),
            };
            if !passed.is_empty() {
                let time = self.history.get(position)?.time;
                let origin = Origin { position, blob: base.blob, mode: base.mode, path: path.clone() };
                enqueue(&mut queue, Job { origin, lines: passed, data: body, time });
            }
        }
        if !staged.is_empty()
            && !lines.is_empty()
            && let (Some(image), Some(score)) = (image, self.opts.copy_score)
        {
            for (origin, span) in self.copies(lazy, &mut lines, staged, image, score, &mut workspace)? {
                self.enqueue_copy(&mut queue, origin, span)?;
            }
        }
        if self.opts.score_debug
            && exact.is_none()
            && let Some(previous) = &previous
        {
            self.origins.insert((Id::null(), path.clone()), previous.clone());
        }
        for span in lines {
            result.push(Credit {
                id: Id::null(),
                span,
                path: path.clone(),
                previous: previous.clone(),
                boundary: false,
            });
        }
        while let Some(mut job) = queue.pop() {
            if job.lines.is_empty() {
                continue;
            }
            let id = self.history.id(job.origin.position)?;
            let current = job.data.as_deref().unwrap_or(data);
            let (boundary, parents) = self.parents(&job.origin, current, &mut scratch)?;
            let previous =
                parents.first().map(|p| self.history.id(p.position).map(|id| (id, p.path.clone()))).transpose()?;
            if self.opts.score_debug
                && let Some(previous) = &previous
                && !parents.iter().any(|p| p.blob == job.origin.blob)
            {
                self.origins.entry((id, job.origin.path.clone())).or_insert_with(|| previous.clone());
            }
            let ordinary = parents.iter().map(|p| (p, false));
            let fuzzy = parents.iter().filter(|_| self.ignored.contains(&id)).map(|p| (p, true));
            for (parent, ignored) in ordinary.chain(fuzzy) {
                if job.lines.is_empty() {
                    break;
                }
                let (passed, body) = if parent.blob == job.origin.blob {
                    (std::mem::take(&mut job.lines), job.data.take())
                } else {
                    if let Some(stats) = &mut self.stats {
                        stats.patches += 1;
                        if job.data.is_none() && std::mem::take(&mut stats.unloaded_tip) {
                            // Explicit blame reads the display buffer and the initial origin separately.
                            stats.blobs += 1;
                        }
                        // Git keeps a loaded preimage only while that origin holds lines.
                        stats.blobs += usize::from(
                            !queue
                                .iter()
                                .any(|job| job.origin.position == parent.position && job.origin.path == parent.path),
                        );
                    }
                    let mut body = Vec::new();
                    blob(&mut self.reader, lazy, self.history.overrides(), parent.blob, &mut body)?;
                    self.opts.convert(&parent.path, &mut body, parent.mode, parent.blob)?;
                    let current = job.data.as_deref().unwrap_or(data);
                    let appended =
                        if self.opts.whitespace || !matches!(diff.algorithm, fori_diff::text::Algorithm::Myers) {
                            None
                        } else {
                            spans::append(&body, current)
                        };
                    let edits = match &appended {
                        Some(edit) => std::slice::from_ref(edit),
                        None => workspace.diff_without_context(&body, current, diff),
                    };
                    let passed = if ignored {
                        super::ignore::pass(&mut job.lines, &body, current, edits)?
                    } else {
                        spans::pass(&mut job.lines, edits)?
                    };
                    (passed, Some(body))
                };
                if passed.is_empty() {
                    continue;
                }
                let time = self.history.get(parent.position)?.time;
                enqueue(&mut queue, Job { origin: parent.clone(), lines: passed, data: body, time });
            }
            if (!boundary || self.reverse.is_some())
                && !job.lines.is_empty()
                && let Some(image) = image
            {
                for (i, sources) in self.sources(&job.origin, &parents)?.iter().enumerate() {
                    if job.lines.is_empty() {
                        break;
                    }
                    let threshold = if i < parents.len() { self.opts.move_score } else { self.opts.copy_score };
                    let Some(threshold) = threshold else { continue };
                    for (origin, span) in
                        self.copies(lazy, &mut job.lines, sources, image, threshold, &mut workspace)?
                    {
                        self.enqueue_copy(&mut queue, origin, span)?;
                    }
                }
            }
            for span in job.lines {
                result.push(Credit { id, span, previous: previous.clone(), path: job.origin.path.clone(), boundary });
            }
        }
        Ok(result)
    }
}
