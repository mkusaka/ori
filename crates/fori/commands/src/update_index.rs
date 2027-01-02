//! The parser separates object-free index edits from worktree reads. All
//! paths and index extensions are checked before the first reservation.
mod input;
use crate::{
    Context, ExitStatus, add,
    stage::Snapshot,
    working::{Action, LockedIndex, Updates},
};
use fori_core::{Error, Format, HashKind, Id, RepoPath, Result, Sha1, Sha256};
pub(super) use input::decode;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, Default, PartialEq)]
enum Operation {
    #[default]
    Work,
    Info,
    Cache,
    Remove,
    Assume(bool),
    Skip(bool),
    Monitor(bool),
    Unresolve,
    Refresh(bool),
    Again,
}
#[derive(Clone, Copy)]
enum Edit<'a> {
    Path(Operation, &'a [u8], Option<bool>),
    Cache((&'a [u8], &'a [u8], &'a [u8]), bool, bool),
}

#[derive(Clone, Default)]
struct Options<'a> {
    op: Operation,
    add: bool,
    info_only: bool,
    chmod: Option<bool>,
    remove: bool,
    replace: bool,
    quiet: bool,
    verbose: bool,
    ignore_missing: bool,
    ignore_submodules: bool,
    ignore_skipped: bool,
    unmerged: bool,
    stdin: bool,
    nul: bool,
    clear: bool,
    show_version: bool,
    split: Option<bool>,
    version: Option<u32>,
    force: bool,
    cache_enabled: Option<bool>,
    monitor_enabled: Option<bool>,
    paths: Vec<&'a [u8]>,
    cache: Vec<(&'a [u8], &'a [u8], &'a [u8])>,
}
impl<'a> Options<'a> {
    fn path(&mut self, path: &'a [u8], edits: &mut Vec<Edit<'a>>, work: &mut Option<[bool; 4]>) -> Result<()> {
        if self.op == Operation::Work {
            let flags = [self.add, self.remove, self.replace, self.info_only];
            if *work.get_or_insert(flags) != flags {
                return Err(Error::unsupported("mixed update-index worktree options"));
            }
        }
        self.paths.push(path);
        edits.push(Edit::Path(self.op, path, self.chmod));
        Ok(())
    }

    fn set(&mut self, op: Operation) -> Result<()> {
        if self.op != Operation::Work && self.op != op || !self.paths.is_empty() {
            return Err(Error::unsupported("mixed update-index operations"));
        }
        self.op = op;
        Ok(())
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut edits = Vec::new();
    let mut marks = [None; 3];
    let mut force_remove = false;
    let mut work = None;
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                for path in args {
                    opts.path(path, &mut edits, &mut work)?;
                }
                break;
            }
            b"--add" => opts.add = true,
            b"--info-only" => opts.info_only = true,
            value if value == b"--chmod" || value.starts_with(b"--chmod=") => {
                opts.chmod = Some(match value.strip_prefix(b"--chmod=").or_else(|| args.next()) {
                    Some(b"+x") => true,
                    Some(b"-x") => false,
                    _ => return Ok(ExitStatus::Usage),
                });
            }
            b"--verbose" | b"--no-verbose" if edits.is_empty() => opts.verbose = arg == b"--verbose",
            b"--verbose" | b"--no-verbose" => return Err(Error::unsupported("per-path update-index verbosity")),
            b"--remove" => opts.remove = true,
            b"--replace" => opts.replace = true,
            // Upstream runs the refresh callback immediately. Flags later
            // on the command line cannot change its diagnostics or status.
            b"-q" | b"--quiet" | b"--ignore-missing" | b"--unmerged" | b"--ignore-submodules"
                if matches!(opts.op, Operation::Refresh(_)) => {}
            b"-q" | b"--quiet" => opts.quiet = true,
            b"--ignore-missing" => opts.ignore_missing = true,
            b"--ignore-submodules" => opts.ignore_submodules = true,
            b"--ignore-skip-worktree-entries" | b"--no-ignore-skip-worktree-entries" => {
                opts.ignore_skipped = arg == b"--ignore-skip-worktree-entries"
            }
            b"--unmerged" => opts.unmerged = true,
            b"-z" => opts.nul = true,
            b"--force-remove"
            | b"--assume-unchanged"
            | b"--no-assume-unchanged"
            | b"--skip-worktree"
            | b"--no-skip-worktree"
            | b"--fsmonitor-valid"
            | b"--no-fsmonitor-valid" => {
                if !matches!(
                    opts.op,
                    Operation::Work
                        | Operation::Assume(_)
                        | Operation::Skip(_)
                        | Operation::Monitor(_)
                        | Operation::Remove
                ) {
                    return Err(Error::unsupported("mixed update-index operations"));
                }
                match arg {
                    b"--force-remove" => force_remove = true,
                    b"--assume-unchanged" | b"--no-assume-unchanged" => {
                        marks[0] = Some(Operation::Assume(arg == b"--assume-unchanged"))
                    }
                    b"--skip-worktree" | b"--no-skip-worktree" => {
                        marks[1] = Some(Operation::Skip(arg == b"--skip-worktree"))
                    }
                    _ => marks[2] = Some(Operation::Monitor(arg == b"--fsmonitor-valid")),
                }
                opts.op = marks.into_iter().flatten().next().unwrap_or(if force_remove {
                    Operation::Remove
                } else {
                    Operation::Work
                });
            }
            b"--unresolve" => opts.set(Operation::Unresolve)?,
            b"--clear-resolve-undo" => opts.clear = true,
            b"--force-write-index" => opts.force = true,
            b"--split-index" | b"--no-split-index" => opts.split = Some(arg == b"--split-index"),
            b"--show-index-version" => {
                opts.show_version = true;
                opts.version = None;
            }
            value if value == b"--index-version" || value.starts_with(b"--index-version=") => {
                let Some(number) = value.strip_prefix(b"--index-version=").or_else(|| args.next()) else {
                    return Ok(ExitStatus::Usage);
                };
                opts.version = Some(match number {
                    b"2" => 2,
                    b"3" => 3,
                    b"4" => 4,
                    _ => {
                        return Err(Error::invalid(format!(
                            "index-version {} not in range: 2..4",
                            String::from_utf8_lossy(number)
                        )));
                    }
                });
                opts.show_version = false;
            }
            b"--fsmonitor" | b"--no-fsmonitor" => opts.monitor_enabled = Some(arg == b"--fsmonitor"),
            b"--untracked-cache" | b"--force-untracked-cache" => opts.cache_enabled = Some(true),
            b"--no-untracked-cache" => opts.cache_enabled = Some(false),
            b"--refresh" | b"--really-refresh" => opts.set(Operation::Refresh(arg == b"--really-refresh"))?,
            b"--again" | b"-g" => {
                // Like Git's reupdate callback, consume the remaining words as paths.
                opts.set(Operation::Again)?;
                opts.paths.extend(args);
                break;
            }
            b"--stdin" | b"--index-info" => {
                if args.len() != 0 || !opts.paths.is_empty() {
                    return Ok(ExitStatus::Usage);
                }
                if arg == b"--index-info" {
                    opts.set(Operation::Info)?;
                }
                opts.stdin = true;
            }
            b"--cacheinfo" => {
                if !matches!(
                    opts.op,
                    Operation::Work
                        | Operation::Assume(_)
                        | Operation::Skip(_)
                        | Operation::Monitor(_)
                        | Operation::Remove
                ) {
                    return Err(Error::unsupported("mixed update-index operations"));
                }
                let Some(first) = args.next() else { return Ok(ExitStatus::Usage) };
                let mut parts = first.splitn(3, |&b| b == b',');
                let mode = parts.next().unwrap_or_default();
                let pair =
                    if first.contains(&b',') { (parts.next(), parts.next()) } else { (args.next(), args.next()) };
                let (Some(id), Some(name)) = pair else { return Ok(ExitStatus::Usage) };
                let row = (mode, id, name);
                opts.cache.push(row);
                edits.push(Edit::Cache(row, opts.add, opts.replace));
            }
            word if word.starts_with(b"-") => return crate::help::usage_error(b"update-index"),
            path => opts.path(path, &mut edits, &mut work)?,
        }
    }
    if let Some(flags) = work {
        [opts.add, opts.remove, opts.replace, opts.info_only] = flags;
    }
    if opts.cache.len() == 1 && opts.paths.is_empty() && !opts.stdin && opts.op == Operation::Work {
        opts.op = Operation::Cache;
    }
    let ordered = edits.iter().any(|e| match e {
        Edit::Path(op, _, chmod) => *op != opts.op || *chmod != opts.chmod || opts.verbose && *op == Operation::Work,
        Edit::Cache(_, add, replace) => opts.op != Operation::Cache || (*add, *replace) != (opts.add, opts.replace),
    });
    if ordered
        && (opts.stdin
            || opts.clear
            || opts.split.is_some()
            || opts.show_version
            || opts.version.is_some()
            || opts.cache_enabled.is_some()
            || opts.monitor_enabled.is_some())
    {
        return Err(Error::unsupported("mixed update-index operations"));
    }
    let edits = if ordered { &edits[..] } else { &[] };
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, &opts, edits),
        Format::Sha256 => apply::<Sha256>(ctx, &opts, edits),
    }
}

fn args_for_version_only(opts: &Options<'_>) -> bool {
    opts.op == Operation::Work
        && opts.paths.is_empty()
        && !opts.stdin
        && !opts.clear
        && !opts.force
        && opts.cache_enabled.is_none()
        && opts.monitor_enabled.is_none()
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: &Options<'_>, ordered: &[Edit<'_>]) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    if opts.monitor_enabled == Some(true) && layout.worktree.is_none() {
        return Err(Error::invalid(format!(
            "bare repository '{}' is incompatible with fsmonitor",
            layout.git_dir.display()
        )));
    }
    let mut base = if layout.index_file.parent() == Some(layout.git_dir.as_path()) {
        Snapshot::<H>::read(&layout.index_file)?
    } else {
        let alternate = crate::ls_files::snapshot::<H>(&ctx.repo)?;
        if let Some(shared) = alternate.index.shared_base() {
            shared.verify_checksum()?;
            if shared.checksum().is_null()
                || alternate.index.extension(b"FSMN").is_some()
                || alternate.index.extension(b"sdir").is_some()
            {
                return Err(Error::unsupported(
                    "alternate split index with sparse directories, monitor or missing checksum",
                ));
            }
        }
        alternate
    };
    if let Some(split) = opts.split {
        if opts.show_version
            || opts.monitor_enabled.is_some()
            || matches!(opts.op, Operation::Refresh(_) | Operation::Again)
        {
            return Err(Error::unsupported("combined split index operation"));
        }
        if split
            && (base.index.extension(b"sdir").is_some()
                || base.index.extension(b"FSMN").is_some()
                || ctx.repo.config.boolean("index.sparse", false)?
                || ctx.repo.config.raw("core.fsmonitor").is_some())
        {
            return Err(Error::unsupported("split index with sparse directories or monitor"));
        }
        base.split_request = Some(split);
    }
    if opts.show_version {
        if args_for_version_only(opts) {
            ctx.line(base.index.version().to_string().as_bytes())?;
            return Ok(ExitStatus::Success);
        }
        return Err(Error::unsupported("combined index version query"));
    }
    // A trailing slash is invalid regardless of the physical index layout.
    if let [(_, _, path)] = opts.cache.as_slice()
        && path.ends_with(b"/")
    {
        let name = String::from_utf8_lossy(path);
        eprintln!("error: Invalid path '{name}'");
        return Err(Error::invalid(format!("git update-index: --cacheinfo cannot add {name}")));
    }
    let sparse = base.index.extension(b"sdir").is_some();
    if sparse
        && (!matches!(
            opts.op,
            Operation::Work
                | Operation::Cache
                | Operation::Remove
                | Operation::Assume(_)
                | Operation::Skip(_)
                | Operation::Monitor(_)
        ) || opts.version.is_some()
            || opts.clear
            || opts.cache_enabled.is_some()
            || opts.monitor_enabled.is_some())
    {
        return Err(Error::unsupported("update-index sparse index operation"));
    }
    crate::effects::index::check_write_config(ctx)?;
    let mut updates = Updates::for_image(&base);
    updates.version = opts.version;
    updates.force_write = opts.force
        || opts.split == Some(true)
        || (opts.split == Some(false) && base.index.shared_base().is_some())
        || opts.version.is_some_and(|v| v != base.index.version());
    updates.discard_undo = opts.clear && base.index.extension(b"REUC").is_some();
    updates.updated_skipworktree = true;
    // Cache-only operations also work in a bare repository, including
    // staging object names not present in this repository.
    if ctx.repo.layout.worktree.is_some() && !base.index.racy().is_empty() {
        let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
        if matches!(opts.op, Operation::Refresh(_)) {
            crate::working::preflight_observed(&base, &mut cleaner)?;
        } else {
            crate::working::preflight_racy(&base, &mut cleaner)?;
        }
    }
    let input = if opts.stdin { input::input()? } else { Vec::new() };
    let mut paths = Vec::new();
    if opts.op != Operation::Info {
        let mut decoded = Vec::new();
        for raw in opts.paths.iter().copied().chain(input::records(&input, opts.nul)) {
            decoded.clear();
            input::decode(raw, !opts.stdin || opts.nul, &mut decoded)?;
            if opts.op == Operation::Again {
                paths.push(decoded.clone());
                continue;
            }
            let path = crate::revision::prefix_path(&ctx.repo.layout.prefix, &decoded)?;
            if path.is_empty() || fori_repo::directory_operand(&decoded) {
                let suffix = if path.is_empty() { "" } else { "/" };
                eprintln!("Ignoring path {}{suffix}", String::from_utf8_lossy(&path));
                continue;
            }
            RepoPath::new(&path)?;
            paths.push(path);
        }
        paths.sort_unstable();
        paths.dedup();
    }
    let mut recollapse = None;
    if sparse {
        let mut cursor = base.index.cursor();
        for &(_, _, path) in &opts.cache {
            for slash in memchr::memchr_iter(b'/', path) {
                if cursor.get(&path[..=slash], 0)?.is_some_and(|entry| entry.mode == 0o040000) {
                    let name = String::from_utf8_lossy(path);
                    if !opts.add {
                        eprintln!("error: {name}: cannot add to the index - missing --add option?");
                        return Err(Error::invalid(format!("git update-index: --cacheinfo cannot add {name}")));
                    }
                    return Err(Error::unsupported("cacheinfo entry overlaps a sparse directory"));
                }
            }
        }
        for path in &paths {
            if !base.materialized(path)? {
                if opts.op == Operation::Remove && ordered.is_empty() {
                    recollapse = base.sparse_rules_with_patterns(ctx)?;
                }
                base = crate::sparse_checkout::expand_snapshot(ctx, base)?.0;
                if crate::sparse_checkout::advise_expansion(ctx)? {
                    crate::sparse_checkout::expansion_advice(ctx);
                }
                break;
            }
        }
    }
    if !ordered.is_empty() {
        return apply_ordered(ctx, base, updates, opts, ordered);
    }
    match opts.op {
        Operation::Info => input::info(&input, opts.nul, &mut updates, &ctx.repo.config)?,
        Operation::Cache => {
            for &(mode, id, path) in &opts.cache {
                let (id, mode) = cache_entry(ctx, (mode, id, path))?;
                if !opts.add && base.index.cursor().get(path, 0)?.is_none() {
                    return Err(Error::invalid("missing --add option"));
                }
                if !opts.replace {
                    check_collision(&base, path, Operation::Cache, |_| false)?;
                }
                if opts.verbose {
                    verbose_path(ctx, b"add", path)?;
                }
                updates.push(path, Action::Stage(0, id, mode, Default::default(), Default::default()));
            }
        }
        Operation::Unresolve => {
            let mut found = 0;
            for entry in base.index.resolve_undo() {
                let entry = entry?;
                if paths.binary_search_by(|p| p.as_slice().cmp(entry.path)).is_err() {
                    continue;
                }
                found += 1;
                for (stage, item) in (1..=3).zip(entry.stages) {
                    if let Some((mode, id)) = item {
                        updates
                            .push(entry.path, Action::Stage(stage, id, mode, Default::default(), Default::default()));
                    }
                }
            }
            // Git silently skips names with no saved conflict stages.
            updates.consume_undo = found != 0;
        }
        Operation::Assume(_) | Operation::Skip(_) | Operation::Monitor(_) | Operation::Remove => {
            let mut cursor = base.index.cursor();
            for path in &paths {
                if opts.op == Operation::Remove {
                    if opts.chmod.is_some() {
                        return Err(Error::unsupported("chmod after index removal"));
                    }
                    updates.push(path, Action::Remove);
                    continue;
                }
                let entry = cursor.get(path, 0)?.ok_or_else(|| Error::invalid("Unable to mark file"))?;
                updates.push(
                    path,
                    mark_entry(opts.op, entry.id, chmod_mode(entry.mode, opts.chmod)?, entry.stat, entry.flags)?,
                );
            }
        }
        Operation::Work if paths.is_empty() => (),
        Operation::Work | Operation::Refresh(_) | Operation::Again => {
            if opts.clear
                || opts.force && !matches!(opts.op, Operation::Refresh(_))
                || opts.version.is_some()
                || opts.cache_enabled.is_some()
                || opts.monitor_enabled.is_some()
            {
                return Err(Error::unsupported("combined index rewrite"));
            }
            return work(ctx, base, paths, opts, (None, None));
        }
    }
    if let Some(enabled) = opts.cache_enabled {
        let existing = base.index.extension(b"UNTR").is_some();
        if enabled != existing {
            updates.cache = if enabled {
                fori_work::CacheUpdate::Replace(crate::effects::index::empty_cache::<H>(ctx)?)
            } else {
                fori_work::CacheUpdate::Remove
            };
        }
    }
    if let Some(enabled) = opts.monitor_enabled
        && enabled != base.index.monitor().is_some()
    {
        if enabled {
            let observation = crate::monitor::query(&ctx.repo, &base)?;
            if observation.active {
                observation.apply(
                    &ctx.repo,
                    &base,
                    &Default::default(),
                    crate::monitor::Pass::Refresh,
                    &mut updates,
                )?;
            }
            // A private watcher can be active without supplying a Git FSMN token.
            if updates.monitor.is_none() {
                // Git fsmonitor.c:initialize_fsmonitor_last_update starts with
                // the current nanosecond timestamp and no valid entries.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| Error::invalid("invalid clock"))?
                    .as_nanos()
                    .to_string();
                updates.monitor = Some(base.index.monitor_update(Some(stamp.as_bytes()))?);
            }
        } else {
            updates.monitor = Some(base.index.monitor_update(None)?);
        }
        updates.force_write = true;
    }
    let old_version = base.index.version();
    if !updates.is_empty() {
        let mut checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
        if let Some((rules, patterns)) = recollapse {
            crate::read_tree::verify_rules(ctx, Some(&patterns))?;
            checked.recollapse(ctx, &rules)?;
            checked.publish_after(ctx, || crate::read_tree::verify_rules(ctx, Some(&patterns)))?;
        } else {
            checked.publish(ctx)?;
        }
    }
    if let Some(version) = opts.version.filter(|_| opts.verbose) {
        ctx.line(format!("index-version: was {old_version}, set to {version}").as_bytes())?;
    }
    Ok(ExitStatus::Success)
}

fn verbose_path(ctx: &mut Context<'_>, verb: &[u8], path: &[u8]) -> Result<()> {
    ctx.line(&[verb, b" '", path, b"'"].concat())
}

fn chmod_mode(mode: u32, chmod: Option<bool>) -> Result<u32> {
    match chmod {
        None => Ok(mode),
        Some(on) if mode & 0o170000 == 0o100000 => Ok(if on { 0o100755 } else { 0o100644 }),
        Some(_) => Err(Error::invalid("cannot chmod non-regular index entry")),
    }
}

fn cache_entry<H: HashKind>(ctx: &Context<'_>, (mode, id, path): (&[u8], &[u8], &[u8])) -> Result<(Id<H>, u32)> {
    let checked = RepoPath::new(path)?;
    let mode = input::mode(mode)?;
    if mode == 0o120000 && !input::valid_link(checked, &ctx.repo.config)? {
        let path = String::from_utf8_lossy(path);
        eprintln!("error: Invalid path '{path}'");
        return Err(Error::invalid(format!("git update-index: --cacheinfo cannot add {path}")));
    }
    if mode == 0 {
        return Err(Error::invalid("invalid cacheinfo mode"));
    }
    let id = Id::from_hex(id).ok_or_else(|| Error::invalid("invalid cacheinfo object"))?;
    Ok((id, mode))
}

fn mark_entry<H: HashKind>(
    op: Operation,
    id: Id<H>,
    mode: u32,
    stat: fori_index::StatData,
    mut flags: fori_index::Flags,
) -> Result<Action<H>> {
    match op {
        Operation::Assume(value) => flags.assume_valid = value,
        Operation::Skip(value) => flags.skip_worktree = value,
        Operation::Monitor(value) => flags.fsmonitor_valid = value,
        _ => return Err(Error::unsupported("mixed update-index worktree operation")),
    }
    Ok(Action::Stage(0, id, mode, stat, flags))
}

fn apply_ordered<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    mut updates: Updates<H>,
    opts: &Options<'_>,
    edits: &[Edit<'_>],
) -> Result<ExitStatus> {
    let boundary = edits.iter().take_while(|edit| matches!(edit, Edit::Path(Operation::Work, ..))).count();
    let (first, suffix) = edits.split_at(boundary);
    if suffix.iter().any(|edit| matches!(edit, Edit::Path(Operation::Work, ..))) {
        return Err(Error::unsupported("worktree edit after index-only operation"));
    }
    let status = if !first.is_empty() {
        let paths = first
            .iter()
            .map(|edit| match edit {
                Edit::Path(_, name, chmod) => {
                    Ok((crate::revision::prefix_path(&ctx.repo.layout.prefix, name)?, *chmod))
                }
                _ => Err(Error::invalid("unexpected index path operation")),
            })
            .collect::<Result<add::Chmods>>()?;
        let mut review = |ctx: &Context<'_>, base: &Snapshot<H>, updates: &mut Updates<H>| {
            let staged = base.projected(updates.project(ctx, base)?);
            updates.replace_path_edits(ordered_entries(ctx, &staged, suffix)?);
            Ok(())
        };
        let review = (!suffix.is_empty()).then_some(&mut review as add::IndexReview<'_, H>);
        let opts = Options { op: Operation::Work, ..opts.clone() };
        work(ctx, base, paths.keys().cloned().collect(), &opts, (Some(&paths), review))?
    } else {
        updates.replace_path_edits(ordered_entries(ctx, &base, suffix)?);
        if !updates.is_empty() {
            LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish(ctx)?;
        }
        ExitStatus::Success
    };
    if opts.verbose && status == ExitStatus::Success {
        for edit in edits {
            match *edit {
                Edit::Path(Operation::Work | Operation::Remove, raw, chmod) => {
                    let path = crate::revision::prefix_path(&ctx.repo.layout.prefix, raw)?;
                    verbose_path(
                        ctx,
                        if matches!(edit, Edit::Path(Operation::Remove, ..)) { b"remove" } else { b"add" },
                        &path,
                    )?;
                    if let Some(on) = chmod {
                        verbose_path(ctx, if on { b"chmod +x" } else { b"chmod -x" }, &path)?;
                    }
                }
                Edit::Cache((_, _, path), ..) => verbose_path(ctx, b"add", path)?,
                _ => (),
            }
        }
    }
    Ok(status)
}

fn ordered_entries<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    edits: &[Edit<'_>],
) -> Result<std::collections::BTreeMap<Vec<u8>, Action<H>>> {
    use std::collections::{BTreeMap, BTreeSet};
    // Keep a single final edit per path. Subsequent operations consult the
    // in-memory changes, not a freshly published index or the initial row.
    let mut changed = BTreeMap::new();
    let mut additions = BTreeSet::new();
    let mut cursor = base.index.cursor();
    for &edit in edits {
        let path = match edit {
            Edit::Cache((_, _, path), ..) => path.to_vec(),
            Edit::Path(_, path, _) => crate::revision::prefix_path(&ctx.repo.layout.prefix, path)?,
        };
        RepoPath::new(&path)?;
        let current = match changed.get(&path).copied() {
            Some(Action::Stage(0, id, mode, stat, flags)) => Some((id, mode, stat, flags)),
            Some(Action::Remove) => None,
            Some(_) => return Err(Error::invalid("invalid ordered index edit")),
            None => cursor.get(&path, 0)?.map(|e| (e.id, e.mode, e.stat, e.flags)),
        };
        let action = match edit {
            Edit::Path(Operation::Remove, _, chmod) => {
                if chmod.is_some() {
                    return Err(Error::unsupported("chmod after index removal"));
                }
                additions.remove(&path);
                Action::Remove
            }
            Edit::Path(op, _, chmod) => {
                let (id, mode, stat, flags) = current.ok_or_else(|| Error::invalid("Unable to mark file"))?;
                mark_entry(op, id, chmod_mode(mode, chmod)?, stat, flags)?
            }
            Edit::Cache(row, add, _) => {
                let (id, mode) = cache_entry(ctx, row)?;
                if !add && current.is_none() {
                    return Err(Error::invalid("missing --add option"));
                }
                check_collision(base, &path, Operation::Cache, |_| false)?;
                let dir = [path.as_slice(), b"/"].concat();
                if additions.range(dir.clone()..).next().is_some_and(|name: &Vec<u8>| name.starts_with(&dir))
                    || memchr::memchr_iter(b'/', &path).any(|i| additions.contains(&path[..i]))
                {
                    return Err(Error::unsupported("file and directory overlap in mixed index edits"));
                }
                additions.insert(path.clone());
                Action::Stage(0, id, mode, Default::default(), Default::default())
            }
        };
        changed.insert(path, action);
    }
    Ok(changed)
}

// The shared stage writer resolves D/F conflicts by replacing the old
// entries. Plumbing requires explicit --replace before it may do that.
fn check_collision<H: HashKind>(
    base: &Snapshot<H>,
    path: &[u8],
    op: Operation,
    removed: impl Fn(&[u8]) -> bool,
) -> Result<()> {
    let mut cursor = base.index.cursor();
    let mut conflict = !base.index.directory(path).is_empty();
    for (i, &byte) in path.iter().enumerate() {
        if byte == b'/' && !removed(&path[..i]) && cursor.get(&path[..i], 0)?.is_some() {
            conflict = true;
            break;
        }
    }
    if !conflict {
        return Ok(());
    }
    let path = String::from_utf8_lossy(path);
    eprintln!("error: '{path}' appears as both a file and as a directory");
    eprintln!("error: {path}: cannot add to the index - missing --add option?");
    Err(Error::invalid(if op == Operation::Cache {
        format!("git update-index: --cacheinfo cannot add {path}")
    } else {
        format!("Unable to process path {path}")
    }))
}

fn work<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    mut paths: Vec<Vec<u8>>,
    opts: &Options<'_>,
    (chmod_each, review): (Option<&add::Chmods>, Option<add::IndexReview<'_, H>>),
) -> Result<ExitStatus> {
    if let Operation::Refresh(really) = opts.op {
        let combined = !paths.is_empty();
        if combined {
            if really || !opts.quiet || !opts.stdin || opts.add || opts.remove || opts.replace || opts.force {
                return Err(Error::unsupported("refresh followed by update"));
            }
            let mut cursor = base.index.cursor();
            for path in &paths {
                if !cursor.get(path, 0)?.is_some_and(|entry| {
                    matches!(entry.mode & 0o170000, 0o100000 | 0o120000)
                        && !entry.flags.assume_valid
                        && !entry.flags.skip_worktree
                }) {
                    return Err(Error::unsupported("refresh followed by update of non-file entry"));
                }
                if !matches!(fori_work::literal(&ctx.repo, &base.index, path, fori_work::Untracked::No)?,
                    fori_work::Literal::Tracked { stat: Some(file), .. } if matches!(file.mode & 0o170000, 0o100000 | 0o120000))
                {
                    return Err(Error::unsupported("refresh followed by update of missing file"));
                }
            }
        }
        let store = ctx.objects::<H>()?;
        let monitor = (opts.force && ctx.repo.config.raw("core.fsmonitor").is_some())
            .then(|| crate::monitor::query(&ctx.repo, &base))
            .transpose()?;
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let mut changed = Vec::new();
        let (held, mut updates) = crate::status::refresh_after(
            ctx,
            &base,
            &store,
            &scan,
            Some(crate::status::Refresh::UpdateIndex { really, ignore_submodules: opts.ignore_submodules }),
            |slot, status, _, _| changed.push((slot, status)),
            // Git tolerates a competing writer until a write proves necessary.
            || Ok(LockedIndex::reserve(ctx, &base)),
        )?;
        updates.updated_skipworktree = true;
        updates.force_write |= opts.force || !base.index.racy().is_empty();
        if let Some(monitor) = monitor {
            monitor.apply(&ctx.repo, &base, &scan, crate::monitor::Pass::Refresh, &mut updates)?;
        }
        let mut status = ExitStatus::Success;
        // Content checks finish after stat-only checks. Restore index order
        // and report just one message per conflicted name, even when quiet.
        changed.sort_unstable_by_key(|&(slot, _)| slot);
        let mut last = None;
        for (slot, letter) in changed {
            let entry = base.index.entry(slot)?;
            if letter == b'U' {
                if opts.unmerged || last == Some(entry.path) {
                    continue;
                }
                last = Some(entry.path);
            } else {
                if really && letter != b'D' {
                    let mut flags = entry.flags;
                    flags.assume_valid = false;
                    flags.fsmonitor_valid = false;
                    updates.push(entry.path, Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
                    updates.force_write = true;
                }
                if opts.quiet || (letter == b'D' && opts.ignore_missing) {
                    continue;
                }
            }
            let msg: &[u8] = if letter == b'U' { b": needs merge" } else { b": needs update" };
            ctx.line(&[entry.path, msg].concat())?;
            status = ExitStatus::Failure;
        }
        if combined {
            let refreshed = updates.refreshed_paths();
            let mut remaining = Vec::new();
            for path in paths {
                if let Some(stat) = refreshed.get(path.as_slice())
                    && matches!(fori_work::literal(&ctx.repo, &base.index, &path, fori_work::Untracked::No)?,
                        fori_work::Literal::Tracked { stat: Some(file), .. } if file.stat == *stat)
                {
                    continue;
                }
                remaining.push(path);
            }
            if !remaining.is_empty() {
                let staged = add::update_paths(
                    ctx,
                    base,
                    &remaining,
                    false,
                    &[],
                    (None, opts.info_only, None),
                    (Some((held?, updates)), None),
                )?;
                return Ok(if status == ExitStatus::Success { staged } else { status });
            }
        }
        if !updates.is_empty() {
            held?.bind(base)?.check_observed(ctx, updates)?.publish(ctx)?;
        }
        return Ok(status);
    }
    if opts.op == Operation::Again {
        ctx.root()?;
        let args = std::mem::take(&mut paths)
            .into_iter()
            .map(std::os::unix::ffi::OsStringExt::from_vec)
            .collect::<Vec<OsString>>();
        let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &args)?;
        if spec.needs_attributes() {
            return Err(Error::unsupported("update-index --again attribute pathspec"));
        }
        let head = crate::revision::head::<H>(&ctx.repo.layout)?;
        crate::stage::changes(&ctx.objects()?, head.id, &base.index, false, |change| {
            if let Some(after) = change.after
                && spec.matches_entry(change.path, after.mode == 0o160000, None)?
            {
                paths.push(change.path.to_vec());
            }
            Ok(())
        })?;
    }
    if paths.is_empty() {
        return Ok(ExitStatus::Success);
    }
    let root = ctx.root()?;
    let mut skip_removals = Vec::new();
    let mut directory_removals = std::collections::BTreeSet::new();
    let mut selected = Vec::new();
    let mut cursor = base.index.cursor();
    for path in paths {
        let entry = cursor.get(&path, 0)?;
        let chmod = chmod_each.and_then(|modes| modes.get(&path)).copied().unwrap_or(opts.chmod);
        if chmod.is_some() && entry.is_some_and(|e| e.flags.skip_worktree || e.flags.assume_valid) {
            return Err(Error::unsupported("chmod on skipped entry"));
        }
        if entry.is_some_and(|e| e.flags.skip_worktree) {
            if ctx.repo.config.boolean("core.sparsecheckout", false)?
                && let fori_work::Literal::Tracked { stat: Some(file), .. } =
                    fori_work::literal(&ctx.repo, &base.index, &path, fori_work::Untracked::No)?
            {
                if !matches!(file.mode & 0o170000, 0o100000 | 0o120000) {
                    return Err(Error::unsupported("update-index materialized directory"));
                }
                selected.push(path);
                continue;
            }
            if opts.remove && !opts.ignore_skipped {
                skip_removals.push(path);
            }
            continue;
        }
        let file = root.join(std::ffi::OsStr::from_bytes(&path));
        let tracked = entry.is_some();
        match std::fs::symlink_metadata(&file) {
            Ok(m) if m.is_dir() => {
                let existing_link = entry.is_some_and(|e| e.mode == 0o160000);
                if tracked
                    && !existing_link
                    && opts.remove
                    && chmod.is_none()
                    && !file.join(".git").try_exists().map_err(|e| Error::io("inspect", &file, e))?
                {
                    // The directory replaced a tracked leaf. Remove only the
                    // index row; a later operand can now stage a child.
                    directory_removals.insert(path.clone());
                    skip_removals.push(path);
                    continue;
                }
                if (!existing_link && (!opts.add || tracked)) || chmod.is_some() {
                    return Err(Error::unsupported("update-index directory"));
                }
                if !file.join(".git").try_exists().map_err(|e| Error::io("inspect", &file, e))? {
                    if existing_link {
                        continue;
                    }
                    return Err(Error::unsupported("update-index directory"));
                }
                check_collision(&base, &path, Operation::Work, |name| directory_removals.contains(name))?;
            }
            Ok(m) if m.is_symlink() && !input::valid_link(RepoPath::new(&path)?, &ctx.repo.config)? => {
                eprintln!("Ignoring path {}", String::from_utf8_lossy(&path));
                continue;
            }
            Ok(_) if !tracked && !opts.add => return Err(Error::invalid("missing --add option")),
            Ok(m) if !m.is_file() && chmod.is_some() => {
                return Err(Error::invalid(format!(
                    "git update-index: cannot chmod {}x '{}'",
                    if chmod == Some(true) { '+' } else { '-' },
                    String::from_utf8_lossy(&path)
                )));
            }
            Ok(_) if !tracked && !opts.replace => {
                check_collision(&base, &path, Operation::Work, |name| directory_removals.contains(name))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && chmod.is_some() && opts.remove => {
                return Err(Error::unsupported("chmod of missing path"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !opts.remove => {
                return Err(Error::invalid("missing --remove option"));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::io("stat", file, e)),
            Err(_) if !tracked && (1..=3).all(|s| matches!(cursor.get(&path, s), Ok(None))) => continue,
            _ => (),
        }
        selected.push(path);
    }
    if selected.is_empty() {
        let mut updates = Updates::for_image(&base);
        updates.updated_skipworktree = true;
        for path in skip_removals {
            updates.push(&path, Action::Remove);
        }
        if let Some(review) = review {
            review(ctx, &base, &mut updates)?;
        }
        if !updates.is_empty() {
            LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish(ctx)?;
        }
        return Ok(ExitStatus::Success);
    }
    add::update_paths(
        ctx,
        base,
        &selected,
        opts.add,
        &skip_removals,
        (opts.chmod, opts.info_only, chmod_each),
        (None, review),
    )
}
