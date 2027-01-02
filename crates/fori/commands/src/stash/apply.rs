use super::{
    Context, Error, ExitStatus, HashKind, Id, RefName, RefStore, Result, STASH, Snapshot, Store, revision, validate,
};
use crate::{
    effects::index::{Action, LockedIndex, Updates},
    merge,
};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

// If the index still equals the stash base, the merge would install
// exactly the saved tree. Prove a dirty overwrite without installing any
// merge objects or touching the stash. Only status refreshes skip bits.
fn sparse_apply<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    local: &Snapshot<H>,
    base: Id<H>,
    saved: Id<H>,
    report_dirty: bool,
) -> Result<Option<ExitStatus>> {
    let store = Store(objects).materialize(ctx)?;
    if !fori_diff::merge::staged_paths(&store, base, &local.index)?.is_empty()
        || ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?
    {
        return Err(Error::unsupported("sparse stash with staged or ignored outside paths"));
    }
    let mut cleaner = crate::cleaner(&ctx.repo, &local.index)?;
    let mut data = Vec::new();
    let mut dirty = Vec::new();
    let rules = crate::sparse_checkout::Rules::open(ctx)?.ok_or_else(|| Error::invalid("missing sparse rules"))?;
    let (hfs, ntfs) = crate::checkout_index::protection(ctx)?;
    let mut reader = objects.reader();
    let mut attrs = fori_work::SnapshotAttributes::from_tree(&ctx.repo, saved, |id, buf| reader.read(id, buf))?;
    let config = &ctx.repo.policies()?.conversion;
    let mut outside = false;
    fori_diff::tree_to_tree(&store, Some(base), Some(saved), |change| {
        outside |= !rules.includes(change.path);
        fori_core::RepoPath::checked(change.path, hfs, ntfs)?;
        if change.after.is_some_and(|item| item.mode & 0o170000 == 0o100000) {
            fori_work::checkout::Smudge::select(&attrs.query(change.path, false)?, config)?;
        }
        let Some(file) = cleaner.stat_cached(change.path)? else { return Ok(()) };
        let Some(entry) = local.index.cursor().get(change.path, 0)? else {
            return Err(Error::unsupported("sparse stash with untracked obstruction"));
        };
        if entry.flags.assume_valid
            || entry.mode & 0o170000 != 0o100000
            || file.mode & 0o170000 != 0o100000
            || cleaner.would_convert(change.path)?
        {
            return Err(Error::unsupported("special sparse stash entry"));
        }
        cleaner.read(change.path, &file, &mut data)?;
        if fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? != entry.id {
            dirty.extend_from_slice(b"\t");
            dirty.extend_from_slice(change.path);
            dirty.push(b'\n');
        }
        Ok(())
    })?;
    if dirty.is_empty() {
        if outside {
            return Err(Error::unsupported("sparse stash checkout outside patterns"));
        }
        local.sparse_rules(ctx, true)?;
        merge::preflight::sparse_merge(ctx, &local.index)?;
        merge::preflight::sparse_paths(&local.index, &rules, &mut cleaner)?;
        return Ok(None);
    }
    if !report_dirty {
        return Err(Error::unsupported("dirty sparse stash checkout"));
    }
    drop(cleaner);
    drop(LockedIndex::reserve(ctx, local)?);
    // Let the normal long status preflight refuse unsupported settings
    // before emitting an overwrite diagnostic or changing the index.
    crate::status::stash_refresh(ctx)?;
    eprintln!(
        "error: Your local changes to the following files would be overwritten by merge:\n{}Please commit your changes or stash them before you merge.\nAborting",
        String::from_utf8_lossy(&dirty)
    );
    Ok(Some(ExitStatus::Fatal))
}

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    verb: &[u8],
    args: &[OsString],
) -> Result<ExitStatus> {
    let (branch, args) = if verb == b"branch" {
        let Some((branch, rest)) = args.split_first() else { return Ok(ExitStatus::Usage) };
        if branch.as_bytes().starts_with(b"-") {
            return Ok(ExitStatus::Usage);
        }
        (Some(branch), rest)
    } else {
        (None, args)
    };
    let mut index =
        branch.is_some() || matches!(verb, b"apply" | b"pop") && ctx.repo.config.boolean("stash.index", false)?;
    let (mut quiet, mut selector) = (false, None);
    let (mut base_label, mut ours_label, mut theirs_label) = (None, None, None);
    let mut options = true;
    for arg in args {
        let raw = arg.as_bytes();
        match if options { raw } else { b"" } {
            b"--" | b"--end-of-options" => options = false,
            b"-q" | b"--quiet" => quiet = true,
            b"--index" if verb != b"drop" => index = true,
            b"--no-index" if matches!(verb, b"apply" | b"pop") => index = false,
            s if verb == b"apply" && s.starts_with(b"--label-ours=") => ours_label = s.strip_prefix(b"--label-ours="),
            s if verb == b"apply" && s.starts_with(b"--label-theirs=") => {
                theirs_label = s.strip_prefix(b"--label-theirs=")
            }
            s if verb == b"apply" && s.starts_with(b"--label-base=") => base_label = s.strip_prefix(b"--label-base="),
            [b'-', b'-', option @ ..] => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                return crate::help::usage_error(b"stash");
            }
            [b'-', option, ..] => {
                eprintln!("error: unknown switch `{}'", char::from(*option));
                return crate::help::usage_error(b"stash");
            }
            _ => {
                if let Some(first) = selector.replace(raw) {
                    eprintln!(
                        "Too many revisions specified: '{}' '{}'",
                        String::from_utf8_lossy(first),
                        arg.to_string_lossy()
                    );
                    return Ok(ExitStatus::Fatal);
                }
            }
        }
    }
    let name = RefName::new(STASH)?;
    let Some(super::Selection { id, position, bare }) = super::select(ctx, store, selector, verb)? else {
        return Ok(ExitStatus::Fatal);
    };
    let selector = selector.unwrap_or(b"0");
    let remove = verb != b"apply" && position.is_some();
    let bare_recovery = (bare && verb == b"pop").then(|| super::Recovery::new("refs/stash (entry kept)", id));
    let recovery = position
        .as_ref()
        .filter(|_| verb == b"pop")
        .map(|(n, _)| super::Recovery::new(&format!("stash@{{{n}}} (entry kept)"), id));
    let objects = ctx.objects::<H>()?;
    let commit = validate(&objects, id, Some(selector))?;
    if matches!(verb, b"pop" | b"drop") && !bare && position.is_none() {
        eprintln!("error: '{}' is not a stash reference", super::selector_label(selector));
        return Ok(ExitStatus::Fatal);
    }
    if verb != b"drop" {
        let preflight = fori_core::trace::region("stash", "apply-preflight");
        let super::Validated { parent, base, staged, extra, .. } = commit;
        let extra = extra.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?;
        let mut local = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if local.index.conflicts().len() > 0 {
            crate::stage::needs_merge(ctx.out, &local.index)?;
            if branch.is_some() {
                eprintln!("error: you need to resolve your current index first");
                return Ok(ExitStatus::Failure);
            }
            eprintln!("error: could not write index");
            if verb == b"pop" {
                ctx.line(b"The stash entry is kept in case you need it again.")?;
            }
            return Ok(ExitStatus::Fatal);
        }
        if !quiet {
            ctx.repo.config.boolean("advice.statushints", true)?;
            for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG"] {
                if ctx.repo.layout.git_dir.join(name).exists() {
                    return Err(Error::unsupported("long status during operation"));
                }
            }
        }
        crate::effects::index::policy(ctx)?;
        let pairs = [(Some(base), commit.tree), (Some(base), staged)].into_iter().chain(extra.map(|id| (None, id)));
        let objects = merge::prepare_blobs(ctx, &objects, pairs)?.unwrap_or(objects);
        // For a staged-only stash, installing its worktree already installs
        // the requested index. No second merge or read-tree is needed.
        let staged_only = index && staged == commit.tree && ctx.repo.config.boolean("core.sparsecheckout", false)?;
        let recurse = ctx.repo.config.boolean("submodule.recurse", false)?;
        let sparse = branch.is_none()
            && (!index || staged_only)
            && ctx.repo.config.boolean("core.sparsecheckout", false)?
            && !recurse;
        if sparse {
            let report_dirty = verb == b"apply" && !quiet && extra.is_none();
            if let Some(status) = sparse_apply(ctx, &objects, &local, base, commit.tree, report_dirty)? {
                return Ok(status);
            }
        } else {
            // Plain stash replay merges the superproject without resetting child worktrees.
            let nonrecursive = recurse && branch.is_none() && !index;
            if nonrecursive {
                fori_diff::tree_to_tree(&Store(&objects), Some(base), Some(commit.tree), |change| {
                    if [change.before, change.after].into_iter().flatten().any(|item| item.mode == 0o160000) {
                        return Err(Error::unsupported("recursive stash gitlink change"));
                    }
                    Ok(())
                })?;
            }
            merge::preflight::checked_index(ctx, &local.index, nonrecursive)?;
        }
        let rerere = crate::rerere::enabled(ctx)?;
        let mut options = merge::settings(&ctx.repo.config)?;
        // The merge preflight checks the actual checkout delta before installing
        // it. Only a branch switch can publish earlier; --index and untracked
        // restoration have separate targets not covered by that merge.
        if !sparse && branch.is_some() {
            crate::checkout_index::preflight_tree(ctx, &objects, commit.tree)?;
        }
        if !sparse && (index || branch.is_some()) {
            crate::checkout_index::preflight_tree(ctx, &objects, staged)?;
        }
        if let Some(tree) = extra {
            crate::checkout_index::preflight_tree(ctx, &objects, tree)?;
        }
        drop(preflight);
        if let Some(branch) = branch {
            let args = [OsString::from("-b"), branch.clone(), OsString::from(parent.hex().as_str())];
            let status = crate::switch::checkout(ctx, &args)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
            local = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        }
        let ours = if sparse { base } else { crate::stage::index_tree(&objects, &local.index)? };
        let reset = if index && !staged_only && staged != base && staged != ours {
            options.labels = [b"Stash base", b"Current index", b"Stashed index changes"];
            let (result, _) = merge::integrate(ctx, &objects, merge::Input::Trees([base, ours, staged]), &options)?;
            if !result.plan.clean() {
                eprintln!("error: conflicts in index. Try without --index.");
                return Ok(ExitStatus::Failure);
            }
            merge::install(&objects, &result.plan)?;
            Some(result.root)
        } else {
            None
        };
        options.labels = [
            base_label.unwrap_or(b"Stash base"),
            ours_label.unwrap_or(if ours == base { b"Version stash was based on" } else { b"Updated upstream" }),
            theirs_label.unwrap_or(b"Stashed changes"),
        ];
        let mut outcome = ExitStatus::Success;
        if base == commit.tree {
            // merge_ort_nonrecursive short-circuits before AUTO_MERGE when
            // the stashed tree is the base (typically an untracked-only stash).
            let updates = Updates::for_image(&local);
            let mut checked = LockedIndex::after_preflight(ctx, local)?.check(ctx, updates)?;
            checked.tree(ctx, &objects)?;
            checked.publish(ctx)?;
            ctx.line(b"Already up to date.")?;
        } else {
            let merge = fori_core::trace::region("stash", "merge");
            let (result, _) =
                merge::integrate(ctx, &objects, merge::Input::Trees([base, ours, commit.tree]), &options)?;
            drop(merge);
            let mut messages = Vec::new();
            if !quiet {
                let [_, ours, theirs] = options.labels;
                merge::display(&mut messages, &result.plan, [ours, theirs], false)?;
            }
            let phase = fori_core::trace::region("stash", "checkout");
            let installed = merge::checkout::publish(ctx, &objects, ours, &result, options.labels)?;
            drop(phase);
            if installed {
                ctx.out.write_all(&messages).map_err(crate::output_error)?;
            }
            if !installed {
                outcome = ExitStatus::Fatal;
            } else if !result.plan.clean() {
                if rerere {
                    crate::rerere::record::<H>(ctx)?;
                }
                outcome = ExitStatus::Failure;
            }
        }
        // Git goes directly to restore_untracked on merge conflicts. Leave
        // stages intact and keep the stash, but still recover its third tree.
        if outcome != ExitStatus::Success {
            if index {
                eprintln!("Index was not unstashed.");
            }
        } else if let Some(tree) = reset {
            crate::read_tree::run(ctx, &["--reset".into(), tree.hex().as_str().into()])?;
        } else if !staged_only {
            unstage(ctx, &Store(&objects), ours)?;
        }
        if let Some(tree) = extra
            && !super::untracked::restore(ctx, &objects, tree)?
        {
            eprintln!("error: could not restore untracked files from stash");
            outcome = ExitStatus::Fatal;
        }
        if !quiet {
            let status = crate::status::run(ctx, &[])?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        if matches!(outcome, ExitStatus::Success | ExitStatus::Failure)
            && let Some(saved) = bare_recovery
            && let Ok(current) = super::refs::store::<H>(ctx)
            && super::store::tip(&*current).is_ok_and(|tip| tip == Some(id))
        {
            saved.done();
        }
        if outcome != ExitStatus::Success {
            if verb == b"pop" {
                ctx.line(b"The stash entry is kept in case you need it again.")?;
                // Only a fully installed conflict with the original selector needs no recovery warning.
                if outcome == ExitStatus::Failure
                    && let Some((n, _)) = position
                    && let Ok(log) = store.reflog(name)
                    && log.entries().rev().nth(n).is_some_and(|entry| entry.new == id)
                    && let Some(saved) = recovery
                {
                    saved.done();
                }
            }
            return Ok(outcome);
        }
    }
    // A bare ref can supply the replay, but reflog deletion requires @{...}.
    if bare && verb != b"apply" {
        let label = String::from_utf8_lossy(selector);
        eprintln!("error: not a reflog: {label}\nerror: {label}: Could not drop stash entry");
        return Ok(ExitStatus::Fatal);
    }
    if remove {
        let (n, cut) = position.ok_or_else(|| Error::invalid("missing stash position"))?;
        // Retrying the apply could overwrite edits or select the next stash.
        // Only repeat the drop: the cut names its row and the tip, and both
        // are checked again under the lock.
        let retry = (verb == b"pop").then(|| cut.clone());
        crate::prune::at("stash-drop");
        let dropped = store.prune_log_update(name, cut, true).or_else(|error| {
            if !error.is_ref_published()
                && matches!(error.reason(), fori_core::Reason::Io { .. })
                && let Some(retry) = retry
                && {
                    crate::prune::at("stash-retry");
                    store.prune_log_update(name, retry, true).is_ok()
                }
            {
                return Ok(());
            }
            Err(error)
        });
        if let Err(error) = dropped {
            // Compaction can fail after deletion. Another positional drop would select a different entry.
            if let Ok(log) = store.reflog(name)
                && log.entries().rev().nth(n).is_some_and(|entry| entry.new == id)
            {
                if verb == b"pop" {
                    eprintln!(
                        "hint: The stash was applied but not dropped. Check 'git status' and 'git stash list' before dropping it. Do not repeat 'git stash pop'."
                    );
                }
                return Err(error);
            }
            if let Some(saved) = recovery {
                saved.done();
            }
            eprintln!("stash@{{{n}}} ({id}) may already be dropped. Check 'git stash list' before retrying.");
            return Err(error);
        }
        if let Some(saved) = recovery {
            saved.done();
        }
        if !quiet {
            let label = super::selector_label(selector);
            ctx.line(format!("Dropped {label} ({})", id.hex().as_str()).as_bytes())?;
        }
    }
    Ok(ExitStatus::Success)
}

// Keep newly added files staged; restore old index entries (including
// deleted paths) with invalidated stat information for changed contents.
pub(crate) fn unstage<H: HashKind>(ctx: &Context<'_>, store: &Store<'_, H>, tree: Id<H>) -> Result<()> {
    let _phase = fori_core::trace::region("stash", "restore-index");
    let lock = LockedIndex::<H>::take(ctx)?;
    let index = &ctx.repo.layout.index_file;
    let original = lock.base().metadata.as_ref().map(crate::prune_packed::Stamp::from_metadata);
    let write = |lock: LockedIndex<H>| {
        let base = lock.base();
        let mut updates = Updates::for_image(base);
        let trees = store.materialize(ctx)?;
        if base.index.extension(b"sdir").is_none() && trees.can_skip_subtrees() {
            // Like do_diff_cache, skip intact cache-tree ranges, but leave
            // new entries staged and verify the index again before replacing it.
            fori_diff::staged(&trees, Some(tree), &base.index, fori_diff::Intent::Show, |change| {
                if let Some(item) = change.before {
                    updates.push(
                        change.path,
                        Action::Stage(0, item.id, item.mode, Default::default(), Default::default()),
                    );
                }
                Ok(())
            })?;
            return lock.check(ctx, updates)?.publish(ctx);
        }
        let mut cursor = base.index.cursor();
        let mut dirs = base.index.cursor();
        crate::read_tree::unpack_except(
            &trees,
            Some(tree),
            |path, item| {
                if !cursor.get(path, 0)?.is_some_and(|entry| entry.id == item.id && entry.mode == item.mode) {
                    updates.push(path, Action::Stage(0, item.id, item.mode, Default::default(), Default::default()));
                }
                Ok(())
            },
            |dir, id| {
                let Some(entry) = dirs.get(dir, 0)? else { return Ok(false) };
                if entry.id != id {
                    return Err(Error::unsupported("checkout changes collapsed directory"));
                }
                Ok(true)
            },
        )?;
        lock.check(ctx, updates)?.publish(ctx)
    };
    let result = write(lock);
    if result.as_ref().is_err_and(|e| {
        matches!(e.reason(), fori_core::Reason::Io { path, .. }
        if path == index || path == &index.with_added_extension("lock"))
    }) && let Ok(lock) = LockedIndex::<H>::take(ctx)
        && lock.base().metadata.as_ref().map(crate::prune_packed::Stamp::from_metadata) == original
    {
        return write(lock);
    }
    result
}
