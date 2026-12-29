//! Reverse the staged delta without rewriting unrelated worktree paths.
use crate::{Context, checkout_index, effects::index, restore::Leaves, stage::Snapshot};
use fori_core::{Error, HashKind, ObjectKind, RepoPath, Result, hash_object};
use fori_diff::Item;
use fori_odb::ObjectStore;
use fori_work::checkout::{Decision, Disk, Mode, PathState, Plan, Trees, Worktree, plan};

pub(super) struct Reverse<'a, H: HashKind> {
    work: Worktree,
    plan: Plan<'a, H>,
    prepared: checkout_index::Prepared<H>,
}
impl<'a, H: HashKind> Reverse<'a, H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        base: &'a Leaves<H>,
        snapshot: &'a Snapshot<H>,
    ) -> Result<Self> {
        let policy = index::policy(ctx)?;
        let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
        let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &snapshot.index, |id, data| {
            objects.read(id, data)?;
            Ok(())
        })?;
        let mut data = Vec::new();
        let mut cursor = snapshot.index.cursor();
        let mut entry = cursor.advance()?;
        let mut at = 0;
        let mut old = base.get(at)?;
        let mut states = Vec::new();
        while let Some(path) = old.map(|e| e.0).into_iter().chain(entry.map(|e| e.path)).min() {
            let target = old.filter(|e| e.0 == path).map(|e| e.1);
            let index = entry.filter(|e| e.path == path).map(|e| Item { mode: e.mode, id: e.id });
            if target.is_some() {
                at += 1;
                old = base.get(at)?;
            }
            if index.is_some() {
                entry = cursor.advance()?;
            }
            // The base walk already verified and omitted identical sparse directories.
            if target == index || index.is_some_and(|item| item.mode == fori_diff::DIRECTORY) {
                continue;
            }
            let path = RepoPath::new(path)?;
            let disk = match (index, work.stat(path)?) {
                (None, None) => Disk::Missing,
                (Some(item), Some(file)) => {
                    data.clear();
                    cleaner.read(path.as_bytes(), &file, &mut data)?;
                    if index::mode(&file, Some(item.mode), policy)? != item.mode
                        || hash_object::<H>(ObjectKind::Blob, &data)? != item.id
                    {
                        return Err(Error::unsupported("stash overlapping staged and unstaged changes"));
                    }
                    Disk::Clean
                }
                _ => return Err(Error::unsupported("stash staged path obstructed")),
            };
            states.push(PathState { path, trees: Trees::One, index, target, disk });
        }
        let Decision::Ready(plan) = plan(states, Mode::Discard)? else {
            return Err(Error::invalid("cannot reverse staged changes"));
        };
        let prepared = checkout_index::prepare(ctx, objects, snapshot, None, &plan)?;
        Ok(Self { work, plan, prepared })
    }
    pub(super) fn apply(self, ctx: &Context<'_>, objects: &ObjectStore<H>) -> Result<()> {
        checkout_index::materialize(ctx, objects, self.prepared, &self.work, &self.plan)?;
        Ok(())
    }
}
