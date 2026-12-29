//! Moving a common gitdir changes both halves of relative worktree links.
//! Never trust a backlink until its .git file points back to this entry.
use crate::effects::bootstrap::Links;
use fori_core::{Error, Result};
use std::{
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(crate) fn line(file: &Path) -> Result<Vec<u8>> {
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

pub(crate) fn plan(git: &Path, target: &Path, relative: bool) -> Result<Links> {
    let mut changes = Links::default();
    let dir = git.join("worktrees");
    if dir.is_symlink() {
        return Err(Error::invalid("symbolic worktree administrative directory"));
    }
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Links::default()),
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
        changes.push(dot, old, after);
        if reverse != raw {
            changes.push(back, raw, reverse);
        }
    }
    Ok(changes)
}
