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
    excludes: Option<fori_repo::Ignore>,
    interactive: bool,
    patterns: Option<fori_repo::Pathspec>,
}

impl Options {
    fn implicit(&self) -> bool {
        self.patterns.is_none()
    }
    fn excluded(&self, path: &[u8]) -> bool {
        self.excludes.as_ref().and_then(|rules| rules.check(path, false)).is_some_and(|m| m.ignored)
    }
    fn exclude(&mut self, ctx: &Context<'_>, pattern: &[u8]) -> Result<()> {
        // Keep exclusions component-local: a path-relative or negative rule
        // would require descending into otherwise excluded directories.
        if pattern.is_empty()
            || pattern.starts_with(b"!")
            || !pattern.iter().all(|b| b.is_ascii_alphanumeric() || b"._-*?@!".contains(b))
        {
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
    let mut patterns = Vec::new();
    let mut args = crate::options::Flags::new(args);
    while let Some(arg) = args.next_with_end_of_options() {
        match arg {
            Flag(b"f" | b"--force") => opts.force = opts.force.saturating_add(1),
            Flag(b"--no-force") => opts.force = 0,
            Flag(b"n" | b"--dry-run") => opts.dry = true,
            Flag(b"--no-dry-run") => opts.dry = false,
            Flag(b"q" | b"--quiet") => opts.quiet = true,
            Flag(b"--no-quiet") => opts.quiet = false,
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
                if word.starts_with(b"/") {
                    let tail = crate::ls_files::within(ctx.root()?, std::path::Path::new(arg))?;
                    let mut absolute = OsString::new();
                    for _ in ctx.repo.layout.prefix.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
                        absolute.push("../");
                    }
                    absolute.push("./");
                    absolute.push(tail);
                    if !tail.as_os_str().is_empty()
                        && fori_repo::directory_operand(word)
                        && !absolute.as_bytes().ends_with(b"/")
                    {
                        absolute.push("/");
                    }
                    patterns.push(absolute);
                } else {
                    patterns.push(arg.clone());
                }
            }
        }
    }
    if !patterns.is_empty() {
        let prefix = &ctx.repo.layout.prefix;
        let mut spec = ctx.repo.config.pathspec(prefix, &patterns)?;
        if spec.only_negative() && !prefix.is_empty() {
            patterns.push(".".into());
            spec = ctx.repo.config.pathspec(prefix, &patterns)?;
        }
        opts.patterns = Some(spec);
    }
    if opts.all && opts.ignored {
        return Err(Error::invalid("options '-x' and '-X' cannot be used together"));
    }
    if opts.force > 1 && (opts.ignored || opts.interactive) {
        return Err(Error::unsupported("recursive clean of nested repositories"));
    }
    if !opts.dry && !opts.interactive && opts.force == 0 && ctx.repo.config.boolean("clean.requireforce", true)? {
        return Err(Error::invalid("clean.requireForce is true and -f not given: refusing to clean"));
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
    let base = if base.index.has_sparse_directories() && crate::sparse_checkout::materialized_directory(ctx, &base)? {
        let (base, _) = crate::sparse_checkout::expand_snapshot(ctx, base)?;
        if crate::sparse_checkout::advise_expansion(ctx)? {
            crate::sparse_checkout::expansion_advice(ctx);
        }
        base
    } else {
        base
    };
    // Sparse directories must go through the scan: tracked::sparse checks
    // that every collapsed subtree is absent before treating files as untracked.
    // An unreadable untracked directory cannot be enumerated. For a single
    // explicit root with ignores disabled, rmdir can still prove emptiness
    // atomically. Never infer that descendants are safe to remove.
    let prefixes = opts.patterns.as_ref().and_then(fori_repo::Pathspec::literal_prefixes).unwrap_or_default();
    if opts.all
        && base.index.extension(b"sdir").is_none()
        && !opts.interactive
        && opts.excludes.is_none()
        && !opts.dry
        && let [name] = prefixes.as_slice()
        && opts
            .patterns
            .as_ref()
            .is_some_and(|spec| !spec.has_wildcards() && !spec.has_exclusions() && !spec.needs_attributes())
        && !name.is_empty()
        && !name.contains(&b'/')
        && fori_core::RepoPath::new(name).is_ok()
        && ctx.repo.layout.prefix.is_empty()
        && base.index.conflicts().next().is_none()
        && base.index.cursor().get(name, 0)?.is_none()
        && base.index.directory(&[name.as_slice(), b"/"].concat()).is_empty()
        && let Some(dir) = dirs::unreadable(&root, name)?
    {
        let mut one = vec![dir];
        dirs::retain_unindexed(&mut one, &base, ctx)?;
        if one.is_empty() {
            return Ok(ExitStatus::Success);
        }
        if !base.unchanged(&ctx.repo.layout.index_file) {
            return Err(Error::invalid("index changed during clean"));
        }
        if dirs::protect_cwd(&mut one)?.is_some() {
            ctx.out.write_all(b"Refusing to remove current working directory\n").map_err(output_error)?;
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
    let plan = if opts.excludes.is_none() && !base.index.has_sparse_directories() {
        fori_work::ScanPlan::listing(&ctx.repo, &prefixes)?
    } else {
        Default::default()
    };
    let mut scope = plan.scope().with_leading_directory(
        opts.patterns.as_ref().map_or(&ctx.repo.layout.prefix, fori_repo::Pathspec::leading_directory),
    );
    if opts.excludes.is_none() && !opts.ignored && base.index.extension(b"sdir").is_none() {
        scope = scope.anchor_directory(&prefixes);
    }
    let mut promoted = std::collections::BTreeSet::new();
    if opts.ignored
        && opts.excludes.is_none()
        && let Some(spec) = opts.patterns.as_ref().filter(|spec| !spec.needs_attributes())
    {
        let leading = spec.leading_directory();
        let ignored = fori_work::scan_listing(
            &ctx.repo,
            &base.index,
            rules.clone(),
            true,
            fori_work::Listing {
                paths: Some(spec),
                ignored: Some(fori_work::Ignored::Traditional),
                directory: true,
                include_empty: true,
            },
        )?;
        for path in ignored.untracked.iter() {
            if let Some(name) = path.strip_suffix(b"/")
                && (path.starts_with(leading) || leading.starts_with(path))
                && base.index.directory(name).is_empty()
                && (rules.check(name, true).is_some_and(|m| m.ignored)
                    || fori_work::ignored_directory(&ctx.repo, name)?)
            {
                promoted.insert(path.to_vec());
            }
        }
        if !promoted.is_empty() {
            scope = fori_work::ScanScope::default().with_leading_directory(leading);
        }
    }
    let filtered = || fori_work::list_untracked(&ctx.repo, &base.index, Untracked::All, rules.clone(), scope);
    let list = if opts.all || opts.ignored {
        // -x -e prunes explicit exclusions without reading .gitignore.
        let excludes = opts.all.then(|| opts.excludes.clone()).flatten().unwrap_or_default();
        fori_work::list_untracked(&ctx.repo, &base.index, Untracked::Unfiltered, excludes, scope)?
    } else {
        filtered()?
    };
    let ordinary = opts.ignored.then(filtered).transpose()?;
    let visible: Vec<_> = ordinary.iter().flat_map(|paths| paths.iter()).collect();
    let prefix = ctx.repo.layout.prefix.as_slice();
    let mut attrs = if opts.patterns.as_ref().is_some_and(fori_repo::Pathspec::needs_attributes) {
        if std::env::var_os("GIT_ATTR_SOURCE").is_some() || ctx.repo.config.raw("attr.tree").is_some() {
            return Err(Error::unsupported("clean alternate attribute source"));
        }
        let store = ctx.objects::<H>()?;
        Some(crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &base.index, move |id, data| {
            crate::merge::read_blob(&store, *id, data)
        })?)
    } else {
        None
    };
    let mut selected = |name: &[u8], directory| {
        let Some(spec) = &opts.patterns else { return Ok(name.starts_with(prefix)) };
        if !promoted.is_empty() && memchr::memchr_iter(b'/', name).any(|i| promoted.contains(&name[..=i])) {
            return Ok(true);
        }
        let resolved = if let Some(source) = &mut attrs {
            if !source.reachable(spec, name.strip_suffix(b"/").unwrap_or(name))? {
                return Ok(false);
            }
            Some(source.resolve(spec, name)?)
        } else {
            None
        };
        if directory {
            // -X can report an ignored parent of a selected leaf. The directory
            // plan still requires every entry to be accounted for before rmdir.
            Ok(spec
                .directory_match(name, resolved.as_ref())?
                .is_some_and(|kind| opts.ignored || kind != fori_repo::PathMatch::Leading))
        } else {
            spec.matches(name, resolved.as_ref())
        }
    };
    let mut plan = Vec::new();
    let mut linked = std::collections::BTreeSet::new();
    let mut nested = std::collections::BTreeSet::new();
    let mut found = work_path::Siblings::default();
    for name in list.iter() {
        if let Some(repo) = name.strip_suffix(b"/") {
            nested.insert(repo);
            if opts.force > 1 && opts.excludes.is_some() && !opts.excluded(repo) && selected(name, true)? {
                return Err(Error::unsupported("exclusions inside nested repository"));
            }
            continue;
        }
        if (opts.implicit() && !name.starts_with(prefix))
            || (if opts.excluded(name) { !opts.ignored } else { visible.binary_search(&name).is_ok() })
        {
            continue;
        }
        if !selected(name, false)? {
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
    let mut dirs = dirs::plan(ctx, opts, &base, &plan, &rules, &nested, (scope, &mut selected))?;
    dirs::retain_unindexed(&mut dirs, &base, ctx)?;
    let protected = dirs::protect_cwd(&mut dirs)?;
    if dirs.iter().flat_map(dirs::Directory::links).any(|id| !linked.insert(id)) {
        return Err(Error::unsupported("multiple clean targets for one inode"));
    }
    let mut reports: Vec<_> =
        plan.iter().map(|(path, _)| (*path, false)).chain(dirs.iter().map(|d| (d.name.as_slice(), true))).collect();
    fn report_cmp((a, ad): &(&[u8], bool), (b, bd): &(&[u8], bool)) -> std::cmp::Ordering {
        a.iter().copied().chain(ad.then_some(b'/')).cmp(b.iter().copied().chain(bd.then_some(b'/')))
    }
    reports.sort_unstable_by(report_cmp);
    fn below_cwd<'a>(name: &'a [u8], cwd: Option<&[u8]>) -> Option<&'a [u8]> {
        name.strip_prefix(cwd?)?.strip_prefix(b"/")
    }
    if let Some(cwd) = &protected {
        // Git reports the children of the retained cwd in directory order.
        use std::collections::HashMap;
        let order = std::fs::read_dir(".")
            .and_then(|entries| {
                entries
                    .enumerate()
                    .map(|(i, item)| Ok((item?.file_name(), i)))
                    .collect::<std::io::Result<HashMap<_, _>>>()
            })
            .map_err(|e| Error::io("read current directory", ".", e))?;
        let first = reports.partition_point(|item| report_cmp(item, &(cwd, true)).is_lt());
        let len = reports[first..].partition_point(|(name, _)| below_cwd(name, Some(cwd)).is_some());
        reports[first..first + len].sort_by_cached_key(|(name, _)| {
            let tail = below_cwd(name, Some(cwd)).unwrap_or_default();
            let child = std::ffi::OsStr::from_bytes(tail.split(|&b| b == b'/').next().unwrap_or_default());
            order.get(child).copied().unwrap_or(usize::MAX)
        });
    }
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
    if let Some(cwd) = &protected {
        let at = reports.partition_point(|item| report_cmp(item, &(cwd, true)).is_lt());
        reports.insert(at, (cwd, true));
    }
    if !opts.quiet || protected.is_some() {
        let mut line = Vec::new();
        let mut reported = None;
        for (name, directory) in reports {
            if protected.as_deref() == Some(name) {
                ctx.out
                    .write_all(if opts.dry {
                        b"Would refuse to remove current working directory\n"
                    } else {
                        b"Refusing to remove current working directory\n"
                    })
                    .map_err(output_error)?;
                continue;
            }
            if opts.quiet || reported.is_some_and(|parent| add::matches(parent, name)) {
                continue;
            }
            if directory {
                reported = Some(name);
            }
            line.clear();
            line.extend_from_slice(if opts.dry { b"Would remove " } else { b"Removing " });
            let relative = if let Some(tail) = below_cwd(name, protected.as_deref()) {
                let relative = crate::rev_parse::relative(
                    &ctx.cwd,
                    &root.join(std::ffi::OsStr::from_bytes(protected.as_deref().unwrap_or_default())),
                );
                [relative.as_slice(), if relative.ends_with(b"/") { b"" } else { b"/" }, tail].concat()
            } else {
                let mut relative = crate::rev_parse::relative(&ctx.cwd, &root.join(std::ffi::OsStr::from_bytes(name)));
                if directory && !relative.ends_with(b"/") {
                    relative.push(b'/');
                }
                relative
            };
            fori_diff::quote_path(&mut line, &relative, quote);
            line.push(b'\n');
            ctx.out.write_all(&line).map_err(output_error)?;
        }
    }
    Ok(ExitStatus::Success)
}
