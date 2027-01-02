//! Copy selected index entries to disk. No lock is taken without -u.
use crate::{
    Context, ExitStatus,
    effects::index::{Action, LockedIndex, Updates},
    options::{Argument, Flags, long_option},
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256};
use fori_diff::Item;
use fori_index::{Comparison, StatData};
use fori_odb::{Batch, Body, ObjectStore};
use fori_work::{
    SnapshotAttributes,
    checkout::{Decision, Disk, Mode, PathState, Plan, Smudge, Trees, Worktree, plan},
};
use std::{borrow::Cow, ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options<'a> {
    all: bool,
    force: bool,
    quiet: bool,
    update: bool,
    existing: bool,
    stdin: bool,
    nul: bool,
    ignore_skip: bool,
    stage: u8,
    all_stages: bool,
    temp: bool,
    prefix: Option<&'a [u8]>,
    paths: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut args = Flags::with_dash_operand(args);
    let mut temp = None;
    while let Some(arg) = args.next_with_end_of_options() {
        match arg {
            Argument::Operand(path) => opts.paths.push(path.as_bytes()),
            Argument::Flag(b"a") => opts.all = true,
            Argument::Flag(b"f") => opts.force = true,
            Argument::Flag(b"u") => opts.update = true,
            Argument::Flag(b"q") => opts.quiet = true,
            Argument::Flag(b"n") => opts.existing = true,
            Argument::Flag(b"z") => opts.nul = true,
            Argument::Flag([b'-', b'-', long @ ..]) => {
                // Stage is the only non-negatable option. Git also accepts the
                // literal negation of --no-create as a synonym for --create.
                const NAMES: &[&[u8]] = &[
                    b"all",
                    b"ignore-skip-worktree-bits",
                    b"force",
                    b"quiet",
                    b"create",
                    b"index",
                    b"stdin",
                    b"temp",
                    b"prefix",
                    b"stage",
                ];
                let names: &[&[u8]] = if long.starts_with(b"no-no-") {
                    &[b"no-create"]
                } else if long.starts_with(b"no-") || matches!(long, b"n" | b"no") {
                    &NAMES[..NAMES.len() - 1]
                } else {
                    NAMES
                };
                let Some((name, enabled)) = long_option(long, names)? else {
                    return crate::help::usage_error(b"checkout-index");
                };
                let value = long.splitn(2, |&b| b == b'=').nth(1);
                if enabled && matches!(name, b"stage" | b"prefix") {
                    let Some(value) = value.or_else(|| args.value()) else {
                        eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                        return Ok(ExitStatus::Usage);
                    };
                    if name == b"prefix" {
                        opts.prefix = (!value.is_empty()).then_some(value);
                    } else {
                        opts.all_stages = value == b"all";
                        if !opts.all_stages {
                            opts.stage = stage(value)?;
                        }
                    }
                    continue;
                }
                if value.is_some() {
                    let neg = if enabled { "" } else { "no-" };
                    eprintln!("error: option `{neg}{}' takes no value", String::from_utf8_lossy(name));
                    return Ok(ExitStatus::Usage);
                }
                match name {
                    b"all" => opts.all = enabled,
                    b"ignore-skip-worktree-bits" => opts.ignore_skip = enabled,
                    b"force" => opts.force = enabled,
                    b"quiet" => opts.quiet = enabled,
                    b"create" => opts.existing = !enabled,
                    b"no-create" => opts.existing = enabled,
                    b"index" => opts.update = enabled,
                    b"stdin" => opts.stdin = enabled,
                    b"temp" => temp = Some(enabled),
                    b"prefix" => opts.prefix = None,
                    _ => return Err(Error::unsupported("checkout-index option")),
                }
            }
            Argument::Flag(flag) => {
                eprintln!("error: unknown switch `{}'", String::from_utf8_lossy(flag));
                return crate::help::usage_error(b"checkout-index");
            }
        }
    }
    // Only the final option values select the output mode.
    if opts.all_stages && temp == Some(false) {
        return Err(Error::invalid("options '--stage=all' and '--no-temp' cannot be used together"));
    }
    opts.temp = opts.all_stages || temp == Some(true);
    opts.update &= !opts.temp && opts.prefix.is_none();
    if opts.all && !opts.paths.is_empty() {
        return Err(Error::invalid("git checkout-index: don't mix '--all' and explicit filenames"));
    }
    if opts.stdin && !opts.paths.is_empty() {
        return Err(Error::invalid("git checkout-index: don't mix '--stdin' and explicit filenames"));
    }
    if opts.stdin && opts.all {
        return Err(Error::invalid("git checkout-index: don't mix '--all' and '--stdin'"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => checkout::<Sha1>(ctx, opts),
        Format::Sha256 => checkout::<Sha256>(ctx, opts),
    }
}

fn stage(value: &[u8]) -> Result<u8> {
    // Git's option_parse_stage checks the first byte for numbered stages.
    match value {
        [digit @ b'1'..=b'3', ..] => Ok(digit - b'0'),
        _ => Err(Error::invalid("stage should be between 1 and 3 or all")),
    }
}

// Preflight the whole stream so a malformed final record or a link alias
// across records cannot leave a partially applied forced checkout.
fn stdin_paths(ctx: &Context<'_>, nul: bool) -> Result<Vec<Vec<u8>>> {
    let mut budget = crate::bounded::Budget::new(64 << 20);
    let input = budget.stdin()?;
    let sep = if nul { 0 } else { b'\n' };
    let mut names = Vec::new();
    let mut decoded = Vec::new();
    for record in input.split_inclusive(|&b| b == sep) {
        let raw = record.strip_suffix(&[sep]).unwrap_or(record);
        let path = if nul { raw } else { crate::hash_object::unquote(raw, &mut decoded)? };
        if path.contains(&0) {
            return Err(Error::invalid("NUL in checkout-index path"));
        }
        let name = normalize(ctx, path)?;
        budget.charge(size_of::<Vec<u8>>() + name.capacity())?;
        names.push(name);
    }
    Ok(names)
}

fn normalize(ctx: &Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
    use std::path::{Component, Path};
    let arg = Path::new(std::ffi::OsStr::from_bytes(input));
    let outside = || Error::invalid("checkout-index path outside repository");
    let relative = if arg.is_absolute() {
        arg.strip_prefix(ctx.root()?).map_err(|_| outside())?.to_path_buf()
    } else {
        Path::new(std::ffi::OsStr::from_bytes(&ctx.repo.layout.prefix)).join(arg)
    };
    let mut name = Vec::new();
    for part in relative.components() {
        match part {
            Component::Normal(s) => {
                if !name.is_empty() {
                    name.push(b'/');
                }
                name.extend_from_slice(s.as_bytes());
            }
            Component::ParentDir if !name.is_empty() => {
                name.truncate(name.iter().rposition(|b| *b == b'/').unwrap_or(0))
            }
            Component::CurDir => (),
            _ => return Err(outside()),
        }
    }
    if !name.is_empty() && input.ends_with(b"/") {
        name.push(b'/');
    }
    Ok(name)
}

// A forced checkout in argv order may replace a directory with a link and
// then recreate the directory. A sorted batch cannot represent that sequence.
// Check filesystem aliases even when precomposition of argv is disabled.
fn check_link_aliases<H: HashKind>(entries: &[(usize, fori_index::Entry<'_, H>)]) -> Result<()> {
    fn key(name: &[u8], buf: &mut Vec<u8>) {
        buf.clear();
        #[cfg(target_os = "macos")]
        if !name.is_ascii()
            && let Ok(text) = std::str::from_utf8(name)
        {
            use unicode_normalization::UnicodeNormalization;
            for c in text.nfd().flat_map(char::to_lowercase) {
                buf.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            return;
        }
        buf.extend(name.iter().map(u8::to_ascii_lowercase));
    }
    let mut links = std::collections::HashSet::new();
    for (_, entry) in entries.iter().filter(|(_, e)| e.mode == 0o120000) {
        let mut name = Vec::new();
        key(entry.path, &mut name);
        links.insert(name);
    }
    if !links.is_empty() {
        let mut name = Vec::new();
        for (_, entry) in entries.iter().filter(|(_, e)| e.path.contains(&b'/')) {
            key(entry.path, &mut name);
            for slash in memchr::memchr_iter(b'/', &name) {
                if name.get(..slash).is_some_and(|dir| links.contains(dir)) {
                    return Err(Error::unsupported("checkout-index symbolic link and directory alias"));
                }
            }
        }
    }
    Ok(())
}

// Git tries to rebuild TREE both before and after expanding. Conflicts
// prevent caching a tree, not checking out an individual index entry.
fn report_unmerged<H: HashKind>(index: &fori_index::Image<H>) -> Result<()> {
    use std::io::Write;
    let mut err = std::io::stderr().lock();
    for (n, slot) in index.conflicts().enumerate() {
        if n == 10 {
            writeln!(err, "...").map_err(crate::output_error)?;
            break;
        }
        let entry = index.entry(slot)?;
        err.write_all(entry.path).map_err(crate::output_error)?;
        writeln!(err, ": unmerged ({})", entry.id.hex().as_str()).map_err(crate::output_error)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Problem {
    Exists,
    Missing,
    SparseDirectory,
    Skipped,
    Unmerged,
    Stage(u8),
}

impl Problem {
    fn report(self, path: &[u8]) -> Result<()> {
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        let write = |e| Error::io("write", "stderr", e);
        if !matches!(self, Self::Exists) {
            err.write_all(b"git checkout-index: ").map_err(write)?;
        }
        err.write_all(path).map_err(write)?;
        let reason = match self {
            Self::Exists => "already exists, no checkout",
            Self::Missing => "is not in the cache",
            Self::SparseDirectory => "is a sparse directory",
            Self::Skipped => "has skip-worktree enabled; use '--ignore-skip-worktree-bits' to checkout",
            Self::Unmerged => "is unmerged",
            Self::Stage(stage) => return writeln!(err, " does not exist at stage {stage}").map_err(write),
        };
        writeln!(err, " {reason}").map_err(write)
    }
}

fn checkout<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let mut tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let names = if opts.stdin {
        stdin_paths(ctx, opts.nul)?
    } else {
        opts.paths.iter().map(|name| normalize(ctx, name)).collect::<Result<Vec<_>>>()?
    };
    let mut snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let sparse = ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let probe = sparse && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
    let collapsed = snapshot.index.extension(b"sdir").is_some();
    let rules = if opts.update && collapsed {
        snapshot.sparse_rules_with_patterns(ctx)?
    } else if opts.update && sparse {
        crate::sparse_checkout::Rules::snapshot(&ctx.repo)?
    } else {
        None
    };
    let mut expand = false;
    if collapsed {
        // Search large stdin batches without rescanning them for each sparse
        // directory. Keep the original order for missing-path diagnostics.
        let mut sorted: Vec<_> = names.iter().map(Vec::as_slice).collect();
        sorted.sort_unstable();
        for slot in snapshot.index.slots() {
            let entry = snapshot.index.entry(slot)?;
            if entry.mode != 0o040000 {
                continue;
            }
            // Naming the directory itself is an error, not a request to
            // recursively check out its contents.
            let dir = entry.path.strip_suffix(b"/").ok_or_else(|| Error::corrupt("sparse directory"))?;
            let next = sorted.partition_point(|&name| name <= entry.path);
            if (opts.all && opts.ignore_skip)
                || sorted.get(next).is_some_and(|name| name.starts_with(entry.path))
                || (probe && tree.stat(RepoPath::new(dir)?)?.is_some_and(|file| file.mode & 0o170000 == 0o040000))
            {
                expand = true;
                break;
            }
        }
        if expand {
            snapshot = crate::sparse_checkout::expand_snapshot(ctx, snapshot)?.0;
            let advice = crate::sparse_checkout::advise_expansion(ctx)?;
            report_unmerged(&snapshot.index)?;
            if advice {
                crate::sparse_checkout::expansion_advice(ctx);
            }
            report_unmerged(&snapshot.index)?;
        }
    }
    let base = &snapshot;
    // Only paths already present before checkout lose their skip bit. This
    // includes unselected paths, but not new --ignore-skip-worktree-bits outputs.
    let mut restage = std::collections::BTreeMap::new();
    if opts.update && probe {
        use fori_core::Reason;
        use std::io::ErrorKind;
        let mut inspect = tree.candidates(true);
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if !entry.flags.skip_worktree || entry.mode == 0o040000 {
                continue;
            }
            match inspect(RepoPath::new(entry.path)?) {
                Ok(Some(_)) => {
                    restage.insert(entry.path, entry);
                }
                Ok(None) => (),
                // A file blocking a skipped subtree isn't a materialized child.
                Err(e) if matches!(e.reason(), Reason::Io { source, .. } if source.kind() == ErrorKind::NotADirectory) =>
                    {}
                Err(e) => return Err(e),
            }
        }
    }
    let selected = |entry: fori_index::Entry<'_, H>| -> Result<bool> {
        Ok(entry.mode != 0o040000
            && (opts.ignore_skip
                || !entry.flags.skip_worktree
                || restage.contains_key(entry.path)
                || (!opts.update && probe && tree.stat(RepoPath::new(entry.path)?)?.is_some())))
    };
    let mut entries = Vec::new();
    // Keep one small result per explicit operand. Planning needs path order,
    // but Git interleaves index and filesystem errors in request order.
    let mut problems = vec![None; names.len()];
    let mut status = ExitStatus::Success;
    let prefix = ctx.repo.layout.prefix.as_slice();
    if opts.all {
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if (if opts.all_stages { entry.stage != 0 } else { entry.stage == opts.stage })
                && entry.path.starts_with(prefix)
                && selected(entry)?
            {
                entries.push((entries.len(), entry));
            }
        }
    } else {
        let mut cursor = base.index.cursor();
        for (i, path) in names.iter().enumerate() {
            if opts.all_stages {
                let mut found = false;
                for stage in 0..=3 {
                    if let Some(e) = cursor.get(path, stage)? {
                        found = true;
                        if stage != 0 && selected(e)? {
                            entries.push((i, e));
                        }
                    }
                }
                if !found {
                    status = ExitStatus::Failure;
                    if !opts.quiet {
                        problems[i] = Some(Problem::Missing);
                    }
                }
                continue;
            }
            let entry = cursor.get(path, opts.stage)?;
            if let Some(e) = entry
                && selected(e)?
            {
                entries.push((i, e));
                continue;
            }
            status = ExitStatus::Failure;
            if !opts.quiet {
                // Git checks skip-worktree before comparing the requested stage.
                let zero = if opts.stage == 0 { entry } else { cursor.get(path, 0)? };
                problems[i] = Some(if zero.is_some_and(|e| e.mode == 0o040000) {
                    Problem::SparseDirectory
                } else if entry.is_some() || matches!(zero, Some(e) if !selected(e)?) {
                    Problem::Skipped
                } else if zero.is_some()
                    || cursor.get(path, 1)?.is_some()
                    || cursor.get(path, 2)?.is_some()
                    || cursor.get(path, 3)?.is_some()
                {
                    if opts.stage == 0 { Problem::Unmerged } else { Problem::Stage(opts.stage) }
                } else {
                    Problem::Missing
                });
            }
        }
        entries.sort_unstable_by_key(|(i, entry)| (entry.path, *i));
    }
    if opts.temp {
        for (name, problem) in names.iter().zip(problems) {
            if let Some(problem) = problem {
                problem.report(name)?;
            }
        }
        entries.sort_by_key(|(position, entry)| (*position, entry.stage));
        return temporary(ctx, base, entries, &opts, status);
    }
    let mut destination_prefix = None;
    let mut destinations = Vec::new();
    if let Some(output) = opts.prefix {
        let (root, prefix) = prefix_root(ctx, output)?;
        tree = root;
        let hfs = ctx.repo.config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
        let ntfs = ctx.repo.config.boolean("core.protectntfs", true)?;
        for (_, entry) in &entries {
            let name = [prefix.as_slice(), entry.path].concat();
            let path = RepoPath::checked(&name, hfs, ntfs)?;
            if entry.mode == 0o120000 {
                path.check_symlink(hfs, ntfs)?;
            }
            if tree.blocker(path)?.is_some() {
                return Err(Error::invalid("checkout-index prefix crosses a non-directory"));
            }
            destinations.push(name);
        }
        destination_prefix = Some(prefix);
    }
    if opts.force && (cfg!(target_os = "macos") || ctx.repo.config.boolean("core.ignorecase", false)?) {
        check_link_aliases(&entries)?;
    }
    let policy = if opts.update { crate::effects::index::policy(ctx)? } else { ctx.repo.policies()?.stat };
    let store = ctx.objects::<H>()?;
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, blobs(&store, "expected attribute blob"))?;
    let empty = fori_core::hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut data = Vec::new();
    let mut paths = Vec::<PathState<'_, H>>::new();
    let mut blockers = std::collections::BTreeMap::new();
    let mut displaced = Vec::new();
    let mut observed = Vec::new();
    let mut missing = Vec::new();
    // Planning sorts paths, but the first conversion query follows operand order.
    let mut first = std::collections::HashMap::new();
    for (_, entry) in &entries {
        if let Some(dir) = attribute_base(entry.path) {
            first.insert(dir, (usize::MAX, None));
        }
    }
    let mut query = |i, entry: fori_index::Entry<'_, H>, writing: bool| {
        if first.is_empty() || entry.mode & 0o170000 != 0o100000 {
            return;
        }
        let mut dir = entry.path;
        loop {
            dir = dir.iter().rposition(|&c| c == b'/').map_or(&[][..], |end| &dir[..end]);
            if let Some((position, incoming)) = first.get_mut(dir)
                && i < *position
            {
                *position = i;
                *incoming =
                    (writing && entry.stage == 0 && attribute_base(entry.path) == Some(dir)).then_some(entry.id);
            }
            if dir.is_empty() {
                break;
            }
        }
    };
    let mut probe = tree.candidates(!ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(b"filter.")));
    let mut exists = |i: usize, path: &[u8]| -> Result<()> {
        status = ExitStatus::Failure;
        if !opts.quiet {
            if opts.all {
                Problem::Exists.report(path)?;
            } else {
                problems[i] = Some(Problem::Exists);
            }
        }
        Ok(())
    };
    for (pos, (i, entry)) in entries.into_iter().enumerate() {
        let path = RepoPath::new(destinations.get(pos).map_or(entry.path, Vec::as_slice))?;
        // An earlier occurrence creates the leaf. Only -u refreshes the cached
        // stat for the next occurrence to recognize it as already up to date.
        if paths.last().is_some_and(|prior| prior.path == path) {
            if !opts.force && !opts.update {
                exists(i, entry.path)?;
            }
            continue;
        }
        let actual = match probe(path) {
            Err(error) if opts.force && destination_prefix.is_none() => {
                let Some(parent) = tree.blocker(path)? else { return Err(error) };
                if !opts.existing && !blockers.contains_key(&parent) {
                    let Some(file) = tree.stat(parent)? else { return Err(error) };
                    blockers.insert(parent, file);
                }
                None
            }
            Ok(None) if !opts.existing && entry.mode != 0o160000 => {
                missing.push(path);
                None
            }
            result => result?,
        };
        let disk = match actual {
            None if opts.existing => continue,
            None => Disk::Missing,
            Some(actual) => {
                if destination_prefix.is_none()
                    && entry.stat.compare(entry.mode, &actual.stat, actual.mode, policy, entry.id == empty, false)
                        == Comparison::Clean
                {
                    if !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds) {
                        continue;
                    }
                    data.clear();
                    query(i, entry, false);
                    cleaner.read(entry.path, &actual, &mut data)?;
                    if fori_core::hash_object::<H>(ObjectKind::Blob, &data)? == entry.id {
                        continue;
                    }
                }
                if !opts.force {
                    exists(i, entry.path)?;
                    continue;
                }
                if actual.mode & 0o170000 == 0o040000 {
                    if entry.mode == 0o160000 {
                        continue;
                    }
                    if destination_prefix.is_some() {
                        return Err(Error::unsupported("checkout-index prefix would replace a directory"));
                    }
                    tree.displace(path, &mut displaced)?;
                }
                observed.push((path, actual));
                Disk::Modified
            }
        };
        query(i, entry, true);
        // Refresh addresses stage zero. Keep the selected conflict row so a
        // stat update cannot resolve it or disturb the other stages.
        if opts.update && entry.stage != 0 {
            restage.insert(entry.path, entry);
        }
        let target = Some(Item { id: entry.id, mode: entry.mode });
        paths.push(PathState { path, trees: Trees::One, index: target, target, disk });
    }
    drop(probe);
    if !opts.quiet {
        for (name, problem) in names.into_iter().zip(problems) {
            if let Some(problem) = problem {
                problem.report(&name)?;
            }
        }
    }
    let Decision::Ready(mut plan) = plan(paths, Mode::Discard)? else {
        return Err(Error::invalid("checkout-index refused"));
    };
    displaced.extend(blockers.into_iter().map(|(p, stat)| (p.as_bytes().to_vec(), stat)));
    for (name, stat) in &displaced {
        observed.push((RepoPath::new(name)?, *stat));
    }
    plan.displace(displaced.iter().map(|(p, _)| p))?;
    plan.expect_removals(observed)?;
    let mut inputs = crate::restore::PathRules {
        incoming: first.into_iter().filter_map(|(dir, (_, id))| Some((dir.to_vec(), id?))).collect(),
        endings: Vec::new(),
    };
    let mut prepared = if let Some(prefix) = destination_prefix.as_deref() {
        let source = plan
            .files
            .iter()
            .map(|(path, item)| {
                let name =
                    path.as_bytes().strip_prefix(prefix).ok_or_else(|| Error::invalid("missing output prefix"))?;
                Ok((RepoPath::new(name)?, *item))
            })
            .collect::<Result<_>>()?;
        let output = std::mem::replace(&mut plan.files, source);
        let mut prepared = prepare_planned(ctx, &store, base, None, &plan, Rules::Indexed)?;
        prepared.check_blobs(&store, &plan)?;
        let objects = prepared.refreshed.take();
        prepared.prefilter(ctx, base, &plan, |id, data| {
            crate::merge::read_blob(objects.as_ref().unwrap_or(&store), id, data)
        })?;
        prepared.refreshed = objects;
        plan.files = output;
        prepared
    } else {
        let rules = Rules::Paths(&inputs.incoming, &mut inputs.endings);
        prepare_planned(ctx, &store, base, None, &plan, rules)?
    };
    prepared.delay = false;
    if opts.update {
        crate::effects::index::preflight_racy(base, &mut cleaner)?;
    }
    let lock = opts.update.then(|| LockedIndex::reserve(ctx, base)).transpose()?;
    let verify = || -> Result<()> {
        if let Some((_, patterns)) = &rules {
            let repo = crate::sparse_checkout::current_repo(ctx)?;
            for key in [
                "core.sparsecheckout",
                "core.sparsecheckoutcone",
                "index.sparse",
                "sparse.expectfilesoutsideofpatterns",
            ] {
                if repo.config.boolean(key, false)? != ctx.repo.config.boolean(key, false)? {
                    return Err(Error::invalid("sparse settings changed during checkout-index"));
                }
            }
            crate::sparse_checkout::verify_patterns(ctx, Some(patterns), "checkout-index")?;
        }
        Ok(())
    };
    verify()?;
    if !plan.removals.is_empty() {
        tree.verify_absent(&missing)?;
    }
    let local = crate::restore::can_save_inputs(&plan);
    let guarded = local || plan.removals.is_empty();
    if destination_prefix.is_some() && !guarded {
        return Err(Error::unsupported("checkout-index prefix cannot retain the preimage"));
    }
    let mut check = guarded.then(|| {
        prepared.remember_outputs();
        crate::restore::output_check(&plan, &[], false)
    });
    let verify_rules = |installed| {
        if check.is_some() && !inputs.endings.is_empty() {
            crate::restore::check_path_rules(ctx, &store, base, &plan, &prepared, &inputs, installed)?;
        }
        Ok(())
    };
    verify_rules(None)?;
    if local {
        crate::restore::save_displaced(ctx, &mut tree, &plan, displaced.iter().map(|(name, _)| name.as_slice()))?;
    }
    let cleanup = (opts.update || check.is_some()).then(|| prepared.cleanup_paths(base, &plan, false, None, guarded));
    let stats = match materialize_prepared(ctx, &store, &prepared, &tree, &plan) {
        Ok(stats) => stats,
        Err(error) => {
            tree.restore_unopened();
            if let Err(secondary) = tree.release_inputs(false) {
                eprintln!("error: {secondary}");
            }
            if matches!(error.reason(), fori_core::Reason::Io { .. }) {
                eprintln!("error: {error}");
                return Ok(ExitStatus::Failure);
            }
            return Err(error);
        }
    };
    let publish = opts.update && status == ExitStatus::Success;
    let verified = verify_rules(Some(&tree)).and_then(|()| {
        if !publish && let Some(check) = check.take() {
            check(&tree, &stats)?;
        }
        Ok(())
    });
    let result = if let Err(error) = verified {
        if let Some(held) = lock
            && let Err(secondary) = held.release_submodule()
        {
            eprintln!("error: {secondary}");
        }
        Err(error)
    } else if let Some(held) = lock {
        // A missing argument still checks out the other names but must not refresh the index.
        if publish {
            let mut updates = Updates::for_image(base);
            updates.force_write = true;
            // Neither flag changes nor conflict stat updates change tree objects.
            let cache =
                if !expand && !restage.is_empty() { base.index.extension(b"TREE").map(<[u8]>::to_vec) } else { None };
            let refresh = |entry: fori_index::Entry<'_, H>, stat| {
                let flags = fori_index::Flags { skip_worktree: false, ..entry.flags };
                Action::Stage(entry.stage, entry.id, entry.mode, stat, flags)
            };
            for ((path, _), &stat) in plan.files.iter().zip(&stats) {
                let action = restage.remove(path.as_bytes()).map_or(Action::Refresh(stat), |e| refresh(e, stat));
                updates.push(path.as_bytes(), action);
            }
            for (path, entry) in restage {
                updates.push(path, refresh(entry, entry.stat));
            }
            // Like convert_to_sparse(), keep the full index while conflicts remain.
            let collapse = expand && base.index.conflicts().len() == 0;
            held.bind(snapshot).and_then(|lock| lock.check(ctx, updates)).and_then(|mut checked| {
                if collapse && let Some((rules, _)) = &rules {
                    checked.recollapse(ctx, rules)?;
                } else if let Some(cache) = cache {
                    checked.prime(ctx, &cache)?;
                }
                checked.publish_after(ctx, || {
                    verify()?;
                    check.map_or(Ok(()), |check| check(&tree, &stats))
                })
            })
        } else {
            held.release_submodule()
        }
    } else {
        Ok(())
    };
    if result.is_err()
        && let Some(cleanup) = cleanup
    {
        cleanup(ctx, &tree, &stats);
    }
    crate::restore::finish_inputs(&mut tree, publish, result)?;
    Ok(status)
}

fn prefix_root(ctx: &Context<'_>, raw: &[u8]) -> Result<(Worktree, Vec<u8>)> {
    use std::ffi::OsStr;
    use std::io::ErrorKind;
    let slash = raw.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    let (directory, fragment) = raw.split_at(slash);
    let dir = ctx.root()?.join(OsStr::from_bytes(directory));
    let mut root = dir.as_path();
    let work = loop {
        match Worktree::open_prefix(root, &ctx.repo.config) {
            Ok(work) => break work,
            Err(err) if matches!(err.reason(), fori_core::Reason::Io { source, .. } if source.kind() == ErrorKind::NotFound) =>
            {
                root = root.parent().ok_or(err)?;
            }
            Err(err) => return Err(err),
        }
    };
    // Missing directories belong to the checkout plan, not its preflight.
    // Existing links were resolved only while opening the trusted operand.
    let missing = dir.strip_prefix(root).map_err(|_| Error::invalid("invalid checkout prefix"))?;
    let mut prefix = missing.as_os_str().as_bytes().to_vec();
    if !prefix.is_empty() && !prefix.ends_with(b"/") {
        prefix.push(b'/');
    }
    prefix.extend_from_slice(fragment);
    Ok((work, prefix))
}

fn temporary<H: HashKind>(
    ctx: &mut Context<'_>,
    base: &Snapshot<H>,
    entries: Vec<(usize, fori_index::Entry<'_, H>)>,
    opts: &Options<'_>,
    status: ExitStatus,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut failed = false;
    for (_, entry) in &entries {
        let name = String::from_utf8_lossy(entry.path);
        if entry.mode == 0o160000 {
            eprintln!("error: cannot create temporary submodule {name}");
            failed = true;
        } else if let Err(err) = store.header(&entry.id) {
            if !matches!(err.reason(), fori_core::Reason::Missing(_)) {
                return Err(err);
            }
            let id = entry.id;
            eprintln!("error: unable to read sha1 file of {name} ({id})");
            failed = true;
        }
    }
    if failed {
        return Ok(ExitStatus::Failure);
    }
    // A path may have several stages. Prepare the source conversions in output
    // order, without sending these duplicate names to the worktree planner.
    let plan = Plan {
        files: entries
            .iter()
            .map(|(_, e)| Ok((RepoPath::new(e.path)?, Item { mode: e.mode, id: e.id })))
            .collect::<Result<_>>()?,
        removals: Vec::new(),
        expected: Vec::new(),
        prune_only: Vec::new(),
        directories: Vec::new(),
        edits: Vec::new(),
    };
    let prepared = prepare_planned(ctx, &store, base, None, &plan, Rules::Indexed)?;
    let objects = prepared.store(&store);
    let mut filtered = prepared
        .has_filters()
        .then(|| prepared.preconvert(ctx, base, &plan, |id, data| crate::merge::read_blob(objects, id, data)))
        .transpose()?
        .map(Vec::into_iter);
    let mut reader = objects.reader();
    let (mut plain, mut scratch) = (Vec::new(), Vec::new());
    let mut recipes = prepared.recipes().iter();
    let mut out = Vec::new();
    let mut guards = Vec::new();
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let root = ctx.root()?;
    for group in entries.chunk_by(|(a, left), (b, right)| (opts.all || a == b) && left.path == right.path) {
        let Some((_, head)) = group.first() else { continue };
        let mut names = [const { None }; 4];
        for (_, entry) in group {
            let buffered;
            let data = if let Some(filtered) = &mut filtered {
                buffered = filtered.next().ok_or_else(|| Error::invalid("missing checkout temporary body"))?;
                &*buffered
            } else {
                if reader.read(&entry.id, &mut plain)? != ObjectKind::Blob {
                    return Err(Error::corrupt("invalid checkout temporary blob"));
                }
                if let Some((Some((smudge, eol)), _)) = recipes.next() {
                    let crlf = eol.convert(&plain);
                    smudge.apply(entry.id, &mut plain, &mut scratch, crlf)?;
                }
                plain.as_slice()
            };
            let file = crate::effects::checkout_index::temporary(root, entry.mode == 0o120000, data)?.close()?;
            let leaf = file.path().file_name().ok_or_else(|| Error::invalid("missing checkout temporary name"))?;
            *names.get_mut(usize::from(entry.stage)).ok_or_else(|| Error::corrupt("invalid checkout stage"))? =
                Some(leaf.as_bytes().to_vec());
            guards.push(file);
        }
        if opts.all_stages {
            for (i, temp) in names[1..].iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                out.extend_from_slice(temp.as_deref().unwrap_or(b"."));
            }
        } else {
            let name = names
                .get(usize::from(opts.stage))
                .and_then(Option::as_deref)
                .ok_or_else(|| Error::invalid("missing checkout temporary stage"))?;
            out.extend_from_slice(name);
        }
        out.push(b'\t');
        let name = head.path.strip_prefix(ctx.repo.layout.prefix.as_slice()).unwrap_or(head.path);
        if opts.nul {
            out.extend_from_slice(name);
            out.push(0);
        } else {
            fori_diff::quote_path(&mut out, name, quote);
            out.push(b'\n');
        }
    }
    ctx.out.write_all(&out).and_then(|()| ctx.out.flush()).map_err(crate::output_error)?;
    for guard in guards {
        guard.keep();
    }
    Ok(status)
}

pub(super) fn attribute_base(name: &[u8]) -> Option<&[u8]> {
    let prefix = name.strip_suffix(b".gitattributes")?;
    if prefix.is_empty() { Some(prefix) } else { prefix.strip_suffix(b"/") }
}

// The final index check can read unchanged racy files outside the checkout selection.
// Reject unsupported encodings before removing or creating any worktree paths.
pub(super) fn preflight_index<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: &Snapshot<H>,
    plan: &Plan<'_, H>,
) -> Result<()> {
    if base.index.racy().is_empty() || plan.files.is_empty() && plan.removals.is_empty() {
        return Ok(());
    }
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, blobs(store, "expected attribute blob"))?;
    crate::effects::index::preflight_racy(base, &mut cleaner)
}

pub(super) fn blobs<H: HashKind>(
    store: &ObjectStore<H>,
    error: &'static str,
) -> impl FnMut(&Id<H>, &mut Vec<u8>) -> Result<()> {
    move |id, data| match store.read(id, data)? {
        ObjectKind::Blob => Ok(()),
        _ => Err(Error::corrupt(error)),
    }
}

pub(super) fn protection(ctx: &Context<'_>) -> Result<(bool, bool)> {
    let hfs = ctx.repo.config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let ntfs = ctx.repo.config.boolean("core.protectntfs", true)?;
    if (cfg!(target_os = "macos") && !hfs) || !ntfs {
        return Err(Error::unsupported("checkout relaxed filesystem protection"));
    }
    Ok((hfs, ntfs))
}

/// Commands that must first create a branch, registration or stash commit
/// cannot wait until the index reservation to validate conversion policy.
pub(super) fn preflight_tree<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    tree: fori_core::Id<H>,
) -> Result<()> {
    crate::effects::index::check_write_config(ctx)?;
    let (hfs, ntfs) = protection(ctx)?;
    let refreshed = promised(ctx, objects, || Ok(vec![tree]))?;
    let objects = refreshed.as_ref().unwrap_or(objects);
    let mut reader = objects.reader();
    let trees = crate::stage::Store(objects).materialize(ctx)?;
    let mut attrs = SnapshotAttributes::from_tree(&ctx.repo, tree, |id, buf| reader.read(&trees.resolve(*id)?, buf))?;
    let config = &ctx.repo.policies()?.conversion;
    crate::read_tree::unpack(&trees, Some(tree), |path, item| {
        RepoPath::checked(path, hfs, ntfs)?;
        if item.mode & 0o170000 == 0o100000 {
            Smudge::select(&attrs.query(path, false)?, config)?;
        }
        Ok(())
    })?;
    Ok(())
}

pub(super) type Recipe = (Option<(Smudge, fori_work::CheckoutEol)>, Option<Vec<u8>>);

pub(super) fn recipe(attrs: &fori_repo::Resolved<'_>, config: &fori_repo::Conversion) -> Result<Recipe> {
    let (builtin, filter) = Smudge::recipe(attrs, config)?;
    let driver = match filter {
        fori_repo::Attribute::Value(name) if config.driver(name).is_some() => Some(name.to_owned()),
        _ => None,
    };
    Ok((builtin, driver))
}

const FILTER_FILES: usize = 128;
const FILTER_BYTES: usize = 8 * 1024 * 1024;

// Unlike preconverted bodies, streamed filter results arrive after cleanup is armed.
type FilterOutputs = std::rc::Rc<[std::cell::OnceCell<Box<[u8]>>]>;

pub(super) struct Prepared<H: HashKind> {
    pub(super) source: Option<fori_core::Id<H>>,
    pub(super) reference: Option<Vec<u8>>,
    delay: bool,
    recipes: Vec<Recipe>,
    filtered: Option<std::rc::Rc<[Box<[u8]>]>>,
    outputs: Option<FilterOutputs>,
    refreshed: Option<ObjectStore<H>>,
}

// Only a raw, single-link stage-zero preimage can be reconstructed without
// re-running drivers. Bind the proof to the identity checked at unlink.
pub(super) fn merge_preimages<H: HashKind>(
    work: &Worktree,
    base: &Snapshot<H>,
    plan: &Plan<'_, H>,
) -> Result<Vec<Option<Id<H>>>> {
    let removals: std::collections::HashMap<_, _> = plan
        .removals
        .iter()
        .zip(&plan.expected)
        .filter_map(|(path, file)| file.map(|f| (path.as_bytes(), f)))
        .collect();
    let mut cursor = base.index.cursor();
    let mut matches_blob = work.match_blobs();
    let mut proven = Vec::with_capacity(plan.edits.len());
    for (path, _) in &plan.edits {
        let name = path.as_bytes();
        let clean = if let Some(file) = removals.get(name)
            && file.nlink == 1
            && file.mode & 0o170000 == 0o100000
            && let Some(entry) = cursor.get(name, 0)?
            && !entry.flags.skip_worktree
            && !entry.flags.intent_to_add
            && entry.mode == if file.mode & 0o100 != 0 { 0o100755 } else { 0o100644 }
        {
            matches_blob(*path, *file, entry.id)?.then_some(entry.id)
        } else {
            None
        };
        proven.push(clean);
    }
    Ok(proven)
}

#[derive(Default)]
pub(super) struct BackedInputs<H: HashKind> {
    pub(super) mask: Vec<bool>,
    names: Vec<u8>,
    files: Vec<(usize, usize, Item<H>)>,
}

impl<H: HashKind> BackedInputs<H> {
    pub(super) fn covers(&self, removals: usize) -> bool {
        removals != 0 && self.files.len() == removals
    }

    pub(super) fn restore(&self, work: &Worktree, store: &ObjectStore<H>, unchanged: bool) {
        let mut reader = store.reader();
        let mut start = 0;
        for &(slot, end, item) in &self.files {
            let name = &self.names[start..end];
            start = end;
            let restore = RepoPath::new(name).and_then(|path| {
                work.restore_retired_blob(slot, path, || {
                    if !unchanged {
                        return Err(Error::invalid("index changed during checkout"));
                    }
                    let mut data = Vec::new();
                    if reader.read(&item.id, &mut data)? != ObjectKind::Blob
                        || fori_core::hash_object::<H>(ObjectKind::Blob, &data)? != item.id
                    {
                        return Err(Error::corrupt("invalid checkout preimage blob"));
                    }
                    Ok((item.mode, data))
                })
            });
            if let Err(error) = restore {
                eprintln!("error: cannot restore '{}' from the old index: {error}", String::from_utf8_lossy(name));
            }
        }
    }
}

// A cache hit is usable only when a checkout of the old index can produce
// the bytes without an external filter or a potentially lossy conversion.
pub(super) fn rollback_blobs<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: &Snapshot<H>,
    plan: &Plan<'_, H>,
    same_raw_rules: bool,
) -> Result<BackedInputs<H>> {
    let mut cursor = base.index.cursor();
    let symlinks = ctx.repo.config.boolean("core.symlinks", true)?;
    let mut attrs = (!same_raw_rules)
        .then(|| fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, blobs(store, "expected attribute blob")))
        .transpose()?;
    let stamp = base.timestamp();
    let empty = fori_core::hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut backed = BackedInputs {
        mask: Vec::with_capacity(plan.removals.len()),
        names: Vec::new(),
        files: Vec::with_capacity(plan.removals.len()),
    };
    for (slot, (name, file)) in plan.removals.iter().zip(&plan.expected).enumerate() {
        let path = name.as_bytes();
        let clean = if let Some(f) = file
            && f.nlink == 1
            && let Some(e) = cursor.get(path, 0)?
            && !e.flags.assume_valid
            && !e.flags.skip_worktree
            && !e.flags.intent_to_add
            && e.stat == f.stat
            && stamp.sec != 0
            && !e.stat.is_racy(e.mode, stamp, true)
            && (e.stat.size != 0 || e.id == empty)
            && (matches!(f.mode, 0o100644 | 0o100755) && e.mode == f.mode
                || symlinks && f.mode & 0o170000 == 0o120000 && e.mode == 0o120000)
        {
            let raw = e.mode == 0o120000
                || attrs.as_mut().is_none_or(|attrs| matches!(attrs.would_convert_observed(path), Ok(false)));
            raw.then_some(Item { id: e.id, mode: e.mode })
        } else {
            None
        };
        backed.mask.push(clean.is_some());
        if let Some(item) = clean {
            backed.names.extend_from_slice(path);
            backed.files.push((slot, backed.names.len(), item));
        }
    }
    Ok(backed)
}

pub(super) fn index_identity<H: HashKind>(snapshot: &Snapshot<H>) -> (Option<(u64, u64, StatData)>, Id<H>) {
    use fori_core::FileDigest;
    use std::os::unix::fs::MetadataExt;
    let file = snapshot.metadata.as_ref().map(|m| (m.dev(), m.ino(), StatData::from(m)));
    let mut digest = H::File::default();
    digest.update(snapshot.index.original_bytes());
    (file, digest.finish())
}

// Compare the physical input, not the projected image owned by publication.
pub(super) fn index_guard<H: HashKind>(snapshot: &Snapshot<H>) -> impl Fn(&Context<'_>) -> Result<()> + use<H> {
    let original = index_identity(snapshot);
    move |ctx| {
        let current = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if index_identity(&current) != original {
            return Err(Error::invalid(crate::effects::index::STALE_PLAN));
        }
        Ok(())
    }
}

impl<H: HashKind> Prepared<H> {
    pub(super) fn remember_outputs(&mut self) {
        if self.recipes.len() <= FILTER_FILES && self.has_filters() {
            self.outputs = Some(self.recipes.iter().map(|_| std::cell::OnceCell::new()).collect());
        }
    }

    // The plan borrows the old index, which publication consumes. Keep only
    // the output names and recipes; reopen blobs only on publication failure.
    pub(super) fn cleanup_for_unpack(
        &self,
        base: &Snapshot<H>,
        plan: &Plan<'_, H>,
    ) -> impl FnOnce(&Context<'_>, &Worktree, &[StatData]) + use<H> {
        self.cleanup_paths(base, plan, false, None, true)
    }

    pub(super) fn cleanup_paths(
        &self,
        base: &Snapshot<H>,
        plan: &Plan<'_, H>,
        retain_restored: bool,
        merge: Option<&[Option<Id<H>>]>,
        local: bool,
    ) -> impl FnOnce(&Context<'_>, &Worktree, &[StatData]) + use<H> {
        let cleanup = self.checkout_cleanup(base, plan, retain_restored, merge, local, &|_, _| {});
        move |ctx, work, stats| cleanup(ctx, work, stats, None)
    }

    pub(super) fn checkout_cleanup<'a>(
        &self,
        base: &Snapshot<H>,
        plan: &Plan<'_, H>,
        retain_restored: bool,
        merge: Option<&[Option<Id<H>>]>,
        local: bool,
        restore_blobs: &'a dyn Fn(&Worktree, bool),
    ) -> impl FnOnce(&Context<'_>, &Worktree, &[StatData], Option<&Snapshot<H>>) + use<'a, H> {
        let merge = merge.map(|proof| {
            plan.edits
                .iter()
                .zip(proof)
                .filter_map(|((_, change), &clean)| {
                    matches!(change, fori_work::checkout::Change::Replace(Some(_))).then_some(clean.is_some())
                })
                .collect::<Vec<_>>()
        });
        let filtered = self.filtered.clone();
        let outputs = self.outputs.clone();
        let original = base.metadata.as_ref().map(StatData::from);
        let image = local.then(|| index_identity(base));
        let mut names = Vec::new();
        let files: Vec<_> = plan
            .files
            .iter()
            .zip(&self.recipes)
            .map(|((path, item), (recipe, driver))| {
                names.extend_from_slice(path.as_bytes());
                (names.len(), *item, *recipe, driver.is_some())
            })
            .collect();
        move |ctx, work, stats, reset| {
            if stats.is_empty() && merge.is_none() && !local {
                return;
            }
            // A failed hook can follow a successful rename. Never undo an
            // installed index, or race a peer that has since taken the lock.
            let lock = if reset.is_none() { LockedIndex::<H>::take(ctx).ok() } else { None };
            let base = reset.or_else(|| lock.as_ref().map(LockedIndex::base));
            let unchanged = base.is_some_and(|b| {
                b.metadata.as_ref().map(StatData::from) == original
                    && image.is_none_or(|before| index_identity(b) == before)
            });
            let store = ctx.objects::<H>().ok();
            let mut tracked =
                base.filter(|_| unchanged && (retain_restored || merge.is_some())).map(|b| b.index.cursor());
            let mut start = 0;
            for (i, ((end, item, recipe, external), &stat)) in files.into_iter().zip(stats).enumerate() {
                let path = &names[start..end];
                start = end;
                let entry = tracked.as_mut().map(|cursor| cursor.get(path, 0));
                // A newly created output can block the same merge on retry.
                // Just like a replaced path, discard it only with its exact write proof.
                let (keep, restore) = match (entry, &merge) {
                    (Some(Ok(Some(e))), Some(proof)) => {
                        let restore = proof.get(i) == Some(&true);
                        (!restore, restore.then_some(Item { id: e.id, mode: e.mode }))
                    }
                    // Dropping an already-restored file would turn the next stash into a deletion.
                    (Some(Ok(Some(e))), None) => (
                        !e.flags.skip_worktree
                            && !e.flags.intent_to_add
                            && e.id == item.id
                            && e.mode == item.mode
                            && !work.replaced_input(path),
                        None,
                    ),
                    (Some(Err(_)), _) => (true, None),
                    _ => (false, None),
                };
                if unchanged
                    && let Some(data) = filtered.as_ref().and_then(|batch| batch.get(i)).or_else(|| {
                        // Streamed reset outputs follow the same missing-file policy as plain blobs.
                        if keep { None } else { outputs.as_ref()?.get(i)?.get() }
                    })
                {
                    discard_filtered(work, path, stat, data);
                    continue;
                }
                discard(
                    work,
                    store.as_ref().filter(|_| unchanged && !external && !keep),
                    path,
                    item,
                    recipe,
                    stat,
                    restore,
                );
            }
            // A deletion has no written stat. Restore it only under the same
            // original-index proof, after removing any proven new outputs.
            if unchanged && (merge.is_some() || local) {
                work.restore_unopened();
            }
            restore_blobs(work, unchanged);
        }
    }

    pub(super) fn store<'a>(&'a self, original: &'a ObjectStore<H>) -> &'a ObjectStore<H> {
        self.refreshed.as_ref().unwrap_or(original)
    }

    // Validate fallible built-in conversions before removing any tracked preimage.
    pub(super) fn check_blobs(&self, objects: &ObjectStore<H>, plan: &Plan<'_, H>) -> Result<()> {
        let mut reader = self.store(objects).reader();
        let mut data = Vec::new();
        let mut scratch = Vec::new();
        for ((_, item), (recipe, _)) in plan.files.iter().zip(&self.recipes) {
            if item.mode == 0o160000 {
                continue;
            }
            if let Some((recipe, eol)) = recipe {
                data.clear();
                if reader.read(&item.id, &mut data)? != ObjectKind::Blob {
                    return Err(Error::corrupt("invalid checkout blob"));
                }
                let crlf = eol.convert(&data);
                recipe.apply(item.id, &mut data, &mut scratch, crlf)?;
            } else if reader.header(&item.id)?.0 != ObjectKind::Blob {
                return Err(Error::corrupt("invalid checkout blob"));
            }
        }
        Ok(())
    }

    // For conflict recreation and prefix additions, finish the entire conversion
    // before removing a resolution or creating the first destination. Keep the
    // exact bytes for failed-publication cleanup; never replay a filter.
    pub(super) fn prefilter(
        &mut self,
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        plan: &Plan<'_, H>,
        load: impl FnMut(Id<H>, &mut Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        if !self.has_filters() {
            return Ok(());
        }
        self.filtered = Some(self.preconvert(ctx, base, plan, load)?.into());
        Ok(())
    }

    pub(super) fn recipes(&self) -> &[Recipe] {
        &self.recipes
    }

    pub(super) fn check_prefilter(&self, ctx: &Context<'_>, plan: &Plan<'_, H>) -> Result<()> {
        let config = &ctx.repo.policies()?.conversion;
        if plan.files.len() > FILTER_FILES
            || self
                .recipes
                .iter()
                .any(|(_, name)| name.as_deref().and_then(|n| config.driver(n)).is_some_and(|d| d.process.is_some()))
        {
            return Err(Error::unsupported("large or process-filtered checkout batch"));
        }
        Ok(())
    }

    pub(super) fn preconvert(
        &self,
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        plan: &Plan<'_, H>,
        mut load: impl FnMut(Id<H>, &mut Vec<u8>) -> Result<()>,
    ) -> Result<Vec<Box<[u8]>>> {
        self.check_prefilter(ctx, plan)?;
        let mut bodies = Vec::with_capacity(plan.files.len());
        let mut scratch = Vec::new();
        let mut filters = fori_work::SmudgeFilters::default();
        let mut remaining = FILTER_BYTES;
        for ((path, item), (recipe, driver)) in plan.files.iter().zip(&self.recipes) {
            let mut data = Vec::new();
            if item.mode != 0o160000 {
                load(item.id, &mut data)?;
            }
            if let Some((recipe, eol)) = recipe {
                let crlf = eol.convert(&data);
                recipe.apply(item.id, &mut data, &mut scratch, crlf)?;
            }
            if let Some(driver) = driver {
                let blob = item.id.hex();
                let meta = fori_work::FilterMeta { reference: None, treeish: None, blob: Some(blob.as_bytes()) };
                filters.apply(&ctx.repo, driver, path.as_bytes(), meta, &mut data)?;
            }
            remaining = remaining
                .checked_sub(data.len())
                .ok_or_else(|| Error::invalid("filtered checkout output exceeds 8 MiB"))?;
            bodies.push(data.into_boxed_slice());
        }
        if !base.unchanged(&ctx.repo.layout.index_file) {
            return Err(Error::invalid("index changed during checkout filter"));
        }
        Ok(bodies)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn is_raw(&self) -> bool {
        self.filtered.is_none() && self.recipes.iter().all(|(recipe, driver)| recipe.is_none() && driver.is_none())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn omit_clones(&mut self, stats: &[StatData]) {
        let mut stats = stats.iter();
        self.recipes.retain(|_| stats.next() == Some(&StatData::default()));
    }

    pub(super) fn has_filters(&self) -> bool {
        self.recipes.iter().any(|(_, driver)| driver.is_some())
    }
}

pub(super) fn discard_filtered(work: &Worktree, path: &[u8], stat: StatData, data: &[u8]) {
    if stat != StatData::default() && !RepoPath::new(path).is_ok_and(|name| work.discard_written(name, stat, data)) {
        warn_left(path);
    }
}

fn warn_left(path: &[u8]) {
    eprintln!("error: checkout left '{}' in the worktree; inspect it before retrying", String::from_utf8_lossy(path));
}

fn discard<H: HashKind>(
    work: &Worktree,
    objects: Option<&ObjectStore<H>>,
    path: &[u8],
    item: Item<H>,
    recipe: Option<(Smudge, fori_work::CheckoutEol)>,
    stat: StatData,
    restore: Option<Item<H>>,
) {
    if item.mode == 0o160000 || stat == StatData::default() {
        return;
    }
    let remove = || -> Result<bool> {
        let Some(objects) = objects else { return Ok(false) };
        let mut data = Vec::new();
        if objects.read(&item.id, &mut data)? != ObjectKind::Blob {
            return Ok(false);
        }
        if let Some((recipe, eol)) = recipe {
            let crlf = eol.convert(&data);
            recipe.apply(item.id, &mut data, &mut Vec::new(), crlf)?;
        }
        let name = RepoPath::new(path)?;
        let restore = restore.filter(|_| !work.has_merge_input(name));
        let mut old = Vec::new();
        if let Some(prior) = restore
            && (objects.read(&prior.id, &mut old)? != ObjectKind::Blob
                || fori_core::hash_object::<H>(ObjectKind::Blob, &old)? != prior.id)
        {
            return Ok(false);
        }
        if !work.discard_written(name, stat, &data) {
            return Ok(false);
        }
        if let Some(prior) = restore
            && let Err(error) = work.restore_regular(name, prior.mode, &old)
        {
            eprintln!("error: could not restore '{}' from the index: {error}", String::from_utf8_lossy(path));
        }
        Ok(true)
    };
    if !remove().unwrap_or(false) {
        warn_left(path);
    }
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    base: &Snapshot<H>,
    source: Option<fori_core::Id<H>>,
    plan: &Plan<'_, H>,
) -> Result<Prepared<H>> {
    prepare_paths(ctx, store, base, source, plan, use_worktree_attributes(base, plan)?)
}

pub(super) fn use_worktree_attributes<H: HashKind>(base: &Snapshot<H>, plan: &Plan<'_, H>) -> Result<bool> {
    // In checkout direction an installed attributes file wins. When none
    // is tracked, consult per-directory worktree rules (e.g. read-tree -u
    // with an untracked .gitattributes). Never reuse a deleted rule file.
    let changes_rules = plan.edits.iter().any(|(path, _)| attribute_base(path.as_bytes()).is_some());
    Ok(!changes_rules && base.index.cursor().get(b".gitattributes", 0)?.is_none())
}

pub(super) fn promised<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    collect: impl FnOnce() -> Result<Vec<Id<H>>>,
) -> Result<Option<ObjectStore<H>>> {
    if crate::submodule::children::partial(&ctx.repo) && crate::transfer::promisor::ensure(ctx, store, collect()?)? {
        return ctx.objects().map(Some);
    }
    Ok(None)
}

pub(super) fn prepare_paths<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    base: &Snapshot<H>,
    source: Option<fori_core::Id<H>>,
    plan: &Plan<'_, H>,
    worktree_attributes: bool,
) -> Result<Prepared<H>> {
    let rules = if worktree_attributes { Rules::Indexed } else { Rules::Snapshot };
    prepare_planned(ctx, store, base, source, plan, rules)
}

pub(super) fn prepare_planned<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: &Snapshot<H>,
    source: Option<Id<H>>,
    plan: &Plan<'_, H>,
    rules: Rules<'_, H>,
) -> Result<Prepared<H>> {
    // The writer removes old paths before reading its first page. Resolve the
    // entire batch here, including blobs needed to select checkout attributes.
    let refreshed = promised(ctx, store, || {
        Ok(plan.files.iter().filter(|(_, item)| item.mode != 0o160000).map(|(_, item)| item.id).collect())
    })?;
    let mut prepared = prepare_with_attributes(ctx, refreshed.as_ref().unwrap_or(store), base, source, plan, rules)?;
    prepared.refreshed = refreshed;
    Ok(prepared)
}

// Conflict checkout resolves all stages before computing private output IDs.
pub(super) fn prepare_resolved<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: &Snapshot<H>,
    source: Option<Id<H>>,
    plan: &Plan<'_, H>,
    worktree_attributes: bool,
) -> Result<Prepared<H>> {
    // A path checkout reads local attributes, unlike a branch transition
    // which must take attributes from the incoming tree.
    let rules = if worktree_attributes { Rules::Worktree } else { Rules::Snapshot };
    prepare_with_attributes(ctx, store, base, source, plan, rules)
}

pub(super) enum Rules<'a, H: HashKind> {
    Snapshot,
    Worktree,
    Indexed,
    TrackRaw(&'a mut bool),
    Paths(&'a std::collections::HashMap<Vec<u8>, Id<H>>, &'a mut Vec<&'static str>),
    Prefix(&'a mut fori_repo::Attributes),
}

pub(super) fn prepare_with_attributes<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: &Snapshot<H>,
    source: Option<Id<H>>,
    plan: &Plan<'_, H>,
    mut rules: Rules<'_, H>,
) -> Result<Prepared<H>> {
    let read_rules = blobs(store, "expected attribute blob");
    let mut local = match rules {
        Rules::Paths(incoming, _) => {
            Some(fori_work::Cleaner::for_path_checkout(&ctx.repo, &base.index, read_rules, incoming, None)?)
        }
        Rules::Worktree | Rules::Indexed | Rules::TrackRaw(_) => {
            Some(fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, read_rules)?)
        }
        _ => None,
    };
    let mut reader = store.reader();
    let config = &ctx.repo.policies()?.conversion;
    let replacements = crate::ranges::replacements(ctx)?;
    let read = |id: &fori_core::Id<H>, buf: &mut Vec<u8>| reader.read(&replacements.resolve(*id)?, buf);
    // A local Cleaner already resolves both worktree and index attributes.
    // Opening the tree resolver too would read the root tree and rule files
    // again without ever querying them.
    let mut attrs = match (&rules, source) {
        (Rules::Snapshot, Some(id)) => Some(SnapshotAttributes::from_tree(&ctx.repo, id, read)?),
        (Rules::Snapshot, None) => Some(SnapshotAttributes::from_index(&ctx.repo, &base.index, read)?),
        _ => None,
    };
    let hfs = ctx.repo.config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let ntfs = ctx.repo.config.boolean("core.protectntfs", true)?;
    let mut recipes = Vec::with_capacity(plan.files.len());
    for (path, item) in &plan.files {
        RepoPath::checked(path.as_bytes(), hfs, ntfs)?;
        if !matches!(item.mode, 0o100644 | 0o100755 | 0o120000 | 0o160000) {
            return Err(Error::unsupported("checkout file mode"));
        }
        let recipe = if item.mode & 0o170000 == 0o100000 {
            let resolved = match (&mut rules, &mut local, &mut attrs) {
                (Rules::Prefix(attrs), _, _) => attrs.query(path.as_bytes(), false),
                (rule @ (Rules::Indexed | Rules::TrackRaw(_)), Some(cleaner), _) => {
                    let resolved = cleaner.indexed_attributes(path.as_bytes())?;
                    if let Rules::TrackRaw(raw) = rule
                        && **raw
                    {
                        // These worktree-first rules also describe the outgoing file.
                        **raw = !config.auto
                            && !config.input
                            && [b"text".as_slice(), b"crlf", b"eol", b"filter", b"ident", b"working-tree-encoding"]
                                .into_iter()
                                .all(|name| resolved.get(name) == fori_repo::Attribute::Unspecified);
                    }
                    resolved
                }
                (Rules::Paths(_, endings), Some(cleaner), _) => {
                    let attrs = cleaner.indexed_attributes(path.as_bytes())?;
                    endings.push(fori_work::eol_attr(&attrs));
                    attrs
                }
                (_, Some(cleaner), _) => cleaner.checkout_attributes(path.as_bytes())?,
                (_, _, Some(attrs)) => attrs.query(path.as_bytes(), false)?,
                _ => return Err(Error::invalid("missing attribute source")),
            };
            recipe(&resolved, config)?
        } else {
            (None, None)
        };
        recipes.push(recipe);
    }
    Ok(Prepared { source, recipes, reference: None, delay: true, refreshed: None, filtered: None, outputs: None })
}

pub(super) fn materialize<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    prepared: Prepared<H>,
    tree: &Worktree,
    plan: &Plan<'_, H>,
) -> Result<Vec<StatData>> {
    materialize_prepared(ctx, store, &prepared, tree, plan)
}

fn materialize_prepared<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    prepared: &Prepared<H>,
    tree: &Worktree,
    plan: &Plan<'_, H>,
) -> Result<Vec<StatData>> {
    let (stats, status, _) = materialize_paths(ctx, store, prepared, tree, plan, None)?;
    if status != ExitStatus::Success {
        return Err(Error::invalid("filter did not return all delayed blobs"));
    }
    Ok(stats)
}

// A worker keeps one reader across pages so packed deltas can reuse its
// scratch. Stream overflow into a single reusable buffer, not one per blob.
fn populate_range<H: HashKind>(
    store: &ObjectStore<H>,
    files: &[(RepoPath<'_>, Item<H>)],
    mut writer: fori_work::checkout::BatchWriter<'_, H>,
) -> Result<fori_work::checkout::Written> {
    let mut reader = store.reader();
    let mut page = Batch::filling(4 * 1024 * 1024).check_packed_size();
    let mut ids = Vec::new();
    let mut large = Vec::new();
    for chunk in files.chunks(512) {
        fori_core::check_interrupt();
        ids.clear();
        ids.extend(chunk.iter().map(|(_, item)| item.id));
        let mut bodies = Vec::with_capacity(chunk.len());
        for result in reader.read_into(&ids, &mut page) {
            match result? {
                Body::Bytes(ObjectKind::Blob, bytes) => bodies.push(bytes),
                Body::Stream(id) => {
                    if !bodies.is_empty() {
                        writer = writer.write_prefix(&bodies)?;
                        bodies.clear();
                    }
                    if reader.read(&id, &mut large)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected blob"));
                    }
                    writer = writer.write_prefix(std::slice::from_ref(&large))?;
                }
                _ => return Err(Error::corrupt("expected blob")),
            }
        }
        writer = writer.write_prefix(&bodies)?;
    }
    writer.write(&[] as &[&[u8]])
}

/// Write already prepared bytes, retaining them for exact partial-write cleanup.
pub(super) fn write_bodies<H: HashKind>(
    tree: &Worktree,
    plan: &Plan<'_, H>,
    bodies: &[impl AsRef<[u8]> + Sync],
) -> Result<Vec<StatData>> {
    if bodies.len() != plan.files.len() {
        return Err(Error::invalid("checkout body count"));
    }
    let failed = |stats: &[StatData]| {
        for (((path, _), &stat), data) in plan.files.iter().zip(stats).zip(bodies) {
            discard_filtered(tree, path.as_bytes(), stat, data.as_ref());
        }
    };
    let mut remaining = bodies;
    tree.execute_pages(plan, failed, |files, writer| {
        let page = remaining.split_off(..files.len()).ok_or_else(|| Error::invalid("checkout batch"))?;
        writer.write(page)
    })
}

/// A path checkout reports successful entries even after a missing blob or
/// an omitted filter response. A partial result never carries index stats.
pub(super) fn materialize_paths<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    prepared: &Prepared<H>,
    tree: &Worktree,
    plan: &Plan<'_, H>,
    mut session: Option<&mut fori_work::SmudgeFilters>,
) -> Result<(Vec<StatData>, ExitStatus, usize)> {
    let mut failed = 0usize;
    let Prepared { source, recipes, reference, delay, filtered, outputs, .. } = prepared;
    let delay = *delay;
    if let Some(bodies) = filtered {
        return Ok((write_bodies(tree, plan, bodies)?, ExitStatus::Success, plan.files.len()));
    }
    let store = prepared.store(store);
    // The writer has not returned to its caller to publish an index yet.
    let failed_write = |stats: &[StatData]| {
        for (i, (((path, item), (recipe, driver)), &stat)) in plan.files.iter().zip(recipes).zip(stats).enumerate() {
            if let Some(data) = outputs.as_ref().and_then(|batch| batch.get(i)?.get()) {
                discard_filtered(tree, path.as_bytes(), stat, data);
            } else {
                discard(tree, driver.is_none().then_some(store), path.as_bytes(), *item, *recipe, stat, None);
            }
        }
    };
    if session.is_none()
        && plan.files.len() >= 512
        && recipes.iter().all(|(recipe, driver)| recipe.is_none() && driver.is_none())
        && plan.files.iter().all(|(_, item)| matches!(item.mode, 0o100644 | 0o100755))
        && let Some(result) =
            tree.populate_plain(plan, failed_write, |files, writer| populate_range(store, files, writer))
    {
        return result.map(|stats| (stats, ExitStatus::Success, plan.files.len()));
    }
    // Keep only actual responses. Never replay a helper to identify a file on rollback.
    let mut remaining = FILTER_BYTES;
    let mut remember = |slot: usize, data: &[u8]| {
        if let Some(cell) = outputs.as_ref().and_then(|batch| batch.get(slot))
            && data.len() <= remaining
        {
            remaining -= data.len();
            cell.get_or_init(|| data.into());
        }
    };
    let mut reader = store.reader();
    let mut filters = fori_work::SmudgeFilters::default();
    let mut pending =
        fori_work::checkout::Delayed::with_filters(session.as_deref_mut().map(std::mem::take).unwrap_or_default());
    let mut slot = 0;
    let treeish = source.map(|id| id.hex());
    let mut page = Batch::filling(8 * 1024 * 1024).check_packed_size();
    let mut ids = Vec::new();
    let mut scratch = Vec::new();
    let mut large = Vec::new();
    let mut stats = tree.execute_pages(plan, failed_write, |files, mut writer| {
        let mut retained = 0usize;
        let mut delayed = Vec::new();
        ids.clear();
        ids.extend(files.iter().filter(|(_, item)| item.mode != 0o160000).map(|(_, item)| item.id));
        let mut objects = reader.read_into(&ids, &mut page);
        let mut bodies = Vec::with_capacity(files.len());
        for (path, item) in files {
            let (recipe, driver) = recipes.get(slot).ok_or_else(|| Error::invalid("missing checkout recipe"))?;
            let mut data = if item.mode == 0o160000 {
                Cow::Borrowed(b"".as_slice())
            } else {
                let body = objects.next().ok_or_else(|| Error::corrupt("checkout batch"))?;
                if let Ok(Body::Stream(id)) = &body
                    && session.is_none()
                    && delayed.is_empty()
                    && recipe.is_none()
                    && driver.is_none()
                    && matches!(item.mode, 0o100644 | 0o100755)
                {
                    if !bodies.is_empty() {
                        writer = writer.write_prefix(&bodies)?;
                        bodies.clear();
                        retained = 0;
                    }
                    if reader.read(id, &mut large)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected blob"));
                    }
                    writer = writer.write_prefix(std::slice::from_ref(&large))?;
                    slot += 1;
                    continue;
                }
                let body = body.and_then(|body| match body {
                    Body::Bytes(ObjectKind::Blob, bytes) => Ok(Cow::Borrowed(bytes)),
                    Body::Stream(id) => {
                        let mut data = Vec::new();
                        if reader.read(&id, &mut data)? != ObjectKind::Blob {
                            return Err(Error::corrupt("expected blob"));
                        }
                        Ok(Cow::Owned(data))
                    }
                    _ => Err(Error::corrupt("expected blob")),
                });
                match body {
                    Ok(data) => data,
                    Err(err) if session.is_some() && matches!(err.reason(), fori_core::Reason::Missing(_)) => {
                        let name = String::from_utf8_lossy(path.as_bytes());
                        eprintln!(
                            "error: unable to read sha1 file of {name} ({})",
                            String::from_utf8_lossy(item.id.hex().as_bytes())
                        );
                        // Skip just this slot, as for a deferred write, but
                        // never offer its path to the filter for retry.
                        delayed.push(bodies.len());
                        bodies.push(Cow::Borrowed(b"".as_slice()));
                        failed = failed.saturating_add(1);
                        slot += 1;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            };
            if let Some((recipe, eol)) = recipe {
                let crlf = eol.convert(&data);
                recipe.apply(item.id, data.to_mut(), &mut scratch, crlf)?;
            }
            if let Some(driver) = driver {
                let blob = item.id.hex();
                let meta = fori_work::FilterMeta {
                    reference: reference.as_deref(),
                    treeish: treeish.as_ref().map(|id| id.as_bytes()),
                    blob: Some(blob.as_bytes()),
                };
                if delay && pending.submit(&ctx.repo, driver, path.as_bytes(), meta, data.to_mut(), slot)? {
                    delayed.push(bodies.len());
                } else {
                    if !delay {
                        filters.apply(&ctx.repo, driver, path.as_bytes(), meta, data.to_mut())?;
                    }
                    remember(slot, &data);
                }
            }
            slot += 1;
            if matches!(data, Cow::Owned(_)) {
                retained = retained.saturating_add(data.len());
            }
            bodies.push(data);
            if retained >= 8 * 1024 * 1024 && delayed.is_empty() {
                writer = writer.write_prefix(&bodies)?;
                bodies.clear();
                retained = 0;
            }
        }
        writer.write_ready(&bodies, &delayed)
    })?;
    let (omitted, resumed) = pending
        .finish_reusing(|filters, slot| {
            let invalid = || Error::invalid("invalid delayed filter slot");
            let &(path, item) = plan.files.get(slot).ok_or_else(invalid)?;
            let driver = recipes.get(slot).and_then(|r| r.1.as_deref()).ok_or_else(invalid)?;
            let blob = item.id.hex();
            let meta = fori_work::FilterMeta {
                reference: reference.as_deref(),
                treeish: treeish.as_ref().map(|id| id.as_bytes()),
                blob: Some(blob.as_bytes()),
            };
            let mut data = Vec::new();
            filters.apply(&ctx.repo, driver, path.as_bytes(), meta, &mut data)?;
            remember(slot, &data);
            *stats.get_mut(slot).ok_or_else(invalid)? = tree.write_delayed(plan, slot, &stats, &data)?;
            Ok(())
        })
        .inspect_err(|_| {
            if outputs.is_some() {
                failed_write(&stats);
            }
        })?;
    let failures = failed.saturating_add(omitted);
    if let Some(session) = session {
        *session = resumed;
    } else if failures != 0 {
        // A whole checkout cannot publish the index with an omitted response.
        failed_write(&stats);
    }
    let status = if failed != 0 {
        ExitStatus::Negative
    } else if omitted != 0 {
        ExitStatus::Code(omitted as u8)
    } else {
        ExitStatus::Success
    };
    Ok((stats, status, plan.files.len().saturating_sub(failures)))
}

// Only a file that is certainly the indexed blob may be written back from it,
// and only such a file is then removed without another backup.
#[cfg(test)]
#[test]
fn only_certainly_clean_files_are_backed_by_their_blobs() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::repack::tests::git;
    use std::time::{Duration, SystemTime};
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    let names = ["assumed", "clean", "converted", "linked", "racy", "skipped", "stale"];
    std::fs::write(root.join(".gitattributes"), "converted text eol=crlf\n")?;
    let touch = |name: &str, time| std::fs::File::open(root.join(name)).and_then(|file| file.set_modified(time));
    for name in names {
        std::fs::write(root.join(name), "one\r\n")?;
        touch(name, SystemTime::now() - Duration::from_secs(100))?;
    }
    // Written no earlier than the index: its stat proves nothing.
    touch("racy", SystemTime::now() + Duration::from_secs(1000))?;
    std::fs::hard_link(root.join("linked"), root.join("other"))?;
    git(root, &["add", "--", ".gitattributes", "assumed", "clean", "converted", "linked", "racy", "skipped", "stale"]);
    git(root, &["update-index", "--assume-unchanged", "assumed"]);
    git(root, &["update-index", "--skip-worktree", "skipped"]);
    std::fs::write(root.join("stale"), "two\r\n")?;
    let mut out = std::io::sink();
    let ctx = crate::Context {
        repo: fori_repo::Repository::discover(root, &[])?,
        out: &mut out,
        cwd: root.to_owned(),
        optional_locks: false,
        overrides: Vec::new(),
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    let objects = ctx.objects::<fori_core::Sha1>()?;
    let base = Snapshot::<fori_core::Sha1>::read(&ctx.repo.layout.index_file)?;
    let tree = fori_work::checkout::Worktree::open(root, &ctx.repo.config)?;
    let removals = names.iter().map(|name| RepoPath::new(name.as_bytes())).collect::<Result<Vec<_>>>()?;
    let expected = removals.iter().map(|&name| tree.stat(name)).collect::<Result<Vec<_>>>()?;
    let plan = Plan {
        removals,
        expected,
        prune_only: Vec::new(),
        directories: Vec::new(),
        files: Vec::new(),
        edits: Vec::new(),
    };
    let backed = rollback_blobs(&ctx, &objects, &base, &plan, false)?;
    let clean: Vec<_> = names.iter().zip(&backed.mask).filter(|(_, backed)| **backed).map(|(name, _)| *name).collect();
    assert_eq!(clean, ["clean"]);
    Ok(())
}
