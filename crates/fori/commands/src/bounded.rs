//! A shared byte allowance for inputs retained together until preflight ends.
use fori_core::{Error, Result};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub(crate) fn fetch_head(ctx: &crate::Context<'_>) -> Result<Vec<u8>> {
    let path = ctx.repo.layout.git_dir.join("FETCH_HEAD");
    if !path.symlink_metadata().map_err(|e| Error::io("stat", &path, e))?.is_file() {
        return Err(Error::invalid("invalid FETCH_HEAD"));
    }
    Budget::new(64 << 20).file(&path)
}

pub(crate) struct Budget(usize);

impl Budget {
    pub(crate) fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    pub(crate) fn charge(&mut self, bytes: usize) -> Result<()> {
        self.0 = self.0.checked_sub(bytes).ok_or_else(|| Error::invalid("input exceeds byte limit"))?;
        Ok(())
    }

    pub(crate) fn file(&mut self, path: &Path) -> Result<Vec<u8>> {
        let file = File::open(path).map_err(|e| Error::io("read", path, e))?;
        self.read(file, path)
    }

    pub(crate) fn regular_file(&mut self, path: &Path) -> Result<(Vec<u8>, std::fs::Metadata)> {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = File::from(open(path, flags, Mode::empty()).map_err(|e| Error::io("open", path, e.into()))?);
        let meta = file.metadata().map_err(|e| Error::io("stat", path, e))?;
        if !meta.is_file() {
            return Err(Error::invalid("expected a regular file"));
        }
        Ok((self.read(file, path)?, meta))
    }

    pub(crate) fn stdin(&mut self) -> Result<Vec<u8>> {
        self.read(io::stdin().lock(), Path::new("stdin"))
    }

    fn read(&mut self, mut input: impl Read, path: &Path) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let max = chunk.len().min(self.0.saturating_add(1));
            match input.read(&mut chunk[..max]) {
                Ok(0) => return Ok(bytes),
                Ok(n) => {
                    self.charge(n)?;
                    bytes.try_reserve(n).map_err(|_| Error::invalid("input allocation"))?;
                    bytes.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::io("read", path, e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_eof_and_cumulative_limit() -> Result<()> {
        let mut budget = Budget::new(16386);
        let path = Path::new("input");
        assert_eq!(budget.read(&[0; 16385][..], path)?.len(), 16385);
        assert_eq!(budget.read(&b"a"[..], path)?, b"a");
        assert!(budget.read(io::empty(), path)?.is_empty());
        assert!(budget.read(io::repeat(0), path).is_err());
        Ok(())
    }
}
