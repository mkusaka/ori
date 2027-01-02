//! The seven arguments describe a proposed merge, not necessarily the
//! index. Only a content merge needs an actual stage-two checkout.
mod content;
use crate::{
    Context, ExitStatus,
    effects::index::{self, Action, LockedIndex, Updates},
    merge_index::Stages,
    output_error,
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_diff::Item;
use fori_work::checkout::{Decision, Disk, Mode, PathState, Trees, Worktree, plan};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => direct::<Sha1>(ctx, args),
        Format::Sha256 => direct::<Sha256>(ctx, args),
    }
}
fn direct<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let [_, _, _, path, _, _, _] = args else { return Ok(ExitStatus::Usage) };
    let (ids, rest) = args.split_at(3);
    let stages = Stages::<H>::parse(ids, rest.get(1..).unwrap_or_default())?;
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    apply(ctx, base, path.as_bytes(), stages)
}

/// The cases git-merge-one-file rejects without looking at the worktree.
pub(super) fn refused<H: HashKind>(name: &[u8], [old, left, right]: [Option<Item<H>>; 3]) -> Option<String> {
    let label = String::from_utf8_lossy(name);
    match (old, left, right) {
        (Some(ancestor), ours, theirs) if ours.is_none() || theirs.is_none() => {
            let other = ours.or(theirs);
            if other.is_some_and(|v| v.id != ancestor.id) {
                let show = |v: Option<Item<H>>| v.map(|x| x.id.to_string()).unwrap_or_default();
                let (a, b, c) = (ancestor.id, show(ours), show(theirs));
                return Some(format!("ERROR: {label}: Not handling case {a} -> {b} -> {c}\n"));
            }
            other.is_none_or(|v| v.mode != ancestor.mode).then(|| {
                format!("ERROR: File {label} deleted on one branch but had its\nERROR: permissions changed on the other.\n")
            })
        }
        (None, Some(ours), Some(theirs)) if ours.id == theirs.id => (ours.mode != theirs.mode).then(|| {
            format!(
                "ERROR: File {label} added identically in both branches,\nERROR: but permissions conflict {:o}->{:o}.\n",
                ours.mode, theirs.mode
            )
        }),
        (_, Some(ours), Some(theirs)) => {
            [(0o120000, "symbolic link changes"), (0o160000, "conflicting submodule changes")]
                .into_iter()
                .find(|&(mode, _)| ours.mode == mode || theirs.mode == mode)
                .map(|(_, reason)| format!("ERROR: {label}: Not merging {reason}.\n"))
        }
        _ => None,
    }
}

/// What update-index says when stage zero holds a file or directory in the way.
pub(super) fn collision(label: &str) -> String {
    format!(
        "error: '{label}' appears as both a file and as a directory\nerror: {label}: cannot add to the index - missing --add option?\nfatal: git update-index: --cacheinfo cannot add {label}\n"
    )
}

fn collides<H: HashKind>(index: &fori_index::Image<H>, name: &[u8]) -> Result<bool> {
    let mut cursor = index.cursor();
    for end in memchr::memchr_iter(b'/', name) {
        let (parent, _) = name.split_at(end);
        if cursor.get(parent, 0)?.is_some() {
            return Ok(true);
        }
    }
    for at in index.directory(name) {
        let Some(slot) = index.slot(at) else { break };
        if index.entry(slot)?.stage == 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) use content::{failure, style};

fn announce(ctx: &mut Context<'_>, prefix: &[u8], name: &[u8]) -> Result<()> {
    ctx.out.write_all(prefix).map_err(output_error)?;
    ctx.line(name)
}

pub(super) fn apply<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    name: &[u8],
    stages: Stages<H>,
) -> Result<ExitStatus> {
    let path = RepoPath::checked(name, true, true)?;
    let tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    if base.index.extension(b"sdir").is_some() || ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::unsupported("sparse one-file merge"));
    }
    let [old, left, right] = stages.0;
    let label = String::from_utf8_lossy(name);
    // An ours-only addition is cacheinfo, even for an absent or unrelated
    // index entry. In particular the working file must not be consulted.
    if let Some(error) = refused(name, stages.0) {
        eprint!("{error}");
        return Ok(ExitStatus::Failure);
    }
    if let [None, Some(ours), None] = stages.0 {
        if collides(&base.index, name)? {
            eprint!("{}", collision(&label));
            return Ok(ExitStatus::Failure);
        }
        if !matches!(ours.mode, 0o100644 | 0o100755 | 0o120000 | 0o160000) {
            return Err(Error::unsupported("one-file cacheinfo mode"));
        }
        let mut updates = Updates::for_image(&base);
        updates.push(name, Action::Stage(0, ours.id, ours.mode, Default::default(), Default::default()));
        LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish(ctx)?;
        return Ok(ExitStatus::Success);
    }
    if let [None, None, Some(_)] = stages.0
        && collides(&base.index, name)?
    {
        announce(ctx, b"Adding ", name)?;
        eprint!("{}", collision(&label));
        return Ok(ExitStatus::Failure);
    }
    if tree.blocker(path)?.is_some() {
        return Err(Error::invalid("unsafe merge destination"));
    }
    let before = tree.stat(path)?;
    if before.is_some_and(|st| st.mode & 0o170000 != 0o100000) {
        return Err(Error::unsupported("non-regular one-file destination"));
    }
    let store = ctx.objects::<H>()?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, data| match store.read(id, data)? {
            ObjectKind::Blob => Ok(()),
            _ => Err(Error::corrupt("expected attribute blob")),
        })?;
    if cleaner.would_convert_observed(name)? {
        return Err(Error::unsupported("one-file conversion"));
    }
    index::preflight_racy(&base, &mut cleaner)?;
    let mut updates = Updates::for_image(&base);
    let mut message = b"Adding ".as_slice();
    let mut index_edit = true;
    let mut body = Vec::new();
    let target = match (old, left, right) {
        (Some(_), ours, theirs) if ours.is_none() || theirs.is_none() => {
            let mut cursor = base.index.cursor();
            let prior = cursor.get(name, 0)?;
            index_edit = prior.is_some()
                || cursor.get(name, 1)?.is_some()
                || cursor.get(name, 2)?.is_some()
                || cursor.get(name, 3)?.is_some();
            if ours.is_none() {
                // update-index --remove still stages an existing tracked file.
                if let Some(actual) = before {
                    if !index_edit {
                        eprintln!("error: {label}: cannot add to the index - missing --add option?");
                        return Err(Error::invalid(format!("Unable to process path {label}")));
                    }
                    if cleaner.read_raw_stat(name, &mut body)? != Some(actual) {
                        return Err(Error::invalid("merge destination changed"));
                    }
                    let mode = index::mode(&actual, prior.map(|e| e.mode), index::policy(ctx)?)?;
                    let id = hash_object::<H>(ObjectKind::Blob, &body)?;
                    updates.push(name, Action::Stage(0, id, mode, actual.stat, Default::default()));
                } else if index_edit {
                    updates.push(name, Action::Remove);
                } else {
                    return Ok(ExitStatus::Success);
                }
                drop(cleaner);
                let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
                checked.publish_paths(ctx, || {
                    if tree.stat(path)? != before {
                        return Err(Error::invalid("merge destination changed"));
                    }
                    if before.is_some() {
                        store.write(ObjectKind::Blob, &body)?;
                    }
                    Ok(Vec::new())
                })?;
                return Ok(ExitStatus::Success);
            }
            message = b"Removing ";
            None
        }
        (None, ours, Some(theirs)) if ours.is_none_or(|v| v.id == theirs.id) => {
            if ours.is_none()
                && let Some(actual) = before
            {
                // A failed index publication can leave the exact stage-three addition on disk.
                let mut cursor = base.index.cursor();
                if cursor.get(name, 1)?.is_none()
                    && cursor.get(name, 2)?.is_none()
                    && cursor.get(name, 3)?.is_some_and(|e| e.id == theirs.id && e.mode == theirs.mode)
                    && matches!(theirs.mode, 0o100644 | 0o100755)
                    && actual.mode & 0o170100 == theirs.mode & 0o170100
                    && cleaner.read_raw_stat(name, &mut body)? == Some(actual)
                    && hash_object::<H>(ObjectKind::Blob, &body)? == theirs.id
                {
                    drop(cleaner);
                    updates.push(name, Action::Stage(0, theirs.id, theirs.mode, actual.stat, Default::default()));
                    LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish_after(ctx, || {
                        if tree.stat(path)? != before {
                            return Err(Error::invalid("merge destination changed"));
                        }
                        Ok(())
                    })?;
                    announce(ctx, message, name)?;
                    return Ok(ExitStatus::Success);
                }
                announce(ctx, message, name)?;
                eprintln!("ERROR: untracked {label} is overwritten by the merge.");
                return Ok(ExitStatus::Failure);
            }
            if !matches!(theirs.mode, 0o100644 | 0o100755) {
                return Err(Error::unsupported("one-file addition type"));
            }
            if store.read(&theirs.id, &mut body)? != ObjectKind::Blob {
                return Err(Error::invalid("expected merge blob"));
            }
            Some(theirs)
        }
        (ancestor, Some(ours), Some(theirs)) => {
            drop(cleaner);
            return content::merge(ctx, base, name, ancestor, ours, theirs);
        }
        _ => return Err(Error::invalid("missing merge stages")),
    };
    drop(cleaner);
    match target {
        Some(item) => updates.push(name, Action::Stage(0, item.id, item.mode, Default::default(), Default::default())),
        None => updates.push(name, Action::Remove),
    }
    let state = PathState {
        path,
        trees: Trees::One,
        index: left,
        target,
        disk: if before.is_some() { Disk::Modified } else { Disk::Missing },
    };
    let Decision::Ready(plan) = plan([state], Mode::Discard)? else {
        return Err(Error::invalid("one-file checkout refused"));
    };
    let edit = || {
        if tree.stat(path)? != before {
            return Err(Error::invalid("merge destination changed"));
        }
        let mut body = Some(body);
        let stats =
            tree.execute(&plan, |_| Ok(vec![body.take().ok_or_else(|| Error::invalid("unexpected checkout batch"))?]))?;
        Ok(stats.into_iter().map(|stat| (name.to_vec(), stat)).collect())
    };
    if index_edit {
        LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish_paths(ctx, edit)?;
    } else {
        // update-index --remove leaves a missing index absent, even if the
        // deletion removed an unrelated file from the worktree.
        let _held = LockedIndex::reserve(ctx, &base)?;
        edit()?;
    }
    announce(ctx, message, name)?;
    Ok(ExitStatus::Success)
}
