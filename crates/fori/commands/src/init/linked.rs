//! Moving a common gitdir changes both halves of relative worktree links.
//! Never trust a backlink until its .git file points back to this entry.
use fori_core::{Error, FileMode, Lock, Result};
use std::{
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn line(file: &Path) -> Result<Vec<u8>> {
    if !file.symlink_metadata().map_err(|e| Error::io("stat", file, e))?.is_file() {
        return Err(Error::invalid("not a regular worktree link"));
    }
    fs::read(file).map_err(|e| Error::io("read", file, e))
}

fn resolve(root: &Path, data: &[u8]) -> Result<PathBuf> {
    let path = root.join(super::path(data.strip_suffix(b"\n").unwrap_or(data)));
    if path.is_symlink() {
        return Err(Error::invalid("symbolic worktree link"));
    }
    path.canonicalize().map_err(|e| Error::io("resolve", path, e))
}

fn path_from(dir: &Path, to: &Path, relative: bool) -> PathBuf {
    if relative {
        let mut prefix = PathBuf::new();
        for base in dir.ancestors() {
            if let Ok(rest) = to.strip_prefix(base) {
                return prefix.join(rest);
            }
            prefix.push("..");
        }
    }
    to.to_owned()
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
        if &line(&self.file)? != old {
            return Err(Error::invalid("worktree link changed during init"));
        }
        lock.write_all(new).map_err(|e| Error::io("write link", &self.file, e))?;
        Ok(lock)
    }
}

#[derive(Default)]
pub(super) struct Links(Vec<Change>);

impl Links {
    pub(super) fn plan(git: &Path, target: &Path, relative: bool) -> Result<Self> {
        let mut changes = Vec::new();
        let dir = git.join("worktrees");
        if dir.is_symlink() {
            return Err(Error::invalid("symbolic worktree administrative directory"));
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(Error::io("read", dir, e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("read", &dir, e))?;
            let admin = entry.path();
            if !entry.file_type().map_err(|e| Error::io("stat", &admin, e))?.is_dir() {
                continue;
            }
            let back = admin.join("gitdir");
            let raw = line(&back)?;
            let dot = resolve(&admin, &raw)?;
            let work = dot
                .parent()
                .filter(|_| dot.ends_with(".git") && !dot.starts_with(git))
                .ok_or_else(|| Error::invalid("invalid worktree backlink"))?;
            let old = line(&dot)?;
            let forward = old.strip_prefix(b"gitdir: ").ok_or_else(|| Error::invalid("invalid worktree gitfile"))?;
            if resolve(work, forward)? != admin {
                return Err(Error::invalid("mismatched worktree gitfile"));
            }
            let new = target.join("worktrees").join(entry.file_name());
            let path = path_from(work, &new, relative);
            let after = [b"gitdir: ".as_slice(), path.as_os_str().as_bytes(), b"\n"].concat();
            let path = path_from(&new, &dot, relative);
            let reverse = [path.as_os_str().as_bytes(), b"\n"].concat();
            changes.push(Change { file: dot, before: old, after });
            if reverse != raw {
                changes.push(Change { file: back, before: raw, after: reverse });
            }
        }
        Ok(Self(changes))
    }

    pub(super) fn relocate(self, move_git: impl FnOnce() -> Result<()>) -> Result<()> {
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
