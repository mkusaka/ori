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
pub(crate) fn child(fd: impl rustix::fd::AsFd, name: &[u8]) -> Result<Option<OwnedFd>> {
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
struct Group<'a> {
    dirs: &'a mut [Directory],
    slots: &'a mut [Option<FileStat>],
    start: usize,
}
struct Walk {
    paths: crate::Paths,
    ignore: Ignore,
    mode: Untracked,
    fold: bool,
    prefix: Vec<u8>,
    scratch: Vec<u8>,
}
impl Walk {
    fn children(&mut self, fd: &OwnedFd, group: Group<'_>, list: bool, depth: usize, budget: usize) -> Result<()> {
        let Group { dirs, slots, start } = group;
        let (Some(first), Some(last)) = (dirs.first(), dirs.last()) else { return Ok(()) };
        let size = last.end - first.start;
        let budget = budget.min(crate::tracked::workers(size));
        if budget > 1 && dirs.len() > 1 {
            // Split only between sibling directories. A dominant subtree keeps
            // its share of the worker budget to split again further down.
            let mid = first.start + size / 2;
            let pivot = dirs.partition_point(|d| d.start + (d.end - d.start) / 2 < mid).clamp(1, dirs.len() - 1);
            let boundary = dirs[pivot].start;
            let n = ((boundary - first.start) * budget / size).clamp(1, budget - 1);
            let (a, b) = dirs.split_at_mut(pivot);
            let (left, right) = slots.split_at_mut(boundary - start);
            let mut other = Self {
                paths: Default::default(),
                ignore: self.ignore.clone(),
                mode: self.mode,
                fold: self.fold,
                prefix: self.prefix.clone(),
                scratch: Vec::new(),
            };
            crate::tracked::split(
                || self.children(fd, Group { dirs: a, slots: left, start }, list, depth, n),
                || other.children(fd, Group { dirs: b, slots: right, start: boundary }, list, depth, budget - n),
            )?;
            self.paths.append(other.paths);
            return Ok(());
        }
        let len = self.prefix.len();
        for sub in dirs {
            if let Some(child) = child(fd, &sub.name)? {
                self.prefix.extend_from_slice(&sub.name);
                let descend = list && !self.ignore.direct(&self.prefix, true).is_some_and(|m| m.ignored);
                let range = sub.start - start..sub.end - start;
                self.visit(child, sub, &mut slots[range], descend, depth, budget)?;
                self.prefix.truncate(len)
            }
        }
        Ok(())
    }
    fn visit(
        &mut self,
        fd: OwnedFd,
        tracked: &mut Directory,
        slots: &mut [Option<FileStat>],
        list: bool,
        depth: usize,
        budget: usize,
    ) -> Result<()> {
        if depth > 256 {
            return Err(Error::unsupported("deep worktree"));
        }
        tracked.stat(&fd, slots, list && self.fold, budget)?;
        let len = self.prefix.len();
        let data = if list { read_ignore(&fd)? } else { None };
        if let Some(data) = &data {
            self.ignore.push(&self.prefix, path(&self.prefix).join(".gitignore"), data)
        }
        if len != 0 {
            self.prefix.push(b'/')
        }
        let base = self.prefix.len();
        self.children(
            &fd,
            Group { dirs: &mut tracked.children, slots, start: tracked.start },
            list,
            depth + 1,
            budget,
        )?;
        if list {
            let mut entries = Dir::new(fd).map_err(|e| Error::io("opendir", path(&self.prefix), e.into()))?;
            while let Some(entry) = entries.read() {
                let fd = || entries.fd().map_err(|e| Error::io("dirfd", ".", e.into()));
                let entry = entry.map_err(|e| Error::io("readdir", path(&self.prefix), e.into()))?;
                let name = entry.file_name().to_bytes();
                if matches!(name, b"." | b".." | b".git") || self.fold && name.eq_ignore_ascii_case(b".git") {
                    continue;
                }
                let key = if self.fold && name.iter().any(u8::is_ascii_uppercase) {
                    self.scratch.clear();
                    self.scratch.extend_from_slice(name);
                    self.scratch.make_ascii_lowercase();
                    self.scratch.as_slice()
                } else {
                    name
                };
                let kind = match entry.file_type() {
                    FileType::Unknown => match fs::statat(fd()?, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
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
                if directory && tracked.has_child(name, self.fold) {
                    continue;
                }
                self.prefix.extend_from_slice(name);
                if !self.ignore.direct(&self.prefix, directory).is_some_and(|m| m.ignored) {
                    if directory {
                        if let Some(dir) = child(fd()?, name)? {
                            self.untracked_dir(dir, depth + 1, indexed.is_some())?
                        }
                    } else if matches!(kind, FileType::RegularFile | FileType::Symlink) {
                        self.paths.push(&self.prefix, false)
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
        let before = self.paths.len();
        if !nested {
            self.visit(fd, &mut Directory::default(), &mut [], true, depth, 1)?
        }
        if nested || self.mode == Untracked::Normal && before != self.paths.len() {
            self.paths.truncate(before);
            self.paths.push(&self.prefix, true)
        }
        Ok(())
    }
}
pub fn scan<H: HashKind>(repo: &Repository, index: &Index<H>, untracked: Untracked) -> Result<Scan> {
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let fd = fs::open(root, flags() | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open worktree", root, e.into()))?;
    if index.extension(b"link").is_some() || index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("split or sparse worktree scan"));
    }
    let mut tracked = vec![None; index.len()];
    let jobs = crate::tracked::workers(index.len());
    if untracked == Untracked::No {
        crate::tracked::tracked_only(index, &fd, 0, &mut tracked, jobs)?;
        return Ok(Scan { tracked, untracked: Default::default() });
    }
    let mut walk = Walk {
        paths: Default::default(),
        ignore: Ignore::open(repo)?,
        mode: untracked,
        fold: repo.config.boolean("core.ignorecase", false)?,
        prefix: Vec::new(),
        scratch: Vec::new(),
    };
    walk.visit(fd, &mut Directory::build(index)?, &mut tracked, true, 0, jobs)?;
    walk.paths.sort();
    Ok(Scan { tracked, untracked: walk.paths })
}
