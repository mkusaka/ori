//! Journal retirement must never recurse through another writer's locks.
use fori_core::{Error, Lock, Reason, Result};
use rustix::fs::{AtFlags, Mode, OFlags, openat, unlinkat};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Catch outstanding writers before recovery changes the index or HEAD.
/// A skip resets the conflicted pick before trying to publish the next
/// command, so its todo lock is checked at that publication boundary.
pub(crate) fn check_journal(dir: &Path, skip_todo: Option<&str>) -> Result<()> {
    let meta = match dir.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("stat", dir, e)),
        Ok(meta) => meta,
    };
    if !meta.is_dir() {
        return Err(Error::invalid("invalid sequencer directory"));
    }
    for entry in fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))? {
        let entry = entry.map_err(|e| Error::io("read", dir, e))?;
        let name = entry.file_name();
        if name.as_encoded_bytes().ends_with(b".lock") && !skip_todo.is_some_and(|s| name == s) {
            return Err(Reason::Locked(entry.path()).into());
        }
    }
    Ok(())
}

/// Acquire the whole set before the first unlink, even if a target is
/// missing but a writer is preparing to install it.
pub(super) fn remove(files: impl IntoIterator<Item = PathBuf>) -> Result<()> {
    let mut held = Vec::new();
    for file in files {
        let lock = Lock::take(&file, 0o666)?.close()?;
        held.push((file, lock));
    }
    for (file, _) in &held {
        if let Err(e) = fs::remove_file(file)
            && e.kind() != ErrorKind::NotFound
        {
            return Err(Error::io("remove", file, e));
        }
    }
    Ok(())
}

// A path-based lock guard would unlink a new session's lock after rename.
struct Locks<'a> {
    dir: &'a File,
    names: Vec<(OsString, u64)>,
}
impl Locks<'_> {
    fn release_one(&mut self) -> std::io::Result<()> {
        let Some((name, ino)) = self.names.pop() else { return Ok(()) };
        if rustix::fs::statat(self.dir, &name, AtFlags::SYMLINK_NOFOLLOW)?.st_ino != ino {
            return Err(ErrorKind::InvalidData.into());
        }
        unlinkat(self.dir, &name, AtFlags::empty())?;
        Ok(())
    }
}
impl Drop for Locks<'_> {
    fn drop(&mut self) {
        while !self.names.is_empty() {
            let _ = self.release_one();
        }
    }
}

pub(crate) fn retire_rebase(dir: &Path) -> Result<()> {
    retire(dir, None)
}

pub(super) fn retire(dir: &Path, allowed: Option<&[&str]>) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let private =
        dir.with_file_name(format!(".fori-retired-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    retire_to(dir, allowed, &private, fori_core::close, |_| Ok(()))
}

fn retire_to(
    dir: &Path,
    allowed: Option<&[&str]>,
    private: &Path,
    mut close: impl FnMut(File) -> std::io::Result<()>,
    mut before_remove: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let io = |e| Error::io("inspect journal", dir, e);
    let pin = File::from(
        rustix::fs::open(dir, OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| io(e.into()))?,
    );
    let original = pin.metadata().map_err(io)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name();
        if name.as_encoded_bytes().ends_with(b".lock") {
            return Err(Reason::Locked(entry.path()).into());
        }
        let meta = entry.metadata().map_err(io)?;
        if !meta.is_file() || allowed.is_some_and(|names| !names.iter().any(|s| name == *s)) {
            return Err(Error::invalid("unexpected journal entry"));
        }
        files.push((name, meta.ino()));
    }
    let mut locks = Locks { dir: &pin, names: Vec::new() };
    for (name, _) in &files {
        let mut lock = name.clone();
        lock.push(".lock");
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
        let fd = openat(&pin, &lock, flags, Mode::RUSR | Mode::WUSR)
            .map_err(|e| Error::io("lock", dir.join(&lock), e.into()))?;
        let file = File::from(fd);
        let path = dir.join(&lock);
        locks.names.push((lock, file.metadata().map_err(io)?.ino()));
        close(file).map_err(|e| Error::io("close journal lock", path, e))?;
    }
    let same = |path: &Path| -> Result<()> {
        let found = path.symlink_metadata().map_err(io)?;
        if (original.dev(), original.ino()) != (found.dev(), found.ino()) {
            return Err(Error::invalid("journal changed"));
        }
        Ok(())
    };
    same(dir)?;
    let mut expected: std::collections::BTreeSet<_> = files.iter().chain(&locks.names).collect();
    for entry in fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let key = (entry.file_name(), entry.metadata().map_err(io)?.ino());
        if !expected.remove(&key) {
            return Err(Error::invalid("journal changed while locking"));
        }
    }
    if !expected.is_empty() {
        return Err(Error::invalid("journal entry disappeared"));
    }
    let parent = private;
    let retired = crate::effects::claim::retire(dir, parent).map_err(|e| Error::io("retire journal", dir, e.into()))?;
    let private = retired.as_path();
    same(private)?;
    for (name, ino) in files {
        let path = private.join(&name);
        before_remove(&path)?;
        if rustix::fs::statat(&pin, &name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| io(e.into()))?.st_ino != ino {
            return Err(Error::invalid("retired journal entry changed"));
        }
        unlinkat(&pin, &name, AtFlags::empty()).map_err(|e| Error::io("remove", path, e.into()))?;
    }
    while let Some((name, _)) = locks.names.last() {
        before_remove(&private.join(name))?;
        locks.release_one().map_err(|e| Error::io("unlock", private, e))?;
    }
    before_remove(private)?;
    same(private)?;
    fs::remove_dir(private).map_err(|e| Error::io("remove", private, e))?;
    if private != parent {
        fs::remove_dir(parent).map_err(|e| Error::io("remove", parent, e))?;
    }
    Ok(())
}

#[test]
fn journal_retirement_boundaries() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-retire-{}", std::process::id()));
    fs::create_dir(&root)?;
    for (session, names) in [
        ("rebase-merge", ["head-name", "onto", "orig-head"]),
        ("rebase-apply", ["next", "last", "rebasing"]),
        ("sequencer", ["head", "todo", "opts"]),
    ] {
        let dir = root.join(session);
        let private = root.join("private");
        for fail in 0..=names.len().saturating_mul(2) {
            fs::create_dir(&dir)?;
            for name in names {
                fs::write(dir.join(name), b"saved")?;
            }
            fs::create_dir(&private)?;
            assert!(retire_to(&dir, None, &private, fori_core::close, |_| Ok(())).is_err());
            for name in names {
                assert_eq!(fs::read(dir.join(name))?, b"saved");
            }
            fs::remove_dir(&private)?;
            let foreign = Lock::take(&dir.join(names[0]), 0o600)?;
            assert!(retire_rebase(&dir).is_err());
            assert!(foreign.path().exists());
            drop(foreign);
            if fail < names.len() {
                let mut closed = 0;
                let close = |file| {
                    fori_core::close(file)?;
                    closed += 1;
                    if closed == fail + 1 {
                        return Err(std::io::ErrorKind::Other.into());
                    }
                    Ok(())
                };
                assert!(retire_to(&dir, None, &private, close, |_| Ok(())).is_err());
                assert_eq!(closed, fail + 1);
                assert!(!private.exists());
                assert_eq!(fs::read_dir(&dir)?.count(), names.len());
                for name in names {
                    assert_eq!(fs::read(dir.join(name))?, b"saved");
                }
            }
            let mut step = 0;
            let result = retire_to(&dir, None, &private, fori_core::close, |_| {
                assert!(!dir.exists());
                if step == fail {
                    return Err(Error::invalid("injected removal failure"));
                }
                step += 1;
                Ok(())
            });
            assert_eq!(step, fail);
            assert!(result.is_err() && !dir.exists() && private.is_dir());
            let child = fs::read_dir(&private)?.next().transpose()?.map(|e| e.path()).filter(|p| p.is_dir());
            let actual = child.as_ref().unwrap_or(&private);
            assert_eq!(fs::read_dir(actual)?.count(), names.len().saturating_sub(fail));
            retire_rebase(actual)?;
            if child.is_some() {
                fs::remove_dir(&private)?;
            }
        }
    }
    fs::remove_dir(root)?;
    Ok(())
}
