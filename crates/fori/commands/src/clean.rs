//! Plan only from the untracked listing. Never recursively unlink a directory:
//! a nested repository or an ignored file may survive inside it.
mod dirs;
mod interactive;
use crate::{Context, ExitStatus, add, output_error, stage::Snapshot, work_path};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_work::{FileStat, Untracked};
use rustix::fs::{self, AtFlags};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options {
    dry: bool,
    quiet: bool,
    dirs: bool,
    all: bool,
    ignored: bool,
    force: u8,
    /// Literal names, and whether each was given as "name/" and so never means a file.
    specs: Vec<(Vec<u8>, bool)>,
    excludes: Option<fori_repo::Ignore>,
    interactive: bool,
    patterns: Option<fori_repo::Pathspec>,
}

impl Options {
    fn implicit(&self) -> bool {
        self.patterns.is_none() && self.specs.is_empty()
    }
    fn selected(&self, name: &[u8], directory: bool) -> Result<bool> {
        if self.specs.iter().any(|(spec, tree)| add::matches(spec, name) && (directory || !tree || spec != name)) {
            return Ok(true);
        }
        self.patterns.as_ref().map_or(Ok(false), |set| set.matches(name, None))
    }
    fn excluded(&self, path: &[u8]) -> bool {
        self.excludes.as_ref().and_then(|rules| rules.check(path, false)).is_some_and(|m| m.ignored)
    }
    fn exclude(&mut self, ctx: &Context<'_>, pattern: &[u8]) -> Result<()> {
        // Keep exclusions component-local: a path-relative or negative rule
        // would require descending into otherwise excluded directories.
        if pattern.is_empty() || !pattern.iter().all(|b| b.is_ascii_alphanumeric() || b"._-*?".contains(b)) {
            return Err(Error::unsupported("clean exclude pattern"));
        }
        let fold = ctx.repo.config.boolean("core.ignorecase", false)?;
        self.excludes.get_or_insert_with(|| fori_repo::Ignore::new(fold)).push(b"", "-e".into(), pattern);
        Ok(())
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    use crate::options::Argument::{Flag, Operand};
    let mut protected = false;
    let mut patterns = Vec::new();
    let mut args = crate::options::Flags::new(args);
    while let Some(arg) = args.next() {
        match arg {
            Flag(b"f" | b"--force") => opts.force = opts.force.saturating_add(1),
            Flag(b"n" | b"--dry-run") => opts.dry = true,
            Flag(b"q" | b"--quiet") => opts.quiet = true,
            Flag(b"i" | b"--interactive") => opts.interactive = true,
            Flag(b"--no-interactive") => opts.interactive = false,
            Flag(b"e" | b"--exclude") => {
                opts.exclude(ctx, args.value().ok_or_else(|| Error::invalid("missing clean exclude"))?)?
            }
            Flag(flag) if let Some(pattern) = flag.strip_prefix(b"--exclude=") => opts.exclude(ctx, pattern)?,
            Flag(b"d") => opts.dirs = true,
            Flag(b"x") => opts.all = true,
            Flag(b"X") => opts.ignored = true,
            Flag(_) => return Err(Error::unsupported("clean option")),
            Operand(arg) => {
                let word = arg.as_bytes();
                // A literal .git component can never be an untracked candidate.
                // Remember the exclusion: an empty selection must not mean all.
                if word.split(|&b| b == b'/').any(|part| part.eq_ignore_ascii_case(b".git")) {
                    protected = true;
                    continue;
                }
                let directory = word.ends_with(b"/");
                if word.starts_with(b"/") {
                    let tail = std::path::Path::new(arg)
                        .strip_prefix(ctx.root()?)
                        .map_err(|_| Error::invalid("path outside repository"))?;
                    let name = add::normalize(
                        b"",
                        if tail.as_os_str().is_empty() { b"." } else { tail.as_os_str().as_bytes() },
                    )?;
                    opts.specs.push((name, directory));
                } else if ctx.repo.config.pathspec_defaults.icase()?
                    || word == b":/"
                    || !word.starts_with(b":") && word.iter().any(|b| b"*?[\\".contains(b))
                {
                    patterns.push(arg.clone());
                } else {
                    opts.specs.push((add::normalize(&ctx.repo.layout.prefix, word)?, directory));
                }
            }
        }
    }
    if !patterns.is_empty() {
        opts.patterns = Some(ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &patterns)?);
    }
    if opts.all && opts.ignored {
        return Err(Error::invalid("options '-x' and '-X' cannot be used together"));
    }
    if opts.force > 1 && (protected || opts.ignored || opts.interactive) {
        return Err(Error::unsupported("recursive clean of nested repositories"));
    }
    if !opts.dry && !opts.interactive && opts.force == 0 && ctx.repo.config.boolean("clean.requireforce", true)? {
        return Err(Error::invalid("clean.requireForce is true and -f not given: refusing to clean"));
    }
    if protected && opts.implicit() {
        return Ok(ExitStatus::Success);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => clean::<Sha1>(ctx, &opts),
        Format::Sha256 => clean::<Sha256>(ctx, &opts),
    }
}

fn clean<H: HashKind>(ctx: &mut Context<'_>, opts: &Options) -> Result<ExitStatus> {
    let root = ctx.root()?.to_owned();
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    // Sparse directories must go through the scan: tracked::sparse checks
    // that every collapsed subtree is absent before treating files as untracked.
    // An unreadable untracked directory cannot be enumerated. For a single
    // explicit root with ignores disabled, rmdir can still prove emptiness
    // atomically. Never infer that descendants are safe to remove.
    if opts.all
        && base.index.extension(b"sdir").is_none()
        && !opts.interactive
        && opts.excludes.is_none()
        && opts.patterns.is_none()
        && !opts.dry
        && let [(name, _)] = opts.specs.as_slice()
        && !name.is_empty()
        && !name.contains(&b'/')
        && ctx.repo.layout.prefix.is_empty()
        && base.index.conflicts().next().is_none()
        && base.index.cursor().get(name, 0)?.is_none()
        && base.index.directory(&[name.as_slice(), b"/"].concat()).is_empty()
        && let Some(dir) = dirs::unreadable(&root, name)?
    {
        if !base.unchanged(&ctx.repo.layout.index_file) {
            return Err(Error::invalid("index changed during clean"));
        }
        let mut one = vec![dir];
        if dirs::protect_cwd(&mut one)? {
            if !opts.quiet {
                ctx.out.write_all(b"Refusing to remove current working directory\n").map_err(output_error)?;
            }
            return Ok(ExitStatus::Success);
        }
        for dir in one {
            dir.remove(&root)?;
        }
        if !opts.quiet {
            let mut line = b"Removing ".to_vec();
            fori_diff::quote_path(&mut line, &[name.as_slice(), b"/"].concat(), quote);
            line.push(b'\n');
            ctx.out.write_all(&line).map_err(output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    // An absent skip-worktree ignore file still protects untracked files.
    // Load the fallback before planning even a single removal.
    let mut rules = fori_repo::Ignore::default();
    if !opts.all {
        rules = fori_repo::Ignore::open(&ctx.repo)?;
        let mut cursor = base.index.cursor();
        let mut data = Vec::new();
        while let Some(e) = cursor.advance()? {
            if !e.flags.skip_worktree || e.stage != 0 || !(e.path == b".gitignore" || e.path.ends_with(b"/.gitignore"))
            {
                continue;
            }
            let path = std::ffi::OsStr::from_bytes(e.path);
            if fori_work::Cleaner::new(&ctx.repo, &base.index)?.stat(e.path)?.is_some() {
                continue;
            }
            data.clear();
            if ctx.objects::<H>()?.read(&e.id, &mut data)? != fori_core::ObjectKind::Blob {
                return Err(Error::corrupt("non-blob ignore file"));
            }
            rules.push(e.path.strip_suffix(b"/.gitignore").unwrap_or_default(), path.into(), &data);
        }
    }
    // A pattern without a fixed prefix can match anywhere.
    let mut prefixes: Vec<_> = opts.specs.iter().map(|(name, _)| name.clone()).collect();
    if let Some(spec) = &opts.patterns {
        match spec.literal_prefixes().filter(|_| !spec.needs_attributes()) {
            Some(more) => prefixes.extend(more),
            None => prefixes.clear(),
        }
    }
    let scope = if opts.excludes.is_none() {
        fori_work::ScanScope::new(&ctx.repo, &base.index, &prefixes)?
    } else {
        fori_work::ScanScope::default()
    };
    let filtered = || {
        fori_work::scan_scoped_with_ignore(&ctx.repo, &base.index, Untracked::All, rules.clone(), scope)
            .map(|(scan, _)| scan)
    };
    let list = if opts.all
        && let Some(excludes) = &opts.excludes
    {
        fori_work::scan_excluding(&ctx.repo, &base.index, excludes.clone())?
    } else if opts.all || opts.ignored {
        fori_work::scan_scoped(&ctx.repo, &base.index, Untracked::Unfiltered, scope)?
    } else {
        filtered()?
    };
    let ordinary = opts.ignored.then(filtered).transpose()?;
    let visible: Vec<_> = ordinary.iter().flat_map(|s| s.untracked.iter()).collect();
    let prefix = ctx.repo.layout.prefix.as_slice();
    let mut plan = Vec::new();
    let mut linked = std::collections::BTreeSet::new();
    let mut nested = std::collections::BTreeSet::new();
    let mut found = work_path::Siblings::default();
    for name in list.untracked.iter() {
        if let Some(repo) = name.strip_suffix(b"/") {
            nested.insert(repo);
            if opts.force > 1
                && opts.excludes.is_some()
                && !opts.excluded(repo)
                && (opts.implicit() || opts.selected(name, true)? || opts.selected(repo, true)?)
            {
                return Err(Error::unsupported("exclusions inside nested repository"));
            }
            continue;
        }
        if (opts.implicit() && !name.starts_with(prefix))
            || (if opts.excluded(name) { !opts.ignored } else { visible.binary_search(&name).is_ok() })
        {
            continue;
        }
        if !opts.implicit() && !opts.selected(name, false)? {
            continue;
        }
        if !opts.dirs
            && opts.implicit()
            && let Some(i) = name.iter().rposition(|&b| b == b'/')
            && let Some(dir) = name.get(..=i)
            && dir != prefix
            && base.index.directory(dir).is_empty()
        {
            continue;
        }
        let (dir, leaf) = found.parent(&root, name)?;
        let stat = fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| Error::io("stat", leaf, e.into()))?;
        let file = FileStat::from(stat);
        if !matches!(file.mode & 0o170000, 0o120000 | 0o100000) {
            return Err(Error::unsupported("special untracked file"));
        }
        // Unlinking one name changes ctime for all its aliases. A second
        // planned alias would then fail the identity check after a removal.
        if file.nlink > 1 && !linked.insert((i128::from(stat.st_dev), stat.st_ino)) {
            return Err(Error::unsupported("multiple clean targets for one inode"));
        }
        plan.push((name, file));
    }
    let mut dirs = dirs::plan(ctx, opts, &base, &plan, &rules, &nested, scope)?;
    let protected = dirs::protect_cwd(&mut dirs)?;
    if dirs.iter().flat_map(dirs::Directory::links).any(|id| !linked.insert(id)) {
        return Err(Error::unsupported("multiple clean targets for one inode"));
    }
    let mut reports: Vec<_> =
        plan.iter().map(|(path, _)| (*path, false)).chain(dirs.iter().map(|d| (d.name.as_slice(), true))).collect();
    reports.sort_unstable();
    // A collapsed directory could have appeared during enumeration. Its
    // children are not explicit index entries, so never unlink from that plan.
    if !reports.is_empty() && base.index.has_sparse_directories() {
        let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
        for slot in base.index.slots() {
            if let Some(dir) = base.index.path(slot)?.strip_suffix(b"/")
                && cleaner.stat_cached(dir)?.is_some()
            {
                return Err(Error::unsupported("materialized sparse directory"));
            }
        }
    }
    if !base.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed during clean"));
    }
    let picks = if opts.interactive {
        let selected = interactive::choose(ctx, &root, &reports, quote)?;
        if !base.unchanged(&ctx.repo.layout.index_file) {
            return Err(Error::invalid("index changed during clean"));
        }
        Some(selected)
    } else {
        None
    };
    let chosen = |name: &[u8]| picks.as_ref().is_none_or(|selected| interactive::contains(selected, name));
    reports.retain(|(name, _)| chosen(name));
    if !opts.dry {
        let mut files = work_path::Siblings::default();
        for (name, file) in plan {
            if chosen(name) {
                files.remove(&root, name, file, name, b"")?;
            }
        }
        for directory in &dirs {
            if chosen(&directory.name) {
                directory.remove(&root)?;
            }
        }
    }
    if !opts.quiet {
        if protected {
            ctx.out
                .write_all(if opts.dry {
                    b"Would refuse to remove current working directory\n"
                } else {
                    b"Refusing to remove current working directory\n"
                })
                .map_err(output_error)?;
        }
        let mut line = Vec::new();
        let mut reported = None;
        for (name, directory) in reports {
            if reported.is_some_and(|parent| add::matches(parent, name)) {
                continue;
            }
            if directory {
                reported = Some(name);
            }
            line.clear();
            line.extend_from_slice(if opts.dry { b"Would remove " } else { b"Removing " });
            let mut relative = crate::rev_parse::relative(&ctx.cwd, &root.join(std::ffi::OsStr::from_bytes(name)));
            if directory {
                relative.push(b'/');
            }
            fori_diff::quote_path(&mut line, &relative, quote);
            line.push(b'\n');
            ctx.out.write_all(&line).map_err(output_error)?;
        }
    }
    Ok(ExitStatus::Success)
}
