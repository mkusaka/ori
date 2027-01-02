mod colour;
mod directory;
mod lines;
mod nested;
pub(crate) use nested::Download;
mod open;
pub(crate) use directory::standalone;
mod options;
pub(crate) mod pattern;
mod trees;

use crate::diff_tree::drivers::Drivers as Converters;
use crate::{Context, ExitStatus, output_error, revision, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::text::{Drivers, Finder};
use fori_history::{Overrides, Peel};
use fori_index::Image;
use fori_odb::ObjectStore;
use fori_repo::{Attribute, Pathspec, Repository, Resolved};
use fori_work::{Cleaner, Untracked};
use lines::Matches;
use options::{Options, Source};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

fn locale() -> String {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .replace('-', "")
}

pub(crate) fn utf_locale() -> bool {
    locale().contains("utf8")
}

pub(crate) fn basic(bytes: &[u8]) -> Result<impl Fn(&[u8]) -> Result<bool>> {
    let pattern = pattern::Pattern::compile(bytes, pattern::Settings { utf: utf_locale(), ..Default::default() })?;
    Ok(move |line: &[u8]| Ok(pattern.find(line, 0)?.is_some()))
}

// The regular stdout pager is selected before command parsing. Do not
// consume -f input here or treat a pattern or path as a pager request.
pub(super) fn opens_files(args: &[OsString]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        if bytes == b"--open-files-in-pager" || bytes.starts_with(b"--open-files-in-pager=") {
            return true;
        }
        if bytes == b"--" || !bytes.starts_with(b"-") {
            break;
        }
        if bytes.starts_with(b"--") {
            if matches!(
                bytes,
                b"--threads"
                    | b"--max-depth"
                    | b"--max-count"
                    | b"--context"
                    | b"--before-context"
                    | b"--after-context"
            ) {
                args.next();
            }
            continue;
        }
        let mut keys = bytes.iter().skip(1);
        while let Some(&key) = keys.next() {
            if key == b'O' {
                return true;
            }
            if b"efABCm".contains(&key) {
                if keys.next().is_none() {
                    args.next();
                }
                break;
            }
        }
    }
    false
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut options = options::parse(&ctx.repo.config, &ctx.cwd, args)?;
    options.colours = options.colour.resolve(ctx.colour("grep")?);
    if options.max == Some(0) {
        return Ok(ExitStatus::Failure);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => search::<Sha1>(ctx, options),
        Format::Sha256 => search::<Sha256>(ctx, options),
    }
}

struct Search<'a, H: HashKind> {
    repo: &'a Repository,
    root_repo: &'a Repository,
    overrides: &'a [OsString],
    store: ObjectStore<H>,
    replacements: Overrides<H>,
    opts: &'a Options,
    paths: &'a Pathspec,
    prefix: &'a [u8],
    base: &'a [u8],
    depth: u8,
    checking_conversions: bool,
    quote: bool,
}

// A named blob ignores pathspec filtering. Validate every operand before searching it.
fn sources<H: HashKind>(
    ctx: &Context<'_>,
    opts: &mut Options,
    store: &ObjectStore<H>,
) -> Result<Vec<revision::Revision<H>>> {
    let mut resolved = Vec::new();
    if !matches!(opts.source, Source::Work | Source::Cached) {
        return Ok(resolved);
    }
    let args = if opts.explicit_paths { &opts.revisions } else { &opts.paths };
    let mut index = None;
    for arg in args {
        let raw = arg.as_bytes();
        let source = match raw.strip_prefix(b":") {
            Some(path) => revision::index_path(ctx, path, &mut index),
            None => revision::resolve_in(ctx, raw, store),
        };
        let rev = match source {
            Ok(rev) => rev,
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                if opts.explicit_paths {
                    return Err(Error::invalid(format!("unable to resolve revision: {}", arg.to_string_lossy())));
                }
                break;
            }
            Err(e) => return Err(e),
        };
        if !opts.explicit_paths
            && ctx.repo.layout.worktree.is_some()
            && (ctx.cwd.join(arg).symlink_metadata().is_ok() || revision::top_path_exists(ctx, raw))
        {
            return Err(revision::ambiguous_argument(raw, "both revision and filename"));
        }
        resolved.push(rev);
    }
    if !opts.explicit_paths {
        opts.revisions.extend(opts.paths.drain(..resolved.len()));
        for (i, arg) in opts.paths.iter().enumerate() {
            let raw = arg.as_bytes();
            if crate::rev_parse::is_path(ctx, raw, false) {
                continue;
            }
            if i == 0 {
                if let (name, Some(path)) = revision::split_path(raw) {
                    crate::rev_parse::diagnose(ctx, name, path, index.as_ref())?;
                }
                return Err(revision::unknown_argument(raw));
            }
            return Err(crate::rev_parse::missing_path(arg));
        }
    }
    Ok(resolved)
}

fn search<H: HashKind>(ctx: &mut Context<'_>, mut opts: Options) -> Result<ExitStatus> {
    let store = ctx.display_objects::<H>()?;
    let resolved = sources(ctx, &mut opts, &store)?;
    if opts.source != Source::Work && !opts.revisions.is_empty() {
        // Diagnostics from Git builtin/grep.c.
        return Err(Error::invalid(if opts.source == Source::Cached {
            "both --cached and trees are given"
        } else {
            "--no-index or --untracked cannot be used with revs"
        }));
    }
    if opts.exclude.is_some() && matches!(opts.source, Source::Work | Source::Cached) {
        return Err(Error::invalid("--[no-]exclude-standard cannot be used for tracked contents"));
    }
    let open = opts.open.take();
    if let Some(pager) = &open {
        pager.prepare(&mut opts)?;
    }
    let repo = &ctx.repo;
    let paths = Pathspec::grep(Some(&repo.layout.prefix), &opts.paths, repo.config.pathspec_defaults)?;
    if opts.recurse && opts.source == Source::Untracked {
        return Err(Error::invalid("--untracked not supported with --recurse-submodules"));
    }
    let mut search = Search::<H> {
        repo,
        root_repo: repo,
        overrides: &ctx.overrides,
        store,
        replacements: replacements(ctx, &opts)?,
        opts: &opts,
        paths: &paths,
        prefix: &repo.layout.prefix,
        base: b"",
        depth: 0,
        checking_conversions: opts.textconv && opts.recurse && opts.revisions.is_empty(),
        quote: repo.config.boolean("core.quotepath", true)?,
    };
    let mut matches = Matches::default();
    if opts.textconv {
        // Check all child indexes and driver configurations before running the first converter.
        if search.checking_conversions {
            search.converted(ctx, &mut matches, &resolved)?;
            search.checking_conversions = false;
        }
        search.converted(ctx, &mut matches, &resolved)?;
    } else if search.opts.revisions.is_empty() {
        search.work(ctx, &mut matches, None)?;
    } else {
        let mut pending = Vec::new();
        for (name, rev) in opts.revisions.iter().zip(resolved) {
            let name = name.as_bytes();
            let mut data = Vec::new();
            let (id, kind) = search.replacements.peel(&search.store, rev.id, Peel::Tags, &mut data)?;
            if kind == ObjectKind::Blob {
                search.named_blob(ctx, name, id, None, &mut matches)?;
            } else {
                let tree = if kind == ObjectKind::Tree {
                    id
                } else {
                    let physical = search.replacements.resolve(id)?;
                    if search.store.read(&physical, &mut data)? != ObjectKind::Commit {
                        return Err(Error::corrupt("expected grep commit"));
                    }
                    fori_history::Commit::parse(&data)?.tree
                };
                if let Some(download) = search.tree(ctx, tree, name, &mut matches, &mut pending)? {
                    pending.push(nested::Pending { repo: None, download });
                }
            }
        }
        for task in pending {
            task.publish(ctx)?;
        }
    }
    if let Some(pager) = open {
        return pager.run(&ctx.cwd, matches);
    }
    ctx.out.write_all(&matches.bytes).map_err(output_error)?;
    Ok(if matches.hit { ExitStatus::Success } else { ExitStatus::Failure })
}

fn replacements<H: HashKind>(ctx: &Context<'_>, opts: &Options) -> Result<Overrides<H>> {
    if opts.source == Source::Cached || !opts.revisions.is_empty() {
        crate::ranges::replacements(ctx)
    } else {
        Ok(Overrides::default())
    }
}

#[derive(Default)]
struct FileKind<'a> {
    binary: Option<bool>,
    finder: Option<Finder<'a>>,
}

pub(crate) fn functions<'a>(config: &fori_repo::Config, driver: &[u8], cache: &'a mut Drivers) -> Result<Finder<'a>> {
    for (_, key, value) in config.entries().rev() {
        if let Some(field) = key.strip_prefix(b"diff.").and_then(|s| s.strip_prefix(driver))
            && matches!(field, b".funcname" | b".xfuncname")
        {
            let name = std::str::from_utf8(key).map_err(|_| Error::unsupported("non-UTF-8 driver"))?;
            cache.custom_driver(name, || crate::diff_tree::drivers::function_patterns(key, value))?;
            return cache.get(name);
        }
    }
    cache.get(std::str::from_utf8(driver).map_err(|_| Error::unsupported("non-UTF-8 driver"))?)
}

impl<H: HashKind> Search<'_, H> {
    fn kind<'a>(&self, attrs: Resolved<'_>, cache: &'a mut Drivers) -> Result<FileKind<'a>> {
        let mut kind = FileKind::default();
        match attrs.get(b"diff") {
            Attribute::Set => kind.binary = Some(false),
            Attribute::Unset => kind.binary = Some(true),
            Attribute::Unspecified => (),
            Attribute::Value(driver) => {
                let config = &self.repo.config;
                if self.opts.function || self.opts.body {
                    kind.finder = Some(functions(config, driver, cache)?);
                }
                for (_, key, value) in config.entries().rev() {
                    if key.strip_prefix(b"diff.").and_then(|s| s.strip_suffix(b".binary")) == Some(driver) {
                        kind.binary = Some(fori_repo::config_boolean(value)?);
                        break;
                    }
                }
            }
        }
        Ok(kind)
    }

    fn full<'a>(&self, path: &'a [u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        if self.base.is_empty() {
            return path;
        }
        scratch.clear();
        scratch.extend_from_slice(self.base);
        scratch.extend_from_slice(path);
        scratch
    }

    fn selector<'a>(&'a self, image: &'a Image<H>) -> Result<impl FnMut(&[u8], &mut Vec<u8>) -> Result<bool> + 'a> {
        // Recursive pathspecs match the full path in the invoking checkout.
        let repo = self.root_repo;
        let needs = self.paths.needs_attributes();
        let mut bare =
            (needs && repo.layout.worktree.is_none()).then(|| fori_repo::Attributes::open(repo)).transpose()?;
        let mut files = (needs && bare.is_none())
            .then(|| {
                crate::check_attr::PathAttributes::new(repo, self.overrides, image, |id: &Id<H>, data| {
                    if self.store.read(&self.replacements.resolve(*id)?, data)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected attribute blob"));
                    }
                    Ok(())
                })
            })
            .transpose()?;
        Ok(move |path: &[u8], scratch: &mut Vec<u8>| {
            let path = self.full(path, scratch);
            if self.paths.only_negative() && !path.starts_with(self.prefix) {
                return Ok(false);
            }
            let attrs = if let Some(files) = &mut files {
                if self.opts.revisions.is_empty() {
                    Some(files.resolve(self.paths, path)?)
                } else {
                    // A named tree checks the path before asking for the live object mode.
                    let mode = if self.paths.has_object_mode()
                        && self.paths.diff_needs_object_mode(
                            path,
                            true,
                            Some(&files.cleaner.checkout_attributes(path)?),
                        )? {
                        Some(files.work_mode(path)?)
                    } else {
                        None
                    };
                    Some(files.cleaner.checkout_attributes(path)?.with_object_mode(mode))
                }
            } else {
                bare.as_mut().map(|attrs| attrs.query(path, false))
            };
            if !self.opts.revisions.is_empty()
                && let Some(depth) = self.opts.depth
            {
                self.paths.matches_tree_at_depth(path, attrs.as_ref(), depth, self.prefix)
            } else {
                self.paths.matches_at_depth(path, attrs.as_ref(), self.opts.depth, self.prefix)
            }
        })
    }

    fn name(&self, path: &[u8], tree: &[u8], buffer: &mut Vec<u8>, scratch: &mut Vec<u8>) -> Result<()> {
        buffer.clear();
        if !tree.is_empty() {
            buffer.extend_from_slice(tree);
            buffer.push(b':');
        }
        let full = self.full(path, scratch);
        let relative = if self.opts.full_name {
            full
        } else if let Some(name) = full.strip_prefix(self.prefix) {
            name
        } else {
            // An explicit ../ pathspec can select siblings. Reuse the path
            // buffer and back up only to the last common directory boundary.
            let shared = full
                .iter()
                .zip(self.prefix)
                .take_while(|(a, b)| a == b)
                .enumerate()
                .filter_map(|(n, (&byte, _))| (byte == b'/').then_some(n + 1))
                .last()
                .unwrap_or(0);
            let (_, tail) = self.prefix.split_at_checked(shared).ok_or_else(|| Error::invalid("grep prefix"))?;
            let parents = tail.iter().filter(|&&b| b == b'/').count();
            scratch.clear();
            for _ in 0..parents {
                scratch.extend_from_slice(b"../");
            }
            if shared < self.base.len() {
                scratch.extend_from_slice(self.base.get(shared..).ok_or_else(|| Error::invalid("grep base"))?);
                scratch.extend_from_slice(path);
            } else {
                scratch.extend_from_slice(
                    path.get(shared - self.base.len()..).ok_or_else(|| Error::invalid("grep path"))?,
                );
            }
            scratch.as_slice()
        };
        if self.opts.zero {
            buffer.extend_from_slice(relative);
        } else {
            fori_diff::quote_path(buffer, relative, self.quote);
        }
        Ok(())
    }

    // Git diff.c:reuse_worktree_file can give textconv the clean index image.
    // Use the indexed blob, never unverified worktree bytes or a replacement's cache key.
    fn converter_image(&self, image: &Image<H>, path: &[u8], physical: Id<H>) -> Result<Option<(Id<H>, Vec<u8>)>> {
        let Some(entry) = image.cursor().get(path, 0)? else { return Ok(None) };
        if entry.id == physical
            || entry.flags.assume_valid
            || entry.flags.skip_worktree
            || entry.mode & 0o170000 != 0o100000
            || self.replacements.resolve(entry.id)? != physical
        {
            return Ok(None);
        }
        let mut files = Cleaner::new(self.repo, image)?;
        let Some(file) = files.stat(path)? else { return Ok(None) };
        let policy = self.repo.policies()?.stat;
        let empty = entry.id == fori_core::hash_object(ObjectKind::Blob, b"")?;
        if entry.stat.compare(entry.mode, &file.stat, file.mode, policy, empty, false) != fori_index::Comparison::Clean
        {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        if self.store.read(&entry.id, &mut bytes)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected grep blob"));
        }
        Ok(Some((entry.id, bytes)))
    }

    fn named_blob(
        &self,
        ctx: &Context<'_>,
        name: &[u8],
        id: Id<H>,
        drivers: Option<&Converters>,
        out: &mut Matches,
    ) -> Result<()> {
        let physical = self.replacements.resolve(id)?;
        let mut data = Vec::new();
        if self.store.read(&physical, &mut data)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected grep blob"));
        }
        let mut cache = Drivers::default();
        let mut kind = FileKind::default();
        let path = revision::object_path(ctx, name)?;
        if !path.is_empty() {
            let mut reuse = if drivers.is_some() && id != physical && name.starts_with(b":") {
                let snapshot = Snapshot::read_for_lookup(&self.repo.layout.index_file)?;
                self.converter_image(&snapshot.index, &path, physical)?
            } else {
                None
            };
            let (key, input) = reuse.as_mut().map_or((physical, &mut data), |(id, bytes)| (*id, bytes));
            if let Some(drivers) = drivers
                && drivers.convert_for_display(&path, input, 0o100644, Some(key.hex().as_bytes()))?
            {
                if let Some((_, bytes)) = reuse {
                    data = bytes;
                }
                kind.binary = Some(false);
            } else if self.repo.layout.worktree.is_some() {
                let empty = Image::<H>::empty();
                let mut attrs = Cleaner::new(self.repo, &empty)?;
                kind = self.kind(attrs.checkout_attributes(&path)?, &mut cache)?;
            }
        }
        if let Some(candidate) = self.opts.candidate(&data) {
            let mut label = Vec::new();
            self.name(name, b"", &mut label, &mut Vec::new())?;
            self.opts.search(candidate, &label, kind, out)?;
        }
        Ok(())
    }

    // Converters can have side effects. Resolve the source and reject patterns
    // that might refuse the converted bytes before starting any program.
    fn converted(&self, ctx: &Context<'_>, out: &mut Matches, resolved: &[revision::Revision<H>]) -> Result<()> {
        let opts = self.opts;
        if !matches!(opts.source, Source::Work | Source::Cached)
            || (opts.recurse || opts.source == Source::Cached) && !opts.revisions.is_empty()
            || opts.body
            || opts.function
            || !opts.patterns.iter().all(pattern::Pattern::accepts_bytes)
        {
            return Err(Error::unsupported("grep textconv combination"));
        }
        let drivers = Converters::build(Some(ctx), &ctx.repo.config, ctx.root()?, false, true)?;
        match (opts.revisions.as_slice(), resolved) {
            ([], []) => self.work(ctx, out, drivers.as_deref())?,
            ([name], [rev]) if opts.paths.is_empty() => {
                let name = name.as_bytes();
                if revision::split_path(name).1.is_none() {
                    return Err(Error::unsupported("grep textconv tree"));
                }
                if rev.mode.is_none() || self.store.header(&self.replacements.resolve(rev.id)?)?.0 != ObjectKind::Blob {
                    return Err(Error::unsupported("grep textconv object"));
                }
                self.named_blob(ctx, name, rev.id, drivers.as_deref(), out)?;
            }
            ([name], [rev]) if !opts.recurse => {
                let id = rev.id;
                let (tree, _) = self.replacements.peel(&self.store, id, Peel::To(ObjectKind::Tree), &mut Vec::new())?;
                self.converted_tree(tree, name.as_bytes(), drivers.as_deref(), out)?;
            }
            _ => return Err(Error::unsupported("grep textconv revisions")),
        }
        if !self.checking_conversions
            && let Some(drivers) = drivers
        {
            drivers.publish(ctx);
        }
        Ok(())
    }

    fn index<'a>(
        &self,
        image: &'a Image<H>,
        entries: impl Iterator<Item = Result<fori_index::Entry<'a, H>>>,
        out: &mut Matches,
        converters: Option<&Converters>,
    ) -> Result<()> {
        let mut scratch = Vec::new();
        let mut paths = Vec::new();
        let mut ids = Vec::new();
        let cached = self.opts.source == Source::Cached;
        let mut directories = (cached && image.has_sparse_directories()).then(|| self.sparse_scan());
        let mut assumed = Vec::new();
        let sparse = self.opts.source == Source::Work
            && self.repo.config.boolean("core.sparsecheckout", false)?
            && !self.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
        let mut probe = None;
        let mut selected = self.selector(image)?;
        for entry in entries {
            let entry = entry?;
            if self.opts.source == Source::Work && entry.flags.skip_worktree {
                if !sparse || entry.mode & 0o170000 != 0o100000 {
                    continue;
                }
                // Sparse checkout clears skip-worktree for files present on disk.
                // Ordinary reads already skip missing paths. CE_VALID reads the
                // index instead, so it needs a separate presence check.
                if entry.flags.assume_valid {
                    let files = match &mut probe {
                        Some(files) => files,
                        None => probe.insert(Cleaner::new(self.repo, image)?),
                    };
                    if files.stat(entry.path)?.is_none() {
                        continue;
                    }
                }
            }
            if entry.mode == fori_diff::DIRECTORY && cached {
                if converters.is_some() {
                    return Err(Error::unsupported("grep textconv sparse directory"));
                }
                // Keep the physical order, including ordinary files on both
                // sides of this tree. Never replace the index by its leaves.
                if !paths.is_empty() {
                    self.cached(image, &paths, &ids, out)?;
                    paths.clear();
                    ids.clear();
                }
                let scan = directories.as_mut().ok_or_else(|| Error::corrupt("unexpected sparse grep directory"))?;
                self.cached_directory(image, entry, scan, out)?;
                continue;
            }
            if !selected(entry.path, &mut scratch)? {
                continue;
            }
            if entry.mode & 0o170000 != 0o100000 {
                continue;
            }
            if cached || (self.opts.source == Source::Work && entry.flags.assume_valid) {
                if entry.stage != 0 || entry.flags.intent_to_add {
                    continue;
                }
                if !cached {
                    assumed.push(paths.len());
                }
                ids.push(self.replacements.resolve(entry.id)?);
            } else if paths.last() == Some(&entry.path) {
                continue;
            }
            paths.push(entry.path);
        }
        if converters.is_some() && !assumed.is_empty() {
            return Err(Error::unsupported("grep textconv assumed paths"));
        }
        if self.checking_conversions {
            return Ok(());
        }
        if let Some(converters) = converters {
            return self.scan_files(image, &paths, out, Some(converters), &ids, b"");
        }
        if cached {
            return self.cached(image, &paths, &ids, out);
        }
        let scan;
        if self.opts.source == Source::Untracked {
            let untracked = if self.opts.exclude == Some(false) { Untracked::Unfiltered } else { Untracked::All };
            let plan = if image.has_sparse_directories() || self.paths.needs_attributes() {
                Default::default()
            } else {
                fori_work::ScanPlan::listing(self.repo, &self.paths.literal_prefixes().unwrap_or_default())?
            };
            let rules = if untracked == Untracked::Unfiltered {
                fori_repo::Ignore::default()
            } else {
                fori_repo::Ignore::open(self.repo)?
            };
            scan = fori_work::list_untracked(self.repo, image, untracked, rules, plan.scope())?;
            for path in scan.iter() {
                if !path.ends_with(b"/") && selected(path, &mut scratch)? {
                    paths.push(path);
                }
            }
            paths.sort_unstable();
            paths.dedup();
        }
        // CE_VALID entries use the index blob, not the potentially dirty
        // worktree. Keep the ordinary path list free of per-entry tags.
        let mut start = 0;
        for (at, id) in assumed.into_iter().zip(ids.iter()) {
            let run = paths.get(start..at).ok_or_else(|| Error::corrupt("invalid grep run"))?;
            self.opts.parallel(run, out, |_, chunk, result| self.files(image, chunk, result))?;
            let path = paths.get(at).ok_or_else(|| Error::corrupt("missing grep path"))?;
            self.cached(image, std::slice::from_ref(path), std::slice::from_ref(id), out)?;
            start = at.saturating_add(1);
        }
        let rest = paths.get(start..).ok_or_else(|| Error::corrupt("invalid grep run"))?;
        self.opts.parallel(rest, out, |_, chunk, result| self.files(image, chunk, result))
    }
}

impl Options {
    fn parallel<T: Sync>(
        &self,
        paths: &[T],
        out: &mut Matches,
        files: impl Fn(usize, &[T], &mut Matches) -> Result<()> + Sync,
    ) -> Result<()> {
        // Searching a file costs far more than its metadata. Git always starts eight threads.
        let auto = || fori_core::file_threads(paths.len()).max(fori_core::threads(paths.len() / 32).min(8));
        let n = if self.threads == 0 { auto() } else { self.threads.min(32) };
        if n <= 1 || paths.len() < 2 {
            return files(0, paths, out);
        }
        // Keep enough runs to balance uneven files without repeatedly reopening their directories.
        let size = if self.quiet { paths.len().div_ceil(n * 16).max(8) } else { paths.len().div_ceil(n * 4).max(16) };
        let runs: Vec<_> = paths.chunks(size).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || {
            let mut pages = Vec::new();
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(run) = runs.get(i) else { return Ok::<_, Error>(pages) };
                let mut page = Matches::default();
                files(i.saturating_mul(size), run, &mut page)?;
                pages.push((i, page));
            }
        };
        let mut pages = std::thread::scope(|scope| -> Result<Vec<(usize, Matches)>> {
            let mut workers = Vec::new();
            for _ in 0..n.min(runs.len()) {
                let worker = std::thread::Builder::new().spawn_scoped(scope, work);
                workers.push(worker.map_err(|e| Error::io("start grep worker", "grep", e))?);
            }
            let mut pages = Vec::new();
            for worker in workers {
                pages.extend(worker.join().map_err(|_| Error::invalid("grep worker failed"))??);
            }
            Ok(pages)
        })?;
        pages.sort_unstable_by_key(|(i, _)| *i);
        for (_, page) in pages {
            let (before, lines) = page.split();
            out.bytes.extend_from_slice(before);
            if out.shown && page.shown {
                out.bytes.extend_from_slice(self.separator());
            }
            out.shown |= page.shown;
            out.hit |= page.hit;
            out.bytes.extend_from_slice(lines);
        }
        Ok(())
    }
}

impl<H: HashKind> Search<'_, H> {
    fn files(&self, image: &Image<H>, paths: &[&[u8]], out: &mut Matches) -> Result<()> {
        self.scan_files(image, paths, out, None, &[], b"")
    }

    fn scan_files(
        &self,
        image: &Image<H>,
        paths: &[&[u8]],
        out: &mut Matches,
        converters: Option<&Converters>,
        ids: &[Id<H>],
        tree: &[u8],
    ) -> Result<()> {
        let mut reader = self.store.reader();
        let mut files = Cleaner::with_blobs(self.repo, image, |id: &Id<H>, bytes| {
            if reader.read(&self.replacements.resolve(*id)?, bytes)? != ObjectKind::Blob {
                return Err(Error::corrupt("expected attribute blob"));
            }
            Ok(())
        })?;
        let mut drivers = Drivers::default();
        let mut body = Vec::new();
        let mut name = Vec::new();
        let mut scratch = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            let mut reuse = None;
            let key = if let Some(id) = ids.get(i) {
                if self.store.read(id, &mut body)? != ObjectKind::Blob {
                    return Err(Error::corrupt("expected grep blob"));
                }
                if self.opts.source == Source::Cached && converters.is_some() && self.replacements.has_replacements() {
                    reuse = self.converter_image(image, path, *id)?;
                }
                Some(reuse.as_ref().map_or(*id, |(logical, _)| *logical).hex())
            } else {
                if !files.read_raw(path, &mut body)? {
                    continue;
                }
                None
            };
            let attrs = if converters.is_some() { Some(files.checkout_attributes(path)?) } else { None };
            let converted = match (converters, &attrs) {
                (Some(table), Some(attrs)) => table.convert_with_attribute(
                    path,
                    reuse.as_mut().map_or(&mut body, |(_, bytes)| bytes),
                    0o100644,
                    key.as_ref().map(|k| k.as_bytes()),
                    attrs.get(b"diff"),
                )?,
                _ => false,
            };
            if converted && let Some((_, bytes)) = reuse {
                body = bytes;
            }
            let Some(candidate) = self.opts.candidate(&body) else { continue };
            let mut kind = self.kind(
                match attrs {
                    Some(attrs) => attrs,
                    None => files.attributes(path, false)?,
                },
                &mut drivers,
            )?;
            if converted {
                kind.binary = Some(false);
            }
            self.name(path, tree, &mut name, &mut scratch)?;
            self.opts.search(candidate, &name, kind, out)?;
            if out.hit && self.opts.quiet {
                break;
            }
        }
        Ok(())
    }
}
