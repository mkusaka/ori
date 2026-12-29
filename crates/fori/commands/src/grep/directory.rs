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

#[derive(Default)]
struct Listing {
    ignore: Option<fori_repo::Ignore>,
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
        prefix: usize,
    ) -> Result<()> {
        if depth > 256 {
            return Err(Error::unsupported("deep grep directory"));
        }
        let base = path.len();
        let mut pushed = false;
        if let Some(rules) = &mut self.ignore
            && let Some(file) = open(fd, b".gitignore", false)?
        {
            let file = File::from(file);
            let origin = OsStr::from_bytes(path).to_owned();
            if file.metadata().map_err(|e| Error::io("stat .gitignore", &origin, e))?.is_file() {
                const LIMIT: u64 = 100 * 1024 * 1024;
                let mut data = Vec::new();
                file.take(LIMIT).read_to_end(&mut data).map_err(|e| Error::io("read .gitignore", &origin, e))?;
                if (data.len() as u64) < LIMIT {
                    let dir = path.strip_suffix(b"/").unwrap_or(path);
                    rules.push(dir, std::path::Path::new(&origin).join(".gitignore"), &data);
                    pushed = true;
                }
            }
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
                    if opts.paths.is_empty() && opts.depth.is_some_and(|max| depth >= max) {
                        continue;
                    }
                    let Some(child) = open(fd, name, true)? else { continue };
                    path.push(b'/');
                    self.walk(&child, path, opts, paths, depth.saturating_add(1), prefix)?;
                }
                FileType::RegularFile
                    if paths.matches(path, None)?
                        && opts.within_depth(
                            path.get(prefix..).ok_or_else(|| Error::invalid("invalid grep prefix"))?,
                        )? =>
                {
                    let start = self.names.len();
                    self.names.extend_from_slice(path);
                    self.spans.push(start..self.names.len());
                }
                _ => (),
            }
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
        let root =
            fs::open(cwd, flags() | OFlags::DIRECTORY, Mode::empty()).map_err(|e| Error::io("open", cwd, e.into()))?;
        let mut listing = Listing::default();
        if self.opts.exclude == Some(true) {
            if !self.prefix.is_empty() {
                return Err(Error::unsupported("grep parent exclusion layers"));
            }
            listing.ignore = Some(fori_repo::Ignore::open(self.repo)?);
        }
        listing.walk(&root, &mut self.prefix.to_vec(), self.opts, self.paths, 0, self.prefix.len())?;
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
        return Err(Error::invalid("not a git repository"));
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
    let paths = ctx.config.pathspec(b"", &opts.paths)?;
    if paths.needs_attributes() {
        return Err(Error::unsupported("grep attribute pathspec"));
    }
    let quote = ctx.config.boolean("core.quotepath", true)?;
    let root = fs::open(&ctx.cwd, flags() | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open", &ctx.cwd, e.into()))?;
    let mut listing = Listing::default();
    if opts.exclude == Some(true) {
        listing.ignore = Some(fori_repo::Ignore::standalone(&ctx.config, &ctx.cwd)?);
    }
    listing.walk(&root, &mut Vec::new(), &opts, &paths, 0, 0)?;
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
