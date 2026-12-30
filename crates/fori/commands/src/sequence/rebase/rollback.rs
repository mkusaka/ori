//! Explicit abort between publishing the rebased branch and reattaching HEAD.
use crate::{
    Context,
    effects::{refs, sequence as state},
    merge,
    prune_packed::Stamp,
    revision,
    sequence::{message, plan, resume::read},
    stage, switch,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};
use std::path::Path;

// Only the plain, completed pick journal. Never retire an extra instruction,
// reservation, stash, label, lock or draft along with this recovery.
fn receipt(dir: &Path) -> Result<Option<Vec<Stamp>>> {
    let files = [
        "head-name",
        "orig-head",
        "onto",
        "interactive",
        "drop_redundant_commits",
        "no-reschedule-failed-exec",
        "author-script",
        "done",
        "end",
        "msgnum",
        "git-rebase-todo",
        "git-rebase-todo.backup",
        "rewritten-list",
    ];
    if !dir.symlink_metadata().map_err(|e| Error::io("stat", dir, e))?.is_dir() {
        return Ok(None);
    }
    let mut stamps = Vec::new();
    for name in files {
        let Some(stamp) = Stamp::get(&dir.join(name))? else { return Ok(None) };
        stamps.push(stamp);
    }
    let entries = std::fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))?;
    for entry in entries {
        let name = entry.map_err(|e| Error::io("read", dir, e))?.file_name();
        if !files.iter().any(|&key| name == key) {
            return Ok(None);
        }
    }
    Ok(Some(stamps))
}

fn completed<H: HashKind>(
    dir: &Path,
    objects: &ObjectStore<H>,
    refs: &dyn RefStore<H>,
    branch: RefName<'_>,
    original: Id<H>,
    onto: Id<H>,
    tip: Id<H>,
) -> Result<bool> {
    let required = |name| read(dir, name)?.ok_or_else(|| Error::invalid("missing rebase receipt"));
    let done = required("done")?;
    let count = done.split_inclusive(|&b| b == b'\n').count();
    let end = format!("{count}\n");
    if count == 0
        || !done.ends_with(b"\n")
        || !required("git-rebase-todo")?.is_empty()
        || !required("git-rebase-todo.backup")?.starts_with(&done)
        || required("end")? != end.as_bytes()
        || required("msgnum")? != end.as_bytes()
        || required("head-name")?.trim_ascii_end() != branch.as_bytes()
        || required("orig-head")?.trim_ascii_end() != original.hex().as_bytes()
        || required("onto")?.trim_ascii_end() != onto.hex().as_bytes()
    {
        return Ok(false);
    }
    let log = refs.reflog(branch)?;
    let Some(last) = log.checked_entries().next_back().transpose()? else { return Ok(false) };
    if last.old != original || last.new != tip || last.message != super::finish_log(b"rebase", branch.as_bytes(), onto)
    {
        return Ok(false);
    }
    let head = refs.reflog(RefName::new(b"HEAD")?)?;
    let mut entries = head.checked_entries().rev();
    let rewritten = required("rewritten-list")?;
    let mut rows = rewritten.split_inclusive(|&b| b == b'\n').rev().peekable();
    let mut next = tip;
    for (i, line) in done.split_inclusive(|&b| b == b'\n').rev().enumerate() {
        let Some(source) =
            line.strip_prefix(b"pick ").and_then(|s| s.split(|&b| b == b' ').next()).and_then(Id::<H>::from_hex)
        else {
            return Ok(false);
        };
        let Some(entry) = entries.next().transpose()? else { return Ok(false) };
        if entry.new != next
            || ![b"rebase (pick): ".as_slice(), b"rebase (continue): "]
                .iter()
                .any(|prefix| entry.message.starts_with(prefix))
            || i == 0 && (source != original || entry.committer != last.committer)
        {
            return Ok(false);
        }
        if i == 0 {
            let mut raw = Vec::new();
            objects.read(&tip, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            if !commit.parents().eq([entry.old])
                || entry.message != [b"rebase (pick): ".as_slice(), message::subject(commit.message())].concat()
            {
                return Ok(false);
            }
        }
        // The native producer writes the last mapping after reattachment.
        let row = format!("{source} {next}\n");
        if rows.peek().copied() == Some(row.as_bytes()) {
            rows.next();
        } else if i != 0 {
            return Ok(false);
        }
        next = entry.old;
    }
    let Some(start) = entries.next().transpose()? else { return Ok(false) };
    Ok(next == onto
        && rows.next().is_none()
        && start.old == original
        && start.new == onto
        && start.message.starts_with(b"rebase (start): checkout "))
}

pub(super) fn published<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    store: &dyn RefStore<H>,
    name: &[u8],
    original: Id<H>,
    onto: Id<H>,
    tip: Id<H>,
) -> Result<bool> {
    let git = &ctx.repo.layout.git_dir;
    let dir = git.join("rebase-merge");
    let branch = RefName::new(name)?;
    let Some(stamps) = receipt(&dir)? else { return Ok(false) };
    let complete = || completed(&dir, objects, store, branch, original, onto, tip);
    if !complete()? {
        return Ok(false);
    }
    super::check_observers(ctx)?;
    let mut buf = Vec::new();
    let tree = revision::tree(objects, tip, &mut buf)?;
    let old = revision::tree(objects, original, &mut buf)?;
    let direct = |key| -> Result<_> {
        match store.read(RefName::new(key)?)? {
            None => Ok(None),
            Some(Target::Direct(id, _)) => Ok(Some(id)),
            _ => Err(Error::invalid("symbolic rebase receipt")),
        }
    };
    let pick = direct(b"CHERRY_PICK_HEAD")?;
    if pick.is_some_and(|id| id != original) {
        return Ok(false);
    }
    let check = || {
        for file in [
            "MERGE_HEAD",
            "MERGE_MSG",
            "MERGE_MODE",
            "MERGE_AUTOSTASH",
            "MERGE_RR",
            "BISECT_LOG",
            "sequencer",
            "rebase-apply",
        ] {
            if Stamp::get(&git.join(file))?.is_some() {
                return Err(Error::invalid("another operation during rebase rollback"));
            }
        }
        if receipt(&dir)?.as_ref() != Some(&stamps)
            || crate::worktree::registrations(ctx)?.iter().any(|wt| wt.dir != *git)
            || direct(b"ORIG_HEAD")? != Some(original)
            || direct(b"REBASE_HEAD")?.is_some()
            || direct(b"REVERT_HEAD")?.is_some()
        {
            return Err(Error::invalid("rebase rollback receipts changed"));
        }
        Ok(())
    };
    let detached = || {
        check()?;
        super::check_checkout(store, b"HEAD", tip)?;
        if direct(b"AUTO_MERGE")? != Some(tree)
            || direct(b"CHERRY_PICK_HEAD")? != pick
            || direct(name)? != Some(tip)
            || !complete()?
        {
            return Err(Error::invalid("rebase publication changed"));
        }
        Ok(())
    };
    detached()?;
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if plan::preview_index(ctx, objects, &snapshot.index)?.0 != tree {
        return Ok(false);
    }
    let scan = fori_work::scan(&ctx.repo, &snapshot.index, fori_work::Untracked::No)?;
    let mut dirty = false;
    crate::status::refresh_after(ctx, &snapshot, objects, &scan, None, |_, _, _, _| dirty = true, || Ok(()))?;
    if dirty {
        return Ok(false);
    }
    merge::preflight::target(ctx, objects, tree, old, None)?;
    let restore = || {
        detached()?;
        // Unlike ordinary abort, never force a reset over edits or ignored files.
        if !switch::fast_forward(ctx, objects, Some(tree), old, true)? {
            return Err(Error::invalid("could not restore the original checkout"));
        }
        // A two-tree checkout can leave stat data for unchanged paths stale.
        let restored = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if plan::preview_index(ctx, objects, &restored.index)?.0 != old {
            return Err(Error::invalid("index changed during rebase rollback"));
        }
        let refresh = state::refresh_snapshot(ctx, objects, restored)?;
        if let Some(path) = refresh.blocked {
            return Err(fori_core::Reason::Locked(path).into());
        }
        if !refresh.clean {
            return Err(Error::invalid("checkout changed during rebase rollback"));
        }
        detached()
    };
    let log = [super::reflog_action().as_ref(), b" (abort): returning to ", name].concat();
    let edit = Edit {
        name: branch,
        expected: Expected::Direct(tip),
        change: Change::Set(original),
        follow: Follow::NoDeref,
        message: &log,
    };
    // Reserve the published branch before touching the checkout, not afterwards.
    refs::publish_with(ctx, store, &[edit], false, restore).inspect_err(|_| {
        eprintln!("hint: Check the index and branch before retrying; the rebased tip was {tip} and the original was {original}.");
    })?;
    super::move_checkout(ctx, store, (b"HEAD", tip), Some(branch), original, &log)?;
    for (key, id) in [(b"CHERRY_PICK_HEAD".as_slice(), pick), (b"AUTO_MERGE", Some(tree))] {
        if let Some(id) = id {
            check()?;
            super::check_checkout(store, name, original)?;
            super::update(ctx, store, key, Expected::Direct(id), Change::Delete, b"")?;
        }
    }
    check()?;
    super::check_checkout(store, name, original)?;
    state::retire_rebase_checked::<H>(&dir, None)?;
    Ok(true)
}
