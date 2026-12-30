//! Move the index entry, not the worktree contents: unstaged edits must
//! remain unstaged at the new path.
mod sparse;
use crate::{Context, ExitStatus, output_error, stage::Snapshot, work_path, working};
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
    const NAMES: &[&[u8]] = &[b"verbose", b"dry-run", b"force", b"sparse"];
    let mut args = crate::options::Flags::with_dash_operand(args);
    while let Some(arg) = args.next_with_end_of_options() {
        let (flag, positive) = match arg {
            Operand(path) => {
                paths.push(path);
                continue;
            }
            Flag(b"h" | b"--help" | b"--help-all") => return crate::help::usage(ctx.out, b"mv"),
            Flag([b'-', b'-', long @ ..]) => {
                let Some((name, positive)) = crate::options::long_option(long, NAMES)? else {
                    return crate::help::usage_error(b"mv");
                };
                if long.contains(&b'=') {
                    return crate::options::no_value(name, positive);
                }
                (name, positive)
            }
            Flag(short) => (short, true),
        };
        match flag {
            b"f" | b"force" => opts.force = positive,
            b"sparse" => opts.sparse = positive,
            b"n" | b"dry-run" => opts.dry = positive,
            b"v" | b"verbose" => opts.verbose = positive,
            b"k" => opts.keep_going = true,
            _ => {
                eprintln!("error: unknown switch `{}'", String::from_utf8_lossy(flag));
                return crate::help::usage_error(b"mv");
            }
        }
    }
    if paths.len() < 2 {
        return crate::help::usage_error(b"mv");
    }
    opts.destination_dir = paths.last().is_some_and(|p| p.as_bytes().ends_with(b"/"));
    let paths = paths.into_iter().map(|path| literal(ctx, path)).collect::<Result<Vec<_>>>()?;
    let (to, sources) = paths.split_last().ok_or_else(|| Error::invalid("missing destination"))?;
    match ctx.repo.layout.format {
        Format::Sha1 => moves::<Sha1>(ctx, &opts, sources, to),
        Format::Sha256 => moves::<Sha256>(ctx, &opts, sources, to),
    }
}

// Unlike add and rm, mv takes literal filenames, not pathspecs.
fn literal(ctx: &Context<'_>, path: &OsStr) -> Result<Vec<u8>> {
    if path.is_empty() {
        return Err(Error::invalid("empty move path"));
    }
    let path = Path::new(path);
    let name = if path.is_absolute() {
        let relative = crate::ls_files::within(ctx.root()?, path)?;
        crate::revision::prefix_path(b"", relative.as_os_str().as_bytes())?
    } else {
        crate::revision::prefix_path(&ctx.repo.layout.prefix, path.as_os_str().as_bytes())?
    };
    if !name.is_empty() {
        fori_core::RepoPath::new(&name)?;
    }
    Ok(name)
}

fn moves<H: HashKind>(ctx: &mut Context<'_>, opts: &Options, sources: &[Vec<u8>], to: &[u8]) -> Result<ExitStatus> {
    if let [from] = sources
        && !opts.keep_going
    {
        return rename::<H>(ctx, opts, from, to);
    }
    let root = ctx.root()?.to_owned();
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let rules = crate::sparse_checkout::Rules::open(ctx)?;
    let rebuild = base.index.extension(b"sdir").is_some() && base.index.cache_tree()?.is_none_or(|t| t.valid.is_none());
    let (base, collapsed) = crate::sparse_checkout::expand_snapshot(ctx, base)?;
    if collapsed && crate::advice(&ctx.repo.config, "advice.sparseindexexpanded")? {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    let mut selected = Vec::new();
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
    let target_dir = to.is_empty() || cleaner.stat(to)?.is_some_and(|s| s.mode & 0o170000 == 0o040000);
    if sources.len() > 1 && !target_dir {
        return Err(Error::invalid("destination is not a directory"));
    }
    for from in sources {
        if from.is_empty() {
            return Err(Error::invalid("bad source"));
        }
        if cleaner.stat(from)?.is_none() {
            if opts.keep_going {
                continue;
            }
            return Err(Error::invalid("bad source"));
        }
        if opts.keep_going && base.index.cursor().get(from, 0)?.is_none() && base.index.directory(from).is_empty() {
            continue;
        }
        let mut dest = to.to_vec();
        if target_dir {
            if !dest.is_empty() {
                dest.push(b'/');
            }
            dest.extend_from_slice(from.rsplit(|&c| c == b'/').next().unwrap_or_default());
        }
        if !opts.force && cleaner.stat(&dest)?.is_some() && opts.keep_going {
            continue;
        }
        selected.push((from.as_slice(), dest));
    }
    if selected.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if let [(from, _)] = selected.as_slice() {
        return rename::<H>(ctx, opts, from, to);
    }
    let names: std::collections::HashSet<_> = selected.iter().map(|(from, _)| *from).collect();
    for (from, _) in &selected {
        for (end, _) in from.iter().enumerate().filter(|(_, c)| **c == b'/') {
            let (parent, _) = from.split_at(end);
            if names.contains(parent) {
                return Err(Error::invalid(format!(
                    "cannot move both '{}' and its parent directory '{}'",
                    String::from_utf8_lossy(from),
                    String::from_utf8_lossy(parent)
                )));
            }
        }
    }
    for slot in base.index.conflicts() {
        let path = Path::new(OsStr::from_bytes(base.index.path(slot)?));
        for &(from, ref dest) in &selected {
            for name in [from, dest.as_slice()] {
                let moved = Path::new(OsStr::from_bytes(name));
                if path.starts_with(moved) || moved.starts_with(path) {
                    return Err(Error::invalid("conflicted"));
                }
            }
        }
    }
    let mut edits = working::Updates::for_image(&base);
    let mut moves = Vec::new();
    let policy = working::policy(ctx)?;
    let timestamp = base.timestamp();
    let mut names = std::collections::HashSet::new();
    let mut links = Vec::new();
    for (from, dest) in &selected {
        if let Some(rules) = &rules
            && !sparse::outside(&base, rules, from, dest)?.is_empty()
        {
            return Err(Error::unsupported("batch move outside sparse checkout"));
        }
        if !names.insert(dest.to_ascii_lowercase()) || !names.insert(from.to_ascii_lowercase()) {
            return Err(Error::unsupported("overlapping batch move"));
        }
        let src = Slot::read(&work_path::parent(&root, from)?)?;
        let dst = Slot::read(&work_path::destination(&root, dest, from)?)?;
        let original = src.file.ok_or_else(|| Error::invalid("bad source"))?.metadata;
        let existing = dst.file.map(|file| file.metadata);
        let directory = original.mode & 0o170000 == 0o040000;
        if existing.is_some() && (!opts.force || directory) {
            return Err(Error::invalid("destination exists"));
        }
        let entry = base.index.cursor().get(from, 0)?;
        if directory {
            if entry.is_some_and(|e| e.mode == 0o160000) {
                links.push((from.to_vec(), dest.clone()));
            } else {
                links.extend(directory_updates(ctx, &base, from, dest, &mut edits)?);
            }
            moves.push((src, dst, original, None));
            continue;
        }
        let entry = entry.ok_or_else(|| Error::invalid("not under version control"))?;
        if !matches!(original.mode & 0o170000, 0o100000 | 0o120000)
            || original.nlink != 1
            || entry.mode == 0o160000
            || entry.flags.skip_worktree
            || existing.is_some_and(|s| !matches!(s.mode & 0o170000, 0o100000 | 0o120000) || s.nlink != 1)
            || base.index.cursor().get(dest, 0)?.is_some_and(|e| e.flags.skip_worktree || e.mode == 0o160000)
            || !base.index.directory(dest).is_empty()
        {
            return Err(Error::unsupported("overlapping or special batch move"));
        }
        let mut flags = entry.flags;
        flags.fsmonitor_valid = false;
        edits.push(from, working::Action::Remove);
        edits.push(dest, working::Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
        let clean = unchanged(&mut cleaner, &entry, original, dest, policy)?;
        moves.push((src, dst, original, Some((entry.stat, clean))));
    }
    if opts.dry || opts.verbose {
        for ((_, dest), (_, dst, _, _)) in selected.iter().zip(&moves) {
            if opts.verbose && dst.file.is_some() {
                eprintln!("warning: overwriting '{}'", String::from_utf8_lossy(dest));
            }
        }
        describe(ctx.out, &base, &selected, opts.dry)?;
        if opts.dry {
            return Ok(ExitStatus::Success);
        }
    }
    working::preflight_racy(&base, &mut cleaner)?;
    drop(cleaner);
    if collapsed && !links.is_empty() {
        return Err(Error::unsupported("sparse submodule move"));
    }
    // Expansion repairs an invalid pre-move TREE too. Keep those objects
    // private until the replacement index is checked under the lock.
    let objects;
    let expanded = if rebuild {
        objects = ctx.objects::<H>()?;
        let plan = base.index.splice(&[], &Default::default())?.discard_tree();
        Some(crate::stage::prepare_trees(&objects, &plan)?.objects)
    } else {
        None
    };
    let mut moved = 0;
    let apply = || {
        // Catch a changed later operand before moving even the first file.
        for ((from, dest), (src, dst, _, _)) in selected.iter().zip(&moves) {
            src.reopen(&root, from, "move source changed")?;
            dst.reopen(&root, dest, "move destination changed")?;
        }
        if let Some(pending) = expanded {
            pending.commit()?;
        }
        let mut stats = Vec::new();
        for ((from, dest), (src, dst, original, refresh)) in selected.iter().zip(moves) {
            let overwrite = dst.file.is_some();
            let src = src.reopen(&root, from, "move source changed")?;
            let dst = dst.reopen(&root, dest, "move destination changed")?;
            move_file(&src, &dst, overwrite)?;
            moved += 1;
            if let Some((cached, clean)) = refresh
                && let Some(stat) = refreshed(&dst, original, cached, clean, policy, timestamp)
            {
                stats.push((dest.clone(), stat));
            }
        }
        Ok(stats)
    };
    let result = if collapsed {
        let rules = rules.ok_or_else(|| Error::unsupported("inactive sparse index"))?;
        edits.sparse_reset(ctx, base, |dir| !rules.includes(dir), apply)
    } else if links.is_empty() {
        working::LockedIndex::after_preflight(ctx, base)?.check(ctx, edits)?.publish_paths(ctx, apply)
    } else {
        crate::submodule::move_link(ctx, base, edits, &links, apply).map(|_| ())
    };
    result.inspect_err(|_| {
        for (_, dest) in &selected[..moved] {
            eprintln!("error: file moved to '{}'; check the index", String::from_utf8_lossy(dest));
        }
    })?;
    Ok(ExitStatus::Success)
}

// The top-level operands precede all their index descendants in both passes.
fn describe<H: HashKind>(
    out: &mut dyn std::io::Write,
    base: &Snapshot<H>,
    selected: &[(&[u8], Vec<u8>)],
    dry: bool,
) -> Result<()> {
    for checking in [true, false] {
        if checking && !dry {
            continue;
        }
        let mut line = |from: &[u8], dest: &[u8], suffix: &[u8]| {
            let (start, middle, end): (&[u8], &[u8], &[u8]) =
                if checking { (b"Checking rename of '", b"' to '", b"'\n") } else { (b"Renaming ", b" to ", b"\n") };
            out.write_all(&[start, from, middle, dest, suffix, end].concat()).map_err(output_error)
        };
        for (from, dest) in selected {
            line(from, dest, b"")?;
        }
        for (from, dest) in selected {
            for pos in base.index.directory(from) {
                let path = base.index.path(base.index.slot(pos).ok_or_else(|| Error::corrupt("move source"))?)?;
                line(path, dest, &path[from.len()..])?;
            }
        }
    }
    Ok(())
}

// A directory changes names once on disk. Keep every staged blob (and
// any independent unstaged edits) rather than restaging the destination.
fn directory_updates<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    from: &[u8],
    dest: &[u8],
    updates: &mut working::Updates<H>,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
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
    let mut links = Vec::new();
    let policy = working::policy(ctx)?;
    let mut path = dest.to_vec();
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, index)?;
    let materialized = ctx.repo.config.boolean("core.sparsecheckout", false)?
        && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
    for pos in entries {
        let slot = index.slot(pos).ok_or_else(|| Error::corrupt("missing move source"))?;
        let entry = index.entry(slot)?;
        if entry.flags.skip_worktree
            && (!materialized
                || !cleaner.stat_cached(entry.path)?.is_some_and(|f| matches!(f.mode & 0o170000, 0o100000 | 0o120000)))
        {
            return Err(Error::unsupported("move directory with absent sparse entry"));
        }
        let suffix = entry
            .path
            .strip_prefix(from)
            .filter(|s| s.starts_with(b"/"))
            .ok_or_else(|| Error::corrupt("move source path"))?;
        path.truncate(dest.len());
        path.extend_from_slice(suffix);
        fori_core::RepoPath::new(&path)?;
        if entry.mode == 0o160000 {
            links.push((entry.path.to_vec(), path.clone()));
            continue;
        }
        let mut flags = entry.flags;
        // Git clears skip-worktree on populated paths before renaming
        // their parent. Preserve both the staged blob and local contents.
        flags.skip_worktree = false;
        flags.fsmonitor_valid = false;
        // Renaming the parent does not change the child inode's ctime.
        let mut stat = entry.stat;
        if stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
            && let Some(actual) = cleaner.stat_cached(entry.path)?
            && stat.matches(&actual.stat, policy)
            && !unchanged(&mut cleaner, &entry, actual, entry.path, policy)?
        {
            stat.size = 0;
        }
        updates.push(entry.path, working::Action::Remove);
        updates.push(&path, working::Action::Stage(0, entry.id, entry.mode, stat, flags));
    }
    working::preflight_racy(base, &mut cleaner)?;
    Ok(links)
}

fn rename<H: HashKind>(ctx: &mut Context<'_>, opts: &Options, from: &[u8], to: &[u8]) -> Result<ExitStatus> {
    let root = ctx.root()?.to_owned();
    if from.is_empty() {
        return Err(Error::invalid("bad source"));
    }
    if let Some(status) = sparse::check::<H>(ctx, from, to, opts)? {
        return Ok(status);
    }
    let source = work_path::parent(&root, from)?;
    let src = Slot::read(&source)?;
    let stat = src.file.ok_or_else(|| sparse::move_error("bad source", from, to))?;
    let directory = stat.metadata.mode & 0o170000 == 0o040000;
    if !directory && !matches!(stat.metadata.mode & 0o170000, 0o100000 | 0o120000) {
        return Err(Error::unsupported("move special file"));
    }
    let mut dest = to.to_vec();
    if to.is_empty() {
        dest.extend_from_slice(source.leaf.as_bytes());
    } else {
        let p = work_path::destination(&root, to, from)?;
        if fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::Directory)
        {
            dest.push(b'/');
            dest.extend_from_slice(source.leaf.as_bytes());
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
    let dst = Slot::read(&work_path::destination(&root, &dest, from)?)?;
    if opts.dry && !directory {
        ctx.out
            .write_all(&[b"Checking rename of '".as_slice(), from, b"' to '", &dest, b"'\n"].concat())
            .map_err(output_error)?;
    }
    match dst.file {
        Some(s) if s.identity == stat.identity => {
            // A single directory entry can change its spelling. Two hard
            // links, in contrast, would make rename succeed without moving.
            if s.metadata.nlink != 1
                || stat.metadata.nlink != 1
                || !from.eq_ignore_ascii_case(&dest)
                || !ctx.repo.config.boolean("core.ignorecase", false)?
            {
                return Err(Error::unsupported("hardlinked or aliased move"));
            }
        }
        Some(s) if !directory && opts.force && matches!(s.metadata.mode & 0o170000, 0o100000 | 0o120000) => {
            if opts.verbose {
                eprintln!("warning: overwriting '{}'", String::from_utf8_lossy(&dest));
            }
        }
        Some(_) => return Err(sparse::move_error("destination exists", from, &dest)),
        None => (),
    }
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if base.index.extension(b"sdir").is_some() {
        let rules =
            crate::sparse_checkout::Rules::open(ctx)?.ok_or_else(|| Error::unsupported("inactive sparse index"))?;
        if !sparse::outside(&base, &rules, from, &dest)?.is_empty() {
            return Err(Error::unsupported("move outside sparse index"));
        }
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
            let src = src.reopen(&root, from, "move source changed")?;
            let dst = dst.reopen(&root, &dest, "move destination changed")?;
            fori_core::check_interrupt();
            move_file(&src, &dst, false)?;
            Ok(Vec::new())
        };
        let mut updates = working::Updates::for_image(&base);
        let links = if base.index.cursor().get(from, 0)?.is_some_and(|entry| entry.mode == 0o160000) {
            vec![(from.to_vec(), dest.clone())]
        } else {
            directory_updates(ctx, &base, from, &dest, &mut updates)?
        };
        if opts.dry || opts.verbose {
            describe(ctx.out, &base, &[(from, dest.clone())], opts.dry)?;
            if opts.dry {
                return Ok(ExitStatus::Success);
            }
        }
        if !links.is_empty() {
            return crate::submodule::move_link(ctx, base, updates, &links, rename);
        }
        let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        checked.publish_paths(ctx, rename)?;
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
    let original = stat.metadata;
    let policy = working::policy(ctx)?;
    let cached = entry.stat;
    let timestamp = base.timestamp();
    let clean = unchanged(&mut cleaner, &entry, original, &dest, policy)?;
    drop(cleaner);
    let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    checked.publish_move(ctx, &dest, || {
        // Force authorizes only the destination observed before taking the lock.
        let overwrite = opts.force && dst.file.is_some();
        let src = src.reopen(&root, from, "move source changed")?;
        let dst = dst.reopen(&root, &dest, "move destination changed")?;
        move_file(&src, &dst, overwrite)?;
        Ok(refreshed(&dst, original, cached, clean, policy, timestamp))
    })?;
    Ok(ExitStatus::Success)
}

// Index stat data truncates inode numbers and file lengths. Keep the full
// observations, not a descriptor for every operand of a batch move.
#[derive(Clone, Copy, PartialEq)]
struct Image {
    identity: (u64, u64),
    size: i64,
    metadata: fori_work::FileStat,
}

#[derive(PartialEq)]
struct Slot {
    parent: (u64, u64),
    file: Option<Image>,
}

#[allow(clippy::unnecessary_cast)]
fn identity(s: &fs::Stat) -> (u64, u64) {
    (s.st_dev as u64, s.st_ino as u64)
}

impl Slot {
    fn read(path: &work_path::Parent<'_>) -> Result<Self> {
        let parent = fs::fstat(&path.dir).map_err(|e| Error::io("stat parent", path.leaf, e.into()))?;
        let file = match fs::statat(&path.dir, path.leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => Some(Image { identity: identity(&s), size: s.st_size, metadata: s.into() }),
            Err(Errno::NOENT) => None,
            Err(e) => return Err(Error::io("stat", path.leaf, e.into())),
        };
        Ok(Self { parent: identity(&parent), file })
    }

    fn reopen<'a>(&self, root: &Path, name: &'a [u8], changed: &'static str) -> Result<work_path::Parent<'a>> {
        let path = work_path::parent(root, name)?;
        if Self::read(&path)? != *self {
            return Err(Error::invalid(changed));
        }
        Ok(path)
    }
}

fn move_file(src: &work_path::Parent<'_>, dst: &work_path::Parent<'_>, overwrite: bool) -> Result<()> {
    if overwrite {
        fs::renameat(&src.dir, src.leaf, &dst.dir, dst.leaf)
    } else {
        crate::effects::claim::move_new_at(&src.dir, src.leaf.as_ref(), &dst.dir, dst.leaf.as_ref())
    }
    .map_err(|e| Error::io("rename", src.leaf, e.into()))
}

fn unchanged<H: HashKind>(
    cleaner: &mut fori_work::Cleaner<'_, H>,
    entry: &fori_index::Entry<'_, H>,
    original: fori_work::FileStat,
    dest: &[u8],
    policy: fori_index::StatOptions,
) -> Result<bool> {
    if entry.flags.intent_to_add
        || entry.flags.assume_valid
        || working::mode(&original, Some(entry.mode), policy)? != entry.mode
    {
        return Ok(false);
    }
    if entry.mode & 0o170000 == 0o100000 && cleaner.would_convert(dest)? {
        return Err(Error::unsupported("move with destination conversion"));
    }
    let mut data = Vec::new();
    if entry.mode == 0o120000 {
        cleaner.read(entry.path, &original, &mut data)?;
    } else if !cleaner.read_raw(entry.path, &mut data)? {
        return Err(Error::invalid("move source changed"));
    }
    Ok(fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? == entry.id)
}

fn refreshed(
    dst: &work_path::Parent<'_>,
    original: fori_work::FileStat,
    mut cached: fori_index::StatData,
    clean: bool,
    policy: fori_index::StatOptions,
    timestamp: fori_index::Timestamp,
) -> Option<fori_index::StatData> {
    let actual = fori_work::FileStat::from(fs::statat(&dst.dir, dst.leaf, AtFlags::SYMLINK_NOFOLLOW).ok()?);
    let mut expected = original.stat;
    expected.ctime = actual.stat.ctime;
    if actual.mode != original.mode || actual.stat != expected {
        return None;
    }
    // Refresh only a verified clean rename. A racily clean dirty path must
    // still force a content check after this index acquires a new timestamp.
    if cached.matches(&actual.stat, policy) {
        if !clean && cached.is_racy(actual.mode, timestamp, policy.nanoseconds) {
            cached.size = 0;
            return Some(cached);
        }
        return None;
    }
    clean.then_some(actual.stat)
}
