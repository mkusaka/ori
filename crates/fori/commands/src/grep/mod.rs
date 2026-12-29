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
    store: ObjectStore<H>,
    opts: &'a Options,
    paths: &'a Pathspec,
    prefix: &'a [u8],
    base: &'a [u8],
    depth: u8,
    checking_conversions: bool,
    quote: bool,
}

fn search<H: HashKind>(ctx: &mut Context<'_>, mut opts: Options) -> Result<ExitStatus> {
    let store = ctx.display_objects::<H>()?;
    if opts.source == Source::Work && !opts.explicit_paths {
        let count = opts
            .paths
            .iter()
            .take_while(|a| !ctx.cwd.join(a).exists() && revision::resolve_in(ctx, a.as_bytes(), &store).is_ok())
            .count();
        opts.revisions.extend(opts.paths.drain(..count));
    }
    if opts.source != Source::Work && !opts.revisions.is_empty() {
        // Diagnostics from Git builtin/grep.c.
        return Err(Error::invalid(if opts.source == Source::Cached {
            "both --cached and trees are given"
        } else {
            "--no-index or --untracked cannot be used with revs"
        }));
    }
    if let Some(exclude) = opts.exclude {
        match opts.source {
            Source::Work | Source::Cached => {
                return Err(Error::invalid("--[no-]exclude-standard cannot be used for tracked contents"));
            }
            Source::Untracked if !exclude => return Err(Error::unsupported("grep untracked without excludes")),
            _ => (),
        }
    }
    let open = opts.open.take();
    if let Some(pager) = &open {
        pager.prepare(&mut opts)?;
    }
    let repo = &ctx.repo;
    let paths = repo.config.pathspec(&repo.layout.prefix, &opts.paths)?;
    if opts.recurse && opts.source == Source::Untracked {
        return Err(Error::invalid("--untracked not supported with --recurse-submodules"));
    }
    let mut search = Search::<H> {
        repo,
        root_repo: repo,
        store,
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
            search.converted(ctx, &mut matches)?;
            search.checking_conversions = false;
        }
        search.converted(ctx, &mut matches)?;
    } else if search.opts.revisions.is_empty() {
        search.work(ctx, &mut matches, None)?;
    } else {
        let mut pending = Vec::new();
        for name in &opts.revisions {
            let id = revision::resolve_in(ctx, name.as_bytes(), &search.store)?.id;
            let (tree, _) = fori_history::peel(
                &search.store,
                id,
                fori_history::Peel::To(fori_core::ObjectKind::Tree),
                &mut Vec::new(),
            )?;
            if let Some(download) = search.tree(ctx, tree, name.as_bytes(), &mut matches, &mut pending)? {
                pending.push(nested::Pending { repo: None, download });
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
                Cleaner::with_blobs(repo, image, |id: &Id<H>, data| {
                    if self.store.read(id, data)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected attribute blob"));
                    }
                    Ok(())
                })
            })
            .transpose()?;
        Ok(move |path: &[u8], scratch: &mut Vec<u8>| {
            let path = self.full(path, scratch);
            let relative = path.strip_prefix(self.prefix);
            if (self.opts.paths.is_empty() || self.paths.only_negative()) && relative.is_none() {
                return Ok(false);
            }
            let attrs = match &mut bare {
                Some(attrs) => Some(attrs.query(path, false)),
                None => files.as_mut().map(|f| f.checkout_attributes(path)).transpose()?,
            };
            Ok(self.paths.matches(path, attrs.as_ref())? && self.opts.within_depth(relative.unwrap_or(path))?)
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

    // Converters can have side effects. Resolve the source and reject patterns
    // that might refuse the converted bytes before starting any program.
    fn converted(&self, ctx: &Context<'_>, out: &mut Matches) -> Result<()> {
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
        match opts.revisions.as_slice() {
            [] => self.work(ctx, out, drivers.as_deref())?,
            [name] if opts.paths.is_empty() => {
                let name = name.as_bytes();
                let rev = revision::resolve_in(ctx, name, &self.store)?;
                let Some(path) = name.splitn(2, |b| *b == b':').nth(1) else {
                    return Err(Error::unsupported("grep textconv tree"));
                };
                let path = revision::revision_path(ctx, path)?;
                let mut data = Vec::new();
                if rev.mode.is_none() || self.store.read(&rev.id, &mut data)? != ObjectKind::Blob {
                    return Err(Error::unsupported("grep textconv object"));
                }
                let mut kind = FileKind::default();
                if let Some(drivers) = &drivers
                    && drivers.convert_for_display(&path, &mut data, 0o100644, Some(rev.id.hex().as_bytes()))?
                {
                    kind.binary = Some(false);
                }
                if let Some(candidate) = opts.candidate(&data) {
                    opts.search(candidate, name, kind, out)?;
                }
            }
            [name] if !opts.recurse => {
                let id = revision::resolve_in(ctx, name.as_bytes(), &self.store)?.id;
                let tree = revision::tree(&self.store, id, &mut Vec::new())?;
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
                ids.push(entry.id);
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
            scan = fori_work::scan(self.repo, image, Untracked::All)?;
            for path in scan.untracked.iter() {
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
    fn within_depth(&self, path: &[u8]) -> Result<bool> {
        let Some(depth) = self.depth else { return Ok(true) };
        let shallow = |p: &[u8]| memchr::memchr_iter(b'/', p).count() <= depth;
        if self.paths.is_empty() {
            return Ok(shallow(path));
        }
        for spec in &self.paths {
            let raw = spec.as_bytes();
            if raw.starts_with(b":") || raw.split(|&b| b == b'/').any(|s| s == b"..") {
                return Err(Error::unsupported("grep depth with magic or parent pathspec"));
            }
            if raw.iter().any(|c| b"*?[\\".contains(c)) {
                if self.paths.len() == 1 {
                    return Ok(true);
                }
                return Err(Error::unsupported("grep depth with mixed wildcard paths"));
            }
            let raw = raw.strip_prefix(b"./").unwrap_or(raw);
            let base = raw.strip_suffix(b"/").unwrap_or(raw);
            if base.is_empty() || base == b"." {
                if shallow(path) {
                    return Ok(true);
                }
            } else if base == path || path.strip_prefix(base).and_then(|s| s.strip_prefix(b"/")).is_some_and(shallow) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn parallel<T: Sync>(
        &self,
        paths: &[T],
        out: &mut Matches,
        files: impl Fn(usize, &[T], &mut Matches) -> Result<()> + Sync,
    ) -> Result<()> {
        let n = if self.threads == 0 { fori_core::file_threads(paths.len()) } else { self.threads.min(32) };
        if n <= 1 || paths.len() < 2 {
            return files(0, paths, out);
        }
        let files = &files;
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            let size = paths.len().div_ceil(n);
            for (i, chunk) in paths.chunks(size).enumerate() {
                let start = i.saturating_mul(size);
                workers.push(
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || {
                            let mut page = Matches::default();
                            files(start, chunk, &mut page)?;
                            Ok::<_, Error>(page)
                        })
                        .map_err(|e| Error::io("start grep worker", "grep", e))?,
                );
            }
            for worker in workers {
                let page = worker.join().map_err(|_| Error::invalid("grep worker failed"))??;
                if out.shown && page.shown {
                    out.bytes.extend_from_slice(self.separator());
                }
                out.shown |= page.shown;
                out.hit |= page.hit;
                out.bytes.extend_from_slice(&page.bytes);
            }
            Ok(())
        })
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
            if reader.read(id, bytes)? != ObjectKind::Blob {
                return Err(Error::corrupt("expected attribute blob"));
            }
            Ok(())
        })?;
        let mut drivers = Drivers::default();
        let mut body = Vec::new();
        let mut name = Vec::new();
        let mut scratch = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            let key = if let Some(id) = ids.get(i) {
                if self.store.read(id, &mut body)? != ObjectKind::Blob {
                    return Err(Error::corrupt("expected grep blob"));
                }
                Some(id.hex())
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
                    &mut body,
                    0o100644,
                    key.as_ref().map(|k| k.as_bytes()),
                    attrs.get(b"diff"),
                )?,
                _ => false,
            };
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
