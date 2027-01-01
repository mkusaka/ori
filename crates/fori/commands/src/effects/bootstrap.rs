//! Bootstrap writes precede discovery. Keep exclusive cleanup receipts until clone succeeds.
use crate::init::linked;
use fori_core::{Error, FileMode, Lock, Result, TempFile};
use std::{
    fs,
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};
pub(crate) fn directory(dir: &Path) -> Result<()> {
    if dir.is_symlink() {
        return Err(Error::invalid("symbolic link in repository directory"));
    }
    fs::create_dir_all(dir).map_err(|e| Error::io("create directory", dir, e))
}

pub(crate) fn write_new(file: &Path, bytes: &[u8]) -> Result<()> {
    let parent = file.parent().ok_or_else(|| Error::invalid("missing parent directory"))?;
    let mut temp = TempFile::new(parent, FileMode::Normal)?;
    temp.write_all(bytes).map_err(|e| Error::io("write", file, e))?;
    temp.persist_new(file)
}

pub(crate) fn copy_template(
    source: &Path,
    dest: &Path,
    shared: i32,
    entries: Vec<(PathBuf, fs::FileType)>,
) -> Result<()> {
    for (path, kind) in entries {
        let from = source.join(&path);
        let to = dest.join(path);
        if from.symlink_metadata().map_err(|e| Error::io("stat", &from, e))?.file_type() != kind {
            return Err(Error::invalid("template changed during init"));
        }
        if kind.is_dir() {
            directory(&to)?;
            adjust(&to, shared)?;
        } else if !to.is_symlink() && !to.try_exists().map_err(|e| Error::io("stat", &to, e))? {
            if kind.is_symlink() {
                let link = fs::read_link(&from).map_err(|e| Error::io("read link", &from, e))?;
                symlink(link, &to).map_err(|e| Error::io("create link", &to, e))?;
            } else if kind.is_file() {
                let mut file = fs::File::open(&from).map_err(|e| Error::io("open", &from, e))?;
                // Git copy.c: only executability comes from the source; creation applies the umask.
                let mode = file.metadata().map_err(|e| Error::io("stat", &from, e))?.permissions().mode();
                let create = if mode & 0o111 == 0 { FileMode::Normal } else { FileMode::Custom(0o777) };
                let parent = to.parent().ok_or_else(|| Error::invalid("missing template parent"))?;
                let mut temp = TempFile::new(parent, create)?;
                io::copy(&mut file, &mut temp).map_err(|e| Error::io("copy template", &from, e))?;
                if shared != 0 {
                    let perms = temp.file().metadata().map_err(|e| Error::io("stat", &to, e))?.permissions();
                    temp.file()
                        .set_permissions(adjusted(perms, shared, false))
                        .map_err(|e| Error::io("chmod", &to, e))?;
                }
                temp.persist_new(&to)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn adjust(file: &Path, shared: i32) -> Result<()> {
    if shared == 0 {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(file).map_err(|e| Error::io("stat", file, e))?;
    if metadata.is_symlink() {
        return Err(Error::invalid("symbolic link in shared repository"));
    }
    let permissions = adjusted(metadata.permissions(), shared, metadata.is_dir());
    fs::set_permissions(file, permissions).map_err(|e| Error::io("chmod", file, e))
}

// Git path.c: calc_shared_perm and adjust_shared_perm.
pub(crate) fn adjusted(perms: fs::Permissions, shared: i32, directory: bool) -> fs::Permissions {
    let mode = perms.mode();
    let mut grant = shared.unsigned_abs();
    if mode & 0o200 == 0 {
        grant &= !0o222;
    }
    if mode & 0o100 != 0 {
        grant |= (grant & 0o444) >> 2;
    }
    let mut bits = if shared >= 0 { mode | grant } else { (mode & !0o777) | grant };
    if directory {
        bits |= (bits & 0o444) >> 2;
        if bits & 0o060 != 0 {
            bits |= 0o2000;
        }
    }
    fs::Permissions::from_mode(bits)
}

// Git compat/precompose_utf8.c: probe_utf8_pathname_composition. The
// destination volume, not the operating system, decides normalization.
#[cfg(target_os = "macos")]
pub(crate) fn probe_composition(git: &Path) -> Result<Option<bool>> {
    use std::os::unix::fs::OpenOptionsExt;
    let nfc = git.join("\u{e4}");
    let Ok(file) = fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&nfc) else {
        return Ok(None);
    };
    let accessible = fs::metadata(git.join("a\u{308}")).is_ok_and(|info| info.is_file());
    let own = file.metadata().map_err(|e| Error::io("stat probe", &nfc, e))?;
    let current = fs::symlink_metadata(&nfc).map_err(|e| Error::io("stat probe", &nfc, e))?;
    if own.dev() != current.dev() || own.ino() != current.ino() {
        return Err(Error::invalid("pathname probe replaced"));
    }
    fs::remove_file(&nfc).map_err(|e| Error::io("remove pathname probe", &nfc, e))?;
    fori_core::close(file).map_err(|e| Error::io("close pathname probe", &nfc, e))?;
    Ok(Some(accessible))
}

pub(crate) fn separate_existing(dot: &Path, git: &Path, target: &Path, relative: bool) -> Result<PathBuf> {
    let parent = target.parent().ok_or_else(|| Error::invalid("missing git directory parent"))?;
    let leaf = target.file_name().ok_or_else(|| Error::invalid("invalid separate git directory"))?;
    directory(parent)?;
    let target = parent.canonicalize().map_err(|e| Error::io("resolve", parent, e))?.join(leaf);
    if target == git {
        return Ok(target);
    }
    if target.is_symlink() || target.try_exists().map_err(|e| Error::io("stat", &target, e))? || target.starts_with(git)
    {
        return Err(Error::invalid("separate git directory already exists or overlaps source"));
    }
    let linked = linked::plan(git, &target, relative)?;
    let mut link = fori_core::Lock::take(dot, FileMode::Normal)?;
    link.write_all(&[b"gitdir: ".as_slice(), target.as_os_str().as_bytes(), b"\n"].concat())
        .map_err(|e| Error::io("write gitfile", dot, e))?;
    let link = link.close()?;
    linked.relocate(|| {
        fs::rename(git, &target).map_err(|e| Error::io("move git directory", &target, e))?;
        if let Err(e) = link.commit() {
            fs::rename(&target, git).map_err(|e| Error::io("restore git directory", git, e))?;
            return Err(e);
        }
        Ok(())
    })?;
    Ok(target)
}

/// Only clean up directories and gitfiles we created exclusively.
/// Never remove a pre-existing path or a concurrent replacement.
pub(crate) struct PendingClone {
    path: PathBuf,
    identity: fs::Metadata,
}

impl PendingClone {
    pub(crate) fn create(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io("create parent", parent, e))?;
        }
        fs::create_dir(path).map_err(|e| Error::io("create clone directory", path, e))?;
        let identity = fs::symlink_metadata(path).map_err(|e| Error::io("stat", path, e))?;
        if !identity.is_dir() {
            return Err(Error::invalid("clone directory replaced"));
        }
        Ok(Self { path: path.to_owned(), identity })
    }

    pub(crate) fn keep(mut self) {
        self.path.clear();
    }
}

impl Drop for PendingClone {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty()
            && let Ok(info) = fs::symlink_metadata(&self.path)
            && info.dev() == self.identity.dev()
            && info.ino() == self.identity.ino()
        {
            if info.is_dir() && self.identity.is_dir() {
                let _ = fs::remove_dir_all(&self.path);
            } else if info.is_file() && self.identity.is_file() {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

impl PendingClone {
    pub(crate) fn gitfile(root: &Path, git: &Path, dot: &Path, pending: Option<&mut Vec<Self>>) -> Result<()> {
        // A pre-existing empty worktree isn't owned by the cleanup
        // guard. Record the gitfile's identity before publishing it.
        let mut temp = TempFile::new(root, FileMode::Normal)?;
        temp.write_all(&[b"gitdir: ".as_slice(), git.as_os_str().as_bytes(), b"\n"].concat())
            .map_err(|e| Error::io("write gitfile", dot, e))?;
        if let Some(pending) = pending {
            let identity = temp.file().metadata().map_err(|e| Error::io("stat", dot, e))?;
            pending.push(PendingClone { path: dot.to_owned(), identity });
        }
        temp.persist_new(dot)
    }
}
/// Rewrite a private checkout's link before the staged admin directory moves.
pub(crate) fn retarget_gitfile(dot: &Path, old: &Path, new: &Path) -> Result<()> {
    let line = |path: &Path| [b"gitdir: ".as_slice(), path.as_os_str().as_bytes(), b"\n"].concat();
    let (_, expected) = fori_core::open_regular(dot).map_err(|e| Error::io("open gitfile", dot, e))?;
    let mut lock = Lock::take(dot, FileMode::Normal)?;
    lock.write_all(&line(new)).map_err(|e| Error::io("write gitfile", dot, e))?;
    let lock = lock.close()?;
    fori_core::verify_file(dot, &expected, &line(old))?;
    lock.commit()
}

struct Change {
    file: PathBuf,
    before: Vec<u8>,
    after: Vec<u8>,
}

impl Change {
    fn prepare(&self, undo: bool) -> Result<Lock> {
        let mut lock = Lock::take(&self.file, FileMode::Normal)?;
        let (old, new) = if undo { (&self.after, &self.before) } else { (&self.before, &self.after) };
        if &linked::line(&self.file)? != old {
            return Err(Error::invalid("worktree link changed during init"));
        }
        lock.write_all(new).map_err(|e| Error::io("write link", &self.file, e))?;
        Ok(lock)
    }
}

#[derive(Default)]
pub(crate) struct Links(Vec<Change>);

impl Links {
    pub(crate) fn push(&mut self, file: PathBuf, before: Vec<u8>, after: Vec<u8>) {
        self.0.push(Change { file, before, after });
    }
    fn relocate(self, move_git: impl FnOnce() -> Result<()>) -> Result<()> {
        let locks = self.0.iter().map(|c| c.prepare(false)).collect::<Result<Vec<_>>>()?;
        let mut done = 0;
        let result = locks
            .into_iter()
            .try_for_each(|lock| {
                lock.commit()?;
                done += 1;
                Ok(())
            })
            .and_then(|()| move_git());
        if result.is_err() {
            for change in self.0.iter().take(done).rev() {
                change.prepare(true)?.commit()?;
            }
        }
        result
    }
}
