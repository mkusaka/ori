//! Plan removals against one index image. Write the replacement before
//! unlinking anything, and only publish it after the worktree phase.
use crate::{
    Context, ExitStatus, add, output_error, revision,
    stage::{self, Snapshot},
    working,
};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_work::{Cleaner, Untracked};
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
    specs: Vec<Spec>,
    whole_directory: Option<Vec<u8>>,
}

enum Spec {
    Literal { path: Vec<u8>, directory: bool },
    Pattern(fori_repo::Pathspec),
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    use crate::options::Argument::{Flag, Operand};
    let (mut file, mut nul) = (None, false);
    let mut words = Vec::new();
    let mut args = crate::options::Flags::new(args);
    while let Some(arg) = args.next() {
        match arg {
            Flag(b"--cached") => opts.cached = true,
            Flag(b"--sparse") => opts.sparse = true,
            Flag(b"--no-sparse") => opts.sparse = false,
            Flag(b"--pathspec-file-nul") => nul = true,
            Flag(b"--pathspec-from-file") => {
                let Some(value) = args.value() else { return Ok(ExitStatus::Usage) };
                file = Some(std::ffi::OsStr::from_bytes(value));
            }
            Flag(flag) if let Some(value) = flag.strip_prefix(b"--pathspec-from-file=") => {
                file = Some(std::ffi::OsStr::from_bytes(value));
            }
            Flag(b"--ignore-unmatch") => opts.ignore = true,
            Flag(b"n" | b"--dry-run") => opts.dry = true,
            Flag(b"f" | b"--force") => opts.force = true,
            Flag(b"q" | b"--quiet") => opts.quiet = true,
            Flag(b"r") => opts.recursive = true,
            Flag(_) => return Err(Error::unsupported("rm option")),
            Operand(path) => words.push(path.as_bytes()),
        }
    }
    let (mut input, mut decoded) = (Vec::new(), Vec::new());
    add::file_paths(ctx, file, nul, &mut input, &mut decoded, &mut words)?;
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
            path.push(b'/');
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
            let arg = std::ffi::OsStr::from_bytes(word).to_owned();
            let pattern = ctx.repo.config.pathspec(prefix, &[arg])?;
            if pattern.only_negative() || pattern.needs_attributes() {
                return Err(Error::unsupported("rm exclusion or attribute pathspec"));
            }
            opts.specs.push(Spec::Pattern(pattern));
        } else {
            opts.specs.push(Spec::Literal { path: add::normalize(prefix, word)?, directory: word.ends_with(b"/") });
        }
    }
    if opts.specs.is_empty() {
        return Err(Error::invalid("No pathspec was given. Which files should I remove?"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => remove::<Sha1>(ctx, &opts, &words),
        Format::Sha256 => remove::<Sha256>(ctx, &opts, &words),
    }
}

// A pattern matching an entire sparse directory can use its physical
// row. A prefix inside it, or a wildcard that could select only some
// descendants, needs the logical rows even without --sparse.
fn needs_expansion<H: HashKind>(base: &Snapshot<H>, specs: &[Spec]) -> Result<bool> {
    if !base.index.has_sparse_directories() {
        return Ok(false);
    }
    for slot in base.index.slots() {
        let entry = base.index.entry(slot)?;
        if entry.mode != 0o040000 {
            continue;
        }
        for spec in specs {
            match spec {
                Spec::Literal { path, .. } if path.starts_with(entry.path) => return Ok(true),
                Spec::Pattern(pattern) => {
                    for text in pattern.patterns() {
                        let fixed = text.split(|b| matches!(b, b'*' | b'?' | b'[' | b'\\')).next().unwrap_or_default();
                        if fixed.len() > entry.path.len() && fixed.starts_with(entry.path)
                            || entry.path.starts_with(fixed) && !pattern.matches(entry.path, None)?
                        {
                            return Ok(true);
                        }
                    }
                }
                _ => (),
            }
        }
    }
    Ok(false)
}

fn remove<H: HashKind>(ctx: &mut Context<'_>, opts: &Options, words: &[&[u8]]) -> Result<ExitStatus> {
    let root = ctx.root()?.to_owned();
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
    let recollapse = base.sparse_rules(ctx, needs_expansion(&base, &opts.specs)?)?;
    let rebuild = recollapse.is_some() && base.index.cache_tree()?.is_none_or(|tree| tree.valid.is_none());
    if recollapse.is_some() {
        base = crate::sparse_checkout::expand_snapshot(ctx, base)?.0;
        if ctx.repo.config.boolean("advice.sparseindexexpanded", true)? {
            crate::sparse_checkout::expansion_advice(ctx);
        }
    }
    let rules = if !opts.sparse && recollapse.is_none() { crate::sparse_checkout::Rules::open(ctx)? } else { None };
    let rules = recollapse.as_ref().or(rules.as_ref());
    let sparse = base.index.extension(b"sdir").is_some();
    let policy = working::policy(ctx)?;
    let objects = ctx.objects::<H>()?;
    let scan = fori_work::scan(&ctx.repo, &base.index, Untracked::No)?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| objects.read(id, buf).map(|_| ()))?;
    let mut files: Vec<(fori_index::Entry<'_, H>, Option<fori_work::FileStat>, bool)> = Vec::new();
    let mut seen = vec![false; opts.specs.len()];
    let mut skipped = vec![false; opts.specs.len()];
    for (slot, actual) in base.index.slots().zip(&scan.tracked) {
        let entry = base.index.entry(slot)?;
        let mut selected = false;
        // Materializing an excluded file can clear its skip-worktree bit.
        let excluded = !opts.sparse
            && (entry.flags.skip_worktree
                || rules.is_some_and(|r| !r.includes_entry(entry.path, entry.mode == 0o160000)));
        let matches = if excluded { &mut skipped } else { &mut seen };
        for (spec, matched) in opts.specs.iter().zip(matches) {
            match spec {
                Spec::Literal { path, directory } => {
                    // Normalization drops the trailing slash. Never let that turn
                    // a directory-only request into an unlink of a regular file.
                    if *directory && path == entry.path && entry.mode != 0o160000 || !add::matches(path, entry.path) {
                        continue;
                    }
                    if !excluded && !opts.recursive && path != entry.path {
                        return Err(Error::invalid(format!(
                            "not removing '{}' recursively without -r",
                            String::from_utf8_lossy(path)
                        )));
                    }
                }
                Spec::Pattern(pattern) if !pattern.matches(entry.path, None)? => continue,
                Spec::Pattern(pattern) => {
                    if !opts.recursive
                        && let Some(path) = pattern.patterns().next()
                        && (path.len() < entry.path.len() || path.ends_with(b"/"))
                        && !pattern.has_wildcards()
                    {
                        return Err(Error::invalid("not removing directory recursively without -r"));
                    }
                }
            }
            *matched = true;
            selected = true;
        }
        if !selected || excluded {
            continue;
        }
        if entry.mode == 0o040000 {
            return Err(Error::unsupported("rm mixed sparse directory pathspec"));
        }
        let link = entry.mode == 0o160000 && !opts.cached;
        let forced_file = opts.force
            && recollapse.is_none()
            && !entry.flags.skip_worktree
            && entry.mode & 0o170000 == 0o100000
            && actual.is_some_and(|file| file.mode & 0o170000 == 0o100000);
        if (link && (sparse || recollapse.is_some() || entry.flags.skip_worktree))
            || (entry.stage != 0
                && (sparse || (actual.is_some() && !(link || forced_file || opts.cached && opts.force))))
            || actual.is_some_and(|f| !matches!(f.mode & 0o170000, 0o100000 | 0o120000 | 0o040000))
        {
            return Err(Error::unsupported("rm populated conflict, sparse or submodule path"));
        }
        // A conflicted name needs one removal, not one per stage. Forced
        // --cached never touches the worktree; splice saves the stages in REUC.
        if entry.stage != 0
            && let Some((prior, _, _)) = files.last().filter(|(prior, _, _)| prior.path == entry.path)
        {
            if !opts.cached && (prior.mode == 0o160000) != link {
                return Err(Error::unsupported("mixed gitlink conflict"));
            }
            continue;
        }
        if !opts.force && actual.is_some_and(|f| f.mode & 0o170000 == 0o100000) {
            cleaner.preflight(entry.path)?;
        }
        files.push((entry, *actual, false));
    }
    if !opts.ignore && seen.contains(&false) {
        let mut refused = Vec::new();
        for ((matched, excluded), word) in seen.iter().zip(skipped).zip(words) {
            if *matched {
                continue;
            }
            if !excluded {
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
        crate::sparse_checkout::rejected(ctx, &refused)?;
        return Ok(ExitStatus::Failure);
    }
    if files.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if !opts.force {
        let head = revision::head::<H>(&ctx.repo.layout)?;
        stage::changes(&objects, head.id, &base.index, false, |change| {
            if let Ok(i) = files.binary_search_by(|(e, _, _)| e.path.cmp(change.path))
                && let Some(file) = files.get_mut(i)
            {
                file.2 = true;
            }
            Ok(())
        })?;
    }
    // A populated submodule whose recorded tip differs from HEAD needs
    // a child repository check before dropping that staged tip.
    if !opts.force
        && files.iter().any(|(entry, actual, staged)| {
            entry.mode == 0o160000 && *staged && actual.is_some() && (opts.cached || entry.stage == 0)
        })
    {
        return Err(Error::unsupported("rm staged populated submodule"));
    }
    let mut updates = working::Updates::for_image(&base);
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
    working::preflight_racy(&base, &mut cleaner)?;
    let hints = ctx.repo.config.boolean("advice.rmhints", true)?;
    let (mut both, mut cached) = (Vec::new(), Vec::new());
    let gitfile = root.join(".git");
    let linked = opts.cached
        && gitfile.is_file()
        && fori_repo::Repository::resolve_child_git_dir(&root)?.as_ref() == Some(&ctx.repo.layout.git_dir);
    let reservation = working::LockedIndex::reserve(ctx, &base)?;
    let mut data = Vec::new();
    let mut names = Vec::new();
    let mut plan = Vec::with_capacity(files.len());
    for (entry, actual, staged) in files {
        if !opts.force
            && let Some(file) = actual
            // A directory replacing a tracked file is never a blob to hash.
            // The worktree phase uses unlinkat without REMOVEDIR, so a
            // directory fails safely without deleting anything inside it.
            && file.mode & 0o170000 != 0o040000
            && (!opts.cached || staged)
        {
            let read = cleaner.read(entry.path, &file, &mut data)?;
            let modified = working::mode(&read.stat, Some(entry.mode), policy)? != entry.mode
                || hash_object(ObjectKind::Blob, &data)? != entry.id;
            if modified && staged {
                if !opts.cached || !entry.flags.intent_to_add {
                    both.push(entry.path);
                }
            } else if !opts.cached {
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
        plan.push((start..names.len(), actual));
    }
    drop(cleaner);
    if !both.is_empty() || !cached.is_empty() || !local.is_empty() {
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
    if !opts.quiet {
        for (range, _) in &plan {
            let name = names.get(range.clone()).ok_or_else(|| Error::corrupt("removal path"))?;
            for part in [b"rm '".as_slice(), name, b"'\n"] {
                ctx.out.write_all(part).map_err(output_error)?;
            }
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
            return Ok(ExitStatus::Success);
        }
        checked.publish_after(ctx, || {
            // A concurrent deinit can disconnect the checkout while we hold its index lock.
            if linked && fori_repo::Repository::resolve_child_git_dir(&root)?.as_ref() != Some(&ctx.repo.layout.git_dir)
            {
                return Err(Error::invalid("worktree disconnected during cached removal"));
            }
            if !opts.cached {
                // Git builtin/rm.c:403: a missing file is a successful removal.
                // After the first success we must publish even if a later unlink fails.
                for (i, (range, actual)) in plan.into_iter().enumerate() {
                    if let Some(file) = actual {
                        let name = names.get(range).ok_or_else(|| Error::corrupt("removal path"))?;
                        let removed = crate::work_path::remove(&root, name, file, &ctx.repo.layout.prefix);
                        if i == 0
                            && let Err(err) = removed
                        {
                            if let fori_core::Reason::Io { action: "remove", source, .. } = err.reason() {
                                let message = source.to_string();
                                let reason =
                                    message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
                                return Err(Error::invalid(format!(
                                    "git rm: '{}': {reason}",
                                    String::from_utf8_lossy(name)
                                )));
                            }
                            return Err(err);
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(ExitStatus::Success)
}
