//! The outer lock serializes a session; each numbered message is still published independently.
use crate::Context;
use fori_core::{Error, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};
fn bad() -> Error {
    Error::invalid("invalid am state")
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
        const SETUP: &[&str] = &[
            "applying",
            "apply-opt",
            "quoted-cr",
            "scissors",
            "threeway",
            "quiet",
            "sign",
            "utf8",
            "keep",
            "messageid",
            "abort-safety",
            "next",
            "last",
        ];
        let state = Self::at(ctx);
        let matches = |files: &[PathBuf]| -> Result<bool> {
            // Mail splitting precedes setup. Only accept an unbroken series starting at 0001.
            let mail = files.iter().filter(|path| !SETUP.iter().any(|name| **path == state.0.join(name))).count();
            if !(1..=mail).all(|n| files.contains(&state.0.join(format!("{n:04}")))) {
                return Ok(false);
            }
            let last = state.0.join("last");
            if files.contains(&last) && last.symlink_metadata().map_err(|_| bad())?.len() != 0 {
                return Ok(false);
            }
            Ok(files.is_empty()
                || files.contains(&state.0.join("0001"))
                || (quit
                    && files.len() == 2
                    && ["next", "last"]
                        .iter()
                        .all(|name| state.0.join(name).symlink_metadata().is_ok_and(|m| m.len() == 0))))
        };
        if !state.0.symlink_metadata().is_ok_and(|m| m.is_dir()) || !matches(&state.journal()?)? {
            return Ok(false);
        }
        let _guard = Self::lock(ctx)?;
        if !state.0.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(bad());
        }
        let files = state.journal()?;
        if !matches(&files)? {
            return Err(bad());
        }
        let allowed =
            files.iter().map(|p| p.file_name().and_then(|s| s.to_str()).ok_or_else(bad)).collect::<Result<Vec<_>>>()?;
        super::cleanup::retire(&state.0, Some(&allowed))?;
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
        for name in ["author-script", "final-commit"] {
            let path = self.0.join(name);
            match fs::remove_file(&path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("remove am state", path, e)),
            }
        }
        Ok(())
    }
    pub(crate) fn check(&self) -> Result<()> {
        self.journal().map(drop)
    }
    fn journal(&self) -> Result<Vec<PathBuf>> {
        let inspect = |e| Error::io("inspect am journal", &self.0, e);
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.0).map_err(inspect)? {
            let entry = entry.map_err(inspect)?;
            let path = entry.path();
            if entry.file_name().as_encoded_bytes().ends_with(b".lock") {
                return Err(fori_core::Reason::Locked(path).into());
            }
            if !entry.file_type().map_err(inspect)?.is_file() {
                return Err(bad());
            }
            files.push(path);
        }
        Ok(files)
    }
    pub(crate) fn finish(self) -> Result<()> {
        super::cleanup::retire_rebase(&self.0)
    }
}
