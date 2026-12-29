//! Cache changes and index publication precede the MERGE_RR commit.
use fori_core::{Error, FileMode, Lock, Result, TempFile};
use fori_refs::LockTimeout;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
    time::SystemTime,
};

pub(crate) struct Locked(Lock);

impl Locked {
    pub(crate) fn take(path: &Path, wait: LockTimeout) -> Result<Self> {
        wait.take(path).map(Self)
    }

    pub(crate) fn create(&self, dir: &Path) -> Result<()> {
        match fs::create_dir(dir) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists && dir.symlink_metadata().is_ok_and(|m| m.is_dir()) => {
                Ok(())
            }
            result => result.map_err(|e| Error::io("mkdir", dir, e)),
        }
    }

    pub(crate) fn store(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.stage(path, data)?.persist(path)
    }

    fn stage(&self, path: &Path, data: &[u8]) -> Result<TempFile> {
        let dir = path.parent().ok_or_else(|| Error::corrupt("corrupt MERGE_RR"))?;
        let mut tmp = match TempFile::new(dir, FileMode::Normal) {
            Err(e) if e.is_not_found() => {
                self.create(dir)?;
                TempFile::new(dir, FileMode::Normal)?
            }
            result => result?,
        };
        tmp.file_mut().write_all(data).map_err(|e| Error::io("write", path, e))?;
        Ok(tmp)
    }

    pub(crate) fn ensure_preimage(&self, path: &Path, saved: &[u8]) -> Result<()> {
        match path.symlink_metadata() {
            Ok(m) if m.is_file() && fs::read(path).is_ok_and(|bytes| bytes == saved) => Ok(()),
            Ok(_) => Err(Error::invalid("recorded preimage changed")),
            Err(e) if e.kind() == ErrorKind::NotFound => self.stage(path, saved)?.persist_new(path),
            Err(e) => Err(Error::io("stat", path, e)),
        }
    }

    pub(crate) fn resolve(&self, pre: &Path, post: &Path, data: &[u8]) -> Result<()> {
        let saved = fs::read(pre).map_err(|e| Error::io("read", pre, e))?;
        let tmp = self.stage(post, data)?;
        self.ensure_preimage(pre, &saved)?;
        tmp.persist(post)?;
        self.ensure_preimage(pre, &saved)
    }

    pub(crate) fn touch(&self, post: &Path) -> Result<()> {
        fs::File::open(post).and_then(|f| f.set_modified(SystemTime::now())).map_err(|e| Error::io("touch", post, e))
    }

    pub(crate) fn remove(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(Error::io("remove", path, e)),
            _ => Ok(()),
        }
    }

    pub(crate) fn remove_empty(&self, dir: &Path) {
        let _ = fs::remove_dir(dir);
    }

    pub(crate) fn publish(self, data: &[u8]) -> Result<()> {
        let Self(mut lock) = self;
        lock.file_mut().write_all(data).map_err(|e| Error::io("write", lock.path(), e))?;
        lock.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::claim::Claimed;

    #[test]
    fn failed_image_leaves_records_and_no_temporary_file() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = Claimed::scratch(None)?;
        let path = dir.path().join("MERGE_RR");
        let cache = dir.path().join("rr-cache");
        let wait = LockTimeout::from_millis(0)?;
        Locked::take(&path, wait)?.publish(b"old")?;
        {
            let locked = Locked::take(&path, wait)?;
            locked.create(&cache)?;
            let image = cache.join("preimage");
            locked.create(&image)?;
            assert!(locked.store(&image, b"conflict").is_err());
            assert!(locked.remove(&image).is_err());
            assert!(locked.touch(&cache.join("postimage")).is_err());
            locked.remove_empty(&cache);
            assert!(image.is_dir());
            assert_eq!(fs::read_dir(&cache)?.count(), 1);
        }
        assert_eq!(fs::read(&path)?, b"old");
        assert!(!path.with_extension("lock").exists());
        Ok(())
    }

    #[test]
    fn failed_record_commit_keeps_published_image() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = Claimed::scratch(None)?;
        let path = dir.path().join("MERGE_RR");
        let image = dir.path().join("postimage");
        let locked = Locked::take(&path, LockTimeout::from_millis(0)?)?;
        locked.store(&image, b"resolved")?;
        fs::create_dir(&path)?;
        assert!(locked.publish(b"new").is_err());
        assert!(path.is_dir());
        assert!(!path.with_extension("lock").exists());
        assert_eq!(fs::read(image)?, b"resolved");
        Ok(())
    }
}
