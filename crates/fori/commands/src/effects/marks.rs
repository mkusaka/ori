//! A later checkpoint may replace only this import's previous marks generation.
use crate::prune_packed::Stamp;
use fori_core::{Error, FileDigest, FileMode, HashKind, Id, Lock, Result, Sha256};
use rustix::fs::{Mode, OFlags, open};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

type Digest = <Sha256 as HashKind>::File;

pub(crate) struct Generation {
    target: PathBuf,
    stamp: Stamp,
    checksum: Id<Sha256>,
}

fn changed() -> Error {
    Error::invalid("export marks changed during fast-import")
}

impl Generation {
    fn verify(&self, path: &Path) -> Result<()> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = File::from(open(path, flags, Mode::empty()).map_err(|e| Error::io("open", path, e.into()))?);
        let meta = file.metadata().map_err(|e| Error::io("stat", path, e))?;
        if !meta.is_file() || Stamp::from_metadata(&meta) != self.stamp {
            return Err(changed());
        }
        let mut digest = Digest::default();
        let mut input = file.take(self.stamp.len.saturating_add(1));
        let mut buf = [0; 8192];
        loop {
            match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => digest.update(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::io("read", path, e)),
            }
        }
        if digest.finish() != self.checksum || Stamp::get(path)? != Some(self.stamp) {
            return Err(changed());
        }
        Ok(())
    }
}

pub(crate) struct Draft<'a> {
    alias: &'a Path,
    target: PathBuf,
    prior: Option<&'a Generation>,
    lock: Lock,
    digest: Digest,
    original: Option<Stamp>,
}

impl<'a> Draft<'a> {
    pub(crate) fn new(alias: &'a Path, prior: Option<&'a Generation>) -> Result<Self> {
        let target = super::config::resolve_file(alias, "marks")?;
        if prior.is_some_and(|old| old.target != target) {
            return Err(changed());
        }
        let lock = Lock::take(&target, FileMode::Normal)?;
        let original = Stamp::get(&target)?;
        if let Some(prior) = prior
            && original != Some(prior.stamp)
        {
            return Err(changed());
        }
        Ok(Self { alias, target, prior, lock, digest: Digest::default(), original })
    }

    pub(crate) fn publish(self) -> Result<Generation> {
        let meta = self.lock.file().metadata().map_err(|e| Error::io("stat", self.lock.path(), e))?;
        let lock = self.lock.close()?;
        let mut next =
            Generation { target: self.target, stamp: Stamp::from_metadata(&meta), checksum: self.digest.finish() };
        let path = &next.target;
        next.verify(lock.path())?;
        if let Some(prior) = self.prior {
            prior.verify(path)?;
        }
        if super::config::resolve_file(self.alias, "marks")? != *path
            || Stamp::get(lock.path())? != Some(next.stamp)
            || Stamp::get(path)? != self.original
        {
            return Err(changed());
        }
        lock.commit()?;
        // The rename can change ctime. Never adopt a replacement observed after publication.
        next.stamp = Stamp::get(path)?.filter(|stamp| stamp.published_from(&meta)).ok_or_else(changed)?;
        Ok(next)
    }
}

impl Write for Draft<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.lock.write(buf)?;
        self.digest.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.lock.flush()
    }
}
