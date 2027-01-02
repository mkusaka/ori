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
#[derive(Default)]
struct Options<'a> {
    op: Operation,
    add: bool,
    chmod: Option<bool>,
    remove: bool,
    replace: bool,
    quiet: bool,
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
impl Options<'_> {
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
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                opts.paths.extend(args);
                break;
            }
            b"--add" => opts.add = true,
            value if value == b"--chmod" || value.starts_with(b"--chmod=") => {
                if !opts.paths.is_empty() {
                    return Err(Error::unsupported("per-path chmod"));
                }
                opts.chmod = Some(match value.strip_prefix(b"--chmod=").or_else(|| args.next()) {
                    Some(b"+x") => true,
                    Some(b"-x") => false,
                    _ => return Ok(ExitStatus::Usage),
                });
            }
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
            b"--force-remove" => opts.set(Operation::Remove)?,
            b"--assume-unchanged" | b"--no-assume-unchanged" => {
                opts.set(Operation::Assume(arg == b"--assume-unchanged"))?
            }
            b"--skip-worktree" | b"--no-skip-worktree" => opts.set(Operation::Skip(arg == b"--skip-worktree"))?,
            b"--fsmonitor-valid" | b"--no-fsmonitor-valid" => {
                opts.set(Operation::Monitor(arg == b"--fsmonitor-valid"))?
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
                opts.set(Operation::Cache)?;
                let Some(first) = args.next() else { return Ok(ExitStatus::Usage) };
                let mut parts = first.splitn(3, |&b| b == b',');
                let mode = parts.next().unwrap_or_default();
                let pair =
                    if first.contains(&b',') { (parts.next(), parts.next()) } else { (args.next(), args.next()) };
                let (Some(id), Some(name)) = pair else { return Ok(ExitStatus::Usage) };
                opts.cache.push((mode, id, name));
            }
            word if word.starts_with(b"-") => return Err(Error::unsupported("update-index option")),
            path => opts.paths.push(path),
        }
    }
    if opts.chmod.is_some() && opts.op != Operation::Work {
        return Err(Error::unsupported("combined update-index chmod"));
    }
    if opts.op == Operation::Cache && (!opts.paths.is_empty() || opts.stdin) {
        return Err(Error::unsupported("mixed cacheinfo and paths"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, &opts),
        Format::Sha256 => apply::<Sha256>(ctx, &opts),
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

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: &Options<'_>) -> Result<ExitStatus> {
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
        && (!matches!(opts.op, Operation::Work | Operation::Cache | Operation::Remove)
            || opts.version.is_some()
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
    if sparse {
        for path in paths.iter().map(Vec::as_slice).chain(opts.cache.iter().map(|&(_, _, path)| path)) {
            if !base.materialized(path)? {
                return Err(Error::unsupported("update-index path needs sparse index expansion"));
            }
        }
    }
    match opts.op {
        Operation::Info => input::info(&input, opts.nul, &mut updates, &ctx.repo.config)?,
        Operation::Cache => {
            for &(mode, id, path) in &opts.cache {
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
                if !opts.add && base.index.cursor().get(path, 0)?.is_none() {
                    return Err(Error::invalid("missing --add option"));
                }
                if !opts.replace {
                    check_collision(&base, path, Operation::Cache)?;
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
                    updates.push(path, Action::Remove);
                    continue;
                }
                let entry = cursor.get(path, 0)?.ok_or_else(|| Error::invalid("Unable to mark file"))?;
                let mut flags = entry.flags;
                match opts.op {
                    Operation::Assume(value) => flags.assume_valid = value,
                    Operation::Skip(value) => flags.skip_worktree = value,
                    Operation::Monitor(value) => flags.fsmonitor_valid = value,
                    _ => return Err(Error::invalid("index flags")),
                }
                updates.push(path, Action::Stage(0, entry.id, entry.mode, entry.stat, flags));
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
            return work(ctx, base, paths, opts);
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
    if !updates.is_empty() {
        LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(ExitStatus::Success)
}

// The shared stage writer resolves D/F conflicts by replacing the old
// entries. Plumbing requires explicit --replace before it may do that.
fn check_collision<H: HashKind>(base: &Snapshot<H>, path: &[u8], op: Operation) -> Result<()> {
    let mut cursor = base.index.cursor();
    let mut conflict = !base.index.directory(path).is_empty();
    for (i, &byte) in path.iter().enumerate() {
        if byte == b'/' && cursor.get(path.split_at(i).0, 0)?.is_some() {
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
                let staged = add::update_paths(ctx, base, &remaining, false, &[], None, Some((held?, updates)))?;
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
    let mut selected = Vec::new();
    let mut cursor = base.index.cursor();
    for path in paths {
        let entry = cursor.get(&path, 0)?;
        if opts.chmod.is_some() && entry.is_some_and(|e| e.flags.skip_worktree || e.flags.assume_valid) {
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
                if (!existing_link && (!opts.add || tracked)) || opts.chmod.is_some() {
                    return Err(Error::unsupported("update-index directory"));
                }
                if !file.join(".git").try_exists().map_err(|e| Error::io("inspect", &file, e))? {
                    if existing_link {
                        continue;
                    }
                    return Err(Error::unsupported("update-index directory"));
                }
                check_collision(&base, &path, Operation::Work)?;
            }
            Ok(m) if m.is_symlink() && !input::valid_link(RepoPath::new(&path)?, &ctx.repo.config)? => {
                eprintln!("Ignoring path {}", String::from_utf8_lossy(&path));
                continue;
            }
            Ok(_) if !tracked && !opts.add => return Err(Error::invalid("missing --add option")),
            Ok(m) if !m.is_file() && opts.chmod.is_some() => {
                return Err(Error::invalid(format!(
                    "git update-index: cannot chmod {}x '{}'",
                    if opts.chmod == Some(true) { '+' } else { '-' },
                    String::from_utf8_lossy(&path)
                )));
            }
            Ok(_) if !tracked && !opts.replace => check_collision(&base, &path, Operation::Work)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && opts.chmod.is_some() && opts.remove => {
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
        if !skip_removals.is_empty() {
            let mut updates = Updates::for_image(&base);
            updates.updated_skipworktree = true;
            for path in skip_removals {
                updates.push(&path, Action::Remove);
            }
            LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish(ctx)?;
        }
        return Ok(ExitStatus::Success);
    }
    add::update_paths(ctx, base, &selected, opts.add, &skip_removals, opts.chmod, None)
}
