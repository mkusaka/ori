//! Keep the objects produced by each merge private until every reachable
//! step has passed preflight. Conflicts are a boundary: the next tree is
//! supplied by the user, so the rest of the todo must be planned on resume.
use super::{Action, Replay, message};
use crate::{Context, merge, revision, stage};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_diff::{
    PublishTrees, ReadTrees,
    merge::{Merged, Plan},
};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::cell::RefCell;

struct IndexTrees<'a, H: HashKind> {
    objects: &'a ObjectStore<H>,
    pending: RefCell<Plan<H>>,
}
impl<H: HashKind> ReadTrees<H> for IndexTrees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        stage::Store(self.objects).read_tree(id, out)
    }
}
impl<H: HashKind> PublishTrees<H> for IndexTrees<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        stage::Store(self.objects).verify(ids)
    }
    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object(ObjectKind::Tree, data)?;
        self.pending.borrow_mut().trees.entry(id).or_insert_with(|| data.to_vec());
        Ok(id)
    }
}

pub(super) fn preview<H: HashKind>(ctx: &Context<'_>, objects: &ObjectStore<H>) -> Result<(Id<H>, Plan<H>)> {
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    // Merge continuation commits the resolved index without checking it out.
    preview_tree(objects, &image.index)
}
pub(super) fn preview_index<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    index: &fori_index::Image<H>,
) -> Result<(Id<H>, Plan<H>)> {
    merge::preflight::index(ctx, index)?;
    preview_tree(objects, index)
}

fn preview_tree<H: HashKind>(objects: &ObjectStore<H>, index: &fori_index::Image<H>) -> Result<(Id<H>, Plan<H>)> {
    if index.conflicts().len() > 0 {
        return Err(Error::invalid("unmerged files"));
    }
    let source = IndexTrees { objects, pending: RefCell::default() };
    let tree = fori_diff::trees_from_index(&source, index)?;
    Ok((tree, source.pending.into_inner()))
}

pub(super) enum Start<H: HashKind> {
    Staged,
    Ready(Id<H>, Plan<H>),
}

pub(super) fn start<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    tip: Id<H>,
    index: &fori_index::Image<H>,
) -> Result<Start<H>> {
    start_with_body(ctx, machine, tip, index, None)
}

pub(super) fn start_with_body<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    tip: Id<H>,
    index: &fori_index::Image<H>,
    first: Option<&mut Option<(Id<H>, Vec<u8>)>>,
) -> Result<Start<H>> {
    if machine.opts.no_commit {
        let (tree, plan) = preview_index(ctx, machine.objects, index)?;
        return Ok(Start::Ready(tree, plan));
    }
    merge::preflight::index(ctx, index)?;
    if index.conflicts().len() > 0 {
        return Err(Error::invalid("unmerged files"));
    }
    let objects = machine.objects;
    let tree = match first.as_ref().and_then(|cached| cached.as_ref()) {
        Some((id, body)) if *id == tip => Commit::<H>::parse(body)?.tree,
        _ => {
            let mut body = Vec::new();
            let kind = objects.read(&tip, &mut body)?;
            let tree = revision::tree_id(kind, tip, &body)?;
            if kind == ObjectKind::Commit
                && let Some(first) = first
            {
                *first = Some((tip, body));
            }
            tree
        }
    };
    if !fori_diff::merge::staged_paths(&stage::Store(objects), tree, index)?.is_empty() {
        return Ok(Start::Staged);
    }
    Ok(Start::Ready(tree, Plan::default()))
}

pub(super) struct Prepared<H: HashKind> {
    pub merged: Merged<H>,
    pub base: Id<H>,
    pub label: Vec<u8>,
    pub ancestor: Vec<u8>,
    pub output: Vec<u8>,
    pub plain: bool,
    pub text: Vec<u8>,
    objects: Vec<(ObjectKind, Id<H>)>,
}
impl<H: HashKind> Prepared<H> {
    pub(super) fn install(&self, store: &ObjectStore<H>, pending: &Plan<H>) -> Result<()> {
        // A few objects are cheaper without a private directory.
        if self.objects.len() < 16 {
            for &(kind, id) in &self.objects {
                let map = if kind == ObjectKind::Tree { &pending.trees } else { &pending.blobs };
                let bytes = map.get(&id).ok_or_else(|| Error::corrupt("missing replay object"))?;
                if store.write(kind, bytes)? != id {
                    return Err(Error::corrupt("invalid replay object"));
                }
            }
            return Ok(());
        }
        let mut batch = store.transaction();
        for (kind, map) in [(ObjectKind::Blob, &pending.blobs), (ObjectKind::Tree, &pending.trees)] {
            let items = self.objects.iter().filter(|(k, _)| *k == kind).map(|(_, id)| {
                let bytes = map.get(id).ok_or_else(|| Error::corrupt("missing replay object"))?;
                Ok((*id, bytes.as_slice()))
            });
            batch.write_checked(kind, items.collect::<Result<Vec<_>>>()?)?;
        }
        batch.commit()
    }
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    ours: Id<H>,
    id: Id<H>,
    pending: &mut Plan<H>,
    integrate: &mut impl merge::ReplayMerge<H>,
) -> Result<Prepared<H>> {
    let store = machine.objects;
    let mut raw = Vec::new();
    if store.read(&id, &mut raw)? != ObjectKind::Commit {
        return Err(Error::invalid("expected commit"));
    }
    let commit = Commit::<H>::parse(&raw)?;
    let hex = id.hex();
    let short = revision::abbreviated(store, id, &hex, machine.minimum)?;
    for_commit(ctx, machine, machine.objects, ours, (id, &commit, short), pending, integrate)
}

pub(super) fn parent<H: HashKind>(mainline: Option<usize>, commit: &Commit<'_, H>) -> Result<Option<Id<H>>> {
    match (mainline, commit.parents().count()) {
        (Some(n), _) => n
            .checked_sub(1)
            .and_then(|i| commit.parents().nth(i))
            .map(Some)
            .ok_or_else(|| Error::invalid("invalid mainline parent")),
        (None, 0 | 1) => Ok(commit.parents().next()),
        _ => Err(Error::invalid("merge commit requires -m")),
    }
}

pub(super) fn inputs<H: HashKind>(
    machine: &Replay<'_, H>,
    commit: &Commit<'_, H>,
    short: &[u8],
    base: Id<H>,
    ours: Id<H>,
) -> ([Id<H>; 3], Vec<u8>, Vec<u8>) {
    let (label, ancestor) = if machine.opts.mail {
        (message::subject(commit.message()).to_vec(), b"constructed fake ancestor".to_vec())
    } else {
        let label = [short, b" (", message::subject(commit.message()), b")"].concat();
        let ancestor = if commit.parents().next().is_none() {
            b"(empty tree)".to_vec()
        } else {
            [b"parent of ".as_slice(), &label].concat()
        };
        (label, ancestor)
    };
    match machine.action {
        Action::Pick => ([base, ours, commit.tree], ancestor, label),
        Action::Revert => ([commit.tree, ours, base], label, ancestor),
    }
}

pub(super) fn for_commit<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    store: &ObjectStore<H>,
    ours: Id<H>,
    (id, commit, short): (Id<H>, &Commit<'_, H>, &[u8]),
    pending: &mut Plan<H>,
    integrate: &mut impl merge::ReplayMerge<H>,
) -> Result<Prepared<H>> {
    if machine.opts.mainline.is_none() && commit.parents().nth(1).is_some() {
        eprintln!("error: commit {id} is a merge but no -m option was given.");
        return Err(Error::invalid(format!("{} failed", machine.action.command())));
    }
    let parent = parent(machine.opts.mainline, commit)?;
    let mut synthetic = false;
    let base = if let Some(p) = parent {
        revision::tree(store, p, &mut Vec::new())?
    } else {
        let empty = hash_object(ObjectKind::Tree, b"")?;
        if let std::collections::btree_map::Entry::Vacant(entry) = pending.trees.entry(empty) {
            entry.insert(Vec::new());
            synthetic = true;
        }
        empty
    };
    let (trees, base_label, next_label) = inputs(machine, commit, short, base, ours);
    let options = fori_diff::merge::Options { labels: [&base_label, b"HEAD", &next_label], ..machine.strategy };
    let mut merged = if !machine.opts.patch.is_empty()
        && let Some(applied) = crate::apply::replay(ctx, store, &machine.opts.patch, trees, pending, machine.minimum)?
    {
        applied
    } else {
        integrate(trees, &options, pending)?
    };
    if synthetic {
        // A root revert can reuse the synthetic input as its actual output.
        pending.trees.remove(&base);
        if merged.root == base {
            merged.plan.trees.entry(base).or_default();
        }
    }
    let mut text = message::prepare(ctx, machine, id, commit, parent)?;
    message::trailers(ctx, machine, id, &mut text)?;
    let mut output = Vec::new();
    merge::display_with_children(&mut output, &merged.plan, [b"HEAD", &next_label], false, Some(ctx))?;
    if !merged.plan.clean() && !machine.opts.mail {
        let prefix = crate::config::editor::comment(ctx)?;
        merge::conflicts(
            &mut text,
            &merged.plan,
            prefix,
            machine.opts.cleanup == Some(crate::commit::Cleanup::Scissors),
        );
    }
    let mut prepared = Prepared::collect(merged, base, next_label, base_label, output, text, pending);
    prepared.plain = merge::preflight::inspect(ctx, store, ours, prepared.merged.root, Some(pending))?;
    Ok(prepared)
}
impl<H: HashKind> Prepared<H> {
    pub(super) fn collect(
        mut merged: Merged<H>,
        base: Id<H>,
        label: Vec<u8>,
        ancestor: Vec<u8>,
        output: Vec<u8>,
        text: Vec<u8>,
        pending: &mut Plan<H>,
    ) -> Self {
        let mut objects = Vec::new();
        for (kind, new, all) in [
            (ObjectKind::Blob, &mut merged.plan.blobs, &mut pending.blobs),
            (ObjectKind::Tree, &mut merged.plan.trees, &mut pending.trees),
        ] {
            for (id, bytes) in std::mem::take(new) {
                if let std::collections::btree_map::Entry::Vacant(entry) = all.entry(id) {
                    entry.insert(bytes);
                    objects.push((kind, id));
                }
            }
        }
        Self { merged, base, label, ancestor, output, text, objects, plain: false }
    }
}
