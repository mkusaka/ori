//! `grep --no-index` without a repository has neither an index nor a
//! repository attribute stack. Open each component relative to its parent.
use super::{ExitStatus, Matches, Options, Pathspec, Source, options, output_error};
use crate::Standalone;
use fori_core::{Error, Result};
use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;

fn flags() -> OFlags {
    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
}

fn open(fd: &OwnedFd, leaf: &[u8], directory: bool) -> Result<Option<OwnedFd>> {
    let extra = if directory { OFlags::DIRECTORY } else { OFlags::empty() };
    match fs::openat(fd, leaf, flags() | extra, Mode::empty()) {
        Ok(file) => Ok(Some(file)),
        Err(Errno::LOOP | Errno::NOENT | Errno::NOTDIR) => Ok(None),
        Err(e) => Err(Error::io("open", OsStr::from_bytes(leaf), e.into())),
    }
}

fn rules(fd: &OwnedFd, name: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(file) = open(fd, name, false)? else { return Ok(None) };
    let file = File::from(file);
    let leaf = OsStr::from_bytes(name);
    if !file.metadata().map_err(|e| Error::io("stat", leaf, e))?.is_file() {
        return Ok(None);
    }
    const LIMIT: u64 = 100 * 1024 * 1024;
    let mut data = Vec::new();
    file.take(LIMIT).read_to_end(&mut data).map_err(|e| Error::io("read", leaf, e))?;
    Ok(((data.len() as u64) < LIMIT).then_some(data))
}

#[derive(Default)]
struct Listing {
    ignore: Option<fori_repo::Ignore>,
    attributes: Option<fori_repo::Attributes>,
    worktree: bool,
    names: Vec<u8>,
    spans: Vec<Range<usize>>,
}

impl Listing {
    fn walk(
        &mut self,
        fd: &OwnedFd,
        path: &mut Vec<u8>,
        opts: &Options,
        paths: &Pathspec,
        depth: usize,
        prefix: &[u8],
    ) -> Result<()> {
        if depth > 256 {
            return Err(Error::unsupported("deep grep directory"));
        }
        let base = path.len();
        let dir = path.strip_suffix(b"/").unwrap_or(path);
        let mut pushed = false;
        if let Some(ignore) = &mut self.ignore
            && let Some(data) = rules(fd, b".gitignore")?
        {
            ignore.push(dir, std::path::Path::new(OsStr::from_bytes(dir)).join(".gitignore"), &data);
            pushed = true;
        }
        let mut pushed_attrs = false;
        if self.worktree
            && let Some(attrs) = &mut self.attributes
            && let Some(data) = rules(fd, b".gitattributes")?
        {
            attrs.push(dir, &data);
            pushed_attrs = true;
        }
        let entries = Dir::read_from(fd).map_err(|e| Error::io("opendir", OsStr::from_bytes(path), e.into()))?;
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("readdir", OsStr::from_bytes(path), e.into()))?;
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b".." | b".git") {
                continue;
            }
            path.truncate(base);
            path.extend_from_slice(name);
            let kind = match entry.file_type() {
                FileType::Unknown => match fs::statat(fd, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(stat) => FileType::from_raw_mode(stat.st_mode),
                    Err(Errno::NOENT) => continue,
                    Err(e) => return Err(Error::io("stat", OsStr::from_bytes(path), e.into())),
                },
                kind => kind,
            };
            if self
                .ignore
                .as_ref()
                .and_then(|rules| rules.direct(path, kind == FileType::Directory))
                .is_some_and(|hit| hit.ignored)
            {
                continue;
            }
            match kind {
                FileType::Directory => {
                    path.push(b'/');
                    let dir = path.strip_suffix(b"/").unwrap_or(path);
                    let attrs = self.attributes.as_mut().map(|a| a.query(dir, true).with_object_mode(Some(0o040000)));
                    if !paths.matches_at_depth(path, attrs.as_ref(), opts.depth, prefix)? {
                        continue;
                    }
                    let Some(child) = open(fd, name, true)? else { continue };
                    self.walk(&child, path, opts, paths, depth.saturating_add(1), prefix)?;
                }
                FileType::RegularFile => {
                    let mode = if self.attributes.is_some() && paths.needs_object_mode(path, false) {
                        let stat = match fs::statat(fd, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => stat,
                            Ok(_) | Err(Errno::NOENT) => continue,
                            Err(e) => return Err(Error::io("stat", OsStr::from_bytes(path), e.into())),
                        };
                        Some(if stat.st_mode & 0o100 == 0 { 0o100644 } else { 0o100755 })
                    } else {
                        None
                    };
                    let attrs = self.attributes.as_mut().map(|a| a.query(path, false).with_object_mode(mode));
                    if !paths.matches_at_depth(path, attrs.as_ref(), opts.depth, prefix)? {
                        continue;
                    }
                    let start = self.names.len();
                    self.names.extend_from_slice(path);
                    self.spans.push(start..self.names.len());
                }
                _ => (),
            }
        }
        if pushed_attrs && let Some(attrs) = &mut self.attributes {
            attrs.pop();
        }
        if pushed && let Some(rules) = &mut self.ignore {
            rules.pop();
        }
        Ok(())
    }
}

// --no-index sees nested repositories as ordinary directories. An
// untracked scan would instead return a collapsed "child/" marker.
impl<H: fori_core::HashKind> super::Search<'_, H> {
    pub(super) fn directory(&self, cwd: &std::path::Path, out: &mut Matches) -> Result<()> {
        let from_root = !self.opts.paths.is_empty() || self.opts.exclude == Some(true);
        let start = if from_root { self.repo.layout.worktree.as_deref().unwrap_or(cwd) } else { cwd };
        let root = fs::open(start, flags() | OFlags::DIRECTORY, Mode::empty())
            .map_err(|e| Error::io("open", start, e.into()))?;
        let mut listing = Listing { worktree: true, ..Listing::default() };
        if self.opts.exclude == Some(true) {
            listing.ignore = Some(fori_repo::Ignore::open(self.repo)?);
        }
        if self.paths.needs_attributes() {
            listing.attributes = Some(fori_repo::Attributes::open(self.repo)?);
        }
        let mut base = if from_root { Vec::new() } else { self.prefix.to_vec() };
        listing.walk(&root, &mut base, self.opts, self.paths, 0, self.prefix)?;
        let mut paths: Vec<_> = listing.spans.into_iter().filter_map(|r| listing.names.get(r)).collect();
        paths.sort_unstable();
        let image = fori_index::Image::empty();
        self.opts.parallel(&paths, out, |_, chunk, result| self.files(&image, chunk, result))
    }
}

fn read(root: &OwnedFd, path: &[u8], data: &mut Vec<u8>) -> Result<bool> {
    let mut parent = None;
    let mut parts = path.split(|&b| b == b'/').peekable();
    while let Some(name) = parts.next() {
        let directory = parts.peek().is_some();
        let Some(fd) = open(parent.as_ref().unwrap_or(root), name, directory)? else { return Ok(false) };
        if directory {
            parent = Some(fd);
            continue;
        }
        let mut file = File::from(fd);
        if !file.metadata().map_err(|e| Error::io("stat", OsStr::from_bytes(path), e))?.is_file() {
            return Ok(false);
        }
        data.clear();
        file.read_to_end(data).map_err(|e| Error::io("read", OsStr::from_bytes(path), e))?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = options::parse(&ctx.config, &ctx.cwd, args)?;
    opts.colours = opts.colour.resolve(crate::colour::Palette::default());
    if opts.textconv || opts.open.is_some() {
        return Err(Error::unsupported("standalone grep textconv or pager"));
    }
    if opts.source != Source::Directory && ctx.config.boolean("grep.fallbacktonoindex", false)? {
        opts.source = match opts.source {
            Source::Cached => {
                return Err(Error::invalid("options '--no-index' and '--cached' cannot be used together"));
            }
            Source::Untracked => {
                return Err(Error::invalid("options '--no-index' and '--untracked' cannot be used together"));
            }
            _ => Source::Directory,
        };
    }
    if opts.source != Source::Directory || !opts.revisions.is_empty() {
        return Err(Error::invalid(crate::options::NO_REPOSITORY));
    }
    if let Some(path) = opts.paths.iter().find(|path| {
        path.as_bytes().split(|&b| b == b'/').find(|part| !part.is_empty() && *part != b".") == Some(b"..")
    }) {
        if !opts.explicit_paths
            && !path.as_bytes().iter().any(|b| b"*?[\\".contains(b))
            && std::fs::symlink_metadata(ctx.cwd.join(path)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(Error::invalid(format!(
                "{}: no such path in the working tree.\nUse 'git <command> -- <path>...' to specify paths that do not exist locally.",
                path.to_string_lossy()
            )));
        }
        return Err(Error::invalid(format!("'{}' is outside the directory tree", path.to_string_lossy())));
    }
    if opts.max == Some(0) {
        return Ok(ExitStatus::Failure);
    }
    let paths = Pathspec::grep(None, &opts.paths, ctx.config.pathspec_defaults)?;
    let quote = ctx.config.boolean("core.quotepath", true)?;
    let root = fs::open(&ctx.cwd, flags() | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open", &ctx.cwd, e.into()))?;
    let mut listing = Listing::default();
    if opts.exclude == Some(true) {
        listing.ignore = Some(fori_repo::Ignore::standalone(&ctx.config, &ctx.cwd)?);
    }
    if paths.needs_attributes() {
        listing.attributes = Some(fori_repo::Attributes::standalone(&ctx.config, &ctx.cwd)?);
    }
    listing.walk(&root, &mut Vec::new(), &opts, &paths, 0, b"")?;
    let mut paths: Vec<_> = listing.spans.into_iter().filter_map(|r| listing.names.get(r)).collect();
    paths.sort_unstable();
    let mut result = Matches::default();
    opts.parallel(&paths, &mut result, |_, chunk, out| {
        let mut bytes = Vec::new();
        let mut name = Vec::new();
        for path in chunk {
            if !read(&root, path, &mut bytes)? {
                continue;
            }
            let Some(candidate) = opts.candidate(&bytes) else { continue };
            name.clear();
            if opts.zero {
                name.extend_from_slice(path);
            } else {
                fori_diff::quote_path(&mut name, path, quote);
            }
            opts.search(candidate, &name, super::FileKind::default(), out)?;
            if opts.quiet && out.hit {
                break;
            }
        }
        Ok(())
    })?;
    ctx.out.write_all(&result.bytes).map_err(output_error)?;
    Ok(if result.hit { ExitStatus::Success } else { ExitStatus::Failure })
}
