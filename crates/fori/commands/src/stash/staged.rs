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
    absent: Vec<RepoPath<'a>>,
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
        let mut observed = Vec::new();
        let mut absent = Vec::new();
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
            // `git apply -R` leaves a submodule's directory as it is; only its entry goes back.
            if target.is_some_and(|item| item.mode == 0o160000)
                && index.is_none_or(|item| item.mode == 0o160000)
                && work.stat(path)?.is_some_and(|file| file.mode & 0o170000 == 0o040000)
            {
                continue;
            }
            let disk = match (index, work.stat(path)?) {
                (None, None) => {
                    absent.push(path);
                    Disk::Missing
                }
                (Some(item), Some(file)) => {
                    data.clear();
                    cleaner.read(path.as_bytes(), &file, &mut data)?;
                    if index::mode(&file, Some(item.mode), policy)? != item.mode
                        || hash_object::<H>(ObjectKind::Blob, &data)? != item.id
                    {
                        return Err(Error::unsupported("stash overlapping staged and unstaged changes"));
                    }
                    observed.push((path, file));
                    Disk::Clean
                }
                _ => return Err(Error::unsupported("stash staged path obstructed")),
            };
            states.push(PathState { path, trees: Trees::One, index, target, disk });
        }
        let Decision::Ready(mut plan) = plan(states, Mode::Discard)? else {
            return Err(Error::invalid("cannot reverse staged changes"));
        };
        plan.expect_removals(observed)?;
        if plan.expected.len() != plan.removals.len() || plan.expected.iter().any(Option::is_none) {
            return Err(Error::invalid("missing staged input"));
        }
        let prepared = checkout_index::prepare(ctx, objects, snapshot, None, &plan)?;
        Ok(Self { work, plan, prepared, absent })
    }
    pub(super) fn apply(self, ctx: &Context<'_>, objects: &ObjectStore<H>) -> Result<()> {
        for path in self.absent {
            if self.work.stat(path)?.is_some() {
                return Err(Error::invalid("staged deletion recreated after saving stash"));
            }
        }
        checkout_index::materialize(ctx, objects, self.prepared, &self.work, &self.plan)?;
        Ok(())
    }
}
