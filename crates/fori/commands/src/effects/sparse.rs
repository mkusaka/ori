//! Hold the second half of the sparse transition across the worktree update.
use crate::{
    bounded::Budget,
    config::{Matcher, Outcome, Request, edit},
    prune_packed::Stamp,
};
use fori_core::{ClosedLock, Error, FileMode, Lock, Result, verify_file};
use std::{fs, io::Write, os::unix::fs::MetadataExt, path::PathBuf};

pub(crate) struct File {
    path: PathBuf,
    before: Option<Vec<u8>>,
    original: Option<fs::Metadata>,
    after: Vec<u8>,
}

impl File {
    pub(crate) fn config(path: PathBuf, pairs: &[(&[u8], bool)]) -> Result<Self> {
        let (before, original) = if Stamp::get(&path)?.is_some() {
            let (bytes, meta) = Budget::new(100 * 1024 * 1024 - 1).regular_file(&path)?;
            (Some(bytes), Some(meta))
        } else {
            (None, None)
        };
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
        Ok(Self { path, before, original, after })
    }

    pub(crate) fn check_worktree_extension(&self) -> Result<()> {
        let mut config = fori_repo::Config::default();
        if let Some(before) = &self.before {
            config.parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: None }, before)?;
        }
        if config.raw("core.worktree").is_some() || config.boolean("core.bare", false)? {
            return Err(Error::unsupported("worktree config migration"));
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        if let (Some(meta), Some(bytes)) = (&self.original, &self.before) {
            verify_file(&self.path, meta, bytes)?;
        }
        if Stamp::get(&self.path)? != self.original.as_ref().map(Stamp::from_metadata) {
            return Err(Error::invalid("sparse-checkout metadata changed during update"));
        }
        Ok(())
    }

    fn lock(mut self) -> Result<Pending> {
        let mut lock = Lock::take(&self.path, FileMode::Normal)?;
        // The pattern parser supplies bytes, not a generation. Bind them under the lock.
        if self.before.is_some() && self.original.is_none() {
            self.original = Some(self.path.symlink_metadata().map_err(|e| Error::io("stat", &self.path, e))?);
        }
        self.check()?;
        if let Some(meta) = &self.original {
            lock.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod", &self.path, e))?;
        }
        lock.write_all(&self.after).map_err(|e| Error::io("write", &self.path, e))?;
        let (lock, draft) = lock.close_sealed()?;
        Ok(Pending { file: self, lock, draft })
    }
}

struct Pending {
    file: File,
    lock: ClosedLock,
    draft: fs::Metadata,
}

impl Pending {
    fn check(&self) -> Result<()> {
        verify_file(self.lock.path(), &self.draft, &self.file.after)?;
        let current = self.lock.path().symlink_metadata().map_err(|e| Error::io("stat", self.lock.path(), e))?;
        if current.nlink() != 1 || Stamp::from_metadata(&self.draft) != Stamp::from_metadata(&current) {
            return Err(Error::invalid("sparse-checkout lock changed during update"));
        }
        self.file.check()
    }

    fn publish(self) -> Result<()> {
        self.check()?;
        if self.file.before.is_some() { self.lock.commit() } else { self.lock.commit_new() }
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
        self.patterns = Some(File { path, before, original: None, after });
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
        if let Some(patterns) = &patterns {
            patterns.check()?;
        }
        Finish(config).publish()?;
        Ok(Finish(patterns.into_iter().collect()))
    }
}

pub(crate) struct Finish(Vec<Pending>);
impl Finish {
    pub(crate) fn publish(self) -> Result<()> {
        // Do not move the first config if a hook already invalidated the second.
        for pending in self.0.iter().skip(1) {
            pending.check()?;
        }
        for pending in self.0 {
            pending.publish()?;
        }
        Ok(())
    }
}
