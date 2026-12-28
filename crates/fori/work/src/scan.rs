use crate::tracked::{Directory, FileStat};
use fori_core::{Error, HashKind, Result};
use fori_index::Index;
use fori_repo::{Ignore, Repository};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Dir, FileType, Mode, OFlags},
    io::Errno,
};
use std::{ffi::OsStr, fs::File, io::Read, os::unix::ffi::OsStrExt, path::Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Untracked {
    No,
    Normal,
    All,
}
#[derive(Debug, Default)]
pub struct Scan {
    pub tracked: Vec<Option<FileStat>>,
    pub untracked: crate::Paths,
}
pub(crate) fn path(name: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(name))
}
pub(crate) fn flags() -> OFlags {
    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW
}
pub(crate) fn child(fd: &OwnedFd, name: &[u8]) -> Result<Option<OwnedFd>> {
    match fs::openat(fd, name, flags() | OFlags::DIRECTORY, Mode::empty()) {
        Ok(child) => Ok(Some(child)),
        Err(Errno::LOOP | Errno::NOTDIR | Errno::NOENT) => Ok(None),
        Err(e) => Err(Error::io("open directory", path(name), e.into())),
    }
}
fn read_ignore(fd: &OwnedFd) -> Result<Option<Vec<u8>>> {
    let file = match fs::openat(fd, ".gitignore", flags() | OFlags::NONBLOCK, Mode::empty()) {
        Ok(f) => File::from(f),
        Err(Errno::NOENT | Errno::LOOP) => return Ok(None),
        Err(e) => return Err(Error::io("open", ".gitignore", e.into())),
    };
    let mut data = Vec::new();
    file.take(100 * 1024 * 1024 + 1).read_to_end(&mut data).map_err(|e| Error::io("read", ".gitignore", e))?;
    if data.len() > 100 * 1024 * 1024 {
        return Err(Error::unsupported("oversized .gitignore"));
    }
    Ok(Some(data))
}
fn marker(fd: &OwnedFd, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    let s = match fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => s,
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(Error::io("stat", name, e.into())),
    };
    if FileType::from_raw_mode(s.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    let file = fs::openat(fd, name, flags() | OFlags::NONBLOCK, Mode::empty())
        .map_err(|e| Error::io("open", name, e.into()))?;
    let mut bytes = Vec::new();
    File::from(file).take(limit).read_to_end(&mut bytes).map_err(|e| Error::io("read", name, e))?;
    while matches!(bytes.last(), Some(b'\r' | b'\n')) {
        bytes.pop();
    }
    Ok(Some(bytes))
}
fn nested_repo(fd: &OwnedFd) -> Result<bool> {
    let git = if let Some(git) = child(fd, b".git")? {
        git
    } else {
        let Some(data) = marker(fd, ".git", (1 << 20) + 1)? else { return Ok(false) };
        let Some(target) = data.strip_prefix(b"gitdir: ").filter(|_| data.len() <= 1 << 20) else { return Ok(false) };
        let Some(git) = child(fd, target)? else { return Ok(false) };
        git
    };
    let valid = if let Some(head) = marker(&git, "HEAD", 255)? {
        head.strip_prefix(b"ref:").is_some_and(|r| r.trim_ascii_start().starts_with(b"refs/"))
            || matches!(head.len(), 40 | 64) && head.iter().all(u8::is_ascii_hexdigit)
    } else {
        fs::readlinkat(&git, "HEAD", Vec::new()).is_ok_and(|p| p.as_bytes().starts_with(b"refs/"))
    };
    if !valid {
        return Ok(false);
    }
    let common = if let Some(name) = marker(&git, "commondir", 4096)? {
        let Some(common) = child(&git, &name)? else { return Ok(false) };
        common
    } else {
        git
    };
    Ok(child(&common, b"objects")?.is_some() && child(&common, b"refs")?.is_some())
}
struct Walk {
    output: Scan,
    ignore: Ignore,
    mode: Untracked,
    fold: bool,
    prefix: Vec<u8>,
    scratch: Vec<u8>,
}
impl Walk {
    fn visit(&mut self, fd: OwnedFd, tracked: &mut Directory, list: bool, depth: usize) -> Result<()> {
        if depth > 256 {
            return Err(Error::unsupported("deep worktree"));
        }
        tracked.stat(&fd, &mut self.output.tracked, self.fold)?;
        let len = self.prefix.len();
        let data = if list { read_ignore(&fd)? } else { None };
        if let Some(data) = &data {
            self.ignore.push(&self.prefix, path(&self.prefix).join(".gitignore"), data)
        }
        if len != 0 {
            self.prefix.push(b'/')
        }
        let base = self.prefix.len();
        for (name, sub) in &mut tracked.children {
            if let Some(child) = child(&fd, name)? {
                self.prefix.extend_from_slice(name);
                let descend = list && !self.ignore.direct(&self.prefix, true).is_some_and(|m| m.ignored);
                self.visit(child, sub, descend, depth + 1)?;
                self.prefix.truncate(base)
            }
        }
        if list {
            let entries = Dir::read_from(&fd).map_err(|e| Error::io("opendir", path(&self.prefix), e.into()))?;
            for entry in entries {
                let entry = entry.map_err(|e| Error::io("readdir", path(&self.prefix), e.into()))?;
                let name = entry.file_name().to_bytes();
                if matches!(name, b"." | b".." | b".git") || self.fold && name.eq_ignore_ascii_case(b".git") {
                    continue;
                }
                let key = if self.fold {
                    self.scratch.clear();
                    self.scratch.extend_from_slice(name);
                    self.scratch.make_ascii_lowercase();
                    self.scratch.as_slice()
                } else {
                    name
                };
                let kind = match entry.file_type() {
                    FileType::Unknown => match fs::statat(&fd, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(s) => FileType::from_raw_mode(s.st_mode),
                        Err(Errno::NOENT) => continue,
                        Err(e) => return Err(Error::io("lstat", path(name), e.into())),
                    },
                    t => t,
                };
                let directory = kind == FileType::Directory;
                let indexed = tracked.tracked(key);
                if indexed.is_some_and(|link| link || !directory || self.mode == Untracked::Normal) {
                    continue;
                }
                if directory
                    && (tracked.children.contains_key(name)
                        || self.fold && tracked.children.keys().any(|k| k.eq_ignore_ascii_case(name)))
                {
                    continue;
                }
                self.prefix.extend_from_slice(name);
                if !self.ignore.direct(&self.prefix, directory).is_some_and(|m| m.ignored) {
                    if directory {
                        if let Some(dir) = child(&fd, name)? {
                            self.untracked_dir(dir, depth + 1, indexed.is_some())?
                        }
                    } else if matches!(kind, FileType::RegularFile | FileType::Symlink) {
                        self.output.untracked.push(&self.prefix, false)
                    }
                }
                self.prefix.truncate(base)
            }
        }
        self.prefix.truncate(len);
        if data.is_some() {
            self.ignore.pop()
        }
        Ok(())
    }
    fn untracked_dir(&mut self, fd: OwnedFd, depth: usize, indexed: bool) -> Result<()> {
        let nested = nested_repo(&fd)?;
        if nested && indexed {
            return Ok(());
        }
        let before = self.output.untracked.len();
        if !nested {
            self.visit(fd, &mut Directory::default(), true, depth)?
        }
        if nested || self.mode == Untracked::Normal && before != self.output.untracked.len() {
            self.output.untracked.truncate(before);
            self.output.untracked.push(&self.prefix, true)
        }
        Ok(())
    }
}
pub fn scan<H: HashKind>(repo: &Repository, index: &Index<H>, untracked: Untracked) -> Result<Scan> {
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let fd = fs::open(root, flags() | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open worktree", root, e.into()))?;
    let list = untracked != Untracked::No;
    let mut walk = Walk {
        output: Scan { tracked: vec![None; index.len()], untracked: crate::Paths::default() },
        ignore: if list { Ignore::open(repo)? } else { Ignore::default() },
        mode: untracked,
        fold: repo.config.boolean("core.ignorecase", false)?,
        prefix: Vec::new(),
        scratch: Vec::new(),
    };
    walk.visit(fd, &mut Directory::build(index)?, list, 0)?;
    walk.output.untracked.sort();
    Ok(walk.output)
}
