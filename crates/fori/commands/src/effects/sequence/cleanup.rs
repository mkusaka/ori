//! Journal retirement must never recurse through another writer's locks.
use fori_core::{Error, Lock, Reason, Result};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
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

pub(crate) fn retire_rebase(dir: &Path) -> Result<()> {
    check_journal(dir, None)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))? {
        let entry = entry.map_err(|e| Error::io("read", dir, e))?;
        if entry.file_name().as_encoded_bytes().ends_with(b".lock") {
            return Err(Reason::Locked(entry.path()).into());
        }
        if !entry.file_type().map_err(|e| Error::io("stat", entry.path(), e))?.is_file() {
            return Err(Error::invalid("unexpected rebase journal entry"));
        }
        files.push(entry.path());
    }
    remove_rebase(files)?;
    fs::remove_dir(dir).map_err(|e| Error::io("remove", dir, e))
}

fn remove_rebase(mut files: Vec<PathBuf>) -> Result<()> {
    // Keep abort retryable if unlink fails before the basic state is retired.
    files.sort_by_key(|path| match path.file_name().map(|s| s.as_encoded_bytes()) {
        Some(b"orig-head") => 1,
        Some(b"head-name" | b"onto" | b"rebasing" | b"autostash") => 2,
        _ => 0,
    });
    remove(files)
}

#[test]
fn early_unlink_failure_preserves_abort_state() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("fori-rebase-retire-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let basic = ["head-name", "onto", "orig-head", "rebasing", "autostash"].map(|s| dir.join(s));
    for path in &basic {
        fs::write(path, b"saved")?;
    }
    let todo = dir.join("git-rebase-todo");
    // Simulate a file replaced by a directory after enumeration.
    fs::create_dir(&todo)?;
    let mut files = basic.to_vec();
    files.push(todo.clone());
    assert!(remove_rebase(files).is_err());
    for path in &basic {
        assert_eq!(fs::read(path)?, b"saved");
    }
    fs::remove_dir(todo)?;
    retire_rebase(&dir)?;
    Ok(())
}
