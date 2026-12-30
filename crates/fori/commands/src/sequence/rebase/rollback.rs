//! Recovery between publishing the rebased branch and reattaching HEAD.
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
fn receipt(dir: &Path, mails: usize) -> Result<Option<Vec<Stamp>>> {
    inventory(dir, mails, false)
}

// A rescheduled pick may have failed while writing its author script.
pub(super) fn retry_receipt(dir: &Path) -> Result<Option<Vec<Stamp>>> {
    inventory(dir, 0, true)
}

fn inventory(dir: &Path, mails: usize, retry: bool) -> Result<Option<Vec<Stamp>>> {
    let files: &[&str] = if mails != 0 {
        &[
            "head-name",
            "orig-head",
            "onto",
            "rebasing",
            "next",
            "last",
            "abort-safety",
            "rewritten",
            "apply-opt",
            "keep",
            "messageid",
            "patch",
            "patch-merge-index",
            "quiet",
            "quoted-cr",
            "scissors",
            "sign",
            "threeway",
            "utf8",
        ]
    } else {
        &[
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
        ]
    };
    if !dir.symlink_metadata().map_err(|e| Error::io("stat", dir, e))?.is_dir() {
        return Ok(None);
    }
    let mut stamps = Vec::new();
    for name in files {
        let Some(stamp) = Stamp::get(&dir.join(name))? else {
            if retry && matches!(*name, "author-script" | "rewritten-list") {
                continue;
            }
            return Ok(None);
        };
        stamps.push(stamp);
    }
    for n in 1..=mails {
        let Some(stamp) = Stamp::get(&dir.join(format!("{n:04}")))? else { return Ok(None) };
        stamps.push(stamp);
    }
    let entries = std::fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))?;
    for entry in entries {
        let name = entry.map_err(|e| Error::io("read", dir, e))?.file_name();
        let bytes = name.as_encoded_bytes();
        if mails != 0
            && bytes.len() == 4
            && bytes.iter().all(u8::is_ascii_digit)
            && (1..=mails).contains(&revision::number(bytes)?)
        {
            continue;
        }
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
    let apply = dir.ends_with("rebase-apply");
    let rewritten = required(if apply { "rewritten" } else { "rewritten-list" })?;
    let picks = if apply { None } else { Some(required("done")?) };
    let done = picks.as_deref().unwrap_or(&rewritten);
    let count = done.split_inclusive(|&b| b == b'\n').count();
    let end = format!("{count}\n");
    if count == 0
        || !done.ends_with(b"\n")
        || required("head-name")?.trim_ascii_end() != branch.as_bytes()
        || required("orig-head")?.trim_ascii_end() != original.hex().as_bytes()
        || required("onto")?.trim_ascii_end() != onto.hex().as_bytes()
    {
        return Ok(false);
    }
    if apply {
        if required("last")? != end.as_bytes()
            || required("next")? != format!("{}\n", count + 1).as_bytes()
            || required("abort-safety")? != format!("{tip}\n").as_bytes()
            || !required("rebasing")?.is_empty()
        {
            return Ok(false);
        }
    } else if !required("git-rebase-todo")?.is_empty()
        || !required("git-rebase-todo.backup")?.starts_with(done)
        || required("end")? != end.as_bytes()
        || required("msgnum")? != end.as_bytes()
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
    let mut rows = rewritten.split_inclusive(|&b| b == b'\n').rev().peekable();
    let mut next = tip;
    for (i, line) in done.split_inclusive(|&b| b == b'\n').rev().enumerate() {
        let source = if apply { Some(line) } else { line.strip_prefix(b"pick ") };
        let Some(source) = source.and_then(|s| s.split(|&b| b == b' ').next()).and_then(Id::<H>::from_hex) else {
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
        } else if apply || i != 0 {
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

// A later clean mail can leave the earlier fallback's AUTO_MERGE in place.
// Identify that patch in the series and recompute its conflict without drivers.
pub(super) enum Resolution<'a, H: HashKind> {
    Completed(Option<&'a fori_index::Image<H>>),
    Pending(&'a fori_index::Image<H>),
}

pub(super) fn mail_conflict<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    dir: &Path,
    count: usize,
    onto: Id<H>,
    patch_number: usize,
    resolution: Resolution<'_, H>,
) -> Result<Option<Id<H>>> {
    let mut budget = crate::bounded::Budget::new(128 << 20);
    let labels = ctx.repo.layout.git_dir.join("MERGE_LABELS");
    let title = if Stamp::get(&labels)?.is_some() {
        let (labels, _) = budget.regular_file(&labels)?;
        let Some(title) = labels.strip_prefix(b"constructed fake ancestor\nHEAD\n").and_then(|s| s.strip_suffix(b"\n"))
        else {
            return Ok(None);
        };
        Some(title.to_vec())
    } else {
        None
    };
    let (index, _) = budget.regular_file(&dir.join("patch-merge-index"))?;
    let image = fori_index::Image::<H>::open_for_diff(index)?;
    let mut slots = image.slots();
    let Some(slot) = slots.next() else { return Ok(None) };
    let entry = image.entry(slot)?;
    if slots.next().is_some() || entry.stage != 0 {
        return Ok(None);
    }
    let (rewritten, _) = budget.regular_file(&dir.join("rewritten"))?;
    let mut previous = onto;
    let mut prior_source = None;
    let mut candidate = None;
    let mut raw = Vec::new();
    let mut rows = rewritten.split_inclusive(|&b| b == b'\n');
    for n in 1..=count {
        let (mail, _) = budget.regular_file(&dir.join(format!("{n:04}")))?;
        let source = super::apply::envelope::<H>(&mail)?;
        if n == count {
            let (patch, _) = budget.regular_file(&dir.join("patch"))?;
            let mail = if patch_number == count {
                mail
            } else {
                budget.regular_file(&dir.join(format!("{patch_number:04}")))?.0
            };
            let start: usize = mail
                .split_inclusive(|&b| b == b'\n')
                .take_while(|line| !line.starts_with(b"diff --git "))
                .map(<[u8]>::len)
                .sum();
            if patch.is_empty()
                || !mail[start..]
                    .strip_prefix(patch.as_slice())
                    .is_some_and(|tail| tail.is_empty() || tail.starts_with(b"-- \n"))
            {
                return Ok(None);
            }
        }
        if objects.read(&source, &mut raw)? != fori_core::ObjectKind::Commit {
            return Ok(None);
        }
        let commit = Commit::<H>::parse(&raw)?;
        let Some(parent) = plan::parent(None, &commit)? else { return Ok(None) };
        if prior_source.is_some_and(|prior| prior != parent) {
            return Ok(None);
        }
        prior_source = Some(source);
        let subject = message::subject(commit.message());
        let matches = if let Some(title) = &title {
            subject == title.as_slice()
        } else {
            // After a refused skip the labels are gone. Find the unique change
            // that introduced the incoming blob saved in the fallback index.
            let base = revision::tree(objects, parent, &mut Vec::new())?;
            let mut found = false;
            fori_diff::tree_to_tree(&stage::Store(objects), Some(base), Some(commit.tree), |change| {
                if change.path == entry.path
                    && change.after.is_some_and(|item| item.id == entry.id && item.mode == entry.mode)
                {
                    found = true;
                }
                Ok(())
            })?;
            found
        };
        if matches {
            if candidate.is_some() {
                return Ok(None);
            }
            candidate = Some((parent, previous, commit.tree, subject.to_vec()));
        }
        if n == count && matches!(resolution, Resolution::Pending(_)) {
            if !matches {
                return Ok(None);
            }
            break;
        }
        let Some(row) = rows.next() else { return Ok(None) };
        let Some(id) = row
            .strip_prefix(source.hex().as_bytes())
            .and_then(|r| r.strip_prefix(b" "))
            .and_then(|r| r.strip_suffix(b"\n"))
            .and_then(Id::<H>::from_hex)
        else {
            return Ok(None);
        };
        if objects.read(&id, &mut raw)? != fori_core::ObjectKind::Commit
            || !Commit::<H>::parse(&raw)?.parents().eq([previous])
        {
            return Ok(None);
        }
        previous = id;
    }
    let Some((parent, before, theirs, subject)) = candidate else { return Ok(None) };
    if rows.next().is_some() {
        return Ok(None);
    }
    let base = revision::tree(objects, parent, &mut raw)?;
    let ours = revision::tree(objects, before, &mut raw)?;
    let attrs = fori_index::Image::empty();
    let mut replay = merge::replay_trees(&ctx.repo, objects, &attrs, ours)?;
    let options = fori_diff::merge::Options {
        labels: [b"constructed fake ancestor", b"HEAD", &subject],
        ..merge::settings(&ctx.repo.config)?
    };
    let merged = replay([base, ours, theirs], &options, &Default::default())?;
    let Some((path, stages @ [_, Some(_), Some(incoming)])) = merged.plan.conflicts.first_key_value() else {
        return Ok(None);
    };
    if let Resolution::Pending(index) = resolution {
        let mut cursor = index.cursor();
        for (stage, expected) in (1..=3).zip(stages) {
            let Some(actual) = cursor.get(path, stage)? else { return Ok(None) };
            if !expected.is_some_and(|item| item.mode == actual.mode && item.id == actual.id) {
                return Ok(None);
            }
        }
    }
    if let Resolution::Completed(Some(index)) = resolution {
        let mut saved = index.resolve_undo();
        let Some(record) = saved.next().transpose()? else { return Ok(None) };
        if saved.next().is_some()
            || record.path != path.as_slice()
            || record.stages != stages.map(|entry| entry.map(|item| (item.mode, item.id)))
        {
            return Ok(None);
        }
    }
    if merged.plan.conflicts.len() != 1
        || entry.path != path.as_slice()
        || entry.id != incoming.id
        || entry.mode != incoming.mode
    {
        return Ok(None);
    }
    Ok(Some(merged.root))
}

// Return true only for an explicit, completed abort. Even a verified
// continue or skip must report the moved branch and never replay the tip.
pub(super) fn published<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    store: &dyn RefStore<H>,
    dir: &Path,
    name: &[u8],
    (original, onto, tip): (Id<H>, Id<H>, Id<H>),
    abort: bool,
) -> Result<bool> {
    let git = &ctx.repo.layout.git_dir;
    let mails = if dir.ends_with("rebase-apply") {
        let Some(last) = read(dir, "last")? else { return Ok(false) };
        let n = revision::number(last.trim_ascii())?;
        if !(1..=9999).contains(&n) {
            return Ok(false);
        }
        n
    } else {
        0
    };
    let branch = RefName::new(name)?;
    let Some(stamps) = receipt(dir, mails)? else { return Ok(false) };
    let complete = || completed(dir, objects, store, branch, original, onto, tip);
    if !complete()? {
        return Ok(false);
    }
    if !abort && ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"filter.")) {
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
    if pick.is_some_and(|id| mails != 0 || id != original) {
        return Ok(false);
    }
    let labels = git.join("MERGE_LABELS");
    let marker = Stamp::get(&labels)?;
    let auto = direct(b"AUTO_MERGE")?;
    let cleaned = auto.is_none() && marker.is_none() && pick.is_none();
    if !abort && (cleaned || pick.is_some()) {
        return Ok(false);
    }
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let undo = snapshot.index.extension(b"REUC").is_some();
    if snapshot.index.conflicts().next().is_some() || undo && (cleaned || !abort && mails == 0) {
        return Ok(false);
    }
    if mails != 0 {
        // A second interruption can leave only AUTO_MERGE after the index
        // and labels were cleaned. Only explicit abort can use this boundary.
        if marker.is_none() && (!abort || undo) {
            return Ok(false);
        }
        let index = (!abort && undo).then_some(&snapshot.index);
        let Some(root) = mail_conflict(ctx, objects, dir, mails, onto, mails, Resolution::Completed(index))? else {
            return Ok(false);
        };
        if cleaned {
            if objects.read(&root, &mut buf)? != fori_core::ObjectKind::Tree {
                return Ok(false);
            }
        } else if auto != Some(root) {
            return Ok(false);
        }
    } else if marker.is_some() || !cleaned && auto != Some(tree) {
        return Ok(false);
    }
    let check = || {
        for file in [
            "MERGE_HEAD",
            "MERGE_MSG",
            "MERGE_MODE",
            "MERGE_AUTOSTASH",
            "MERGE_RR",
            "MERGE_RR.lock",
            "SQUASH_MSG",
            "BISECT_LOG",
            "sequencer",
            if mails == 0 { "rebase-apply" } else { "rebase-merge" },
        ] {
            if Stamp::get(&git.join(file))?.is_some() {
                return Err(Error::invalid("another operation during rebase rollback"));
            }
        }
        if receipt(dir, mails)?.as_ref() != Some(&stamps)
            || crate::worktree::registrations(ctx)?.iter().any(|wt| wt.dir != *git)
            || direct(b"ORIG_HEAD")? != Some(original)
            || direct(b"REBASE_HEAD")?.is_some()
            || direct(b"REVERT_HEAD")?.is_some()
        {
            return Err(Error::invalid("rebase rollback receipts changed"));
        }
        Ok(())
    };
    let verify_detached = |expected_labels| {
        check()?;
        super::check_checkout(store, b"HEAD", tip)?;
        if direct(b"AUTO_MERGE")? != auto
            || Stamp::get(&labels)? != expected_labels
            || direct(b"CHERRY_PICK_HEAD")? != pick
            || direct(name)? != Some(tip)
            || !complete()?
        {
            return Err(Error::invalid("rebase publication changed"));
        }
        Ok(())
    };
    let detached = || verify_detached(marker);
    detached()?;
    if plan::preview_index(ctx, objects, &snapshot.index)?.0 != tree {
        return Ok(false);
    }
    let scan = fori_work::scan(&ctx.repo, &snapshot.index, fori_work::Untracked::No)?;
    let mut dirty = false;
    let ((), mut updates) =
        crate::status::refresh_after(ctx, &snapshot, objects, &scan, None, |_, _, _, _| dirty = true, || Ok(()))?;
    if dirty {
        return Ok(false);
    }
    if !abort {
        // Git cleans the finished pick before its branch CAS refuses. Do not
        // replay a pick, move a ref back or retire the journal on this path.
        updates.discard_undo = undo;
        let lock = crate::working::LockedIndex::after_preflight(ctx, snapshot)?;
        let mut checked = lock.check(ctx, updates)?;
        if checked.tree(ctx, objects)? != tree {
            return Err(Error::invalid("index changed during rebase recovery"));
        }
        checked.publish_after(ctx, detached)?;
        let current = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if current.index.extension(b"REUC").is_some() || plan::preview_index(ctx, objects, &current.index)?.0 != tree {
            return Err(Error::invalid("index changed during rebase recovery"));
        }
        let verify = |expected_labels| {
            verify_detached(expected_labels)?;
            if !current.unchanged(&ctx.repo.layout.index_file) {
                return Err(Error::invalid("index changed during rebase recovery"));
            }
            Ok(())
        };
        state::finish_merge_checked(ctx, store, || verify(marker), || verify(None))?;
        if direct(b"AUTO_MERGE")?.is_some() || Stamp::get(&labels)?.is_some() {
            return Err(Error::invalid("incomplete rebase cleanup"));
        }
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
    let restored = || {
        check()?;
        if marker.is_none() && Stamp::get(&labels)?.is_some() || auto.is_none() && direct(b"AUTO_MERGE")?.is_some() {
            return Err(Error::invalid("merge state appeared during rebase rollback"));
        }
        super::check_checkout(store, name, original)
    };
    if let Some(stamp) = marker {
        // Check both the locked labels and the prepared AUTO_MERGE deletion.
        let verify = || {
            restored()?;
            if direct(b"AUTO_MERGE")? != auto || direct(b"CHERRY_PICK_HEAD")?.is_some() {
                return Err(Error::invalid("apply conflict changed during rollback"));
            }
            Ok(())
        };
        state::finish_merge_checked(
            ctx,
            store,
            || {
                verify()?;
                if !stamp.matches(&labels) {
                    return Err(Error::invalid("apply labels changed"));
                }
                Ok(())
            },
            verify,
        )?;
        if direct(b"AUTO_MERGE")?.is_some() || Stamp::get(&labels)?.is_some() {
            return Err(Error::invalid("apply conflict cleanup incomplete"));
        }
    } else {
        for (key, id) in [(b"CHERRY_PICK_HEAD".as_slice(), pick), (b"AUTO_MERGE", auto)] {
            if let Some(id) = id {
                restored()?;
                super::update(ctx, store, key, Expected::Direct(id), Change::Delete, b"")?;
            }
        }
    }
    state::retire_rebase_with::<H>(dir, None, restored)?;
    Ok(true)
}
