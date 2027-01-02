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
            crate::status::refresh(ctx, &base, objects, &scan, fori_work::Untracked::No, false, |_, _, _, _| {
                dirty = true
            })?;
        Ok(Self { base, updates, dirty })
    }
    pub(crate) fn publish(self, ctx: &Context<'_>, objects: &fori_odb::ObjectStore<H>) -> Result<()> {
        let Self { base, mut updates, .. } = self;
        let parent_racy = std::mem::take(&mut updates.force_write);
        // Without stale rows, and with no filter or hook to observe it, the second refresh would only write
        // the same rows again. Checkout rereads the index and compares each racy path it replaces itself.
        let settled = updates.is_empty()
            && !updates.filter_ran
            && base.index.extension(b"REUC").is_none()
            && !crate::sequence::rebase::has_hook(ctx, "post-index-change")?;
        // The stash child writes unconditionally. The next refresh observes
        // the parent's original racy entries, even after that child wrote.
        updates.force_write = true;
        super::index::LockedIndex::reserve(ctx, &base)?.bind(base)?.check(ctx, updates)?.publish(ctx)?;
        if settled {
            return Ok(());
        }
        let lock = super::index::LockedIndex::<H>::take(ctx)?;
        let base = lock.base();
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let mut updates =
            crate::status::refresh(ctx, base, objects, &scan, fori_work::Untracked::No, false, |_, _, _, _| {})?;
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
    let prime = staged || base.index.extension(b"sdir").is_some();
    let mut checked = lock.check(ctx, updates)?;
    if prime && checked.tree(ctx, objects)? != index {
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
    if let Some(reservation) = held {
        published = !updates.is_empty();
        reservation.bind(base)?.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(Refresh { blocked, clean, published })
}

pub(crate) fn edit_todo(ctx: &Context<'_>, editor: std::ffi::OsString, template: &[u8]) -> Result<Option<Vec<u8>>> {
    let name = "rebase-merge/git-rebase-todo";
    state(ctx, name, template)?;
    let path = ctx.repo.layout.git_dir.join(name);
    if editor != ":" {
        let mut command = fori_core::child::shell(&editor, true);
        command.arg(&path).current_dir(ctx.root()?);
        ctx.repo.child_env(&mut command);
        let status = fori_core::child::status(&mut command, "editor").map_err(|e| Error::io("run editor", &path, e))?;
        fori_core::child::report_signal(&editor, status);
        if !status.success() {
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
pub(crate) use session::{RebaseDir, SquashSwitch, after_switch, bisect_checked, reset_bisect};
mod cleanup;
pub(super) use cleanup::remove_checked;
pub(crate) use cleanup::{GraftFile, check_journal, retire_rebase_checked, retire_rebase_with};
pub(crate) mod resolution;
mod todo;
pub(crate) use todo::{Publication, ReplayFile, TodoFile};

fn draft(dir: &std::path::Path, name: &str, data: &[u8]) -> Result<fori_core::ClosedLock> {
    let path = dir.join(name);
    let mut file = fori_core::Lock::take(&path, 0o666)?;
    file.write_all(data).map_err(|e| Error::io("write", &path, e))?;
    file.close()
}

pub(crate) fn save_failed_message(
    ctx: &Context<'_>,
    data: &[u8],
    prior: Option<crate::prune_packed::Stamp>,
) -> Result<()> {
    super::message::Message::budget().charge(data.len())?;
    use std::os::unix::fs::MetadataExt;
    let path = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
    let changed = || Error::invalid("commit message changed before saving draft");
    // Replacing a private draft must not expose it through a more permissive lock.
    let mode = if let Some(stamp) = prior {
        let meta = path.symlink_metadata().map_err(|e| Error::io("inspect", &path, e))?;
        if !meta.is_file() || crate::prune_packed::Stamp::from_metadata(&meta) != stamp {
            return Err(changed());
        }
        rustix::fs::access(&path, rustix::fs::Access::WRITE_OK)
            .map_err(|e| Error::io("write commit message", &path, e.into()))?;
        meta.mode() & 0o666
    } else {
        0o666
    };
    let mut file = fori_core::Lock::take(&path, mode)?;
    file.protect_empty()?;
    let written = file.write_all(data);
    let (lock, _) = super::seal_draft(file, data, "inspect commit message")?;
    written.map_err(|e| Error::io("write", &path, e))?;
    let Some(stamp) = prior else { return lock.commit_new() };
    if !stamp.matches(&path) {
        return Err(changed());
    }
    lock.commit()
}

pub(crate) fn state(ctx: &Context<'_>, name: &str, data: &[u8]) -> Result<()> {
    if name == "BISECT_START" {
        return fresh_bisect(ctx, &[(name, data)], || Ok(()));
    }
    draft(&ctx.repo.layout.git_dir, name, data)?.commit()
}

pub(crate) fn fresh_rebase_total(ctx: &Context<'_>, data: &[u8], check: impl FnOnce() -> Result<()>) -> Result<()> {
    fresh_rebase_file(&ctx.repo.layout.git_dir, "rebase-merge/end", data, check).map(drop)
}

pub(crate) fn edit_rebase_total(ctx: &Context<'_>, data: &[u8], check: impl FnOnce() -> Result<()>) -> Result<()> {
    let lock = draft(&ctx.repo.layout.git_dir, "rebase-merge/end", data)?;
    check()?;
    lock.commit()
}

pub(crate) fn fresh_apply_mapping(ctx: &Context<'_>, check: impl FnOnce() -> Result<()>) -> Result<()> {
    fresh_rebase_file(&ctx.repo.layout.git_dir, "rebase-apply/rewritten", b"", check).map(drop)
}

pub(crate) fn fresh_rebase_start(
    dir: &std::path::Path,
    name: &'static str,
    data: &[u8],
) -> Result<crate::prune_packed::Stamp> {
    if !matches!(
        name,
        "head-name"
            | "orig-head"
            | "onto"
            | "squash-onto"
            | "interactive"
            | "reschedule-failed-exec"
            | "no-reschedule-failed-exec"
            | "trailer"
            | "quiet"
            | "verbose"
            | "strategy"
            | "strategy_opts"
            | "allow_rerere_autoupdate"
            | "ignore_date"
            | "cdate_is_adate"
            | "gpg_sign_opt"
            | "signoff"
            | "drop_redundant_commits"
            | "keep_redundant_commits"
            | "git-rebase-todo.backup"
            | "git-rebase-todo"
    ) {
        return Err(Error::invalid("unexpected initial rebase file"));
    }
    fresh_rebase_file(dir, name, data, || Ok(()))
}

fn fresh_rebase_file(
    dir: &std::path::Path,
    name: &str,
    data: &[u8],
    check: impl FnOnce() -> Result<()>,
) -> Result<crate::prune_packed::Stamp> {
    let lock = draft(dir, name, data)?;
    let before = lock.path().symlink_metadata().map_err(|e| Error::io("inspect", lock.path(), e))?;
    check()?;
    lock.commit_new()?;
    crate::prune_packed::Stamp::get(&dir.join(name))?
        .filter(|s| before.is_file() && s.published_from(&before))
        .ok_or_else(|| Error::invalid(format!("{name} changed during publication")))
}

pub(crate) fn update_rebase_refs(
    ctx: &Context<'_>,
    data: Option<&[u8]>,
    check: impl FnOnce() -> Result<()>,
) -> Result<Option<crate::prune_packed::Stamp>> {
    let dir = &ctx.repo.layout.git_dir;
    let name = "rebase-merge/update-refs";
    let path = dir.join(name);
    let Some(data) = data else {
        cleanup::remove_checked([path], check)?;
        return Ok(None);
    };
    let lock = draft(dir, name, data)?;
    let before = lock.path().symlink_metadata().map_err(|e| Error::io("inspect", lock.path(), e))?;
    check()?;
    lock.commit()?;
    crate::prune_packed::Stamp::get(&path)?
        .filter(|s| before.is_file() && s.published_from(&before))
        .map(Some)
        .ok_or_else(|| Error::invalid("update-refs changed during publication"))
}

pub(crate) fn fresh_bisect(
    ctx: &Context<'_>,
    files: &[(&str, &[u8])],
    publish_refs: impl FnOnce() -> Result<()>,
) -> Result<()> {
    install_bisect(&ctx.repo.layout.git_dir, files, publish_refs)
}

fn install_bisect(
    dir: &std::path::Path,
    files: &[(&str, &[u8])],
    publish_refs: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut locks = Vec::new();
    for name in session::BISECT_FILES.into_iter().rev() {
        let data = files.iter().find(|(key, _)| *key == name).map(|(_, data)| *data);
        locks.push((data.is_some(), draft(dir, name, data.unwrap_or_default())?));
    }
    if !locks[0].0 || locks.iter().filter(|(publish, _)| *publish).count() != files.len() {
        return Err(Error::invalid("invalid fresh bisect state"));
    }
    let check = || {
        for name in session::BISECT_FILES {
            let path = dir.join(name);
            match path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("inspect", path, e)),
                Ok(_) => return Err(Error::invalid(format!("bisect state already exists: {name}"))),
            }
        }
        Ok(())
    };
    check()?;
    publish_refs()?;
    check()?;
    // Publish the session marker last. A peer ignoring the locks still wins creation.
    for (publish, lock) in locks.into_iter().rev() {
        if publish {
            lock.persist_new()?;
        }
    }
    Ok(())
}

#[test]
fn fresh_bisect_preserves_peer_state() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("fori-bisect-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let files: &[(&str, &[u8])] = &[("BISECT_START", b"main\n"), ("BISECT_LOG", b"log\n"), ("BISECT_NAMES", b"\n")];
    let start = dir.join("BISECT_START");
    let peer = dir.join("BISECT_TERMS");
    assert!(install_bisect(&dir, files, || Err(Error::invalid("ref changed"))).is_err());
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    assert!(
        install_bisect(&dir, files, || {
            assert!(dir.join("BISECT_LOG.lock").exists());
            fs::write(&peer, b"peer").map_err(|e| Error::io("write", &peer, e))
        })
        .is_err()
    );
    assert!(install_bisect(&dir, files, || panic!("published over existing state")).is_err());
    assert!(!start.exists());
    assert_eq!(fs::read(&peer)?, b"peer");
    assert_eq!(fs::read_dir(&dir)?.count(), 1);
    fs::remove_file(peer)?;
    install_bisect(&dir, files, || Ok(()))?;
    for (name, data) in files {
        assert_eq!(fs::read(dir.join(name))?, *data);
    }
    assert_eq!(fs::read_dir(&dir)?.count(), files.len());
    fs::remove_dir_all(dir)?;
    Ok(())
}

pub(crate) fn discard(ctx: &Context<'_>, name: &str) -> Result<()> {
    cleanup::remove([ctx.repo.layout.git_dir.join(name)])
}

pub(crate) fn write_merge_message(ctx: &Context<'_>, data: &[u8]) -> Result<crate::prune_packed::Stamp> {
    use crate::prune_packed::Stamp;
    let dir = &ctx.repo.layout.git_dir;
    let lock = draft(dir, "MERGE_MSG", data)?;
    let before = lock.path().symlink_metadata().map_err(|e| Error::io("inspect", lock.path(), e))?;
    lock.commit()?;
    Stamp::get(&dir.join("MERGE_MSG"))?
        .filter(|s| before.is_file() && s.published_from(&before))
        .ok_or_else(|| Error::invalid("MERGE_MSG changed during replay"))
}

pub(crate) fn remove_merge_message(ctx: &Context<'_>, check: impl FnOnce() -> Result<()>) -> Result<()> {
    cleanup::remove_checked([ctx.repo.layout.git_dir.join("MERGE_MSG")], check)
}

pub(crate) fn operation_head<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    name: &[u8],
    id: Option<fori_core::Id<H>>,
) -> Result<()> {
    refs::publish(ctx, store, &[operation_edit(name, id)?], false)
}

fn operation_edit<H: HashKind>(name: &[u8], id: Option<Id<H>>) -> Result<Edit<'_, H>> {
    Ok(Edit {
        name: RefName::new(name)?,
        expected: Expected::Any,
        follow: Follow::NoDeref,
        change: id.map_or(Change::Delete, Change::Set),
        message: b"",
    })
}

pub(crate) fn begin(ctx: &Context<'_>) -> Result<()> {
    let dir = ctx.repo.layout.git_dir.join("sequencer");
    std::fs::create_dir(&dir).map_err(|e| fori_core::Error::io("create", dir, e))
}

pub(crate) fn clear_pick_head<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    pick: bool,
    check: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let name: &[u8] = if pick { b"CHERRY_PICK_HEAD" } else { b"REVERT_HEAD" };
    // Preserve the zero old-ID hook input; validate the observed ID under the prepared reservation.
    refs::publish_with(ctx, store, &[operation_edit(name, None)?], false, check)
}

/// Only the replay loop advances abort-safety for a remaining series.
pub(super) fn finish_pick_journal(ctx: &Context<'_>, check: impl FnOnce() -> Result<()>) -> Result<()> {
    if todo::last_pick(ctx)? {
        forget_checked(ctx, check)?;
    }
    Ok(())
}

pub(crate) fn forget(ctx: &Context<'_>) -> Result<()> {
    forget_checked(ctx, || Ok(()))
}

fn forget_checked(ctx: &Context<'_>, check: impl FnOnce() -> Result<()>) -> Result<()> {
    let dir = ctx.repo.layout.git_dir.join("sequencer");
    if !dir.try_exists().map_err(|e| fori_core::Error::io("stat", &dir, e))? {
        return check();
    }
    let journal = cleanup::inspect(&dir, Some(&["todo", "head", "opts", "abort-safety"]))?;
    check()?;
    journal.retire()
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
        // Apply rebase clears its operation ref before staging each successive mail.
        expected: if name == b"REBASE_HEAD" { Expected::Missing } else { Expected::Any },
        follow: Follow::NoDeref,
        message: b"",
    };
    refs::publish_as_in(ctx, objects, store, &[update], &ctx.repo.config.reflog_ident()?, || Ok(()))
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
    use super::state::Marker;
    use crate::{bounded::Budget, prune_packed::Stamp};
    let dir = &ctx.repo.layout.git_dir;
    let mode: &[u8] = if no_ff { b"no-ff" } else { b"" };
    let fields = [("MERGE_HEAD", lines.as_slice()), ("MERGE_MODE", mode), ("MERGE_MSG", message)];
    // An editor veto can legitimately replace an existing set. Capture it before taking any lock.
    let mut budget = Budget::new(64 << 20);
    let originals =
        fields.iter().map(|(name, _)| Marker::capture(dir.join(name), &mut budget)).collect::<Result<Vec<_>>>()?;
    let index = &ctx.repo.layout.index_file;
    let head = crate::revision::head::<H>(&ctx.repo.layout).ok();
    let stamp = Stamp::get(index).ok();
    let check = |i: usize, lock: &fori_core::ClosedLock| -> Result<std::fs::Metadata> {
        let (name, data) = fields[i];
        let (actual, meta) = Budget::new(data.len()).regular_file(lock.path())?;
        if actual != data
            || Stamp::get(lock.path())? != Some(Stamp::from_metadata(&meta))
            || !originals[i].unchanged()?
        {
            return Err(Error::invalid(format!("{name} changed during merge publication")));
        }
        Ok(meta)
    };
    let publish = |verify: &dyn Fn() -> Result<()>| -> Result<()> {
        let drafts = fields.iter().map(|(name, data)| draft(dir, name, data)).collect::<Result<Vec<_>>>()?;
        // Each rename releases one reservation. Do not complete a different merge after a peer intervenes.
        let mut installed = Vec::new();
        let mut pending = drafts.into_iter();
        while let Some(lock) = pending.next() {
            for (i, meta) in installed.iter().enumerate() {
                let (name, data) = fields[i];
                let path = dir.join(name);
                let (actual, now) = Budget::new(data.len()).regular_file(&path)?;
                if actual != data
                    || !Stamp::from_metadata(&now).published_from(meta)
                    || !Stamp::from_metadata(&now).matches(&path)
                {
                    return Err(Error::invalid(format!("{name} changed during merge publication")));
                }
            }
            let i = installed.len();
            for (j, next) in pending.as_slice().iter().enumerate() {
                check(i + j + 1, next)?;
            }
            installed.push(check(i, &lock)?);
            verify()?;
            if originals[i].absent() {
                lock.commit_new()?;
            } else {
                lock.commit()?;
            }
        }
        Ok(())
    };
    crate::prune::at("merge-journal");
    let result = publish(&|| Ok(()));
    crate::prune::at("merge-recover");
    if result.as_ref().is_err_and(|e| matches!(e.reason(), fori_core::Reason::Io { .. }))
        && originals[0].absent()
        && let (Some(head), Some(stamp)) = (head, stamp)
        && let Ok(_lock) = super::index::LockedIndex::<H>::take(ctx)
    {
        // The merged checkout is already visible. Preserve the original error,
        // but give --abort a journal if the same checkout still owns the state.
        let verify = || {
            let current = crate::revision::head::<H>(&ctx.repo.layout)?;
            if (current.name.as_slice(), current.id) != (head.name.as_slice(), head.id) || Stamp::get(index)? != stamp {
                return Err(Error::invalid("checkout changed during merge recovery"));
            }
            Ok(())
        };
        if publish(&verify).is_ok() {
            eprintln!("hint: Merge state was saved; run 'git merge --abort' before retrying.");
        }
    }
    result
}

/// Even an absent AUTO_MERGE has a reference-transaction hook boundary.
pub(crate) fn finish_merge<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
    finish_merge_checked(ctx, store, || Ok(()), || Ok(()))
}

const MERGE_FILES: &[&str] = &["MERGE_RR", "MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE"];

pub(crate) fn finish_fast_forward<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
    finish_files(ctx, store, MERGE_FILES, true, || Ok(()), || Ok(()))
}

pub(crate) fn finish_merge_checked<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    files: impl FnOnce() -> Result<()>,
    heads: impl FnOnce() -> Result<()>,
) -> Result<()> {
    finish_files(ctx, store, MERGE_FILES, false, files, heads)
}

/// Commit must retain MERGE_RR until the resolutions are recorded, just
/// before post-commit. Abort and quit instead discard the pending list.
pub(crate) fn finish_resolution<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
    finish_resolution_checked(ctx, store, || Ok(()), || Ok(()))
}

pub(crate) fn finish_resolution_checked<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    files: impl FnOnce() -> Result<()>,
    heads: impl FnOnce() -> Result<()>,
) -> Result<()> {
    finish_files(ctx, store, &["MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE"], false, files, heads)
}

fn finish_files<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    names: &[&str],
    fast_forward: bool,
    files: impl FnOnce() -> Result<()>,
    heads: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let paths = names.iter().map(|name| ctx.repo.layout.git_dir.join(name));
    cleanup::remove_checked(paths, files)?;
    refs::cleanup_auto_merge_checked(ctx, store, &ctx.repo.config.reflog_ident()?, fast_forward, heads).map(|_| ())
}
