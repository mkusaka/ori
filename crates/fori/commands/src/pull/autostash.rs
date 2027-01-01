//! Protect the user's changes with a reference before resetting anything.
//! On interruption the marker remains available for recovery.
use crate::{
    Context, ExitStatus,
    effects::{index, refs},
    merge, revision,
    stage::{Snapshot, Store},
    stash,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};

pub(crate) struct Saved<H: HashKind> {
    id: Id<H>,
    base: Id<H>,
    saved: Id<H>,
    recovery: Option<stash::Recovery>,
}

pub(crate) fn report_rebase(ctx: &Context<'_>, result: Result<ExitStatus>) -> Result<ExitStatus> {
    if matches!(result, Ok(ExitStatus::Success)) {
        return result;
    }
    for path in ["rebase-merge/autostash", "rebase-apply/autostash"] {
        if ctx.repo.layout.git_dir.join(path).is_file() {
            eprintln!(
                "Verify that {path} in the Git directory matches the original commit ID before running 'git stash apply <commit>' in a clean worktree. Do not use a changed receipt."
            );
        }
    }
    result
}

pub(crate) fn check(ctx: &Context<'_>) -> Result<()> {
    index::check_write_config(ctx)?;
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    if hooks.find("post-index-change").is_some() || hooks.configured("post-index-change")?.next().is_some() {
        return Err(Error::unsupported("autostash temporary-index hooks"));
    }
    if ctx.repo.config.boolean("core.sparsecheckout", false)? || ctx.repo.config.boolean("submodule.recurse", false)? {
        return Err(Error::unsupported("sparse or recursive autostash"));
    }
    merge::settings(&ctx.repo.config)?;
    Ok(())
}

impl<H: HashKind> Saved<H> {
    pub(crate) fn create(ctx: &mut Context<'_>, objects: &ObjectStore<H>, head: Id<H>) -> Result<Option<Self>> {
        let store = refs::store::<H>(ctx)?;
        let name = RefName::new(b"MERGE_AUTOSTASH")?;
        if let Some(id) = store.resolve(name)?.id {
            return Err(stash::Recovery::pending("MERGE_AUTOSTASH", id));
        }
        let base = revision::tree(objects, head, &mut Vec::new())?;
        let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let mut captured = None;
        if stash::create(ctx, &*store, false, &["autostash".into()], Some(&mut captured))? != ExitStatus::Success {
            return Err(Error::invalid("cannot create autostash"));
        }
        let Some(captured) = captured else { return Ok(None) };
        let id = captured.id;
        let mut saved = Self::from_commit(ctx, id, None)?;
        if saved.base != base {
            return Err(Error::invalid("autostash base changed"));
        }
        let hex = id.hex();
        let short = revision::abbreviated(objects, id, &hex, revision::minimum(&ctx.repo.config, objects)?)?;
        if !snapshot.unchanged(&ctx.repo.layout.index_file) || store.resolve(RefName::new(b"HEAD")?)?.id != Some(head) {
            return Err(Error::invalid("repository changed while stashing"));
        }
        let edit =
            Edit { name, expected: Expected::Missing, change: Change::Set(id), follow: Follow::NoDeref, message: b"" };
        refs::publish(ctx, &*store, &[edit], false)
            .inspect_err(|_| stash::Recovery::published(&*store, name, id, "MERGE_AUTOSTASH"))?;
        saved.recovery = Some(stash::Recovery::new("MERGE_AUTOSTASH", id));
        ctx.line(&[b"Created autostash: ".as_slice(), short].concat())?;
        if !captured.discard(ctx, objects, base, &|ctx| stash::check_marker(ctx, name, id))? {
            return Err(Error::invalid("could not reset worktree; changes saved in MERGE_AUTOSTASH"));
        }
        Ok(Some(saved))
    }

    pub(crate) fn resume(ctx: &Context<'_>, id: Id<H>) -> Result<Self> {
        let marker = refs::store::<H>(ctx)?.resolve(RefName::new(b"MERGE_AUTOSTASH")?)?;
        let recovery = (marker.id == Some(id)).then(|| stash::Recovery::new("MERGE_AUTOSTASH", id));
        Self::from_commit(ctx, id, recovery)
    }

    fn from_commit(ctx: &Context<'_>, id: Id<H>, recovery: Option<stash::Recovery>) -> Result<Self> {
        let objects = ctx.objects::<H>()?;
        let mut data = Vec::new();
        objects.read(&id, &mut data)?;
        let stash = fori_history::Commit::<H>::parse(&data)?;
        let mut parents = stash.parents();
        let (Some(parent), Some(_)) = (parents.next(), parents.next()) else {
            return Err(Error::invalid("invalid autostash parents"));
        };
        let base = revision::tree(&objects, parent, &mut Vec::new())?;
        Ok(Self { id, base, saved: stash.tree, recovery })
    }

    pub(crate) fn restored(self) {
        if let Some(recovery) = self.recovery {
            recovery.done();
        }
    }

    pub(crate) fn save(self, ctx: &Context<'_>) -> Result<()> {
        stash::save(ctx, &*refs::store::<H>(ctx)?, self.id, b"autostash")?;
        self.clear(ctx)?;
        eprintln!(
            "Autostash exists; creating a new stash entry.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
        );
        Ok(())
    }

    pub(crate) fn apply(self, ctx: &Context<'_>) -> Result<()> {
        self.apply_detached(ctx)?;
        self.clear(ctx)
    }

    pub(crate) fn apply_detached(&self, ctx: &Context<'_>) -> Result<()> {
        let objects = ctx.objects::<H>()?;
        let mut options = merge::settings(&ctx.repo.config)?;
        let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let target = fori_diff::trees_from_index(&Store(&objects), &snapshot.index)?;
        options.labels = [b"Stash base", b"Updated upstream", b"Stashed changes"];
        let (result, _) =
            merge::integrate(ctx, &objects, merge::Input::Trees([self.base, target, self.saved]), &options)?;
        if merge::checkout::publish(ctx, &objects, target, &result, options.labels)? && result.plan.clean() {
            stash::apply::unstage(ctx, &Store(&objects), target)?;
            eprintln!("Applied autostash.");
        } else {
            stash::save(ctx, &*refs::store::<H>(ctx)?, self.id, b"autostash")?;
            stash::autostash_conflict();
        }
        Ok(())
    }

    fn clear(self, ctx: &Context<'_>) -> Result<()> {
        let store = refs::store::<H>(ctx)?;
        let edit = Edit {
            name: RefName::new(b"MERGE_AUTOSTASH")?,
            expected: Expected::Id(self.id),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        };
        refs::publish(ctx, &*store, &[edit], false)?;
        self.restored();
        Ok(())
    }
}
