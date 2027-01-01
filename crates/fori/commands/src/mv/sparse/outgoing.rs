//! Moving a populated directory outside the cone is not a directory
//! rename. Only dirty leaves are carried to the destination on disk.
use super::{
    AtFlags, Context, Error, ExitStatus, HashKind, Options, RepoPath, Result, Rules, Snapshot, Worktree, dirty_notice,
    fs, work_path, working,
};
use fori_work::FileStat;
use std::ops::Range;

struct Leaf {
    from: Range<usize>,
    dest: Range<usize>,
    file: FileStat,
    dirty: bool,
}

pub(super) fn move_out<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    base: Snapshot<H>,
    rules: &Rules,
    from: &[u8],
    dest: &[u8],
    tree: &Worktree,
) -> Result<Option<ExitStatus>> {
    let root = ctx.root()?;
    let index = &base.index;
    if tree.stat(RepoPath::new(dest)?)?.is_some() || index.cursor().get(dest, 0)?.is_some() {
        return Err(Error::unsupported("populated sparse directory destination"));
    }
    let objects = ctx.objects::<H>()?;
    let mut reader = objects.reader();
    let policy = working::policy(ctx)?;
    let advice = crate::colour::Advice::new(ctx, "advice.updateSparsePath", false)?;
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, index)?;
    let mut updates = working::Updates::for_image(&base);
    let mut names = Vec::new();
    let mut leaves = Vec::new();
    let mut data = Vec::new();
    let mut dirty_names = Vec::new();
    for pos in index.directory(from) {
        let entry = index.entry(index.slot(pos).ok_or_else(|| Error::corrupt("missing move source"))?)?;
        let suffix = entry
            .path
            .strip_prefix(from)
            .filter(|s| s.starts_with(b"/"))
            .ok_or_else(|| Error::corrupt("move source path"))?;
        let start = names.len();
        names.extend_from_slice(entry.path);
        let mid = names.len();
        names.extend_from_slice(dest);
        names.extend_from_slice(suffix);
        let path = names.get(mid..).ok_or_else(|| Error::corrupt("move destination"))?;
        RepoPath::new(path)?;
        if !rules.includes(entry.path)
            || rules.includes(path)
            || entry.flags.skip_worktree
            || entry.flags.assume_valid
            || entry.flags.intent_to_add
            || entry.mode & 0o170000 != 0o100000
            || !index.directory(path).is_empty()
        {
            return Err(Error::unsupported("mixed or special outgoing directory"));
        }
        if let Some(other) = index.cursor().get(path, 0)? {
            if !opts.force {
                return Err(Error::invalid(format!(
                    "destination exists in the index, source={}, destination={}",
                    String::from_utf8_lossy(entry.path),
                    String::from_utf8_lossy(path)
                )));
            }
            if !other.flags.skip_worktree
                || other.flags.assume_valid
                || other.flags.intent_to_add
                || other.mode == 0o160000
            {
                return Err(Error::unsupported("overwrite special sparse entry"));
            }
        } else {
            index.check_sparse_addition(path)?;
        }
        let file =
            cleaner.stat_cached(entry.path)?.ok_or_else(|| Error::unsupported("missing outgoing directory entry"))?;
        if working::mode(&file, Some(entry.mode), policy)? != entry.mode || cleaner.would_convert(entry.path)? {
            return Err(Error::unsupported("sparse move with conversion or mode change"));
        }
        cleaner.read(entry.path, &file, &mut data)?;
        let dirty = fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? != entry.id;
        if dirty {
            if !dirty_names.is_empty() {
                dirty_names.push(b'\n');
            }
            dirty_names.extend_from_slice(path);
        } else if reader.stored_header(&entry.id)?.0 != fori_core::ObjectKind::Blob {
            return Err(Error::corrupt("missing outgoing directory blob"));
        }
        let flags = fori_index::Flags { skip_worktree: !dirty, fsmonitor_valid: false, ..entry.flags };
        updates.push(entry.path, working::Action::Remove);
        updates.push(path, working::Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
        leaves.push(Leaf { from: start..mid, dest: mid..names.len(), file, dirty });
    }
    // Never recursively delete an untracked file. Collect only directories
    // to prune with rmdir after the verified leaves have moved.
    let mut dirs = Vec::new();
    if !tree.inspect_removals(RepoPath::new(from)?, |child, directory| {
        if directory {
            if RepoPath::new(child).is_err() {
                return false;
            }
            dirs.push(child.to_vec());
            true
        } else {
            leaves.binary_search_by(|leaf| names.get(leaf.from.clone()).cmp(&Some(child))).is_ok()
        }
    })? {
        return Err(Error::unsupported("untracked file or nested repository in outgoing sparse directory"));
    }
    dirs.push(from.to_vec());
    working::preflight_racy(&base, &mut cleaner)?;
    drop(cleaner);
    let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    let name = |r: &Range<usize>| names.get(r.clone()).ok_or_else(|| Error::corrupt("move path"));
    checked.publish_after(ctx, || {
        if tree.stat(RepoPath::new(dest)?)?.is_some() {
            return Err(Error::invalid("move destination changed"));
        }
        for leaf in &leaves {
            if tree.stat(RepoPath::new(name(&leaf.from)?)?)? != Some(leaf.file) {
                return Err(Error::invalid("move source changed"));
            }
        }
        for leaf in leaves {
            let src = name(&leaf.from)?;
            if leaf.dirty {
                super::rename_dirty(root, src, name(&leaf.dest)?, leaf.file)?;
            } else {
                work_path::Siblings::default().remove(root, src, leaf.file, src, b"")?;
            }
        }
        for dir in &dirs {
            let parent = work_path::parent(root, dir)?;
            match fs::unlinkat(&parent.dir, parent.leaf, AtFlags::REMOVEDIR) {
                Ok(()) | Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTEMPTY) => (),
                Err(e) => return Err(Error::io("rmdir", parent.leaf, e.into())),
            }
        }
        Ok(())
    })?;
    if !dirty_names.is_empty() {
        dirty_notice(&dirty_names, advice)?;
    }
    Ok(Some(ExitStatus::Success))
}
