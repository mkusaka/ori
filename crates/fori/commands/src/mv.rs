//! Move the index entry, not the worktree contents: unstaged edits must
//! remain unstaged at the new path.
mod sparse;
use crate::{Context, ExitStatus, output_error, stage::Snapshot, work_path, working};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use rustix::{
    fs::{self, AtFlags},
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
    loop {
        if args.path_typo(NAMES) {
            return Ok(ExitStatus::Usage);
        }
        let Some(arg) = args.next_with_end_of_options() else { break };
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
    opts.destination_dir = paths.last().is_some_and(|p| fori_repo::directory_operand(p.as_bytes()));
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

struct Candidate<'a> {
    from: &'a [u8],
    dest: Vec<u8>,
    src: Slot,
    dst: Slot,
}

fn moves<H: HashKind>(ctx: &mut Context<'_>, opts: &Options, sources: &[Vec<u8>], to: &[u8]) -> Result<ExitStatus> {
    if sources.iter().any(Vec::is_empty) {
        return Err(Error::invalid("bad source"));
    }
    let single = sources.len() == 1 && !opts.keep_going;
    if single && let Some(status) = sparse::check::<H>(ctx, &sources[0], to, opts)? {
        return Ok(status);
    }
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let rebuild = !single
        && base.index.extension(b"sdir").is_some()
        && base.index.cache_tree()?.is_none_or(|t| t.valid.is_none());
    let (base, collapsed) = if single { (base, false) } else { crate::sparse_checkout::expand_snapshot(ctx, base)? };
    if collapsed && crate::advice(&ctx.repo.config, "advice.sparseindexexpanded")? {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    let mut selected = candidates(ctx, opts, &base, sources, to)?;
    if selected.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if selected.len() == 1 {
        let candidate = selected.remove(0);
        if !single && let Some(status) = sparse::check::<H>(ctx, candidate.from, to, opts)? {
            return Ok(status);
        }
        let base = if collapsed {
            let original = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
            if original.index.original_bytes() != base.index.original_bytes() {
                return Err(Error::invalid("index changed during move selection"));
            }
            original
        } else {
            base
        };
        return rename(ctx, opts, base, candidate);
    }
    batch(ctx, opts, base, selected, collapsed, rebuild)
}

fn candidates<'a, H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    base: &Snapshot<H>,
    sources: &'a [Vec<u8>],
    to: &[u8],
) -> Result<Vec<Candidate<'a>>> {
    let root = ctx.root()?.to_owned();
    let mut selected = Vec::new();
    let mut targets = std::collections::HashSet::new();
    // Keep the first destination observation. Report invalid leading components
    // only after checking the source, but never skip a failed I/O operation.
    let mut direct = None;
    let mut parent = None;
    if !to.is_empty() {
        match work_path::destination(&root, to, &sources[0]) {
            Ok(path) => {
                let slot = Slot::read(&path)?;
                if let Some(dir) = slot.file.filter(|s| s.metadata.mode & 0o170000 == 0o040000) {
                    parent = Some(dir.identity);
                } else {
                    direct = Some(Ok(slot));
                }
            }
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => direct = Some(Err(e)),
            Err(e) => return Err(e),
        }
    }
    let target_dir = direct.is_none();
    if sources.len() > 1 && !target_dir {
        let slash = if opts.destination_dir { "/" } else { "" };
        return Err(Error::invalid(format!("destination '{}{slash}' is not a directory", String::from_utf8_lossy(to))));
    }
    for from in sources {
        let mut dest = to.to_vec();
        if target_dir {
            if !dest.is_empty() {
                dest.push(b'/');
            }
            dest.extend_from_slice(from.rsplit(|&c| c == b'/').next().unwrap_or_default());
        }
        let src = match work_path::parent(&root, from) {
            Ok(parent) => Some(Slot::read(&parent)?),
            Err(e) if e.is_not_found() => None,
            Err(e) => return Err(e),
        };
        let directory = src.as_ref().and_then(|s| s.file).is_some_and(|s| s.metadata.mode & 0o170000 == 0o040000);
        let trailing = opts.destination_dir && !target_dir && !directory;
        if trailing {
            dest.push(b'/');
        }
        if opts.dry {
            describe_line(ctx.out, from, &dest, b"", true)?;
        }
        let reject = |reason| if opts.keep_going { Ok(()) } else { Err(sparse::move_error(reason, from, &dest)) };
        let Some(src @ Slot { file: Some(original), .. }) = src else {
            reject("bad source")?;
            continue;
        };
        if dest.strip_prefix(from.as_slice()).is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/")) {
            reject("can not move directory into itself")?;
            continue;
        }
        let mut cursor = base.index.cursor();
        if !directory && cursor.get(from, 0)?.is_none() {
            let conflicted =
                cursor.get(from, 1)?.is_some() || cursor.get(from, 2)?.is_some() || cursor.get(from, 3)?.is_some();
            reject(if conflicted { "conflicted" } else { "not under version control" })?;
            continue;
        }
        if trailing {
            reject("destination directory does not exist")?;
            continue;
        }
        let dst = match direct.take() {
            Some(Ok(slot)) => slot,
            Some(Err(_)) if opts.keep_going => continue,
            Some(Err(e)) => return Err(e),
            None => {
                let slot = Slot::read(&work_path::destination(&root, &dest, from)?)?;
                if parent.is_some_and(|expected| expected != slot.parent) {
                    return Err(Error::invalid("move destination changed"));
                }
                slot
            }
        };
        if directory {
            if dst.file.is_some() {
                reject("destination already exists")?;
                continue;
            }
            if cursor.get(from, 0)?.is_none() && base.index.directory(from).is_empty() {
                reject("source directory is empty")?;
                continue;
            }
        } else if let Some(s) = dst.file {
            if s.identity == original.identity
                && from.eq_ignore_ascii_case(&dest)
                && ctx.repo.config.boolean("core.ignorecase", false)?
            {
                if original.metadata.nlink != 1 || s.metadata.nlink != 1 {
                    return Err(Error::unsupported("hardlinked or aliased move"));
                }
            } else if !opts.force || !matches!(s.metadata.mode & 0o170000, 0o100000 | 0o120000) {
                reject(if opts.force { "Cannot overwrite" } else { "destination exists" })?;
                continue;
            } else if s.identity == original.identity {
                return Err(Error::unsupported("hardlinked or aliased move"));
            } else if opts.verbose {
                eprintln!("warning: overwriting '{}'", String::from_utf8_lossy(&dest));
            }
        } else if sources.len() > 1 && !targets.insert(dest.clone()) {
            reject("multiple sources for the same target")?;
            continue;
        }
        selected.push(Candidate { from, dest, src, dst });
    }
    Ok(selected)
}

fn batch<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    base: Snapshot<H>,
    selected: Vec<Candidate<'_>>,
    collapsed: bool,
    rebuild: bool,
) -> Result<ExitStatus> {
    let root = ctx.root()?.to_owned();
    let mut cleaner = crate::cleaner(&ctx.repo, &base.index)?;
    let rules = crate::sparse_checkout::Rules::open(ctx)?;
    let names: std::collections::HashSet<_> = selected.iter().map(|item| item.from).collect();
    for Candidate { from, .. } in &selected {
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
        for Candidate { from, dest, .. } in &selected {
            for name in [*from, dest.as_slice()] {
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
    for Candidate { from, dest, src, dst } in &selected {
        if let Some(rules) = &rules
            && !sparse::outside(&base, rules, from, dest)?.is_empty()
        {
            return Err(Error::unsupported("batch move outside sparse checkout"));
        }
        if !names.insert(dest.to_ascii_lowercase()) || !names.insert(from.to_ascii_lowercase()) {
            return Err(Error::unsupported("overlapping batch move"));
        }
        let original = src.file.ok_or_else(|| Error::invalid("bad source"))?.metadata;
        let existing = dst.file.map(|file| file.metadata);
        let directory = original.mode & 0o170000 == 0o040000;
        let entry = base.index.cursor().get(from, 0)?;
        if directory {
            if entry.is_some_and(|e| e.mode == 0o160000) {
                links.push((from.to_vec(), dest.clone()));
            } else {
                links.extend(directory_updates(ctx, &base, from, dest, &mut edits)?);
            }
            moves.push((original, None));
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
        moves.push((original, Some((entry.stat, clean))));
    }
    if opts.dry || opts.verbose {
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
        for Candidate { from, dest, src, dst } in &selected {
            src.reopen(&root, from, "move source changed")?;
            dst.reopen(&root, dest, "move destination changed")?;
        }
        if let Some(pending) = expanded {
            pending.commit()?;
        }
        let mut stats = Vec::new();
        for (Candidate { from, dest, src, dst }, (original, refresh)) in selected.iter().zip(moves) {
            let dst = work_path::guard::move_after(
                src.reopen(&root, from, "move source changed"),
                || dst.reopen(&root, dest, "move destination changed"),
                opts.force,
                dst.file.is_some(),
                |src, dst, overwrite| move_file(&src, &dst, overwrite).map(|()| dst),
            )?;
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
        for Candidate { dest, .. } in &selected[..moved] {
            eprintln!("error: file moved to '{}'; check the index", String::from_utf8_lossy(dest));
        }
    })?;
    Ok(ExitStatus::Success)
}

fn describe_line(out: &mut dyn std::io::Write, from: &[u8], dest: &[u8], suffix: &[u8], checking: bool) -> Result<()> {
    let (start, middle, end): (&[u8], &[u8], &[u8]) =
        if checking { (b"Checking rename of '", b"' to '", b"'\n") } else { (b"Renaming ", b" to ", b"\n") };
    out.write_all(&[start, from, middle, dest, suffix, end].concat()).map_err(output_error)
}

// Top-level checks were printed in operand order, including any skipped by -k.
fn describe<H: HashKind>(
    out: &mut dyn std::io::Write,
    base: &Snapshot<H>,
    selected: &[Candidate<'_>],
    dry: bool,
) -> Result<()> {
    for checking in [true, false] {
        if checking && !dry {
            continue;
        }
        if !checking {
            for Candidate { from, dest, .. } in selected {
                describe_line(out, from, dest, b"", false)?;
            }
        }
        for Candidate { from, dest, .. } in selected {
            for pos in base.index.directory(from) {
                let path = base.index.path(base.index.slot(pos).ok_or_else(|| Error::corrupt("move source"))?)?;
                describe_line(out, path, dest, &path[from.len()..], checking)?;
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
    if !index.directory(dest).is_empty() || index.cursor().get(dest, 0)?.is_some() {
        return Err(Error::unsupported("move onto tracked directory or file"));
    }
    let mut links = Vec::new();
    let policy = working::policy(ctx)?;
    let mut path = dest.to_vec();
    let mut cleaner = crate::cleaner(&ctx.repo, index)?;
    let materialized = ctx.repo.config.boolean("core.sparsecheckout", false)?
        && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
    for pos in entries {
        let slot = index.slot(pos).ok_or_else(|| Error::corrupt("missing move source"))?;
        let entry = index.entry(slot)?;
        let actual = cleaner.stat_cached(entry.path)?;
        if entry.flags.skip_worktree
            && (!materialized || !actual.is_some_and(|f| matches!(f.mode & 0o170000, 0o100000 | 0o120000)))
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
        let actual = actual.ok_or_else(|| sparse::move_error("bad source", entry.path, &path))?;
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

fn rename<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    base: Snapshot<H>,
    candidate: Candidate<'_>,
) -> Result<ExitStatus> {
    let root = ctx.root()?.to_owned();
    let Candidate { from, ref dest, ref src, ref dst } = candidate;
    let dest = dest.as_slice();
    let stat = src.file.ok_or_else(|| sparse::move_error("bad source", from, dest))?;
    let directory = stat.metadata.mode & 0o170000 == 0o040000;
    if !directory && !matches!(stat.metadata.mode & 0o170000, 0o100000 | 0o120000) {
        return Err(Error::unsupported("move special file"));
    }
    if base.index.extension(b"sdir").is_some() {
        let rules =
            crate::sparse_checkout::Rules::open(ctx)?.ok_or_else(|| Error::unsupported("inactive sparse index"))?;
        if !sparse::outside(&base, &rules, from, dest)?.is_empty() {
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
        for name in [from, dest] {
            let moved = Path::new(OsStr::from_bytes(name));
            if conflict.starts_with(moved) || moved.starts_with(conflict) {
                return Err(Error::unsupported("move overlaps an unmerged entry"));
            }
        }
    }
    if directory {
        let rename = || {
            let src = src.reopen(&root, from, "move source changed")?;
            let dst = dst.reopen(&root, dest, "move destination changed")?;
            fori_core::check_interrupt();
            move_file(&src, &dst, false)?;
            Ok(Vec::new())
        };
        let mut updates = working::Updates::for_image(&base);
        let links = if base.index.cursor().get(from, 0)?.is_some_and(|entry| entry.mode == 0o160000) {
            vec![(from.to_vec(), dest.to_vec())]
        } else {
            directory_updates(ctx, &base, from, dest, &mut updates)?
        };
        if opts.dry || opts.verbose {
            describe(ctx.out, &base, std::slice::from_ref(&candidate), opts.dry)?;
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
    if (entry.flags.skip_worktree && !materialized) || entry.mode == 0o160000 || !base.index.directory(dest).is_empty()
    {
        return Err(Error::unsupported("move special index entry"));
    }
    if base.index.cursor().get(dest, 0)?.is_some_and(|e| (e.flags.skip_worktree && !materialized) || e.mode == 0o160000)
    {
        return Err(Error::unsupported("move onto sparse entry or submodule"));
    }
    if opts.dry || opts.verbose {
        describe_line(ctx.out, from, dest, b"", false)?;
    }
    if opts.dry {
        return Ok(ExitStatus::Success);
    }
    let mut updates = working::Updates::for_image(&base);
    let mut flags = entry.flags;
    flags.fsmonitor_valid = false;
    flags.skip_worktree = false;
    updates.push(from, working::Action::Remove);
    updates.push(dest, working::Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
    let mut cleaner = crate::cleaner(&ctx.repo, &base.index)?;
    crate::working::preflight_racy(&base, &mut cleaner)?;
    let original = stat.metadata;
    let policy = working::policy(ctx)?;
    let cached = entry.stat;
    let timestamp = base.timestamp();
    let clean = unchanged(&mut cleaner, &entry, original, dest, policy)?;
    drop(cleaner);
    let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    checked.publish_move(ctx, dest, || {
        // Force authorizes only the destination observed before taking the lock.
        work_path::guard::move_after(
            src.reopen(&root, from, "move source changed"),
            || dst.reopen(&root, dest, "move destination changed"),
            opts.force,
            dst.file.is_some(),
            |src, dst, overwrite| {
                move_file(&src, &dst, overwrite)?;
                Ok(refreshed(&dst, original, cached, clean, policy, timestamp))
            },
        )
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
    work_path::guard::publish(
        overwrite,
        || fs::renameat(&src.dir, src.leaf, &dst.dir, dst.leaf),
        || crate::effects::claim::move_new_at(&src.dir, src.leaf.as_ref(), &dst.dir, dst.leaf.as_ref()),
    )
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
    let mut data = Vec::new();
    if entry.mode == 0o120000 {
        cleaner.read(entry.path, &original, &mut data)?;
    } else if !cleaner.read_raw(entry.path, &mut data)? {
        return Err(Error::invalid("move source changed"));
    } else if cleaner.would_convert(dest)? {
        // As Git's refresh of the renamed entry: a changed size is already a
        // change, and only then does the destination's conversion decide.
        if original.stat.size != entry.stat.size {
            return Ok(false);
        }
        cleaner.convert_input(dest, &mut data)?;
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
