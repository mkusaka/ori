//! Move the index entry, not the worktree contents: unstaged edits must
//! remain unstaged at the new path.
mod sparse;
use crate::{Context, ExitStatus, add, output_error, stage::Snapshot, work_path, working};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use rustix::{
    fs::{self, AtFlags, FileType},
    io::Errno,
};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Default)]
struct Options {
    dry: bool,
    force: bool,
    verbose: bool,
    destination_dir: bool,
    keep_going: bool,
    sparse: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut paths = Vec::new();
    use crate::options::Argument::{Flag, Operand};
    let mut args = crate::options::Flags::new(args);
    while let Some(arg) = args.next() {
        match arg {
            Flag(b"f" | b"--force") => opts.force = true,
            Flag(b"--sparse") => opts.sparse = true,
            Flag(b"n" | b"--dry-run") => opts.dry = true,
            Flag(b"v" | b"--verbose") => opts.verbose = true,
            Flag(b"k") => opts.keep_going = true,
            Flag(_) => return Err(Error::unsupported("mv option")),
            Operand(path) => {
                opts.destination_dir = path.as_bytes().ends_with(b"/");
                let name = Path::new(path);
                paths.push(if name.is_absolute() {
                    let relative = crate::ls_files::within(ctx.root()?, name)?;
                    add::normalize(
                        b"",
                        if relative.as_os_str().is_empty() { b"." } else { relative.as_os_str().as_bytes() },
                    )?
                } else {
                    add::normalize(&ctx.repo.layout.prefix, path.as_bytes())?
                });
            }
        }
    }
    if paths.len() < 2 {
        return Ok(ExitStatus::Usage);
    }
    let [from, to] = paths.as_slice() else { return Err(Error::unsupported("multiple move sources")) };
    match ctx.repo.layout.format {
        Format::Sha1 => rename::<Sha1>(ctx, &opts, from, to),
        Format::Sha256 => rename::<Sha256>(ctx, &opts, from, to),
    }
}

// A directory changes names once on disk. Keep every staged blob (and
// any independent unstaged edits) rather than restaging the destination.
fn directory_updates<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    from: &[u8],
    dest: &[u8],
) -> Result<working::Updates<H>> {
    let index = &base.index;
    let entries = index.directory(from);
    if index.cursor().get(from, 0)?.is_some() {
        return Err(Error::unsupported("move tracked file replaced by directory"));
    }
    if entries.is_empty() {
        return Err(Error::invalid(format!(
            "source directory is empty, source={}, destination={}",
            String::from_utf8_lossy(from),
            String::from_utf8_lossy(dest)
        )));
    }
    if dest.strip_prefix(from).is_some_and(|part| part.starts_with(b"/")) {
        return Err(Error::invalid("can not move directory into itself"));
    }
    if !index.directory(dest).is_empty() || index.cursor().get(dest, 0)?.is_some() {
        return Err(Error::unsupported("move onto tracked directory or file"));
    }
    let mut updates = working::Updates::for_image(base);
    let mut path = dest.to_vec();
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, index)?;
    let materialized = ctx.repo.config.boolean("core.sparsecheckout", false)?
        && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
    for pos in entries {
        let slot = index.slot(pos).ok_or_else(|| Error::corrupt("missing move source"))?;
        let entry = index.entry(slot)?;
        if entry.mode == 0o160000
            || entry.flags.skip_worktree
                && (!materialized
                    || !cleaner
                        .stat_cached(entry.path)?
                        .is_some_and(|f| matches!(f.mode & 0o170000, 0o100000 | 0o120000)))
        {
            return Err(Error::unsupported("move directory with submodule or absent sparse entry"));
        }
        let suffix = entry
            .path
            .strip_prefix(from)
            .filter(|s| s.starts_with(b"/"))
            .ok_or_else(|| Error::corrupt("move source path"))?;
        path.truncate(dest.len());
        path.extend_from_slice(suffix);
        fori_core::RepoPath::new(&path)?;
        let mut flags = entry.flags;
        // Git clears skip-worktree on populated paths before renaming
        // their parent. Preserve both the staged blob and local contents.
        flags.skip_worktree = false;
        flags.fsmonitor_valid = false;
        updates.push(entry.path, working::Action::Remove);
        updates.push(&path, working::Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
    }
    working::preflight_racy(base, &mut cleaner)?;
    Ok(updates)
}

fn rename<H: HashKind>(ctx: &mut Context<'_>, opts: &Options, from: &[u8], to: &[u8]) -> Result<ExitStatus> {
    let root = ctx.root()?;
    if from.is_empty() {
        return Err(Error::invalid("bad source"));
    }
    if let Some(status) = sparse::check::<H>(ctx, from, to, opts)? {
        return Ok(status);
    }
    if opts.keep_going {
        return Err(Error::unsupported("mv -k"));
    }
    let src = work_path::parent(root, from)?;
    let stat =
        fs::statat(&src.dir, src.leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| Error::io("stat", src.leaf, e.into()))?;
    let directory = FileType::from_raw_mode(stat.st_mode) == FileType::Directory;
    if directory && (opts.dry || opts.verbose || opts.force) {
        return Err(Error::unsupported("directory move with options"));
    }
    if !directory && !matches!(FileType::from_raw_mode(stat.st_mode), FileType::RegularFile | FileType::Symlink) {
        return Err(Error::unsupported("move special file"));
    }
    let mut dest = to.to_vec();
    if to.is_empty() {
        dest.extend_from_slice(src.leaf.as_bytes());
    } else {
        let p = work_path::destination(root, to, from)?;
        if fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::Directory)
        {
            dest.push(b'/');
            dest.extend_from_slice(src.leaf.as_bytes());
        } else if opts.destination_dir && !directory {
            return Err(Error::invalid(format!(
                "destination directory does not exist, source={}, destination={}/",
                String::from_utf8_lossy(from),
                String::from_utf8_lossy(to)
            )));
        }
    }
    if from == dest {
        return Err(Error::invalid("source and destination are the same"));
    }
    let dst = work_path::destination(root, &dest, from)?;
    match fs::statat(&dst.dir, dst.leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) if s.st_dev == stat.st_dev && s.st_ino == stat.st_ino => {
            // A single directory entry can change its spelling. Two hard
            // links, in contrast, would make rename succeed without moving.
            if s.st_nlink != 1
                || stat.st_nlink != 1
                || !from.eq_ignore_ascii_case(&dest)
                || !ctx.repo.config.boolean("core.ignorecase", false)?
            {
                return Err(Error::unsupported("hardlinked or aliased move"));
            }
        }
        Ok(s)
            if opts.force
                && matches!(FileType::from_raw_mode(s.st_mode), FileType::RegularFile | FileType::Symlink) => {}
        Ok(_) => return Err(Error::invalid("destination exists")),
        Err(Errno::NOENT) => (),
        Err(e) => return Err(Error::io("stat", dst.leaf, e.into())),
    }
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if base.index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("move with sparse index"));
    }
    for slot in base.index.conflicts() {
        let path = base.index.path(slot)?;
        if path == from && !directory {
            return Err(Error::invalid("conflicted"));
        }
        // Preserve all unrelated stages; never move a conflicted subtree as stage zero.
        let conflict = Path::new(OsStr::from_bytes(path));
        for name in [from, dest.as_slice()] {
            let moved = Path::new(OsStr::from_bytes(name));
            if conflict.starts_with(moved) || moved.starts_with(conflict) {
                return Err(Error::unsupported("move overlaps an unmerged entry"));
            }
        }
    }
    if directory {
        let rename = || {
            let now = fs::statat(&src.dir, src.leaf, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| Error::io("stat", src.leaf, e.into()))?;
            if stat.st_dev != now.st_dev || stat.st_ino != now.st_ino || stat.st_mode != now.st_mode {
                return Err(Error::invalid("move source changed"));
            }
            fori_core::check_interrupt();
            crate::effects::claim::move_new_at(&src.dir, src.leaf.as_ref(), &dst.dir, dst.leaf.as_ref())
                .map_err(|e| Error::io("rename", src.leaf, e.into()))
        };
        if base.index.cursor().get(from, 0)?.is_some_and(|entry| entry.mode == 0o160000) {
            return crate::submodule::move_link(ctx, base, from, &dest, rename);
        }
        let updates = directory_updates(ctx, &base, from, &dest)?;
        let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        checked.publish_paths(ctx, || {
            rename()?;
            Ok(Vec::new())
        })?;
        return Ok(ExitStatus::Success);
    }
    let entry = base.index.cursor().get(from, 0)?.ok_or_else(|| Error::invalid("not under version control"))?;
    let materialized = opts.sparse && ctx.repo.config.boolean("core.sparsecheckout", false)?;
    if (entry.flags.skip_worktree && !materialized) || entry.mode == 0o160000 || !base.index.directory(&dest).is_empty()
    {
        return Err(Error::unsupported("move special index entry"));
    }
    if base
        .index
        .cursor()
        .get(&dest, 0)?
        .is_some_and(|e| (e.flags.skip_worktree && !materialized) || e.mode == 0o160000)
    {
        return Err(Error::unsupported("move onto sparse entry or submodule"));
    }
    if opts.dry {
        ctx.out
            .write_all(&[b"Checking rename of '".as_slice(), from, b"' to '", &dest, b"'\n"].concat())
            .map_err(output_error)?;
    }
    if opts.dry || opts.verbose {
        ctx.out.write_all(&[b"Renaming ".as_slice(), from, b" to ", &dest, b"\n"].concat()).map_err(output_error)?;
    }
    if opts.dry {
        return Ok(ExitStatus::Success);
    }
    let mut updates = working::Updates::for_image(&base);
    let mut flags = entry.flags;
    flags.fsmonitor_valid = false;
    flags.skip_worktree = false;
    updates.push(from, working::Action::Remove);
    updates.push(&dest, working::Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
    crate::working::preflight_racy(&base, &mut cleaner)?;
    let original = fori_work::FileStat::from(stat);
    let mut data = Vec::new();
    let policy = working::policy(ctx)?;
    let cached = entry.stat;
    let clean = if !entry.flags.intent_to_add
        && !entry.flags.assume_valid
        && working::mode(&original, Some(entry.mode), policy)? == entry.mode
    {
        if entry.mode & 0o170000 == 0o100000 && cleaner.would_convert(&dest)? {
            return Err(Error::unsupported("move with destination conversion"));
        }
        if entry.mode == 0o120000 {
            cleaner.read(from, &original, &mut data)?;
        } else if !cleaner.read_raw(from, &mut data)? {
            return Err(Error::invalid("move source changed"));
        }
        fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? == entry.id
    } else {
        false
    };
    drop(cleaner);
    let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    checked.publish_move(ctx, &dest, || {
        let now = fs::statat(&src.dir, src.leaf, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| Error::io("stat", src.leaf, e.into()))?;
        if fori_work::FileStat::from(now).stat != original.stat {
            return Err(Error::invalid("move source changed"));
        }
        if opts.force {
            fs::renameat(&src.dir, src.leaf, &dst.dir, dst.leaf)
        } else {
            crate::effects::claim::move_new_at(&src.dir, src.leaf.as_ref(), &dst.dir, dst.leaf.as_ref())
        }
        .map_err(|e| Error::io("rename", src.leaf, e.into()))?;
        if clean && let Ok(s) = fs::statat(&dst.dir, dst.leaf, AtFlags::SYMLINK_NOFOLLOW) {
            let actual = fori_work::FileStat::from(s);
            let mut expected = original.stat;
            expected.ctime = actual.stat.ctime;
            // refresh_cache_ent retains the old entry when ie_match_stat
            // considers it clean. In particular a same-second rename can
            // change ctime nanoseconds without triggering a stat refresh.
            if actual.mode == original.mode && actual.stat == expected && !cached.matches(&actual.stat, policy) {
                return Ok(Some(actual.stat));
            }
        }
        Ok(None)
    })?;
    Ok(ExitStatus::Success)
}
