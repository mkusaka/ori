//! Hold the second half of the sparse transition across the worktree update.
use crate::config::{Matcher, Outcome, Request, edit};
use fori_core::{ClosedLock, Error, FileMode, Lock, Result};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

pub(crate) struct File {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => crate::sparse_checkout::read_rules(path).map(Some),
        Ok(_) => Err(Error::invalid("expected a regular sparse-checkout metadata file")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("stat", path, e)),
    }
}

impl File {
    pub(crate) fn config(path: PathBuf, pairs: &[(&[u8], bool)]) -> Result<Self> {
        let before = read(&path)?;
        let mut after = before.clone().unwrap_or_default();
        let mut output = Vec::new();
        for &(key, enabled) in pairs {
            let value: &[u8] = if enabled { b"true" } else { b"false" };
            let request = Request::Pair { key, value: Some(value), matcher: Matcher::Any, all: false, append: false };
            output.clear();
            if edit::rewrite(&after, request, &mut output)? != Outcome::Changed {
                return Err(Error::invalid("ambiguous sparse-checkout configuration"));
            }
            std::mem::swap(&mut after, &mut output);
        }
        fori_repo::parse(&after, |_, _| Ok(()))?;
        Ok(Self { path, before, after })
    }

    fn lock(self) -> Result<ClosedLock> {
        let mut lock = Lock::take(&self.path, FileMode::Normal)?;
        if read(&self.path)? != self.before {
            return Err(Error::invalid("sparse-checkout metadata changed during preflight"));
        }
        if self.before.is_some() {
            let permissions = fs::metadata(&self.path).map_err(|e| Error::io("stat", &self.path, e))?.permissions();
            lock.file().set_permissions(permissions).map_err(|e| Error::io("chmod", &self.path, e))?;
        }
        lock.write_all(&self.after).map_err(|e| Error::io("write", &self.path, e))?;
        lock.close()
    }
}

#[derive(Default)]
pub(crate) struct Update {
    config: Vec<File>,
    patterns: Option<File>,
    disable: bool,
}

impl Update {
    pub(crate) fn plan(config: Vec<File>, disable: bool) -> Self {
        Self { config, patterns: None, disable }
    }
    pub(crate) fn patterns(&mut self, path: PathBuf, before: Option<Vec<u8>>, after: Vec<u8>) {
        self.patterns = Some(File { path, before, after });
    }

    pub(crate) fn start(self) -> Result<Finish> {
        let config = self.config.into_iter().map(File::lock).collect::<Result<Vec<_>>>()?;
        let patterns = if let Some(file) = self.patterns {
            let parent = file.path.parent().ok_or_else(|| Error::invalid("missing info directory"))?;
            if !parent.exists() {
                fs::create_dir(parent).map_err(|e| Error::io("create", parent, e))?;
            }
            if parent.is_symlink() {
                return Err(Error::invalid("symbolic info directory"));
            }
            Some(file.lock()?)
        } else {
            None
        };
        // Enabling is visible to checkout hooks. Disabling waits until every
        // previously skipped file has been restored to the worktree.
        if self.disable {
            return Ok(Finish(config));
        }
        for lock in config {
            lock.commit()?;
        }
        Ok(Finish(patterns.into_iter().collect()))
    }
}

pub(crate) struct Finish(Vec<ClosedLock>);
impl Finish {
    pub(crate) fn publish(self) -> Result<()> {
        for lock in self.0 {
            lock.commit()?;
        }
        Ok(())
    }
}
