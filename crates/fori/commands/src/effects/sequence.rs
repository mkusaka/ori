use super::refs;
use crate::Context;
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use std::io::Write;

/// Reuse the parent refresh to decide whether save_state needs to make
/// a private stash. No lock is taken until the strategy has been checked.
pub(crate) struct Strategy<H: HashKind> {
    base: crate::stage::Snapshot<H>,
    updates: super::index::Updates<H>,
    pub(crate) dirty: bool,
}
impl<H: HashKind> Strategy<H> {
    pub(crate) fn check(
        ctx: &Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        base: crate::stage::Snapshot<H>,
    ) -> Result<Self> {
        let mut dirty = false;
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let updates =
            crate::status::refresh(ctx, &base, objects, &scan, fori_work::Untracked::No, |_, _, _, _| dirty = true)?;
        Ok(Self { base, updates, dirty })
    }
    pub(crate) fn publish(self, ctx: &Context<'_>, objects: &fori_odb::ObjectStore<H>) -> Result<()> {
        let Self { base, mut updates, .. } = self;
        let parent_racy = updates.force_write;
        // The stash child writes unconditionally. The next refresh observes
        // the parent's original racy entries, even after that child wrote.
        updates.force_write = true;
        super::index::LockedIndex::reserve(ctx, &base)?.bind(base)?.check(ctx, updates)?.publish(ctx)?;
        let lock = super::index::LockedIndex::<H>::take(ctx)?;
        let base = lock.base();
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let mut updates = crate::status::refresh(ctx, base, objects, &scan, fori_work::Untracked::No, |_, _, _, _| {})?;
        updates.force_write |= parent_racy;
        // The merge parent cleared resolve-undo before saving the backup.
        // Its refresh must not revive the stash child's stale conflict stages.
        updates.discard_undo = base.index.extension(b"REUC").is_some();
        lock.check(ctx, updates)?.publish(ctx)
    }
}

/// Reproduce stash apply --index metadata without resetting user files.
/// Restoring a staged tree primes TREE; unstaging worktree edits instead
/// invalidates their cache-tree paths and their stat records.
pub(crate) fn restore_backup<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    index: Id<H>,
    work: Id<H>,
    staged: bool,
) -> Result<()> {
    use super::index::{Action, LockedIndex, Updates};
    let store = crate::stage::Store(objects);
    let lock = LockedIndex::<H>::take(ctx)?;
    let base = lock.base();
    if !fori_diff::merge::staged_paths(&store, index, &base.index)?.is_empty() {
        return Err(Error::invalid("index changed during merge"));
    }
    let mut updates = Updates::for_image(base);
    // Reapplying the saved index restores the staged blob, not the stat
    // data of the different worktree version, even on newly staged paths.
    fori_diff::tree_to_tree(&store, Some(index), Some(work), |change| {
        if let Some(item) = change.before {
            updates.push(change.path, Action::Stage(0, item.id, item.mode, Default::default(), Default::default()));
        }
        Ok(())
    })?;
    let mut checked = lock.check(ctx, updates)?;
    if staged && checked.tree(ctx, objects)? != index {
        return Err(Error::invalid("stash index changed"));
    }
    auto_merge(ctx, objects, work, None)?;
    checked.publish(ctx)
}

/// The sequencer refreshes once before starting the list. Unlike the
/// merge strategy's stash child this must not publish an unchanged index.
pub(crate) fn refresh_replay<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
) -> Result<Option<std::path::PathBuf>> {
    let base = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    refresh_snapshot(ctx, objects, base).map(|result| result.blocked)
}
pub(crate) struct Refresh {
    pub blocked: Option<std::path::PathBuf>,
    pub clean: bool,
    pub published: bool,
}
pub(crate) fn refresh_snapshot<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    base: crate::stage::Snapshot<H>,
) -> Result<Refresh> {
    let mut blocked = None;
    let mut clean = true;
    let mut published = false;
    let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
    let (held, mut updates) = crate::status::refresh_after(
        ctx,
        &base,
        objects,
        &scan,
        None,
        |_, _, _, _| clean = false,
        || match super::index::LockedIndex::reserve(ctx, &base) {
            Ok(reservation) => Ok(Some(reservation)),
            Err(e) => match e.reason() {
                fori_core::Reason::Locked(path) => {
                    blocked = Some(path.clone());
                    Ok(None)
                }
                _ => Err(e),
            },
        },
    )?;
    // SKIP_IF_UNCHANGED tests cache_changed, not has_racy_timestamp.
    // A racy entry required comparing content, not necessarily a write.
    updates.force_write = false;
    if let Some(reservation) = held
        && !updates.is_empty()
    {
        reservation.bind(base)?.check(ctx, updates)?.publish(ctx)?;
        published = true;
    }
    Ok(Refresh { blocked, clean, published })
}

pub(crate) fn edit_todo(ctx: &Context<'_>, editor: std::ffi::OsString, template: &[u8]) -> Result<Option<Vec<u8>>> {
    let name = "rebase-merge/git-rebase-todo";
    state(ctx, name, template)?;
    let path = ctx.repo.layout.git_dir.join(name);
    if editor != ":" {
        let mut command = std::process::Command::new("/bin/sh");
        let mut script = editor.clone();
        script.push(" \"$@\"");
        command.arg("-c").arg(script).arg(&editor).arg(&path).current_dir(ctx.root()?);
        ctx.repo.child_env(&mut command);
        if !fori_core::child::status(&mut command, "editor").map_err(|e| Error::io("run editor", &path, e))?.success() {
            eprintln!("error: there was a problem with the editor '{}'", editor.to_string_lossy());
            return Ok(None);
        }
    }
    let meta = path.symlink_metadata().map_err(|e| Error::io("stat", &path, e))?;
    if !meta.is_file() || meta.len() > 64 * 1024 * 1024 {
        return Err(Error::invalid("invalid rebase todo file"));
    }
    std::fs::read(&path).map(Some).map_err(|e| Error::io("read", path, e))
}

mod apply;
pub(crate) use apply::Apply;
mod session;
pub(crate) use session::{RebaseDir, after_switch, bisect_checked, reset_bisect};
mod cleanup;
pub(crate) use cleanup::{check_journal, retire_rebase};
pub(crate) mod resolution;
mod todo;
pub(crate) use todo::{Publication, ReplayFile, TodoFile};

pub(crate) fn state(ctx: &Context<'_>, name: &str, data: &[u8]) -> Result<()> {
    let path = ctx.repo.layout.git_dir.join(name);
    let mut file = fori_core::Lock::take(&path, 0o666)?;
    file.write_all(data).map_err(|e| Error::io("write", &path, e))?;
    file.commit()
}

pub(crate) fn convert_grafts(ctx: &Context<'_>, data: &[u8], publish: impl FnOnce() -> Result<()>) -> Result<()> {
    let path = ctx.repo.layout.common_dir.join("info/grafts");
    let _lock = fori_core::Lock::take(&path, 0o666)?.close()?;
    let check = || {
        if !path.symlink_metadata().map_err(|e| Error::io("stat", &path, e))?.is_file()
            || std::fs::read(&path).map_err(|e| Error::io("read", &path, e))? != data
        {
            return Err(Error::invalid("graft file changed during conversion"));
        }
        Ok(())
    };
    check()?;
    publish()?;
    check()?;
    std::fs::remove_file(&path).map_err(|e| Error::io("remove", &path, e))
}

pub(crate) fn discard(ctx: &Context<'_>, name: &str) -> Result<()> {
    let path = ctx.repo.layout.git_dir.join(name);
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("stat", path, e)),
        Ok(_) => cleanup::remove([path]),
    }
}

pub(crate) fn operation_head<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    name: &[u8],
    id: Option<fori_core::Id<H>>,
) -> Result<()> {
    let edit = Edit {
        name: RefName::new(name)?,
        expected: Expected::Any,
        follow: Follow::NoDeref,
        change: id.map_or(Change::Delete, Change::Set),
        message: b"",
    };
    refs::publish(ctx, store, &[edit], false)
}

pub(crate) fn begin(ctx: &Context<'_>) -> Result<()> {
    let dir = ctx.repo.layout.git_dir.join("sequencer");
    std::fs::create_dir(&dir).map_err(|e| fori_core::Error::io("create", dir, e))
}

/// An ordinary commit consumes the operation ref, not the remaining
/// series. Only the replay loop updates abort-safety after a step.
pub(crate) fn finish_pick<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, pick: bool) -> Result<()> {
    let name: &[u8] = if pick { b"CHERRY_PICK_HEAD" } else { b"REVERT_HEAD" };
    operation_head(ctx, store, name, None)?;
    if todo::last_pick(ctx)? {
        forget(ctx)?;
    }
    Ok(())
}

pub(crate) fn forget(ctx: &Context<'_>) -> Result<()> {
    let dir = ctx.repo.layout.git_dir.join("sequencer");
    if !dir.try_exists().map_err(|e| fori_core::Error::io("stat", &dir, e))? {
        return Ok(());
    }
    cleanup::retire(&dir, Some(&["todo", "head", "opts", "abort-safety"]))
}

pub(crate) fn set_operation<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    store: &dyn RefStore<H>,
    name: &[u8],
    id: Id<H>,
) -> Result<()> {
    let update = Edit {
        name: RefName::new(name)?,
        change: Change::Set(id),
        expected: Expected::Any,
        follow: Follow::NoDeref,
        message: b"",
    };
    refs::publish_as_in(ctx, objects, store, &[update], &ctx.repo.config.reflog_ident()?)
}

pub(crate) fn auto_merge<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    tree: Id<H>,
    labels: Option<[&[u8]; 3]>,
) -> Result<()> {
    let store = refs::store::<H>(ctx)?;
    set_operation(ctx, objects, &*store, b"AUTO_MERGE", tree)?;
    if let Some([base, left, right]) = labels {
        state(ctx, "MERGE_LABELS", &[base, b"\n", left, b"\n", right, b"\n"].concat())?;
    }
    Ok(())
}

pub(crate) fn pending_merge<H: HashKind>(
    ctx: &Context<'_>,
    heads: &[fori_core::Id<H>],
    no_ff: bool,
    message: &[u8],
) -> Result<()> {
    let mut lines = Vec::new();
    for head in heads {
        lines.extend_from_slice(head.hex().as_bytes());
        lines.push(b'\n');
    }
    state(ctx, "MERGE_HEAD", &lines)?;
    state(ctx, "MERGE_MODE", if no_ff { b"no-ff" } else { b"" })?;
    state(ctx, "MERGE_MSG", message)
}

/// Even an absent AUTO_MERGE has a reference-transaction hook boundary.
pub(crate) fn finish_merge<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
    finish_files(ctx, store, &["MERGE_RR", "MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE"])
}

/// Commit must retain MERGE_RR until the resolutions are recorded, just
/// before post-commit. Abort and quit instead discard the pending list.
pub(crate) fn finish_resolution<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
    finish_files(ctx, store, &["MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE"])
}

fn finish_files<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, names: &[&str]) -> Result<()> {
    let paths = names.iter().map(|name| ctx.repo.layout.git_dir.join(name));
    cleanup::remove(
        paths.filter(|path| !matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)),
    )?;
    refs::cleanup_auto_merge(ctx, store, &ctx.repo.config.reflog_ident()?)
}
