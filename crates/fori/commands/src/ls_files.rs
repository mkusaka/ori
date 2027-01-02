pub(super) mod format;
mod nested;
mod worktree;
use crate::{Context, ExitStatus, output_error, revision, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_index::Entry;
use fori_odb::ObjectStore;
use fori_repo::Pathspec;
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};
pub(crate) use worktree::gitlink;

#[derive(Default)]
struct Options {
    ignored: bool,
    per_directory: Option<OsString>,
    excludes: Vec<OsString>,
    eol: bool,
    cached: bool,
    debug: bool,
    recurse: bool,
    deleted: bool,
    modified: bool,
    others: bool,
    killed: bool,
    deduplicate: bool,
    directory: bool,
    no_empty_directory: bool,
    exclude: bool,
    exclude_files: Vec<OsString>,
    stage: bool,
    undo: bool,
    unmerged: bool,
    tags: bool,
    valid: bool,
    fsmonitor: bool,
    zero: bool,
    error_unmatch: bool,
    full: bool,
    sparse: bool,
    format: Option<Result<Vec<format::Field>>>,
    abbrev: Option<Option<usize>>,
    paths: Vec<OsString>,
    with_tree: Option<OsString>,
    unknown: Option<OsString>,
}

const LONG: &[&[u8]] = &[
    b"--cached",
    b"--deleted",
    b"--modified",
    b"--others",
    b"--ignored",
    b"--stage",
    b"--directory",
    b"--no-empty-directory",
    b"--empty-directory",
    b"--unmerged",
    b"--killed",
    b"--resolve-undo",
    b"--exclude",
    b"--exclude-from",
    b"--exclude-per-directory",
    b"--exclude-standard",
    b"--full-name",
    b"--recurse-submodules",
    b"--error-unmatch",
    b"--with-tree",
    b"--abbrev",
    b"--debug",
    b"--deduplicate",
    b"--eol",
    b"--sparse",
    b"--format",
];

impl Options {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut opts = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let raw = arg.as_bytes();
            let (name, value) = crate::options::long_spelling(raw, LONG)?;
            let rewritten;
            let bytes = if name == raw || raw.starts_with(name) {
                raw
            } else if let Some(value) = value {
                rewritten = [name, b"=", value].concat();
                &rewritten
            } else {
                name
            };
            match bytes {
                b"--" | b"--end-of-options" => {
                    opts.paths.extend(args.cloned());
                    break;
                }
                b"--cached" | b"--no-cached" => opts.cached = bytes == b"--cached",
                b"--eol" | b"--no-eol" => opts.eol = bytes == b"--eol",
                b"--debug" | b"--no-debug" => opts.debug = bytes == b"--debug",
                b"--recurse-submodules" => opts.recurse = true,
                b"--no-recurse-submodules" => opts.recurse = false,
                b"--deleted" | b"--no-deleted" => opts.deleted = bytes == b"--deleted",
                b"--modified" | b"--no-modified" => opts.modified = bytes == b"--modified",
                b"--others" | b"--no-others" => opts.others = bytes == b"--others",
                b"--killed" | b"--no-killed" => opts.killed = bytes == b"--killed",
                b"--deduplicate" | b"--no-deduplicate" => opts.deduplicate = bytes == b"--deduplicate",
                b"--ignored" | b"--no-ignored" => opts.ignored = bytes == b"--ignored",
                b"--exclude-per-directory" | b"--no-exclude-per-directory" => {
                    opts.per_directory = if bytes == b"--no-exclude-per-directory" {
                        None
                    } else {
                        Some(args.next().ok_or_else(|| Error::invalid("missing per-directory exclude name"))?.clone())
                    };
                }
                _ if let Some(name) = bytes.strip_prefix(b"--exclude-per-directory=") => {
                    opts.per_directory = Some(std::ffi::OsStr::from_bytes(name).to_owned());
                }
                b"--no-exclude" => opts.excludes.clear(),
                b"--exclude" | b"-x" => {
                    opts.excludes.push(args.next().ok_or_else(|| Error::invalid("missing exclude pattern"))?.clone())
                }
                _ if let Some(pattern) = bytes.strip_prefix(b"--exclude=").or_else(|| bytes.strip_prefix(b"-x")) => {
                    opts.excludes.push(std::ffi::OsStr::from_bytes(pattern).into())
                }
                b"--directory" => opts.directory = true,
                b"--no-directory" => opts.directory = false,
                b"--no-empty-directory" => opts.no_empty_directory = true,
                b"--empty-directory" => opts.no_empty_directory = false,
                b"--stage" | b"--no-stage" => opts.stage = bytes == b"--stage",
                b"--resolve-undo" => opts.undo = true,
                b"--no-resolve-undo" => opts.undo = false,
                b"--unmerged" | b"--no-unmerged" => opts.unmerged = bytes == b"--unmerged",
                b"--exclude-standard" | b"--no-exclude-standard" => opts.exclude = bytes == b"--exclude-standard",
                b"--exclude-from" => {
                    opts.exclude_files.push(args.next().ok_or_else(|| Error::invalid("missing exclude file"))?.clone())
                }
                _ if let Some(file) = bytes.strip_prefix(b"--exclude-from=") => {
                    opts.exclude_files.push(std::ffi::OsStr::from_bytes(file).into())
                }
                b"--error-unmatch" | b"--no-error-unmatch" => opts.error_unmatch = bytes == b"--error-unmatch",
                b"--full-name" | b"--no-full-name" => opts.full = bytes == b"--full-name",
                b"--no-with-tree" => opts.with_tree = None,
                b"--with-tree" => {
                    opts.with_tree = Some(args.next().ok_or_else(|| Error::invalid("missing tree-ish"))?.clone());
                }
                _ if let Some(tree) = bytes.strip_prefix(b"--with-tree=") => {
                    opts.with_tree = Some(std::ffi::OsStr::from_bytes(tree).into());
                }
                b"--sparse" | b"--no-sparse" => opts.sparse = bytes == b"--sparse",
                b"--abbrev" => opts.abbrev = Some(None),
                b"--no-abbrev" => opts.abbrev = None,
                b"--format" => {
                    opts.format =
                        Some(format::parse(args.next().ok_or_else(|| Error::invalid("missing format"))?.as_bytes()))
                }
                _ if bytes.starts_with(b"--format=") => {
                    opts.format = Some(format::parse(bytes.strip_prefix(b"--format=").unwrap_or_default()))
                }
                _ if bytes.starts_with(b"--abbrev=") => {
                    opts.abbrev = Some(Some(revision::number(bytes.strip_prefix(b"--abbrev=").unwrap_or_default())?))
                }
                _ if bytes.starts_with(b"--") => {
                    opts.unknown = Some(arg.clone());
                    break;
                }
                [b'-', flags @ ..] if !flags.is_empty() => {
                    let mut flags = flags.iter();
                    while let Some(flag) = flags.next() {
                        match flag {
                            b'X' => {
                                let file = if flags.as_slice().is_empty() {
                                    args.next().ok_or_else(|| Error::invalid("missing exclude file"))?.clone()
                                } else {
                                    std::ffi::OsStr::from_bytes(flags.as_slice()).into()
                                };
                                opts.exclude_files.push(file);
                                break;
                            }
                            b'c' => opts.cached = true,
                            b'd' => opts.deleted = true,
                            b'm' => opts.modified = true,
                            b'o' => opts.others = true,
                            b'k' => opts.killed = true,
                            b'i' => opts.ignored = true,
                            b's' => opts.stage = true,
                            b'u' => opts.unmerged = true,
                            b't' => opts.tags = true,
                            b'v' => opts.valid = true,
                            b'f' => opts.fsmonitor = true,
                            b'z' => opts.zero = true,
                            _ => return Err(Error::unsupported("ls-files option")),
                        }
                    }
                }
                _ => opts.paths.push(arg.clone()),
            }
        }
        Ok(opts)
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::parse(args)?;
    if let Some(option) = &opts.unknown {
        let name = option.to_string_lossy();
        eprintln!("error: unknown option `{}'", name.strip_prefix("--").unwrap_or(&name));
        eprintln!("usage: git ls-files [<options>] [<file>...]");
        return Ok(ExitStatus::Usage);
    }
    if opts.format.is_some()
        && (opts.stage || opts.others || opts.killed || opts.tags || opts.undo || opts.deduplicate || opts.eol)
    {
        eprintln!("fatal: --format cannot be used with -s, -o, -k, -t, --resolve-undo, --deduplicate, --eol\n");
        return crate::help::usage_error(b"ls-files");
    }
    if opts.ignored {
        if !opts.cached && !opts.others {
            return Err(Error::invalid("ls-files -i must be used with either -o or -c"));
        }
        if !opts.exclude && opts.per_directory.is_none() && opts.exclude_files.is_empty() && opts.excludes.is_empty() {
            return Err(Error::invalid("ls-files --ignored needs some exclude pattern"));
        }
    }
    if opts.ignored || opts.others || opts.killed {
        if opts.per_directory.as_ref().is_some_and(|name| name != ".gitignore") {
            return Err(Error::unsupported("custom per-directory excludes for worktree listings"));
        }
    } else {
        opts.per_directory = None;
    }
    opts.stage |= opts.unmerged;
    opts.deduplicate &= !opts.stage && !opts.tags;
    opts.tags |= opts.fsmonitor;
    opts.cached |= opts.stage || !(opts.deleted || opts.modified || opts.others || opts.killed || opts.undo);
    if opts.recurse {
        if opts.eol || opts.ignored {
            return Err(Error::unsupported("recursive ls-files eol or ignored"));
        }
        if opts.deleted || opts.others || opts.killed || opts.unmerged || opts.modified || opts.undo {
            return Err(Error::invalid("ls-files --recurse-submodules unsupported mode"));
        }
        if opts.error_unmatch {
            return Err(Error::invalid("ls-files --recurse-submodules does not support --error-unmatch"));
        }
        if opts.format.is_some() || opts.abbrev.is_some() || !opts.exclude_files.is_empty() {
            return Err(Error::unsupported("recursive ls-files format or exclusions"));
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, opts),
        Format::Sha256 => list::<Sha256>(ctx, opts),
    }
}

enum Candidate {
    Probe(bool),
    Tracked(bool),
    Other,
}

struct Output<'a, H: HashKind, F> {
    attributes: Option<crate::check_attr::PathAttributes<'a, H, F>>,
    index: &'a fori_index::Image<H>,
    opts: &'a Options,
    store: &'a ObjectStore<H>,
    prefix: &'a [u8],
    paths: Pathspec,
    required: Vec<Option<fori_repo::PathMatch>>,
    high: bool,
    name: Vec<u8>,
    relative: Vec<u8>,
    content: Vec<u8>,
    bytes: Vec<u8>,
}

impl<H: HashKind, F: FnMut(&fori_core::Id<H>, &mut Vec<u8>) -> Result<()>> Output<'_, H, F> {
    fn selected(&mut self, path: &[u8], candidate: Candidate) -> Result<bool> {
        if self.opts.paths.is_empty() {
            return Ok(path.starts_with(self.prefix));
        }
        // Without a positive argument, exclusions subtract from the
        // same directory that a pathless ls-files would have listed.
        if self.paths.only_negative() && !path.starts_with(self.prefix) {
            return Ok(false);
        }
        let directory = matches!(candidate, Candidate::Tracked(true) | Candidate::Probe(true));
        let attrs =
            self.attributes.as_mut().map(|source| source.resolve_entry(&self.paths, path, directory)).transpose()?;
        if self.required.is_empty() {
            return self.paths.matches_entry(path, directory, attrs.as_ref());
        }
        // Only rows eligible for display count. Git's show_ce records hits
        // before subtraction, but its untracked walk already pruned exclusions.
        match candidate {
            Candidate::Probe(_) => return self.paths.matches_positive(path, directory, attrs.as_ref()),
            Candidate::Other if !self.paths.matches(path, attrs.as_ref())? => return Ok(false),
            _ => (),
        }
        self.paths.match_index(path, directory, attrs.as_ref(), &mut self.required)
    }

    fn select_tracked(&mut self, path: &[u8], mode: u32, out: &mut dyn Write) -> Result<bool> {
        // A later attribute lookup can fail after Git has printed earlier rows.
        self.selected(path, Candidate::Tracked(mode == 0o160000)).or_else(|error| {
            self.flush(out)?;
            Err(error)
        })
    }

    fn path(&mut self, path: &[u8]) {
        let path = if self.opts.full {
            path
        } else if path == self.prefix {
            b"./"
        } else if let Some(relative) = path.strip_prefix(self.prefix) {
            relative
        } else {
            let mut prefix = self.prefix;
            let mut rest = path;
            self.relative.clear();
            while let Some(i) = prefix.iter().position(|&b| b == b'/') {
                let (dir, tail) = prefix.split_at(i.saturating_add(1));
                if self.relative.is_empty()
                    && let Some(next) = rest.strip_prefix(dir)
                {
                    rest = next;
                } else {
                    self.relative.extend_from_slice(b"../");
                }
                prefix = tail;
            }
            self.relative.extend_from_slice(rest);
            &self.relative
        };
        self.name.clear();
        if self.opts.zero {
            self.name.extend_from_slice(path);
        } else {
            fori_diff::quote_path(&mut self.name, path, self.high);
        }
    }

    fn endings(&mut self, path: &[u8], blob: Option<&fori_core::Id<H>>) -> Result<[&'static str; 3]> {
        let source =
            &mut self.attributes.as_mut().ok_or_else(|| Error::invalid("missing ls-files attribute source"))?.cleaner;
        let index = if let Some(id) = blob {
            if self.store.read(id, &mut self.content)? != fori_core::ObjectKind::Blob {
                return Err(Error::corrupt("non-blob ls-files entry"));
            }
            fori_work::eol_info(&self.content)
        } else {
            ""
        };
        let work = if !path.ends_with(b"/")
            && source.read_raw_observed(path, &mut self.content)?.is_some_and(|stat| stat.mode & 0o170000 == 0o100000)
        {
            fori_work::eol_info(&self.content)
        } else {
            ""
        };
        let name = path.strip_suffix(b"/").unwrap_or(path);
        let attr = fori_work::eol_attr(&source.indexed_path_attributes(name, path.ends_with(b"/"))?);
        if self.opts.eol {
            write!(self.bytes, "i/{index:<5} w/{work:<5} attr/{attr:<17}\t").map_err(output_error)?;
        }
        Ok([index, work, attr])
    }

    fn other(&mut self, path: &[u8], tag: &[u8]) -> Result<()> {
        if self.paths.needs_attributes()
            && !self.opts.ignored
            && let Some(source) = &mut self.attributes
            && !source.reachable(&self.paths, path)?
        {
            return Ok(());
        }
        if !self.selected(path, Candidate::Other)? {
            return Ok(());
        }
        self.path(path);
        if self.opts.tags || self.opts.valid {
            self.bytes.extend_from_slice(tag);
        }
        if self.opts.eol {
            self.endings(path, None)?;
        }
        self.bytes.extend_from_slice(&self.name);
        self.bytes.push(if self.opts.zero { 0 } else { b'\n' });
        Ok(())
    }

    fn tracked(&mut self, entry: &Entry<'_, H>, tag: u8, width: usize) -> Result<()> {
        self.path(entry.path);
        if let Some(fields) = &self.opts.format {
            // A custom format is only expanded for an entry that will be printed.
            let fields = fields.as_ref().map_err(|err| Error::invalid(err.to_string()))?;
            let hex = entry.id.hex();
            let id = hex.as_bytes().get(..width).unwrap_or(hex.as_bytes());
            let endings = if fields.iter().any(|f| matches!(f, format::Field::Eol(_))) {
                self.endings(entry.path, (entry.mode & 0o170000 == 0o100000).then_some(&entry.id))?
            } else {
                [""; 3]
            };
            format::render(fields, entry, self.store, &self.name, id, endings, &mut self.bytes)?;
        } else {
            if self.opts.tags || self.opts.valid {
                let lower =
                    self.opts.valid && entry.flags.assume_valid || self.opts.fsmonitor && entry.flags.fsmonitor_valid;
                self.bytes.push(if lower { tag.to_ascii_lowercase() } else { tag });
                self.bytes.push(b' ');
            }
            if self.opts.stage {
                write!(self.bytes, "{:06o} ", entry.mode).map_err(output_error)?;
                let hex = entry.id.hex();
                self.bytes.extend_from_slice(hex.as_bytes().get(..width).unwrap_or(hex.as_bytes()));
                self.bytes.extend_from_slice(&[b' ', b'0'.saturating_add(entry.stage), b'\t']);
            }
            if self.opts.eol {
                // Git reports one index EOL classification per path, preferring ours.
                let source = if entry.stage == 0 {
                    *entry
                } else {
                    self.index
                        .cursor()
                        .get(entry.path, 2)?
                        .or(self.index.cursor().get(entry.path, 1)?)
                        .unwrap_or(*entry)
                };
                self.endings(entry.path, (source.mode & 0o170000 == 0o100000).then_some(&source.id))?;
            }
            self.bytes.extend_from_slice(&self.name);
        }
        self.bytes.push(if self.opts.zero { 0 } else { b'\n' });
        if self.opts.debug {
            // Git read-cache-ll.h: in-memory flags shown by ls-files --debug.
            let f = entry.flags;
            let flags = (u32::from(entry.stage) << 12)
                | (u32::from(f.skip_worktree || f.intent_to_add) << 14)
                | (u32::from(f.assume_valid) << 15)
                | (u32::from(f.fsmonitor_valid) << 21)
                | (u32::from(f.intent_to_add) << 29)
                | (u32::from(f.skip_worktree) << 30);
            let s = entry.stat;
            writeln!(self.bytes, "  ctime: {}:{}", s.ctime.sec, s.ctime.nsec).map_err(output_error)?;
            writeln!(self.bytes, "  mtime: {}:{}", s.mtime.sec, s.mtime.nsec).map_err(output_error)?;
            writeln!(self.bytes, "  dev: {}\tino: {}", s.dev, s.ino).map_err(output_error)?;
            writeln!(self.bytes, "  uid: {}\tgid: {}", s.uid, s.gid).map_err(output_error)?;
            writeln!(self.bytes, "  size: {}\tflags: {flags:x}", s.size).map_err(output_error)?;
        }
        Ok(())
    }

    fn undo(&mut self, base: &Snapshot<H>, config: &fori_repo::Config, out: &mut dyn Write) -> Result<()> {
        let mut ids = Vec::new();
        let mut widths = Vec::new();
        if let Some(abbrev) = self.opts.abbrev {
            let minimum = match abbrev {
                Some(n) => n,
                None => revision::minimum(config, self.store)?,
            };
            for entry in base.index.resolve_undo() {
                ids.extend(entry?.stages.into_iter().flatten().map(|(_, id)| id));
            }
            widths.resize(ids.len(), 0);
            self.store.abbreviations(&ids, minimum, &mut widths)?;
        }
        let mut widths = widths.into_iter();
        for entry in base.index.resolve_undo() {
            let entry = entry?;
            let selected = self.select_tracked(entry.path, 0, out)?;
            if selected {
                self.path(entry.path);
            }
            for (stage, item) in (1..=3).zip(entry.stages) {
                let Some((mode, id)) = item else { continue };
                let width = widths.next();
                if !selected {
                    continue;
                }
                if self.opts.tags || self.opts.valid {
                    self.bytes.extend_from_slice(b"U ");
                }
                write!(self.bytes, "{mode:06o} ").map_err(output_error)?;
                let hex = id.hex();
                self.bytes.extend_from_slice(width.and_then(|n| hex.as_bytes().get(..n)).unwrap_or(hex.as_bytes()));
                write!(self.bytes, " {stage}\t").map_err(output_error)?;
                self.bytes.extend_from_slice(&self.name);
                self.bytes.push(if self.opts.zero { 0 } else { b'\n' });
            }
            if self.bytes.len() >= 65536 {
                self.flush(out)?;
            }
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut dyn Write) -> Result<()> {
        out.write_all(&self.bytes).map_err(output_error)?;
        self.bytes.clear();
        Ok(())
    }

    fn finish(&self) -> Result<ExitStatus> {
        let mut failed = false;
        for (arg, matched) in self.opts.paths.iter().zip(&self.required) {
            if matched.is_none() {
                failed = true;
                crate::work_path::unmatched(arg)?;
            }
        }
        if failed {
            // Negative-only arguments have an implicit positive current directory.
            if self.paths.only_negative() {
                crate::work_path::unmatched(std::ffi::OsStr::new("."))?;
            }
            std::io::stderr().write_all(b"Did you forget to 'git add'?\n").map_err(output_error)?;
            return Ok(ExitStatus::Failure);
        }
        Ok(ExitStatus::Success)
    }
}

pub(crate) fn snapshot<H: HashKind>(repo: &fori_repo::Repository) -> Result<Snapshot<H>> {
    Snapshot::read_with(&repo.layout.index_file, |bytes, meta| {
        fori_index::Image::open_with(bytes, fori_index::StatData::from(meta).mtime, false, |id| {
            let name = format!("sharedindex.{id}");
            let path = repo.layout.git_dir.join(&name);
            match std::fs::read(&path) {
                Ok(bytes) => Ok(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // GIT_INDEX_FILE may point at another repository's split index.
                    let sibling = repo.layout.index_file.with_file_name(name);
                    std::fs::read(&sibling).map_err(|e| Error::io("read shared index", sibling, e))
                }
                Err(e) => Err(Error::io("read shared index", path, e)),
            }
        })
    })
}

/// Discovery returns the physical worktree. An absolute argument can use a
/// symlink to that directory (or an ancestor). Never resolve the name inside
/// the worktree: it may itself be a tracked symlink or a deleted file.
pub(super) fn within<'a>(root: &std::path::Path, path: &'a std::path::Path) -> Result<&'a std::path::Path> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Ok(relative);
    }
    let mut prefix = std::path::PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        if prefix.canonicalize().is_ok_and(|physical| physical == root) {
            return path.strip_prefix(prefix).map_err(|_| Error::invalid("path outside repository"));
        }
    }
    Err(Error::invalid("path outside repository"))
}

fn overlay<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    base: &Snapshot<H>,
    revision: &[u8],
) -> Result<Snapshot<H>> {
    if base.index.conflicts().len() != 0 || base.index.monitor().is_some() {
        return Err(Error::unsupported("ls-files tree overlay with conflicts or fsmonitor"));
    }
    let resolved = revision::resolve::<H>(ctx, revision).map_err(|e| {
        if revision::is_missing(&e) {
            Error::invalid(format!("tree-ish {} not found.", String::from_utf8_lossy(revision)))
        } else {
            e
        }
    })?;
    let mut buf = Vec::new();
    let tree = revision::tree(store, resolved.id, &mut buf)?;
    let prefix = ctx.repo.layout.prefix.as_slice();
    let mut extra = Vec::new();
    let mut index = base.index.cursor();
    fori_diff::tree_to_tree_bounded(
        &crate::stage::Store(store),
        None,
        Some(tree),
        2048,
        |name| name.starts_with(prefix) || prefix.strip_prefix(name).is_some_and(|tail| tail.starts_with(b"/")),
        |change| {
            if change.path.starts_with(prefix) && index.get(change.path, 0)?.is_none() {
                let item = change.after.ok_or_else(|| Error::corrupt("expected a tree overlay entry"))?;
                extra.push((change.path.to_vec(), item));
            }
            Ok(())
        },
    )?;
    let mut entries = base.index.slots().map(|slot| base.index.entry(slot)).collect::<Result<Vec<_>>>()?;
    entries.extend(extra.iter().map(|(path, item)| Entry {
        path,
        id: item.id,
        mode: item.mode,
        stage: 0,
        stat: Default::default(),
        flags: Default::default(),
    }));
    entries.sort_unstable_by_key(|entry| entry.path);
    let mut writer = base.index.sparse_writer(false)?;
    for entry in &entries {
        if memchr::memchr_iter(b'/', entry.path)
            .any(|end| entries.binary_search_by_key(&&entry.path[..end], |r| r.path).is_ok())
        {
            return Err(Error::unsupported("ls-files tree overlay with a file/directory collision"));
        }
        writer.push(*entry)?;
    }
    let index = fori_index::Image::open(writer.finish(None, false)?, base.timestamp(), false)?;
    Ok(base.projected(index))
}

fn list<H: HashKind>(ctx: &mut Context<'_>, opts: Options) -> Result<ExitStatus> {
    let mut base = snapshot::<H>(&ctx.repo)?;
    let store = ctx.objects::<H>()?;
    if let Some(tree) = &opts.with_tree {
        if opts.stage || opts.unmerged {
            return Err(Error::invalid("options 'ls-files --with-tree' and '-s/-u' cannot be used together"));
        }
        if opts.recurse {
            return Err(Error::unsupported("recursive ls-files tree overlay"));
        }
        if base.index.extension(b"sdir").is_some() {
            base = crate::sparse_checkout::read_expanded(ctx)?.0;
        }
        base = overlay(ctx, &store, &base, tree.as_bytes())?;
    }
    let collapsed = base.index.extension(b"sdir").is_some();
    let mut materialized = false;
    if collapsed
        && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?
        && let Some(root) = &ctx.repo.layout.worktree
    {
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if entry.mode == 0o040000
                && root
                    .join(std::ffi::OsStr::from_bytes(entry.path.strip_suffix(b"/").unwrap_or(entry.path)))
                    .symlink_metadata()
                    .is_ok()
            {
                materialized = true;
                break;
            }
        }
    }
    if collapsed && opts.ignored && opts.cached && !opts.sparse {
        materialized = true;
    }
    if materialized {
        base = crate::sparse_checkout::read_expanded(ctx)?.0;
    }
    if materialized && ctx.repo.config.boolean("advice.sparseindexexpanded", true)? {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    let prefix = &ctx.repo.layout.prefix;
    let mut normalized = Vec::new();
    let path_args = if opts.paths.iter().any(|arg| arg.as_bytes().starts_with(b"/")) {
        for arg in &opts.paths {
            let path = std::path::Path::new(arg);
            if path.is_absolute() {
                let rel = within(ctx.root()?, path)?;
                let mut local = OsString::new();
                for _ in prefix.iter().filter(|&&c| c == b'/') {
                    local.push("../");
                }
                local.push("./");
                local.push(rel);
                if fori_repo::directory_operand(arg.as_bytes()) && !local.as_bytes().ends_with(b"/") {
                    local.push("/");
                }
                normalized.push(local);
            } else {
                normalized.push(arg.clone());
            }
        }
        &normalized
    } else {
        &opts.paths
    };
    if prefix.is_empty() && path_args.iter().any(|arg| arg == ".." || arg.as_bytes().starts_with(b"../")) {
        return Err(Error::invalid("path outside repository"));
    }
    let paths = ctx.repo.config.pathspec(prefix, path_args)?;
    let read = |id: &fori_core::Id<H>, data: &mut Vec<u8>| store.read(id, data);
    let attributes = if opts.eol
        || paths.needs_attributes()
        || opts
            .format
            .as_ref()
            .and_then(|f| f.as_ref().ok())
            .is_some_and(|fields| fields.iter().any(|f| matches!(f, format::Field::Eol(_))))
    {
        if opts.recurse {
            return Err(Error::unsupported("recursive ls-files attribute pathspec"));
        }
        if ctx.repo.layout.worktree.is_none() {
            return Err(Error::unsupported("bare ls-files attribute pathspec"));
        }
        let cleaner = fori_work::Cleaner::for_query(
            &ctx.repo,
            &base.index,
            |id, data| crate::merge::read_blob(&store, *id, data),
            &read,
        )?;
        Some(crate::check_attr::PathAttributes::with_cleaner(&ctx.repo, &ctx.overrides, &base.index, cleaner))
    } else {
        None
    };
    let required = if opts.error_unmatch { vec![None; path_args.len()] } else { Vec::new() };
    let mut output = Output {
        index: &base.index,
        attributes,
        opts: &opts,
        store: &store,
        prefix,
        paths,
        required,
        high: ctx.repo.config.boolean("core.quotepath", true)?,
        name: Vec::new(),
        relative: Vec::new(),
        content: Vec::new(),
        bytes: Vec::new(),
    };
    if opts.recurse {
        output.recurse(ctx, &base, &mut Vec::new(), 0)?;
        output.flush(ctx.out)?;
        return output.finish();
    }
    if opts.killed && collapsed {
        return Err(Error::unsupported("ls-files killed paths with a sparse index"));
    }
    let rules = worktree::excludes(ctx, &opts, &base, &store)?;
    let dirty = worktree::observe(ctx, &base, &mut output, &rules)?;
    let ignored = (opts.ignored && opts.cached && (opts.exclude || opts.per_directory.is_some()))
        .then(|| fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config))
        .transpose()?;
    output.flush(ctx.out)?;
    let mut widths = Vec::new();
    let mut sparse_minimum = None;
    if let Some(abbrev) = opts.abbrev
        && (opts.stage || opts.format.is_some())
    {
        let minimum = match abbrev {
            Some(n) => n,
            None => revision::minimum(&ctx.repo.config, &store)?,
        };
        sparse_minimum = Some(minimum);
        let ids = base.index.slots().map(|s| base.index.entry(s).map(|e| e.id)).collect::<Result<Vec<_>>>()?;
        widths.resize(ids.len(), 0);
        store.abbreviations(&ids, minimum, &mut widths)?;
    }
    if opts.cached || opts.modified || opts.deleted {
        // Stream the expanded logical index without building a second DIRC.
        // Git prunes the index by the common directory prefix before it
        // encounters a sparse directory. Never open unrelated trees for a
        // literal within a populated directory.
        let prefixes = (collapsed && !opts.sparse).then(|| output.paths.literal_prefixes()).flatten();
        let parent = prefixes.as_deref().and_then(|paths| match paths {
            [name] => name.iter().rposition(|&b| b == b'/').and_then(|n| name.get(..n)),
            _ => None,
        });
        let mut expansion = None;
        let deduplicate = opts.deduplicate;
        let mut last = None;
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if deduplicate && last == Some(entry.path) {
                continue;
            }
            if opts.ignored && opts.cached {
                let directory = matches!(entry.mode, 0o160000 | 0o040000);
                let path = entry.path.strip_suffix(b"/").unwrap_or(entry.path);
                let matched = match &ignored {
                    Some(tree) => tree.ignored(&rules, fori_core::RepoPath::new(path)?, directory)?,
                    None => rules.check(path, directory).is_some_and(|hit| hit.ignored),
                };
                if !matched {
                    continue;
                }
            }
            if entry.mode == 0o040000 && !opts.sparse {
                if parent.is_some_and(|p| !entry.path.starts_with(p) && !p.starts_with(entry.path)) {
                    continue;
                }
                if expansion.is_none() {
                    if ctx.repo.config.boolean("advice.sparseindexexpanded", true)? {
                        crate::sparse_checkout::expansion_advice(ctx);
                    }
                    expansion = Some(fori_core::trace::region("index", "ensure_full_index"));
                }
                if opts.cached && !opts.unmerged {
                    let mut path = entry.path.to_vec();
                    if !path.ends_with(b"/") {
                        path.push(b'/');
                    }
                    let prefix = path.len();
                    fori_diff::tree_to_tree(&crate::stage::Store(&store), None, Some(entry.id), |c| {
                        let item = c.after.ok_or_else(|| Error::corrupt("missing sparse tree entry"))?;
                        path.truncate(prefix);
                        path.extend_from_slice(c.path);
                        if output.select_tracked(&path, item.mode, ctx.out)? {
                            let mut width = usize::MAX;
                            if let Some(n) = sparse_minimum {
                                store.abbreviations(&[item.id], n, std::slice::from_mut(&mut width))?;
                            }
                            output.tracked(
                                &Entry { path: &path, mode: item.mode, id: item.id, ..entry },
                                b'S',
                                width,
                            )?;
                            if output.bytes.len() >= 65536 {
                                output.flush(ctx.out)?;
                            }
                        }
                        Ok(())
                    })?;
                }
                continue;
            }
            let cached = opts.cached && (!opts.unmerged || entry.stage != 0);
            let change = dirty.get(slot.index());
            let deleted = opts.deleted && change == Some(&worktree::Change::Missing);
            let modified =
                opts.modified && matches!(change, Some(worktree::Change::Missing | worktree::Change::Modified));
            if !(cached || deleted || modified) || !output.select_tracked(entry.path, entry.mode, ctx.out)? {
                continue;
            }
            let width = widths.get(slot.index()).copied().unwrap_or(usize::MAX);
            if cached {
                let tag = if entry.stage != 0 {
                    b'M'
                } else if entry.flags.skip_worktree
                    && !matches!(change, Some(worktree::Change::Materialized | worktree::Change::Modified))
                {
                    b'S'
                } else {
                    b'H'
                };
                output.tracked(&entry, tag, width)?;
            }
            if deleted && (!deduplicate || !cached) {
                output.tracked(&entry, b'R', width)?;
            }
            if modified && (!deduplicate || !cached && !deleted) {
                output.tracked(&entry, b'C', width)?;
            }
            last = Some(entry.path);
            if output.bytes.len() >= 65536 {
                output.flush(ctx.out)?;
            }
        }
    }
    if opts.undo {
        output.undo(&base, &ctx.repo.config, ctx.out)?;
    }
    output.flush(ctx.out)?;
    output.finish()
}
