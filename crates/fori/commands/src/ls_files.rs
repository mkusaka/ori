mod format;
mod worktree;
use crate::{Context, ExitStatus, output_error, revision, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_index::Entry;
use fori_odb::ObjectStore;
use fori_repo::Pathspec;
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options {
    cached: bool,
    deleted: bool,
    modified: bool,
    others: bool,
    exclude: bool,
    stage: bool,
    unmerged: bool,
    tags: bool,
    valid: bool,
    zero: bool,
    error_unmatch: bool,
    full: bool,
    format: Option<Vec<format::Field>>,
    abbrev: Option<Option<usize>>,
    paths: Vec<OsString>,
}

impl Options {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut opts = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let bytes = arg.as_bytes();
            match bytes {
                b"--" => {
                    opts.paths.extend(args.cloned());
                    break;
                }
                b"--cached" => opts.cached = true,
                b"--deleted" => opts.deleted = true,
                b"--modified" => opts.modified = true,
                b"--others" => opts.others = true,
                b"--stage" => opts.stage = true,
                b"--unmerged" => opts.unmerged = true,
                b"--exclude-standard" => opts.exclude = true,
                b"--error-unmatch" => opts.error_unmatch = true,
                b"--full-name" => opts.full = true,
                b"--abbrev" => opts.abbrev = Some(None),
                b"--no-abbrev" => opts.abbrev = None,
                b"--format" => {
                    opts.format =
                        Some(format::parse(args.next().ok_or_else(|| Error::invalid("missing format"))?.as_bytes())?)
                }
                _ if bytes.starts_with(b"--format=") => {
                    opts.format = Some(format::parse(bytes.strip_prefix(b"--format=").unwrap_or_default())?)
                }
                _ if bytes.starts_with(b"--abbrev=") => {
                    opts.abbrev = Some(Some(revision::number(bytes.strip_prefix(b"--abbrev=").unwrap_or_default())?))
                }
                [b'-', flags @ ..] if !flags.is_empty() => {
                    for flag in flags {
                        match flag {
                            b'c' => opts.cached = true,
                            b'd' => opts.deleted = true,
                            b'm' => opts.modified = true,
                            b'o' => opts.others = true,
                            b's' => opts.stage = true,
                            b'u' => opts.unmerged = true,
                            b't' => opts.tags = true,
                            b'v' => opts.valid = true,
                            b'z' => opts.zero = true,
                            _ => return Err(Error::unsupported("ls-files option")),
                        }
                    }
                }
                _ => opts.paths.push(arg.clone()),
            }
        }
        opts.stage |= opts.unmerged;
        opts.cached |= opts.stage || !(opts.deleted || opts.modified || opts.others);
        Ok(opts)
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let opts = Options::parse(args)?;
    if opts.format.is_some() && (opts.stage || opts.others || opts.tags) {
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, opts),
        Format::Sha256 => list::<Sha256>(ctx, opts),
    }
}

struct Output<'a, H: HashKind> {
    opts: &'a Options,
    store: &'a ObjectStore<H>,
    prefix: &'a [u8],
    paths: Pathspec,
    required: Vec<(Pathspec, bool)>,
    high: bool,
    name: Vec<u8>,
    relative: Vec<u8>,
    bytes: Vec<u8>,
}

impl<H: HashKind> Output<'_, H> {
    fn selected(&self, path: &[u8]) -> Result<bool> {
        if self.opts.paths.is_empty() {
            return Ok(path.starts_with(self.prefix));
        }
        self.paths.matches(path, None)
    }

    fn path(&mut self, path: &[u8]) -> Result<()> {
        for (spec, matched) in &mut self.required {
            if !*matched && spec.matches(path, None)? {
                *matched = true;
            }
        }
        let path = if self.opts.full {
            path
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
        Ok(())
    }

    fn other(&mut self, path: &[u8]) -> Result<()> {
        if !self.selected(path)? {
            return Ok(());
        }
        self.path(path)?;
        if self.opts.tags || self.opts.valid {
            self.bytes.extend_from_slice(b"? ");
        }
        self.bytes.extend_from_slice(&self.name);
        self.bytes.push(if self.opts.zero { 0 } else { b'\n' });
        Ok(())
    }

    fn tracked(&mut self, entry: &Entry<'_, H>, tag: u8, width: usize) -> Result<()> {
        self.path(entry.path)?;
        if let Some(fields) = &self.opts.format {
            let hex = entry.id.hex();
            let id = hex.as_bytes().get(..width).unwrap_or(hex.as_bytes());
            format::render(fields, entry, self.store, &self.name, id, &mut self.bytes)?;
        } else {
            if self.opts.tags || self.opts.valid {
                let lower = self.opts.valid && entry.flags.assume_valid;
                self.bytes.push(if lower { tag.to_ascii_lowercase() } else { tag });
                self.bytes.push(b' ');
            }
            if self.opts.stage {
                write!(self.bytes, "{:06o} ", entry.mode).map_err(output_error)?;
                let hex = entry.id.hex();
                self.bytes.extend_from_slice(hex.as_bytes().get(..width).unwrap_or(hex.as_bytes()));
                self.bytes.extend_from_slice(&[b' ', b'0'.saturating_add(entry.stage), b'\t']);
            }
            self.bytes.extend_from_slice(&self.name);
        }
        self.bytes.push(if self.opts.zero { 0 } else { b'\n' });
        Ok(())
    }

    fn flush(&mut self, out: &mut dyn Write) -> Result<()> {
        out.write_all(&self.bytes).map_err(output_error)?;
        self.bytes.clear();
        Ok(())
    }

    fn finish(&self) -> Result<ExitStatus> {
        let mut failed = false;
        let mut err = std::io::stderr().lock();
        for (arg, (_, matched)) in self.opts.paths.iter().zip(&self.required) {
            if !matched {
                failed = true;
                for bytes in
                    [b"error: pathspec '".as_slice(), arg.as_bytes(), b"' did not match any file(s) known to git\n"]
                {
                    err.write_all(bytes).map_err(output_error)?;
                }
            }
        }
        if failed {
            err.write_all(b"Did you forget to 'git add'?\n").map_err(output_error)?;
            return Ok(ExitStatus::Failure);
        }
        Ok(ExitStatus::Success)
    }
}

fn list<H: HashKind>(ctx: &mut Context<'_>, opts: Options) -> Result<ExitStatus> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if base.index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("ls-files sparse index"));
    }
    let store = ctx.objects::<H>()?;
    let prefix = &ctx.repo.layout.prefix;
    let paths = Pathspec::parse(prefix, &opts.paths)?;
    if paths.needs_attributes() {
        return Err(Error::unsupported("ls-files attribute pathspec"));
    }
    let mut required = Vec::new();
    if opts.error_unmatch {
        for arg in &opts.paths {
            required.push((Pathspec::parse(prefix, std::slice::from_ref(arg))?, false));
        }
    }
    let mut output = Output {
        opts: &opts,
        store: &store,
        prefix,
        paths,
        required,
        high: ctx.repo.config.boolean("core.quotepath", true)?,
        name: Vec::new(),
        relative: Vec::new(),
        bytes: Vec::new(),
    };
    let dirty = worktree::observe(ctx, &base, &mut output)?;
    output.flush(ctx.out)?;
    let mut widths = Vec::new();
    if let Some(abbrev) = opts.abbrev
        && (opts.stage || opts.format.is_some())
    {
        let minimum = match abbrev {
            Some(n) => n,
            None => revision::minimum(&ctx.repo.config, &store)?,
        };
        let ids = base.index.slots().map(|s| base.index.entry(s).map(|e| e.id)).collect::<Result<Vec<_>>>()?;
        widths.resize(ids.len(), 0);
        store.abbreviations(&ids, minimum, &mut widths)?;
    }
    if opts.cached || opts.modified || opts.deleted {
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if !output.selected(entry.path)? {
                continue;
            }
            let width = widths.get(slot.index()).copied().unwrap_or(usize::MAX);
            if opts.cached && (!opts.unmerged || entry.stage != 0) {
                let tag = if entry.stage != 0 {
                    b'M'
                } else if entry.flags.skip_worktree {
                    b'S'
                } else {
                    b'H'
                };
                output.tracked(&entry, tag, width)?;
            }
            if let Some(change) = dirty.get(slot.index()) {
                if opts.deleted && *change == worktree::Change::Missing {
                    output.tracked(&entry, b'R', width)?;
                }
                if opts.modified && *change != worktree::Change::Clean {
                    output.tracked(&entry, b'C', width)?;
                }
            }
            if output.bytes.len() >= 65536 {
                output.flush(ctx.out)?;
            }
        }
    }
    output.flush(ctx.out)?;
    output.finish()
}
