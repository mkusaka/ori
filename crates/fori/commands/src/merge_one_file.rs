//! Resolve a regular-file content merge against exactly the three stages
//! the caller saw. Refuse non-clean merges before touching the worktree.
use crate::{
    Context, ExitStatus,
    effects::index::{self, Action, LockedIndex, Updates},
    merge_index::Stages,
    output_error,
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_diff::{
    Item,
    text::merge::{Merger, Settings},
};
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
    let name = path.as_bytes();
    if Stages::lookup(&base, name)? != Some(stages) {
        return Err(Error::unsupported("one-file arguments differ from index stages"));
    }
    apply(ctx, base, name, stages)
}

pub(super) fn apply<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    name: &[u8],
    stages: Stages<H>,
) -> Result<ExitStatus> {
    let [Some(ancestor), Some(ours), Some(theirs)] = stages.0 else {
        return Err(Error::unsupported("one-file addition or deletion"));
    };
    if !matches!(ours.mode, 0o100644 | 0o100755) || ours.mode != theirs.mode || ancestor.mode != ours.mode {
        return Err(Error::unsupported("one-file mode or type change"));
    }
    if base.index.extension(b"sdir").is_some() || ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::unsupported("sparse one-file merge"));
    }
    let path = RepoPath::new(name)?;
    let tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let before = tree.stat(path)?;
    if before.is_some_and(|st| st.mode & 0o170000 != 0o100000) || tree.blocker(path)?.is_some() {
        return Err(Error::invalid("unsafe merge destination"));
    }
    let store = ctx.objects::<H>()?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, data| match store.read(id, data)? {
            ObjectKind::Blob => Ok(()),
            _ => Err(Error::corrupt("expected attribute blob")),
        })?;
    if cleaner.would_convert(name)? {
        return Err(Error::unsupported("one-file conversion"));
    }
    index::preflight_racy(&base, &mut cleaner)?;
    drop(cleaner);
    let mut data = [Vec::new(), Vec::new(), Vec::new()];
    for (item, body) in [ancestor, ours, theirs].iter().zip(&mut data) {
        if store.read(&item.id, body)? != ObjectKind::Blob {
            return Err(Error::invalid("expected merge blob"));
        }
        if body.iter().take(8000).any(|&b| b == 0) {
            return Err(Error::unsupported("binary one-file merge"));
        }
    }
    let [old, left, right] = data;
    let outcome = Merger::default().merge_file(&old, &left, &right, Settings::default())?;
    if outcome.conflicts != 0 {
        return Err(Error::unsupported("one-file content conflict"));
    }
    let id = hash_object::<H>(ObjectKind::Blob, &outcome.data)?;
    let state = PathState {
        path,
        trees: Trees::One,
        index: Some(ours),
        target: Some(Item { id, mode: ours.mode }),
        disk: if before.is_some() { Disk::Modified } else { Disk::Missing },
    };
    let Decision::Ready(plan) = plan([state], Mode::Discard)? else {
        return Err(Error::invalid("one-file checkout refused"));
    };
    let mut updates = Updates::for_image(&base);
    updates.push(name, Action::Stage(0, id, ours.mode, Default::default(), Default::default()));
    let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    checked.publish_paths(ctx, || {
        if tree.stat(path)? != before {
            return Err(Error::invalid("merge destination changed"));
        }
        if store.write(ObjectKind::Blob, &outcome.data)? != id {
            return Err(Error::corrupt("unexpected merge object name"));
        }
        let mut body = Some(outcome.data);
        let stats =
            tree.execute(&plan, |_| Ok(vec![body.take().ok_or_else(|| Error::invalid("unexpected checkout batch"))?]))?;
        Ok(stats.into_iter().map(|stat| (name.to_vec(), stat)).collect())
    })?;
    ctx.out.write_all(b"Auto-merging ").map_err(output_error)?;
    ctx.line(name)?;
    Ok(ExitStatus::Success)
}
