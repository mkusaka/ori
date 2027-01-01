//! Check both names against the sparse definition even if a skipped file
//! has reappeared or its destination is not yet tracked.
mod directory;
mod outgoing;
use super::{Context, ExitStatus, HashKind, Options, Result, Snapshot, work_path, working};
use crate::sparse_checkout::Rules;
use fori_core::{Error, RepoPath};
use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
use rustix::fs::{self, AtFlags, FileType};
use std::io::Write;

pub(super) fn check<H: HashKind>(
    ctx: &Context<'_>,
    from: &[u8],
    to: &[u8],
    opts: &Options,
) -> Result<Option<ExitStatus>> {
    let Some((rules, patterns)) = Rules::snapshot(&ctx.repo)? else { return Ok(None) };
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if base.index.conflicts().next().is_some() {
        return Err(fori_core::Error::unsupported("move with unmerged sparse index"));
    }
    // A missing source can be a file or subtree hidden behind a single dir/ row.
    // Keep the original snapshot identity for the locked publication check.
    let (base, expanded) = if base.index.extension(b"sdir").is_some()
        && Worktree::open(ctx.root()?, &ctx.repo.config)?.stat(RepoPath::new(from)?)?.is_none()
    {
        let expanded = crate::sparse_checkout::expand_snapshot(ctx, base)?;
        if crate::advice(&ctx.repo.config, "advice.sparseindexexpanded")? {
            crate::sparse_checkout::expansion_advice(ctx);
        }
        expanded
    } else {
        (base, false)
    };
    let mut dest = to.to_vec();
    let root = ctx.root()?;
    let kind = |name| {
        work_path::parent(root, name).ok().and_then(|p| {
            fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW).ok().map(|s| FileType::from_raw_mode(s.st_mode))
        })
    };
    let destination = (!to.is_empty()).then(|| kind(to)).flatten();
    let directory = to.is_empty() || destination == Some(FileType::Directory) || !base.index.directory(to).is_empty();
    if directory {
        if !dest.is_empty() {
            dest.push(b'/');
        }
        dest.extend_from_slice(from.rsplit(|&b| b == b'/').next().unwrap_or_default());
    }
    let mut rejected = outside(&base, &rules, from, &dest)?;
    if rejected.is_empty() {
        return Ok(None);
    }
    if !opts.keep_going && !directory && destination.is_some() && kind(from) == Some(FileType::Directory) {
        return Err(move_error("destination already exists", from, &dest));
    }
    if expanded && !directory && !opts.keep_going && base.index.cursor().get(from, 0)?.is_none() {
        if opts.destination_dir {
            dest.push(b'/');
        }
        return Err(move_error("not under version control", from, &dest));
    }
    if opts.sparse {
        if base.index.extension(b"sdir").is_some() {
            return Err(Error::unsupported("move outside sparse index"));
        }
        if opts.verbose || opts.dry || opts.keep_going || from == dest || dest.is_empty() {
            return Err(Error::unsupported("sparse move options"));
        }
        if expanded {
            if !directory && (opts.destination_dir || base.index.cursor().get(from, 0)?.is_none()) {
                return Err(move_error("not under version control", from, &dest));
            }
            if !opts.force && base.index.cursor().get(&dest, 0)?.is_some() {
                return Err(move_error("destination exists", from, &dest));
            }
            return directory::explicit(ctx, opts, base, &rules, from, &dest, true);
        }
        return explicit(ctx, opts, base, &rules, &patterns, from, &dest);
    }
    rejected.pop();
    crate::sparse_checkout::rejected(ctx, &rejected)?;
    Ok(Some(if opts.keep_going { ExitStatus::Success } else { ExitStatus::Failure }))
}

pub(super) fn outside<H: HashKind>(base: &Snapshot<H>, rules: &Rules, from: &[u8], to: &[u8]) -> Result<Vec<u8>> {
    let mut dest = to.to_vec();
    let mut rejected = Vec::new();
    let mut consider = |path: &[u8]| {
        if !rules.includes(path) {
            rejected.extend_from_slice(path);
            rejected.push(b'\n');
        }
    };
    if base.index.cursor().get(from, 0)?.is_some() {
        consider(from);
        consider(&dest);
    } else {
        let len = dest.len();
        for pos in base.index.directory(from) {
            let slot = base.index.slot(pos).ok_or_else(|| fori_core::Error::corrupt("missing move source"))?;
            let entry = base.index.entry(slot)?;
            if entry.mode == fori_diff::DIRECTORY {
                return Err(Error::unsupported("move across a collapsed directory"));
            }
            let Some(suffix) = entry.path.strip_prefix(from).filter(|s| s.starts_with(b"/")) else { continue };
            dest.truncate(len);
            dest.extend_from_slice(suffix);
            consider(entry.path);
            consider(&dest);
        }
    }
    Ok(rejected)
}

pub(super) fn move_error(reason: &str, from: &[u8], dest: &[u8]) -> Error {
    Error::invalid(format!(
        "{reason}, source={}, destination={}",
        String::from_utf8_lossy(from),
        String::from_utf8_lossy(dest)
    ))
}

// A materialized file in pattern mode still uses the ordinary rename.
// In cone mode only one side may need a worktree operation.
fn explicit<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    base: Snapshot<H>,
    rules: &Rules,
    patterns: &[u8],
    from: &[u8],
    dest: &[u8],
) -> Result<Option<ExitStatus>> {
    let mut cursor = base.index.cursor();
    let Some(entry) = cursor.get(from, 0)? else {
        return directory::explicit(ctx, opts, base, rules, from, dest, false);
    };
    let other = cursor.get(dest, 0)?;
    if entry.mode == 0o160000
        || entry.flags.assume_valid
        || entry.flags.intent_to_add
        || other.is_some_and(|e| e.mode == 0o160000)
        || !base.index.directory(dest).is_empty()
    {
        return Err(Error::unsupported("sparse move of a special entry"));
    }
    let mut tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let source = RepoPath::new(from)?;
    let actual = tree.stat(source)?;
    let path = RepoPath::new(dest)?;
    let target = tree.stat(path)?;
    let cone = ctx.repo.config.boolean("core.sparsecheckoutcone", false)?;
    let excluded = cone && !rules.includes(dest);
    if actual.is_some() && !excluded {
        return Ok(None);
    }
    if !opts.force {
        if target.is_some() {
            return Err(move_error("destination exists", from, dest));
        }
        if excluded && other.is_some() {
            return Err(move_error("destination exists in the index", from, dest));
        }
    }
    if target.is_some_and(|f| excluded || !matches!(f.mode & 0o170000, 0o100000 | 0o120000))
        || (!cone && target.is_some())
        || (actual.is_none() && !entry.flags.skip_worktree)
    {
        return Err(Error::unsupported("sparse move obstruction"));
    }
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
    working::preflight_racy(&base, &mut cleaner)?;
    let mut dirty = false;
    if let Some(file) = actual {
        let mut data = Vec::new();
        if working::mode(&file, Some(entry.mode), working::policy(ctx)?)? != entry.mode
            || cleaner.would_convert(from)?
        {
            return Err(Error::unsupported("sparse move with conversion or mode change"));
        }
        cleaner.read(from, &file, &mut data)?;
        dirty = fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? != entry.id;
        // Dirty files move verbatim. The destination may not have a parent
        // yet; no clean or smudge filter runs there during rename.
        if dirty && (entry.flags.skip_worktree || !rules.includes(from)) {
            return Err(Error::unsupported("dirty move with skipped source"));
        }
    }
    drop(cleaner);
    let mut flags = entry.flags;
    flags.skip_worktree = (excluded || !cone) && !dirty;
    flags.fsmonitor_valid = false;
    let mut updates = working::Updates::for_image(&base);
    updates.push(from, working::Action::Remove);
    updates.push(dest, working::Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
    if dirty {
        let advice = crate::colour::Advice::new(ctx, "advice.updateSparsePath", false)?;
        let root = ctx.root()?;
        let expected = actual.ok_or_else(|| Error::invalid("missing move source"))?;
        let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        checked.publish_after(ctx, || rename_dirty(root, from, dest, expected))?;
        dirty_notice(dest, advice)?;
    } else if flags.skip_worktree {
        let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        checked.publish_after(ctx, || {
            if let Some(file) = actual {
                work_path::Siblings::default().remove(ctx.root()?, from, file, from, b"")?;
            }
            Ok(())
        })?;
    } else {
        let objects = ctx.objects::<H>()?;
        let state = PathState {
            path,
            trees: Trees::One,
            index: None,
            target: Some(fori_diff::Item { id: entry.id, mode: entry.mode }),
            disk: if target.is_some() { Disk::Modified } else { Disk::Missing },
        };
        let Decision::Ready(mut plan) = plan([state], Mode::Discard)? else {
            return Err(Error::invalid("sparse move refused"));
        };
        if let Some(file) = target {
            plan.expect_removals(vec![(path, file)])?;
        }
        let parent = |tree: &Worktree| -> Result<_> {
            if let Some(i) = dest.iter().rposition(|&b| b == b'/')
                && tree.stat(RepoPath::new(&dest[..i])?)?.is_none()
            {
                return Ok(None);
            }
            let dir = work_path::parent(ctx.root()?, dest)?;
            let st = fs::fstat(&dir.dir).map_err(|e| Error::io("stat move parent", dir.leaf, e.into()))?;
            Ok(Some((st.st_dev, st.st_ino)))
        };
        let original_parent = parent(&tree)?;
        let prepared = crate::checkout_index::prepare_paths(ctx, &objects, &base, None, &plan, true)?;
        if prepared.has_filters() || objects.header(&entry.id)?.0 != fori_core::ObjectKind::Blob {
            return Err(Error::unsupported("sparse move with filters or non-blob"));
        }
        let check_index = crate::checkout_index::index_guard(&base);
        let cleanup = prepared.cleanup_for_unpack(&base, &plan);
        let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        if target.is_some() {
            crate::restore::save_inputs(ctx, &mut tree, &plan)?;
        }
        let verify = || {
            let repo = crate::sparse_checkout::current_repo(ctx)?;
            if !repo.config.boolean("core.sparsecheckout", false)?
                || !repo.config.boolean("core.sparsecheckoutcone", false)?
                || repo.config.boolean("index.sparse", false)? != ctx.repo.config.boolean("index.sparse", false)?
            {
                return Err(Error::invalid("sparse settings changed during move"));
            }
            crate::sparse_checkout::verify_patterns(ctx, Some(patterns), "move")?;
            check_index(ctx)?;
            tree.verify_absent(&[source])
        };
        // Git keeps the skipped source stat. The written stat is only a recovery receipt.
        let mut written = Vec::new();
        let result = checked
            .publish_after(ctx, || {
                verify()?;
                if parent(&tree)? != original_parent || tree.stat(path)? != target {
                    return Err(Error::invalid("sparse move destination changed"));
                }
                written = crate::checkout_index::materialize(ctx, &objects, prepared, &tree, &plan)?;
                verify()?;
                if original_parent.is_some() && parent(&tree)? != original_parent
                    || tree.stat(path)?.is_none_or(|file| Some(&file.stat) != written.first())
                {
                    return Err(Error::invalid("sparse move output changed"));
                }
                Ok(())
            })
            .inspect_err(|_| cleanup(ctx, &tree, &written));
        crate::restore::finish_inputs(&mut tree, true, result)?;
    }
    Ok(Some(ExitStatus::Success))
}

fn rename_dirty(root: &std::path::Path, from: &[u8], dest: &[u8], expected: fori_work::FileStat) -> Result<()> {
    let src = work_path::parent(root, from)?;
    let now =
        fs::statat(&src.dir, src.leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| Error::io("stat", src.leaf, e.into()))?;
    if fori_work::FileStat::from(now) != expected {
        return Err(Error::invalid("move source changed"));
    }
    let dst = work_path::materialize_parent(root, dest)?;
    crate::effects::claim::move_new_at(&src.dir, src.leaf.as_ref(), &dst.dir, dst.leaf.as_ref())
        .map_err(|e| Error::io("rename", src.leaf, e.into()))
}

// Git advice.c:advise_on_moving_dirty_path.
fn dirty_notice(dest: &[u8], advice: Option<crate::colour::Advice>) -> Result<()> {
    let mut err = std::io::stderr().lock();
    writeln!(err, "The following paths have been moved outside the\nsparse-checkout definition but are not sparse due to local\nmodifications.").map_err(crate::output_error)?;
    err.write_all(dest).map_err(crate::output_error)?;
    writeln!(err).map_err(crate::output_error)?;
    if let Some(advice) = advice {
        advice.write(&mut err, b"To correct the sparsity of these paths, do the following:\n* Use \"git add --sparse <paths>\" to update the index\n* Use \"git sparse-checkout reapply\" to apply the sparsity rules").map_err(crate::output_error)?;
    }
    Ok(())
}
