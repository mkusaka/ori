//! Clean is the one consumer that needs even leafless subtrees. Determine
//! which directories will be empty before unlinking anything, so -n and -f
//! report the same roots. Never recursively delete an unexamined subtree.
use super::{Context, FileStat, HashKind, Options, Snapshot, work_path};
use crate::effects::clean::{Contents, Scope};
use fori_core::{Error, Result};
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{self, AtFlags, Dir, FileType, Mode, OFlags},
    io::Errno,
};
use std::collections::BTreeSet;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

const OPEN: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

pub(super) struct Directory {
    pub(super) name: Vec<u8>,
    device: i128,
    inode: u64,
    contents: Option<Contents>,
}
pub(super) fn unreadable(root: &Path, name: &[u8]) -> Result<Option<Directory>> {
    let p = work_path::parent(root, name)?;
    if !matches!(fs::openat(&p.dir, p.leaf, OPEN, Mode::empty()), Err(Errno::ACCESS)) {
        return Ok(None);
    }
    let stat = fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| Error::io("stat directory", p.leaf, e.into()))?;
    Ok((FileType::from_raw_mode(stat.st_mode) == FileType::Directory).then(|| Directory {
        name: name.to_vec(),
        contents: None,
        device: i128::from(stat.st_dev),
        inode: stat.st_ino,
    }))
}
// A folded index directory can use a third spelling, different from both
// the operand and the name returned by the directory walk.
pub(super) fn retain_unindexed<H: HashKind>(
    dirs: &mut Vec<Directory>,
    base: &Snapshot<H>,
    ctx: &Context<'_>,
) -> Result<()> {
    if dirs.is_empty() || !ctx.repo.config.boolean("core.ignorecase", false)? {
        return Ok(());
    }
    let mut unindexed: std::collections::HashSet<_> = dirs.iter().map(|dir| dir.name.to_ascii_lowercase()).collect();
    let mut name = Vec::new();
    for slot in base.index.slots() {
        name.clear();
        name.extend_from_slice(base.index.path(slot)?);
        name.make_ascii_lowercase();
        for end in memchr::memchr_iter(b'/', &name).chain(std::iter::once(name.len())) {
            unindexed.remove(&name[..end]);
        }
        if unindexed.is_empty() {
            break;
        }
    }
    dirs.retain(|dir| unindexed.contains(&dir.name.to_ascii_lowercase()));
    Ok(())
}

// -C changes the command prefix, not the invoking process's directory.
// Compare identities rather than lexical paths (symlinks, case folding).
pub(super) fn protect_cwd(dirs: &mut Vec<Directory>) -> Result<Option<Vec<u8>>> {
    if dirs.is_empty() {
        return Ok(None);
    }
    let cwd = fs::stat(".").map_err(|e| Error::io("stat current directory", ".", e.into()))?;
    let Some(here) = dirs.iter().find(|dir| dir.device == i128::from(cwd.st_dev) && dir.inode == cwd.st_ino) else {
        return Ok(None);
    };
    let path = here.name.clone();
    dirs.retain(|dir| !crate::add::matches(&dir.name, &path));
    Ok(Some(path))
}
impl Directory {
    pub(super) fn links(&self) -> impl Iterator<Item = (i128, u64)> + '_ {
        self.contents.iter().flat_map(Contents::links)
    }

    pub(super) fn remove(&self, root: &Path) -> Result<()> {
        let p = work_path::parent(root, &self.name)?;
        let stat = fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| Error::io("stat directory", p.leaf, e.into()))?;
        if !work_path::guard::same_directory(work_path::directory_id(&stat), (self.device, self.inode), || {
            FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        }) {
            return Err(Error::invalid("directory changed before removal"));
        }
        if let Some(contents) = &self.contents {
            contents.remove(&p.dir, p.leaf)?;
            let after = fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| Error::io("stat directory", p.leaf, e.into()))?;
            if !work_path::guard::same_directory(
                work_path::directory_id(&after),
                work_path::directory_id(&stat),
                || true,
            ) {
                return Err(Error::invalid("nested repository replaced during clean"));
            }
        }
        fs::unlinkat(&p.dir, p.leaf, AtFlags::REMOVEDIR).map_err(|e| Error::io("remove directory", p.leaf, e.into()))
    }
}
#[cfg(test)]
#[test]
fn an_empty_replacement_directory_is_not_removed() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let path = root.path().join("empty");
    std::fs::create_dir(&path)?;
    let stat = fs::stat(&path)?;
    let planned =
        Directory { name: b"empty".to_vec(), device: i128::from(stat.st_dev), inode: stat.st_ino, contents: None };
    std::fs::rename(&path, root.path().join("original"))?;
    std::fs::create_dir(&path)?;
    assert!(planned.remove(root.path()).is_err());
    assert!(path.is_dir());
    Ok(())
}

type Selection<'a> = (fori_work::ScanScope<'a>, &'a mut dyn FnMut(&[u8], bool) -> Result<bool>);

struct Walk<'a, H: HashKind> {
    repo: &'a fori_repo::Repository,
    base: &'a Snapshot<H>,
    opts: &'a Options,
    rules: &'a fori_repo::Ignore,
    files: &'a [(&'a [u8], FileStat)],
    nested: &'a BTreeSet<&'a [u8]>,
    scope: fori_work::ScanScope<'a>,
    selected: &'a mut dyn FnMut(&[u8], bool) -> Result<bool>,
    dirs: Vec<Directory>,
    path: Vec<u8>,
    disk_path: Vec<u8>,
    visited: usize,
}
impl<H: HashKind> Walk<'_, H> {
    fn visit(&mut self, fd: &OwnedFd, depth: usize) -> Result<bool> {
        if depth > 256 {
            return Err(Error::unsupported("deep clean directory"));
        }
        self.visited = self.visited.saturating_add(1);
        let len = self.path.len();
        let mut empty = true;
        let entries =
            Dir::read_from(fd).map_err(|e| Error::io("open directory", OsStr::from_bytes(&self.path), e.into()))?;
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("read directory", OsStr::from_bytes(&self.path), e.into()))?;
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            if name.eq_ignore_ascii_case(b".git") {
                empty = false;
                continue;
            }
            self.path.truncate(len);
            self.disk_path.truncate(len);
            let spelling = self.scope.directory_name(fd.as_fd(), &self.path, name);
            if len != 0 {
                self.path.push(b'/');
                self.disk_path.push(b'/');
            }
            self.disk_path.extend_from_slice(name);
            self.path.extend_from_slice(spelling);
            if !self.scope.touches(&self.path) {
                empty = false;
                continue;
            }
            if self.files.binary_search_by(|(p, _)| p.cmp(&self.path.as_slice())).is_ok() {
                continue;
            }
            if !matches!(entry.file_type(), FileType::Directory | FileType::Unknown) {
                empty = false;
                continue;
            }
            let prefix = &self.repo.layout.prefix;
            if self.opts.implicit() && !self.path.starts_with(prefix) && !prefix.starts_with(&self.path) {
                empty = false;
                continue;
            }
            let leaf = OsStr::from_bytes(name);
            let stat = fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| Error::io("stat directory", leaf, e.into()))?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::Directory
                || self.base.index.cursor().get(&self.path, 0)?.is_some()
                || self.disk_path != self.path && self.base.index.cursor().get(&self.disk_path, 0)?.is_some()
            {
                empty = false;
                continue;
            }
            let ignored = self.opts.excluded(&self.path)
                || !self.opts.all
                    && (self.rules.check(&self.path, true).is_some_and(|m| m.ignored)
                        || fori_work::ignored_directory(self.repo, &self.path)?);
            if ignored && !self.opts.ignored {
                empty = false;
                continue;
            }
            let child =
                fs::openat(fd, leaf, OPEN, Mode::empty()).map_err(|e| Error::io("open directory", leaf, e.into()))?;
            self.path.push(b'/');
            let tracked = !self.base.index.directory(&self.path).is_empty()
                || self.path.strip_suffix(b"/") != Some(self.disk_path.as_slice())
                    && !self.base.index.directory(&self.disk_path).is_empty();
            let selected = (self.selected)(&self.path, true)?;
            self.path.pop();
            let eligible = selected && !tracked && (!self.opts.ignored || ignored);
            let mut contents = None;
            let removable = match fs::statat(&child, ".git", AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => self.visit(&child, depth + 1)?,
                Ok(_)
                    if eligible
                        && !self.opts.interactive
                        && !self.opts.ignored
                        && self.opts.excludes.is_none()
                        && self.base.index.conflicts().len() == 0 =>
                {
                    if self.nested.contains(self.path.as_slice()) {
                        if self.opts.force > 1 {
                            contents = Some(
                                Contents::inspect(&self.repo.layout, &child, Scope::DoubleForce)?
                                    .ok_or_else(|| Error::unsupported("protected nested repository"))?,
                            );
                        }
                    } else {
                        contents = Contents::inspect(&self.repo.layout, &child, Scope::InvalidMarker)?;
                    }
                    contents.is_some()
                }
                Ok(_) => false,
                Err(e) => return Err(Error::io("inspect nested repository", leaf, e.into())),
            };
            if removable && eligible {
                self.dirs.push(Directory {
                    name: self.path.clone(),
                    contents,
                    device: i128::from(stat.st_dev),
                    inode: stat.st_ino,
                });
            } else {
                empty = false;
            }
        }
        self.path.truncate(len);
        self.disk_path.truncate(len);
        Ok(empty)
    }
}
pub(super) fn plan<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    base: &Snapshot<H>,
    files: &[(&[u8], FileStat)],
    rules: &fori_repo::Ignore,
    nested: &BTreeSet<&[u8]>,
    (scope, selected): Selection<'_>,
) -> Result<Vec<Directory>> {
    if !opts.dirs && opts.implicit() {
        return Ok(Vec::new());
    }
    let root = ctx.root()?;
    let fd = fs::open(root, OPEN, Mode::empty()).map_err(|e| Error::io("open worktree", root, e.into()))?;
    let _region = fori_core::trace::region("dir", "read_directory");
    let mut walk = Walk {
        repo: &ctx.repo,
        base,
        opts,
        rules,
        files,
        nested,
        scope,
        selected,
        dirs: Vec::new(),
        path: Vec::new(),
        disk_path: Vec::new(),
        visited: 0,
    };
    walk.visit(&fd, 0)?;
    fori_core::trace::number("read_directory", "directories-visited", walk.visited);
    Ok(walk.dirs)
}
