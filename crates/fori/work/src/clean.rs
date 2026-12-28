use crate::{
    FileStat,
    scan::{child, flags, path},
};
use fori_core::{Error, HashKind, RepoPath, Result};
use fori_index::{Cursor, Index};
use fori_repo::{Attribute, Attributes, Repository};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};
use std::{fs::File, io::Read};

pub struct Cleaned {
    pub filter_ran: bool,
    pub stat: FileStat,
}
pub struct Cleaner<'a, H: HashKind> {
    repo: &'a Repository,
    index: Cursor<'a, H>,
    attrs: Attributes,
    dirs: Vec<(usize, OwnedFd)>,
    base: Vec<u8>,
}
impl<'a, H: HashKind> Cleaner<'a, H> {
    pub fn new(repo: &'a Repository, index: &'a Index<H>) -> Result<Self> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
        let fd = fs::open(root, flags() | OFlags::DIRECTORY, Mode::empty())
            .map_err(|e| Error::io("open worktree", root, e.into()))?;
        let mut this =
            Self { repo, index: index.cursor(), attrs: Attributes::open(repo)?, dirs: Vec::new(), base: Vec::new() };
        this.enter(fd, b"")?;
        Ok(this)
    }
    fn enter(&mut self, fd: OwnedFd, base: &[u8]) -> Result<()> {
        let mut data = Vec::new();
        match fs::openat(&fd, ".gitattributes", flags() | OFlags::NONBLOCK, Mode::empty()) {
            Ok(file) => {
                File::from(file)
                    .take(100 * 1024 * 1024 + 1)
                    .read_to_end(&mut data)
                    .map_err(|e| Error::io("read", ".gitattributes", e))?;
                if data.len() > 100 * 1024 * 1024 {
                    return Err(Error::unsupported("oversized attributes"));
                }
            }
            Err(Errno::NOENT | Errno::LOOP) => {
                let file = path(base).join(".gitattributes");
                if self.index.get(file.as_os_str().as_encoded_bytes(), 0)?.is_some() {
                    return Err(Error::unsupported("attributes require index blob reader"));
                }
            }
            Err(e) => return Err(Error::io("open", ".gitattributes", e.into())),
        }
        self.attrs.push(base, &data);
        self.base.clear();
        self.base.extend_from_slice(base);
        self.dirs.push((base.len(), fd));
        Ok(())
    }
    fn fd(&self) -> Result<&OwnedFd> {
        self.dirs.last().map(|(_, fd)| fd).ok_or_else(|| Error::invalid("missing worktree directory"))
    }
    fn parent<'b>(&mut self, name: &'b [u8]) -> Result<&'b [u8]> {
        RepoPath::new(name)?;
        while !self.base.is_empty() && !name.strip_prefix(self.base.as_slice()).is_some_and(|r| r.starts_with(b"/")) {
            self.dirs.pop();
            self.attrs.pop();
            self.base.truncate(self.dirs.last().map_or(0, |(n, _)| *n));
        }
        let mut start = if self.base.is_empty() { 0 } else { self.base.len() + 1 };
        while let Some(i) = memchr::memchr(b'/', name.get(start..).ok_or_else(changed)?) {
            let end = start + i;
            let fd = child(self.fd()?, name.get(start..end).ok_or_else(changed)?)?.ok_or_else(changed)?;
            self.enter(fd, name.get(..end).ok_or_else(changed)?)?;
            start = end + 1
        }
        name.get(start..).ok_or_else(changed)
    }
    pub fn read(&mut self, name: &[u8], expected: &FileStat, out: &mut Vec<u8>) -> Result<Cleaned> {
        let leaf = self.parent(name)?;
        let fd = self.fd()?;
        out.clear();
        let kind = expected.mode & 0o170000;
        match kind {
            0o120000 => {
                verify(fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW), expected, name)?;
                *out = fs::readlinkat(fd, leaf, std::mem::take(out))
                    .map_err(|e| Error::io("readlink", path(name), e.into()))?
                    .into_bytes();
                verify(fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW), expected, name)?
            }
            0o100000 => {
                let mut file = File::from(
                    fs::openat(fd, leaf, flags() | OFlags::NONBLOCK, Mode::empty())
                        .map_err(|e| Error::io("open", path(name), e.into()))?,
                );
                verify(fs::fstat(&file), expected, name)?;
                file.read_to_end(out).map_err(|e| Error::io("read", path(name), e))?;
                verify(fs::fstat(&file), expected, name)?;
                let attrs = self.attrs.query(name, false);
                for attr in [b"working-tree-encoding".as_slice(), b"filter", b"text", b"crlf", b"eol", b"ident"] {
                    if !matches!(attrs.get(attr), Attribute::Unset | Attribute::Unspecified) {
                        return Err(Error::unsupported("worktree conversion"));
                    }
                }
                if self.repo.config.boolean("core.autocrlf", false)? {
                    return Err(Error::unsupported("core.autocrlf"));
                }
            }
            _ => return Err(Error::unsupported("non-blob worktree path")),
        }
        Ok(Cleaned { filter_ran: false, stat: *expected })
    }
}
fn changed() -> Error {
    Error::invalid("worktree file changed during read")
}
fn verify(stat: rustix::io::Result<fs::Stat>, expected: &FileStat, name: &[u8]) -> Result<()> {
    let actual = FileStat::from(stat.map_err(|e| Error::io("stat", path(name), e.into()))?);
    if actual != *expected {
        return Err(changed());
    }
    Ok(())
}
