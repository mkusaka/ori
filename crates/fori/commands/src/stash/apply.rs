use super::{
    Context, Error, ExitStatus, HashKind, Id, RefName, RefStore, Result, STASH, Snapshot, Store, clear, revision,
    validate,
};
use crate::{
    effects::index::{Action, LockedIndex, Updates},
    merge,
    restore::Leaves,
};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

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
    let (mut quiet, mut index, mut selector) = (false, branch.is_some(), None);
    for arg in args {
        match arg.as_bytes() {
            b"-q" | b"--quiet" => quiet = true,
            b"--index" if verb != b"drop" => index = true,
            s if !s.starts_with(b"-") && selector.is_none() => selector = Some(s),
            _ => return Err(Error::unsupported("stash apply option")),
        }
    }
    let selector = selector.unwrap_or(b"0");
    let name = RefName::new(STASH)?;
    let Some((id, position)) = super::select(ctx, store, selector)? else {
        if !quiet {
            eprintln!("No stash entries found.");
        }
        return Ok(ExitStatus::Failure);
    };
    let remove = verb != b"apply" && position.is_some();
    if verb != b"drop" && !quiet {
        ctx.repo.config.boolean("advice.statushints", true)?;
        for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply", "BISECT_LOG"] {
            if ctx.repo.layout.git_dir.join(name).exists() {
                return Err(Error::unsupported("long status during operation"));
            }
        }
    }
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    let commit = validate(&objects, id, &mut buf)?;
    if matches!(verb, b"pop" | b"drop") && position.is_none() {
        eprintln!("error: '{}' is not a stash reference", String::from_utf8_lossy(selector));
        return Ok(ExitStatus::Failure);
    }
    if verb != b"drop" {
        let mut parents = commit.parents();
        let (Some(parent), Some(saved)) = (parents.next(), parents.next()) else {
            return Err(Error::invalid("missing stash parents"));
        };
        let extra = parents.next().map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?;
        let mut scratch = Vec::new();
        let base = revision::tree(&objects, parent, &mut scratch)?;
        let staged = revision::tree(&objects, saved, &mut scratch)?;
        let mut local = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if local.index.conflicts().len() > 0 {
            return Ok(ExitStatus::Failure);
        }
        crate::effects::index::policy(ctx)?;
        merge::preflight::index(ctx, &local.index)?;
        let mut options = merge::settings(&ctx.repo.config)?;
        for tree in [Some(commit.tree), Some(staged), extra].into_iter().flatten() {
            crate::checkout_index::preflight_tree(ctx, &objects, tree)?;
        }
        if let Some(branch) = branch {
            let args = [OsString::from("-b"), branch.clone(), OsString::from(parent.hex().as_str())];
            let status = crate::switch::checkout(ctx, &args)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
            local = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        }
        let ours = fori_diff::trees_from_index(&Store(&objects), &local.index)?;
        let reset = if index && staged != base && staged != ours {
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
            b"Stash base",
            if ours == base { b"Version stash was based on" } else { b"Updated upstream" },
            b"Stashed changes",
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
            let (result, _) =
                merge::integrate(ctx, &objects, merge::Input::Trees([base, ours, commit.tree]), &options)?;
            let mut messages = Vec::new();
            if !quiet {
                let [_, ours, theirs] = options.labels;
                merge::display(&mut messages, &result.plan, [ours, theirs], false)?;
            }
            let installed = merge::checkout::publish(ctx, &objects, ours, &result, options.labels)?;
            if installed {
                ctx.out.write_all(&messages).map_err(crate::output_error)?;
            }
            if !installed {
                outcome = ExitStatus::Fatal;
            } else if !result.plan.clean() {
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
        } else {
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
        if outcome != ExitStatus::Success {
            if verb == b"pop" {
                ctx.line(b"The stash entry is kept in case you need it again.")?;
            }
            return Ok(outcome);
        }
    }
    if remove {
        let n = position.ok_or_else(|| Error::invalid("missing stash position"))?;
        let log = store.reflog(name)?;
        let last = log.entries().nth(1).is_none();
        if log.entries().rev().nth(n).map(|entry| entry.new) != Some(id) {
            return Err(Error::invalid("stash changed while applying"));
        }
        store.prune_log_update(name, fori_refs::LogCut::Index(n), true)?;
        if last {
            clear(ctx, store, id)?;
        }
        if !quiet {
            let label = if selector.iter().all(u8::is_ascii_digit) {
                format!("refs/stash@{{{n}}}")
            } else {
                String::from_utf8_lossy(selector).into_owned()
            };
            ctx.line(format!("Dropped {label} ({})", id.hex().as_str()).as_bytes())?;
        }
    }
    Ok(ExitStatus::Success)
}

// Keep newly added files staged; restore old index entries (including
// deleted paths) with invalidated stat information for changed contents.
pub(crate) fn unstage<H: HashKind>(ctx: &Context<'_>, store: &Store<'_, H>, tree: Id<H>) -> Result<()> {
    let saved = Leaves::read(store, Some(tree))?;
    let lock = LockedIndex::<H>::take(ctx)?;
    let base = lock.base();
    let mut updates = Updates::for_image(base);
    let mut cursor = base.index.cursor();
    let mut n = 0;
    while let Some((path, item)) = saved.get(n)? {
        n = n.saturating_add(1);
        if cursor.get(path, 0)?.is_some_and(|entry| entry.id == item.id && entry.mode == item.mode) {
            continue;
        }
        updates.push(path, Action::Stage(0, item.id, item.mode, Default::default(), Default::default()));
    }
    lock.check(ctx, updates)?.publish(ctx)
}
