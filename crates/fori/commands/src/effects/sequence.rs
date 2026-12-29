use super::refs;
use crate::Context;
use fori_core::{Error, HashKind, Result};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use std::io::Write;

/// save_state's stash child writes unconditionally. The strategy refresh
/// observes the parent's original racy entries, even after that child wrote.
pub(crate) fn prepare_strategy<H: HashKind>(ctx: &Context<'_>, objects: &fori_odb::ObjectStore<H>) -> Result<()> {
    let mut parent_racy = false;
    for saving in [true, false] {
        let lock = super::index::LockedIndex::<H>::take(ctx)?;
        let base = lock.base();
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let mut updates = crate::status::refresh(ctx, base, objects, &scan, fori_work::Untracked::No, |_, _, _, _| {})?;
        if saving {
            parent_racy = updates.force_write;
        }
        updates.force_write |= saving || parent_racy;
        lock.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(())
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
        if !command.status().map_err(|e| Error::io("run editor", &path, e))?.success() {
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

pub(crate) fn state(ctx: &Context<'_>, name: &str, data: &[u8]) -> Result<()> {
    let path = ctx.repo.layout.git_dir.join(name);
    let mut file = fori_core::TempFile::new(&ctx.repo.layout.git_dir, 0o666)?;
    file.write_all(data).map_err(|e| fori_core::Error::io("write", &path, e))?;
    file.persist(&path)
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

pub(crate) fn forget(ctx: &Context<'_>) -> Result<()> {
    let dir = ctx.repo.layout.git_dir.join("sequencer");
    if !dir.try_exists().map_err(|e| fori_core::Error::io("stat", &dir, e))? {
        return Ok(());
    }
    if !dir.symlink_metadata().map_err(|e| fori_core::Error::io("stat", &dir, e))?.is_dir() {
        return Err(fori_core::Error::invalid("invalid sequencer directory"));
    }
    for name in ["todo", "head", "opts", "abort-safety"] {
        let file = dir.join(name);
        if let Err(e) = std::fs::remove_file(&file)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(fori_core::Error::io("remove", file, e));
        }
    }
    std::fs::remove_dir(&dir).map_err(|e| fori_core::Error::io("remove", dir, e))
}

pub(crate) fn auto_merge<H: HashKind>(
    ctx: &Context<'_>,
    tree: fori_core::Id<H>,
    labels: Option<[&[u8]; 3]>,
) -> Result<()> {
    let store = refs::store::<H>(ctx)?;
    let update = Edit {
        name: RefName::new(b"AUTO_MERGE")?,
        change: Change::Set(tree),
        expected: Expected::Any,
        follow: Follow::NoDeref,
        message: b"",
    };
    refs::publish(ctx, &*store, &[update], false)?;
    if let Some([base, left, right]) = labels {
        state(ctx, "MERGE_LABELS", &[base, b"\n", left, b"\n", right, b"\n"].concat())?;
    }
    Ok(())
}

pub(crate) fn pending_merge<H: HashKind>(
    ctx: &Context<'_>,
    next: fori_core::Id<H>,
    no_ff: bool,
    message: &[u8],
) -> Result<()> {
    state(ctx, "MERGE_HEAD", &[next.hex().as_bytes(), b"\n"].concat())?;
    state(ctx, "MERGE_MODE", if no_ff { b"no-ff" } else { b"" })?;
    state(ctx, "MERGE_MSG", message)
}

/// Even an absent AUTO_MERGE has a reference-transaction hook boundary.
pub(crate) fn finish_merge<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
    let _ = std::fs::remove_file(ctx.repo.layout.git_dir.join("MERGE_RR"));
    finish_resolution(ctx, store)
}

/// Commit must retain MERGE_RR until the resolutions are recorded, just
/// before post-commit. Abort and quit instead discard the pending list.
pub(crate) fn finish_resolution<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
    for file in ["MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE"] {
        let _ = std::fs::remove_file(ctx.repo.layout.git_dir.join(file));
    }
    refs::cleanup_auto_merge(ctx, store, &ctx.repo.config.committer()?)
}
