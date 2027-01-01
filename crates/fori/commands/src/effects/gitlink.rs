//! Worktree lifecycle for submodules whose repositories are already stored
//! under the superproject's modules directory. No URLs are consulted.
use crate::{
    Context,
    config::{self, Matcher, Outcome, Request},
};
use fori_core::{Error, FileMode, Lock, Result, TempFile};
use fori_repo::Repository;
use std::{
    fs,
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn regular(path: &Path) -> Result<fs::File> {
    use rustix::fs::{Mode, OFlags, open};
    let fd = open(path, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty())
        .map_err(|e| Error::io("open", path, e.into()))?;
    Ok(fs::File::from(fd))
}

pub(crate) struct Pointer(fs::File);
impl Pointer {
    pub(crate) fn pin(repo: &Repository) -> Result<Self> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let pointer = Self(regular(&root.join(".git"))?);
        pointer.verify(repo)?;
        Ok(pointer)
    }

    pub(crate) fn verify(&self, repo: &Repository) -> Result<()> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        self.check_file(root)?;
        verify_target(repo, root)
    }

    fn check_file(&self, root: &Path) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let dot = root.join(".git");
        let pin = self.0.metadata().map_err(|e| Error::io("inspect", &dot, e))?;
        if !pin.is_file()
            || pin.len() > 4096
            || pin.nlink() != 1
            || !dot.symlink_metadata().is_ok_and(|m| (m.dev(), m.ino()) == (pin.dev(), pin.ino()))
        {
            return Err(Error::invalid("submodule gitfile changed during checkout"));
        }
        Ok(())
    }
}

fn verify_target(repo: &Repository, root: &Path) -> Result<()> {
    if Repository::resolve_child_git_dir(root)?.as_ref() != Some(&repo.layout.git_dir) {
        return Err(Error::invalid("submodule gitfile target changed"));
    }
    Ok(())
}

// A move can have thousands of descendants. Keep the identity and contents,
// not an open descriptor, and check both again at the moved pathname.
#[derive(PartialEq, Eq)]
pub(super) struct Image {
    stamp: (u64, u64, u64, i64, i64),
    size: u64,
    content: fori_core::Id<fori_core::Sha256>,
}

impl Image {
    fn stamp(meta: &fs::Metadata) -> (u64, u64, u64, i64, i64) {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.nlink(), meta.ctime(), meta.ctime_nsec())
    }

    pub(super) fn new(meta: &fs::Metadata, bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            stamp: Self::stamp(meta),
            size: bytes.len() as u64,
            content: fori_core::hash_object(fori_core::ObjectKind::Blob, bytes)?,
        })
    }

    pub(super) fn check(&self, path: &Path) -> Result<()> {
        let (bytes, meta) = read(path, self.size)?;
        if Self::new(&meta, &bytes)? != *self || !path.symlink_metadata().is_ok_and(|m| Self::stamp(&m) == self.stamp) {
            return Err(Error::invalid(format!("submodule file changed: {}", path.display())));
        }
        Ok(())
    }
}

pub(crate) struct Backlink(Image);
impl Backlink {
    pub(crate) fn capture(repo: &Repository) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let (bytes, meta) = read(&root.join(".git"), 4096)?;
        if meta.nlink() != 1 {
            return Err(Error::invalid("shared submodule gitfile"));
        }
        let saved = Self(Image::new(&meta, &bytes)?);
        saved.verify(repo)?;
        Ok(saved)
    }

    pub(crate) fn verify(&self, repo: &Repository) -> Result<()> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        self.0.check(&root.join(".git"))?;
        verify_target(repo, root)
    }

    pub(crate) fn relocated(&self, repo: &Repository, destination: &Path) -> Result<impl FnOnce() -> Result<()> + '_> {
        let dot = destination.join(".git");
        let mut replacement = TempFile::new(&repo.layout.git_dir, FileMode::Normal)?;
        let path = crate::rev_parse::relative(destination, &repo.layout.git_dir);
        let bytes = [b"gitdir: ".as_slice(), &path, b"\n"].concat();
        replacement.write_all(&bytes).map_err(|e| Error::io("write", &dot, e))?;
        let meta = replacement.file().metadata().map_err(|e| Error::io("inspect", replacement.path(), e))?;
        let prepared = Image::new(&meta, &bytes)?;
        let replacement = replacement.close()?;
        Ok(move || {
            prepared.check(replacement.path())?;
            self.0.check(&dot)?;
            fs::rename(replacement.path(), &dot).map_err(|e| Error::io("rename to", &dot, e))?;
            replacement.keep();
            Ok(())
        })
    }
}

// When an embedded parent moves, the leaf's gitfile still names the old
// location. Revalidate the pinned pair, not a path read through that gitfile.
pub(crate) struct Relink {
    pointer: Pointer,
    root: PathBuf,
    target: PathBuf,
    admin: fs::File,
    original: Vec<u8>,
    config: Vec<u8>,
}

impl Relink {
    pub(crate) fn prepare(repo: &Repository, root: PathBuf, target: PathBuf) -> Result<Self> {
        let admin = &repo.layout.git_dir;
        let pointer = Pointer::pin(repo)?;
        let original = read(&root.join(".git"), 4096)?.0;
        let config = read(&admin.join("config"), 16 * 1024 * 1024)?.0;
        let admin = super::registration::pin(admin)?;
        Ok(Self { pointer, root, target, admin, original, config })
    }

    pub(crate) fn publish(self) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let verify = || {
            self.pointer.check_file(&self.root)?;
            let pin = self.admin.metadata().map_err(|e| Error::io("inspect", &self.target, e))?;
            if !self.target.symlink_metadata().is_ok_and(|m| (m.dev(), m.ino()) == (pin.dev(), pin.ino()))
                || read(&self.root.join(".git"), 4096)?.0 != self.original
                || read(&self.target.join("config"), 16 * 1024 * 1024)?.0 != self.config
            {
                return Err(Error::invalid("nested repository changed during absorption"));
            }
            Ok(())
        };
        verify()?;
        let mut repo = Repository::discover_absorbed(&self.target, &[])?;
        if repo.layout.common_dir != self.target || repo.layout.git_dir != self.target {
            return Err(Error::invalid("unexpected nested repository"));
        }
        repo.layout.worktree = Some(self.root.clone());
        rewrite(&repo, verify)
    }
}

pub(super) fn read(path: &Path, limit: u64) -> Result<(Vec<u8>, fs::Metadata)> {
    let file = regular(path)?;
    let meta = file.metadata().map_err(|e| Error::io("inspect", path, e))?;
    if !meta.is_file() || meta.len() > limit {
        return Err(Error::invalid("invalid submodule metadata"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).map_err(|e| Error::io("read", path, e))?;
    if bytes.len() as u64 > limit {
        return Err(Error::invalid("oversized submodule metadata"));
    }
    Ok((bytes, meta))
}

// Lock the pointer first, then prepare the config rewrite. Neither name
// changes until both locks and both replacement images are ready.
struct Transition {
    pointer: Lock,
    config: Lock,
    changed: bool,
}
impl Transition {
    fn prepare(repo: &Repository, cwd: &Path, connect: bool) -> Result<Self> {
        let pointer = Lock::take(&cwd.join(".git"), FileMode::Normal)?;
        let path = repo.layout.common_dir.join("config");
        let mut config = Lock::take(&path, FileMode::Normal)?;
        let (bytes, meta) = read(&path, 16 * 1024 * 1024)?;
        let value = connect.then(|| crate::rev_parse::relative(&repo.layout.git_dir, cwd));
        let request = Request::Pair {
            key: b"core.worktree",
            value: value.as_deref(),
            matcher: Matcher::Any,
            all: true,
            append: false,
        };
        let mut out = Vec::new();
        let changed = match config::edit::rewrite(&bytes, request, &mut out)? {
            Outcome::Changed => true,
            Outcome::Missing if !connect => false,
            _ => return Err(Error::invalid("cannot update core.worktree")),
        };
        if changed {
            fori_repo::parse(&out, |_, _| Ok(()))?;
            config.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod", &path, e))?;
            config.write_all(&out).map_err(|e| Error::io("write", &path, e))?;
        }
        Ok(Self { pointer, config, changed })
    }
    fn finish(self) -> Result<()> {
        if self.changed {
            self.config.commit()?;
        }
        Ok(())
    }
}

// Walk one component at a time. Never use core.worktree to find a destination.
pub(crate) fn destination(ctx: &Context<'_>, raw: &[u8], applying: bool) -> Result<PathBuf> {
    fori_core::RepoPath::checked(raw, true, true)?;
    let mut path = ctx.root()?.to_path_buf();
    for part in raw.split(|&b| b == b'/') {
        path.push(std::ffi::OsStr::from_bytes(part));
        match path.symlink_metadata() {
            Ok(m) if m.is_dir() => (),
            Ok(m) if !applying && m.is_file() && path == ctx.root()?.join(std::ffi::OsStr::from_bytes(raw)) => {
                return Ok(path);
            }
            Err(e) if !applying && e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("check submodule directory", &path, e)),
            _ => return Err(Error::invalid("unexpected submodule directory")),
        }
    }
    if applying
        && path.is_dir()
        && fs::read_dir(&path).map_err(|e| Error::io("read submodule directory", &path, e))?.next().is_some()
    {
        return Err(Error::unsupported("reconnect non-empty submodule destination"));
    }
    Ok(path)
}

// A forced checkout can repair a stale relative gitfile, but must not
// redirect through it. The destination gitdir is always determined from a
// validated name in this parent's modules directory, never from this text.
pub(crate) fn stale(ctx: &Context<'_>, path: &[u8]) -> Result<Option<Vec<u8>>> {
    use std::os::unix::fs::MetadataExt;
    let mut dir = ctx.root()?.to_owned();
    for component in path.split(|&b| b == b'/') {
        dir.push(std::ffi::OsStr::from_bytes(component));
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Ok(None);
        }
    }
    let dot = dir.join(".git");
    if !dot.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() < 4096 && m.nlink() == 1) {
        return Ok(None);
    }
    let (bytes, _) = read(&dot, 4096)?;
    let Some(target) = bytes.strip_prefix(b"gitdir: ") else { return Ok(None) };
    let target = target.strip_suffix(b"\n").unwrap_or(target);
    if fori_core::RepoPath::checked(target, true, true).is_err() {
        return Ok(None);
    }
    for part in target.split(|&b| b == b'/') {
        dir.push(std::ffi::OsStr::from_bytes(part));
        match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Some(bytes)),
            Ok(m) if m.is_dir() => (),
            _ => return Ok(None),
        }
    }
    Ok(None)
}

pub(crate) fn repair(ctx: &Context<'_>, path: &[u8], expected: &[u8], repo: &Repository) -> Result<()> {
    rewrite(repo, || {
        if stale(ctx, path)?.as_deref() != Some(expected) {
            return Err(Error::invalid("submodule gitfile changed"));
        }
        Ok(())
    })
}

/// Make the explicit clone layout relocatable before publishing its parent.
pub(crate) fn relativize(repo: &Repository) -> Result<()> {
    let pointer = Pointer::pin(repo)?;
    rewrite(repo, || pointer.verify(repo))
}

fn rewrite(repo: &Repository, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    let cwd = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing child worktree"))?;
    let dot = cwd.join(".git");
    let mut transition = Transition::prepare(repo, cwd, true)?;
    verify()?;
    transition
        .pointer
        .write_all(&[b"gitdir: ".as_slice(), &crate::rev_parse::relative(cwd, &repo.layout.git_dir), b"\n"].concat())
        .map_err(|e| Error::io("write", &dot, e))?;
    transition.pointer.commit()?;
    if transition.changed {
        transition.config.commit()?;
    }
    Ok(())
}

// A custom initial update sees no index. Never discard staged or replaced data.
pub(crate) fn reset_index<H: fori_core::HashKind, T>(
    path: &Path,
    clean: &crate::stage::Snapshot<H>,
    connect: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let _lock = Lock::take(path, FileMode::Normal)?;
    if !clean.unchanged(path) || path.is_symlink() {
        return Err(Error::invalid("retained submodule index changed"));
    }
    let child = connect()?;
    if clean.metadata.is_some() {
        if !clean.unchanged(path) || path.is_symlink() {
            return Err(Error::invalid("retained submodule index changed"));
        }
        fs::remove_file(path).map_err(|e| Error::io("clear retained index", path, e))?;
    }
    Ok(child)
}

pub(crate) fn reconnect(ctx: &Context<'_>, path: &[u8], repo: &Repository) -> Result<PathBuf> {
    let dir = destination(ctx, path, false)?;
    if !dir.try_exists().map_err(|e| Error::io("inspect", &dir, e))? {
        fs::create_dir(&dir).map_err(|e| Error::io("create", &dir, e))?;
    }
    link(ctx, path, repo)
}

pub(crate) fn link(ctx: &Context<'_>, path: &[u8], repo: &Repository) -> Result<PathBuf> {
    link_directory(destination(ctx, path, true)?, repo)
}

pub(crate) fn link_preserving(ctx: &Context<'_>, path: &[u8], repo: &Repository) -> Result<PathBuf> {
    let cwd = destination(ctx, path, false)?;
    if !cwd.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(Error::invalid("submodule destination changed"));
    }
    link_directory(cwd, repo)
}

fn link_directory(cwd: PathBuf, repo: &Repository) -> Result<PathBuf> {
    let admin = &repo.layout.git_dir;
    let dot = cwd.join(".git");
    let transition = Transition::prepare(repo, &cwd, true)?;
    let mut gitfile = TempFile::new(&cwd, FileMode::Normal)?;
    gitfile
        .write_all(&[b"gitdir: ".as_slice(), &crate::rev_parse::relative(&cwd, admin), b"\n"].concat())
        .map_err(|e| Error::io("write", &dot, e))?;
    gitfile.persist_new(&dot)?;
    transition.finish()?;
    Ok(cwd)
}

pub(crate) fn disconnect(ctx: &Context<'_>, pointer: Pointer) -> Result<()> {
    let root = ctx.root()?;
    let transition = Transition::prepare(&ctx.repo, root, false)?;
    let dot = root.join(".git");
    pointer.verify(&ctx.repo)?;
    fs::remove_file(&dot).map_err(|e| Error::io("remove", &dot, e))?;
    transition.finish()?;
    if fs::read_dir(root).map_err(|e| Error::io("inspect", root, e))?.next().is_none() {
        fs::remove_dir(root).map_err(|e| Error::io("remove", root, e))?;
    }
    Ok(())
}
