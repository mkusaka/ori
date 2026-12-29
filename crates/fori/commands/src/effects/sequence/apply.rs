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
    pub(crate) fn remove_empty(self) -> bool {
        fs::remove_dir(self.0).is_ok()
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
        // Never recursively remove a peer's lock, including a new file
        // created after this snapshot. A nonempty directory is an error.
        for path in self.journal()? {
            fs::remove_file(&path).map_err(|e| Error::io("remove am state", path, e))?;
        }
        fs::remove_dir(&self.0).map_err(|e| Error::io("finish am", self.0, e))
    }
}
