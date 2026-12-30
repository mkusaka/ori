//! The outer lock serializes a session; each numbered message is still published independently.
use super::cleanup;
use crate::Context;
use fori_core::{Error, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn stray(journal: &cleanup::Journal<'_>, quit: bool) -> bool {
    let (mut mail, mut highest, mut empty_counters) = (0, 0, 0);
    for (name, size) in journal.entries() {
        match name {
            b"applying" | b"apply-opt" | b"quoted-cr" | b"scissors" | b"threeway" | b"quiet" | b"sign" | b"utf8"
            | b"keep" | b"messageid" | b"abort-safety" => (),
            b"last" if size != 0 => return false,
            b"next" | b"last" => empty_counters += usize::from(size == 0),
            _ => {
                let Some(n) = std::str::from_utf8(name).ok().and_then(|s| s.parse::<usize>().ok()) else {
                    return false;
                };
                if n == 0 || name != format!("{n:04}").as_bytes() {
                    return false;
                }
                highest = highest.max(n);
                mail += 1;
            }
        }
    }
    // Canonical positive numbers are unique in a directory. Count == max excludes gaps.
    let count = journal.entries().len();
    count == 0 || (mail > 0 && mail == highest) || (quit && count == 2 && empty_counters == 2)
}

pub(crate) struct Apply(PathBuf);
impl Apply {
    pub(crate) fn at(ctx: &Context<'_>) -> Self {
        Self(ctx.repo.layout.git_dir.join("rebase-apply"))
    }
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
    // Mail and options precede the counters. Never retire a rebase or a live series.
    // Inspect before locking: even a transient lock changes .git on refusal.
    pub(crate) fn remove_stray(ctx: &Context<'_>, quit: bool) -> Result<bool> {
        let state = Self::at(ctx);
        match state.0.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(Error::io("inspect am state", &state.0, e)),
            Ok(meta) if !meta.is_dir() => return Ok(false),
            Ok(_) => (),
        }
        let journal = cleanup::inspect(&state.0, None)?;
        if !stray(&journal, quit) {
            return Ok(false);
        }
        let _guard = Self::lock(ctx)?.close()?;
        journal.retire()?;
        Ok(true)
    }
    pub(crate) fn create(ctx: &Context<'_>) -> Result<Self> {
        let journal = Self::at(ctx);
        fs::create_dir(&journal.0).map_err(|e| Error::io("begin am", &journal.0, e))?;
        Ok(journal)
    }
    pub(crate) fn lock(ctx: &Context<'_>) -> Result<fori_core::Lock> {
        fori_core::Lock::take(&Self::at(ctx).0, 0o666)
    }
    pub(crate) fn save(ctx: &Context<'_>, name: &str, data: &[u8]) -> Result<()> {
        use std::io::Write;
        let path = ctx.repo.layout.git_dir.join("rebase-apply").join(name);
        let mut file = fori_core::Lock::take(&path, 0o666)?;
        file.write_all(data).map_err(|e| Error::io("write am state", &path, e))?;
        file.commit()
    }
    pub(crate) fn advance(&self) -> Result<()> {
        cleanup::remove(["author-script", "final-commit"].map(|name| self.0.join(name)))
    }
    pub(crate) fn check(&self) -> Result<()> {
        cleanup::inspect(&self.0, None).map(drop)
    }
    pub(crate) fn finish(self, verify: impl FnOnce() -> Result<()>) -> Result<()> {
        let journal = cleanup::inspect(&self.0, None)?;
        verify()?;
        journal.retire()
    }
}

#[test]
fn interrupted_setup_keeps_new_session() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let dir = root.path().join("rebase-apply");
    fs::create_dir(&dir)?;
    let inspect = || cleanup::inspect(&dir, None);
    assert!(stray(&inspect()?, false));
    for name in ["next", "last"] {
        fs::write(dir.join(name), b"")?;
    }
    assert!(stray(&inspect()?, true));
    assert!(!stray(&inspect()?, false));
    fs::write(dir.join("0001"), b"mail")?;
    let setup = inspect()?;
    assert!(stray(&setup, false));
    fs::write(dir.join("last"), b"1\n")?;
    assert!(!stray(&inspect()?, true));
    assert!(setup.retire().is_err());
    assert_eq!(fs::read(dir.join("last"))?, b"1\n");
    fs::remove_file(dir.join("last"))?;
    for name in ["0000", "00001", "0003", "+001", "rebasing", "notes"] {
        fs::write(dir.join(name), b"peer")?;
        assert!(!stray(&inspect()?, true));
        fs::remove_file(dir.join(name))?;
    }
    let setup = inspect()?;
    let other = root.path().join("saved");
    fs::rename(&dir, &other)?;
    fs::create_dir(&dir)?;
    fs::write(dir.join("0001"), b"peer")?;
    assert!(setup.retire().is_err());
    assert_eq!(fs::read(dir.join("0001"))?, b"peer");
    assert_eq!(fs::read(other.join("0001"))?, b"mail");
    inspect()?.retire()?;
    cleanup::retire_rebase(&other)?;
    Ok(())
}

#[test]
fn advance_respects_locked_message() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let dir = root.path();
    let state = Apply(dir.to_owned());
    let author = dir.join("author-script");
    let message = dir.join("final-commit");
    fs::write(&author, b"author")?;
    fs::write(&message, b"message")?;
    let peer = fori_core::Lock::take(&message, 0o600)?;
    assert!(state.advance().is_err());
    assert_eq!(fs::read(&author)?, b"author");
    assert_eq!(fs::read(&message)?, b"message");
    assert!(peer.path().exists());
    drop(peer);
    state.advance()?;
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    Ok(())
}
