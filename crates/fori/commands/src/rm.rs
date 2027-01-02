//! Plan removals against one index image. Write the replacement before
//! unlinking anything, and only publish it after the worktree phase.
mod batch;

use crate::{Context, ExitStatus, add, output_error, revision, stage::Snapshot, working};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_repo::{PathMatch, Pathspec};
use fori_work::Untracked;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options {
    force: bool,
    cached: bool,
    dry: bool,
    quiet: bool,
    recursive: bool,
    sparse: bool,
    ignore: bool,
    whole_directory: Option<Vec<u8>>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    use crate::options::Argument::{Flag, Operand};
    let mut file = add::PathFile::default();
    let mut words = Vec::new();
    const NAMES: &[&[u8]] = &[
        b"dry-run",
        b"quiet",
        b"cached",
        b"force",
        b"ignore-unmatch",
        b"sparse",
        b"pathspec-from-file",
        b"pathspec-file-nul",
    ];
    let mut args = crate::options::Flags::with_dash_operand(args);
    loop {
        if args.path_typo(NAMES) {
            return Ok(ExitStatus::Usage);
        }
        let Some(arg) = args.next_with_end_of_options() else { break };
        let (flag, positive) = match arg {
            Operand(path) => {
                words.push(path.as_bytes());
                continue;
            }
            Flag(b"h" | b"--help" | b"--help-all") => return crate::help::usage(ctx.out, b"rm"),
            Flag([b'-', b'-', long @ ..]) => {
                let Some((name, positive)) = crate::options::long_option(long, NAMES)? else {
                    return crate::help::usage_error(b"rm");
                };
                let inline = long.splitn(2, |&b| b == b'=').nth(1);
                if name == b"pathspec-from-file" && positive {
                    let Some(value) = inline.or_else(|| args.value()) else {
                        eprintln!("error: option `pathspec-from-file' requires a value");
                        return Ok(ExitStatus::Usage);
                    };
                    file.source(ctx, value)?;
                    continue;
                }
                if inline.is_some() {
                    return crate::options::no_value(name, positive);
                }
                (name, positive)
            }
            Flag(short) => (short, true),
        };
        match flag {
            b"cached" => opts.cached = positive,
            b"sparse" => opts.sparse = positive,
            b"pathspec-file-nul" => file.nul = positive,
            // A negated filename option leaves an earlier source in effect.
            b"pathspec-from-file" => (),
            b"ignore-unmatch" => opts.ignore = positive,
            b"n" | b"dry-run" => opts.dry = positive,
            b"f" | b"force" => opts.force = positive,
            b"q" | b"quiet" => opts.quiet = positive,
            b"r" => opts.recursive = true,
            _ => {
                eprintln!("error: unknown switch `{}'", String::from_utf8_lossy(flag));
                return crate::help::usage_error(b"rm");
            }
        }
    }
    // PATHSPEC_PREFER_CWD supplies a path before the file/operand conflict check.
    let implicit = words.is_empty() && !ctx.repo.layout.prefix.is_empty();
    if implicit {
        words.push(b".");
    }
    let (mut input, mut decoded) = (Vec::new(), Vec::new());
    file.append(ctx, &mut input, &mut decoded, &mut words)?;
    let defaults = ctx.repo.config.pathspec_defaults.resolved()?;
    let literal = defaults.literal == Some(true);
    // A literal recursive removal and a plain directory/* can both
    // consume one sparse-directory row without reading its children.
    if opts.sparse
        && let [word] = words.as_slice()
        && !word.starts_with(b":")
        && !word.starts_with(b"/")
        && !(literal || defaults.glob || defaults.noglob || defaults.icase)
        && let Some(dir) = word.strip_suffix(b"/*").or_else(|| opts.recursive.then_some(*word))
        && !dir.iter().any(|b| matches!(b, b'*' | b'?' | b'[' | b'\\'))
    {
        let mut path = add::normalize(&ctx.repo.layout.prefix, dir)?;
        if !path.is_empty() {
            if !path.ends_with(b"/") {
                path.push(b'/');
            }
            opts.whole_directory = Some(path);
        }
    }
    for &word in &words {
        if word.is_empty() {
            return Err(Error::invalid(
                "empty string is not a valid pathspec. please use . instead if you meant to match all paths",
            ));
        }
        let prefix = &ctx.repo.layout.prefix;
        let wildcard = word.iter().any(|b| matches!(b, b'*' | b'?' | b'['));
        if literal || word.starts_with(b":") || wildcard || defaults.icase {
            // Under literal pathspec policy a wildcard-looking directory
            // still needs -r. Never let a pattern bypass that protection.
            if !opts.recursive && wildcard && word.split(|&b| b == b'/').any(|part| part == b"..") {
                return Err(Error::unsupported("rm pattern with literal policy or parent traversal"));
            }
        } else {
            add::normalize(prefix, word)?;
        }
    }
    if words.is_empty() {
        return Err(Error::invalid("No pathspec was given. Which files should I remove?"));
    }
    let mut args: Vec<_> = words.iter().map(|w| std::ffi::OsStr::from_bytes(w).to_owned()).collect();
    let prefix = &ctx.repo.layout.prefix;
    let mut spec = ctx.repo.config.pathspec(prefix, &args)?;
    // Diagnostics use the original prefix, not its relative spelling.
    let implicit_name = implicit.then(|| prefix.clone());
    if let Some(name) = &implicit_name {
        words.clear();
        words.push(name);
    }
    if spec.only_negative() {
        // PATHSPEC_PREFER_CWD: implicit inclusion is relative to the caller,
        // never the entire repository when invoked below the root.
        words.push(b".");
        args.push(".".into());
        spec = ctx.repo.config.pathspec(prefix, &args)?;
    }
    if spec.needs_attributes()
        && (std::env::var_os("GIT_ATTR_SOURCE").is_some() || ctx.repo.config.raw("attr.tree").is_some())
    {
        return Err(Error::unsupported("rm alternate attribute source"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => remove::<Sha1>(ctx, &opts, &words, &spec),
        Format::Sha256 => remove::<Sha256>(ctx, &opts, &words, &spec),
    }
}

// A pattern matching an entire sparse directory can use its physical
// row. A prefix inside it, or a wildcard that could select only some
// descendants, needs the logical rows even without --sparse.
fn needs_expansion<H: HashKind>(base: &Snapshot<H>, spec: &Pathspec) -> Result<bool> {
    if !base.index.has_sparse_directories() {
        return Ok(false);
    }
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        if entry.mode == 0o040000 && spec.needs_expansion(entry.path) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn remove<H: HashKind>(ctx: &mut Context<'_>, opts: &Options, words: &[&[u8]], spec: &Pathspec) -> Result<ExitStatus> {
    let root = ctx.root()?.to_owned();
    // -C changes path resolution, not the directory occupied by the caller.
    let cwd = std::env::current_dir().map_err(|e| Error::io("get working directory", ".", e))?;
    let keep = cwd.strip_prefix(&root).map_or(b"".as_slice(), |p| p.as_os_str().as_bytes());
    if let Some(dir) = &opts.whole_directory
        && ctx.repo.config.boolean("index.sparse", false)?
    {
        let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if base.index.extension(b"sdir").is_some()
            && base.index.cursor().get(dir, 0)?.is_some_and(|entry| entry.mode == 0o040000 && entry.flags.skip_worktree)
        {
            let path = dir.strip_suffix(b"/").ok_or_else(|| Error::invalid("sparse directory"))?;
            let tree = fori_work::checkout::Worktree::open(&root, &ctx.repo.config)?;
            if tree.stat(fori_core::RepoPath::new(path)?)?.is_none() {
                let mut updates = working::Updates::for_image(&base);
                updates.push(dir, working::Action::Remove);
                let checked = working::LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
                if !opts.quiet {
                    for part in [b"rm '".as_slice(), dir, b"'\n"] {
                        ctx.out.write_all(part).map_err(output_error)?;
                    }
                }
                if !opts.dry {
                    checked.publish(ctx)?;
                }
                return Ok(ExitStatus::Success);
            }
        }
    }
    let mut base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if spec.has_object_mode()
        && (base.index.has_sparse_directories() || ctx.repo.config.boolean("core.sparsecheckout", false)?)
    {
        return Err(Error::unsupported("rm object-mode pathspec in sparse checkout"));
    }
    let expand = base.index.has_sparse_directories()
        && (spec.needs_attributes()
            || spec.has_exclusions()
            || needs_expansion(&base, spec)?
            || crate::sparse_checkout::materialized_directory(ctx, &base)?);
    let recollapse = base.sparse_rules(ctx, expand)?;
    let rebuild = recollapse.is_some() && base.index.cache_tree()?.is_none_or(|tree| tree.valid.is_none());
    if recollapse.is_some() {
        base = crate::sparse_checkout::expand_snapshot(ctx, base)?.0;
        if crate::advice(&ctx.repo.config, "advice.sparseindexexpanded")? {
            crate::sparse_checkout::expansion_advice(ctx);
        }
    }
    let rules = if !opts.sparse && recollapse.is_none() { crate::sparse_checkout::Rules::open(ctx)? } else { None };
    let rules = recollapse.as_ref().or(rules.as_ref());
    let sparse = base.index.extension(b"sdir").is_some();
    let policy = working::policy(ctx)?;
    let timestamp = base.timestamp();
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut updates = working::Updates::for_image(&base);
    #[derive(PartialEq)]
    enum Check {
        Modified,
        Unrefreshed,
        Refresh,
    }
    let check = |entry: &fori_index::Entry<'_, H>, file: &fori_work::FileStat| {
        use fori_index::Comparison;
        let comparison = entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty, false);
        if entry.flags.intent_to_add || matches!(comparison, Comparison::ModeChanged | Comparison::TypeChanged) {
            Check::Modified
        } else if entry.flags.assume_valid
            || entry.flags.skip_worktree
            || comparison == Comparison::Clean && !entry.stat.is_racy(entry.mode, timestamp, policy.nanoseconds)
        {
            Check::Unrefreshed
        } else {
            Check::Refresh
        }
    };
    let objects = ctx.objects::<H>()?;
    let plan = fori_work::ScanPlan::paths(&ctx.repo, &base.index, spec)?;
    let scan = fori_work::scan_scoped(&ctx.repo, &base.index, Untracked::No, plan.scope())?;
    let mut source = crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &base.index, |id, buf| {
        objects.read(id, buf).map(|_| ())
    })?;
    let mut files: Vec<(fori_index::Entry<'_, H>, Option<fori_work::FileStat>, bool)> = Vec::new();
    let mut reported = Vec::new();
    let mut seen = vec![None; words.len()];
    let mut skipped = vec![None; words.len()];
    let mut collapsed = false;
    for (slot, actual) in base.index.slots().zip(&scan.tracked) {
        if !plan.selected(slot) {
            continue;
        }
        let entry = base.index.entry(slot)?;
        // Materializing an excluded file can clear its skip-worktree bit.
        let excluded = !opts.sparse
            && (entry.flags.skip_worktree
                || rules.is_some_and(|r| !r.includes_entry(entry.path, entry.mode == 0o160000)));
        let matches = if excluded { &mut skipped } else { &mut seen };
        let attrs = if spec.needs_attributes() {
            Some(source.resolve_entry(spec, entry.path, entry.mode == 0o160000)?)
        } else {
            None
        };
        if !spec.match_index(entry.path, entry.mode == 0o160000, attrs.as_ref(), matches)? || excluded {
            continue;
        }
        if entry.mode == 0o040000 {
            // Check the argument's -r requirement before refusing a mixed plan.
            collapsed = true;
            continue;
        }
        let link = entry.mode == 0o160000 && !opts.cached;
        let conflict_file = recollapse.is_none()
            && !entry.flags.skip_worktree
            && matches!(entry.mode & 0o170000, 0o100000 | 0o120000)
            && (opts.cached || actual.is_some_and(|file| matches!(file.mode & 0o170000, 0o100000 | 0o120000)));
        if (link && (sparse || recollapse.is_some() || entry.flags.skip_worktree))
            || (entry.stage != 0
                && (sparse || (actual.is_some() && !(link || conflict_file || opts.cached && opts.force))))
            || actual.is_some_and(|f| !matches!(f.mode & 0o170000, 0o100000 | 0o120000 | 0o040000))
        {
            return Err(Error::unsupported("rm populated conflict, sparse or submodule path"));
        }
        // One removal per conflicted name; splice saves all stages in REUC.
        if entry.stage != 0
            && let Some((prior, _, _)) = files.last().filter(|(prior, _, _)| prior.path == entry.path)
        {
            if !opts.cached && (prior.mode == 0o160000) != link {
                return Err(Error::unsupported("mixed gitlink conflict"));
            }
            if !opts.quiet {
                reported.push(entry.path);
            }
            continue;
        }
        if !opts.quiet {
            reported.push(entry.path);
        }
        if entry.stage == 0
            && let Some(file) = actual
            && file.mode & 0o170000 == 0o100000
            && check(&entry, file) == Check::Refresh
        {
            source.cleaner.preflight(entry.path)?;
        }
        // Removed rows cannot need smudging when the replacement index is written.
        if entry.stat.is_racy(entry.mode, timestamp, policy.nanoseconds) {
            updates.compared(slot);
        }
        files.push((entry, *actual, false));
    }
    let mut cleaner = source.cleaner;
    let mut refused = Vec::new();
    for ((matched, excluded), word) in seen.into_iter().zip(skipped).zip(words) {
        if matched == Some(PathMatch::Recursive) && !opts.recursive {
            return Err(Error::invalid(format!(
                "not removing '{}' recursively without -r",
                String::from_utf8_lossy(word)
            )));
        }
        if matched.is_none() && !opts.ignore {
            if excluded.is_none() {
                return Err(Error::invalid(format!(
                    "pathspec '{}' did not match any files",
                    String::from_utf8_lossy(word)
                )));
            }
            if !refused.is_empty() {
                refused.push(b'\n');
            }
            refused.extend_from_slice(word);
        }
    }
    let status = if refused.is_empty() {
        ExitStatus::Success
    } else {
        crate::sparse_checkout::rejected(ctx, &refused)?;
        ExitStatus::Failure
    };
    if collapsed {
        return Err(Error::unsupported("rm mixed sparse directory pathspec"));
    }
    if files.is_empty() {
        return Ok(status);
    }
    if !opts.force {
        let head = revision::head::<H>(&ctx.repo.layout)?;
        // rm compares the actual index entry with HEAD, not the porcelain diff.
        let trees = crate::show::Trees::new(&objects);
        let tree = head.id.map(|id| trees.parent_tree(id)).transpose()?;
        fori_diff::staged(&trees, tree, &base.index, fori_diff::Intent::Show, |change| {
            if let Ok(i) = files.binary_search_by(|(e, _, _)| e.path.cmp(change.path))
                && let Some(file) = files.get_mut(i)
            {
                file.2 = true;
            }
            Ok(())
        })?;
    }
    let mut both = Vec::new();
    if !opts.force {
        for (entry, actual, staged) in &files {
            if entry.mode != 0o160000 || !*staged || actual.is_none() || !opts.cached && entry.stage != 0 {
                continue;
            }
            // bad_to_remove_submodule rejects an embedded git directory
            // without running child status. Never discard its staged tip.
            if opts.cached
                && root
                    .join(std::ffi::OsStr::from_bytes(entry.path))
                    .join(".git")
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir())
            {
                both.push(entry.path);
            } else {
                return Err(Error::unsupported("rm staged populated submodule"));
            }
        }
    }
    let mut local = Vec::new();
    let link = if !opts.cached && files.iter().any(|(entry, _, _)| entry.mode == 0o160000) {
        let (entry, manifest) = match files.as_slice() {
            [(entry, _, _)] => (entry, None),
            [a, b] => {
                let (file, link) = if a.0.mode == 0o160000 { (b, a) } else { (a, b) };
                if file.0.path != b".gitmodules" || file.0.stage != 0 || file.1.is_none() {
                    return Err(Error::unsupported("combined submodule and file removal"));
                }
                (&link.0, file.1)
            }
            _ => return Err(Error::unsupported("combined submodule and file removal")),
        };
        if cleaner.would_convert(b".gitmodules")? {
            return Err(Error::unsupported("converted .gitmodules"));
        }
        let target = base.index.cursor().get(entry.path, 2)?.unwrap_or(*entry);
        let link = crate::effects::remove_link::Removal::plan(ctx, &base, target, opts.force, manifest, &mut updates)?;
        if link.is_none() {
            local.push(entry.path);
        }
        link
    } else {
        None
    };
    // A dry run refreshes its targets but never writes or smudges surviving rows.
    if !opts.dry {
        working::preflight_racy(&base, &mut cleaner)?;
    }
    let mut cached = Vec::new();
    let gitfile = root.join(".git");
    let linked = opts.cached
        && gitfile.is_file()
        && fori_repo::Repository::resolve_child_git_dir(&root)?.as_ref() == Some(&ctx.repo.layout.git_dir);
    let reservation = working::LockedIndex::reserve(ctx, &base)?;
    let mut data = Vec::new();
    let mut names = Vec::new();
    let mut plan = Vec::with_capacity(files.len());
    for (entry, actual, staged) in files {
        // Removing an unmerged file resolves it; no stage is a clean worktree baseline.
        if entry.stage == 0
            && let Some(file) = actual
            && file.mode & 0o170000 != 0o040000
        {
            let protect = !opts.force && (!opts.cached || staged);
            let regular = file.mode & 0o170000 == 0o100000;
            // Git refreshes even forced and cached removals before checking local changes.
            let action = check(&entry, &file);
            let modified = if action == Check::Modified {
                true
            } else if !(protect || regular && action == Check::Refresh && cleaner.would_convert(entry.path)?) {
                false
            } else if regular
                && action == Check::Unrefreshed
                && let fori_repo::Attribute::Value(driver) = cleaner.attributes(entry.path, false)?.get(b"filter")
                && ctx.repo.policies()?.conversion.driver(driver).is_some()
            {
                // A clean filter can legitimately change the blob. Trust only the
                // complete, non-racy stat here, never a relaxed match or flag alone.
                let unchanged = entry.stat == file.stat
                    && !entry.stat.is_racy(entry.mode, timestamp, policy.nanoseconds)
                    && (entry.stat.size != 0 || entry.id == empty);
                !unchanged
                    && (cleaner.read_raw_stat(entry.path, &mut data)? != Some(file)
                        || hash_object(ObjectKind::Blob, &data)? != entry.id)
            } else {
                let read = cleaner.read(entry.path, &file, &mut data)?;
                working::mode(&read.stat, Some(entry.mode), policy)? != entry.mode
                    || hash_object(ObjectKind::Blob, &data)? != entry.id
            };
            if protect && modified && staged {
                if !opts.cached || !entry.flags.intent_to_add {
                    both.push(entry.path);
                }
            } else if protect && !opts.cached {
                if staged {
                    cached.push(entry.path);
                }
                if modified {
                    local.push(entry.path);
                }
            }
        }
        updates.push(entry.path, working::Action::Remove);
        let start = names.len();
        names.extend_from_slice(entry.path);
        plan.push(batch::Target { name: start..names.len(), actual });
    }
    drop(cleaner);
    if !both.is_empty() || !cached.is_empty() || !local.is_empty() {
        let hints = crate::advice(&ctx.repo.config, "advice.rmhints")?;
        // Git builtin/rm.c:check_local_mod groups errors by how data would be lost.
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        let keep = "(use --cached to keep the file, or -f to force removal)";
        for (paths, description, advice) in [
            (both, "staged content different from both the\nfile and the HEAD", "(use -f to force removal)"),
            (cached, "changes staged in the index", keep),
            (local, "local modifications", keep),
        ] {
            if paths.is_empty() {
                continue;
            }
            let noun = if paths.len() == 1 { "file has" } else { "files have" };
            let _ = writeln!(err, "error: the following {noun} {description}:");
            for path in paths {
                let _ = err.write_all(b"    ");
                let _ = err.write_all(path);
                let _ = err.write_all(b"\n");
            }
            if hints {
                let _ = writeln!(err, "{advice}");
            }
        }
        return Ok(ExitStatus::Failure);
    }
    for name in reported {
        for part in [b"rm '".as_slice(), name, b"'\n"] {
            ctx.out.write_all(part).map_err(output_error)?;
        }
    }
    if !opts.dry {
        let mut checked = reservation.bind(base)?.check(ctx, updates)?;
        if let Some(rules) = recollapse {
            if rebuild {
                checked.store_expanded_tree(&objects)?;
            }
            checked.recollapse(ctx, &rules)?;
        }
        if let Some(removal) = link {
            removal.publish(ctx, &objects, checked)?;
            return Ok(status);
        }
        let mut partial = None;
        checked.publish_after(ctx, || {
            // A concurrent deinit can disconnect the checkout while we hold its index lock.
            if linked && fori_repo::Repository::resolve_child_git_dir(&root)?.as_ref() != Some(&ctx.repo.layout.git_dir)
            {
                return Err(Error::invalid("worktree disconnected during cached removal"));
            }
            if !opts.cached {
                partial = batch::remove(&root, &names, &mut plan, keep)?;
            }
            Ok(())
        })?;
        if let Some(err) = partial {
            return Err(err);
        }
    }
    Ok(status)
}
