//! Bitmap and reverse-index sidecars. Bind the observed destination before staging.
use crate::prune_packed::Stamp;
use fori_core::{Error, FileMode, FsyncMethod, Result, TempFile};
use std::{io::Write, path::Path};

pub(crate) struct Sidecar<'a> {
    path: &'a Path,
    prior: Option<Stamp>,
    file: TempFile,
}

impl<'a> Sidecar<'a> {
    pub(crate) fn stage(path: &'a Path, prior: Option<Stamp>, bytes: &[u8], sync: Option<FsyncMethod>) -> Result<Self> {
        let dir = path.parent().ok_or_else(|| Error::invalid("missing bitmap directory"))?;
        let mut file = TempFile::new(dir, FileMode::ReadOnly)?;
        file.write_all(bytes).map_err(|e| Error::io("write bitmap", path, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(file.file(), method).map_err(|e| Error::io("sync bitmap", path, e))?;
        }
        Ok(Self { path, prior, file })
    }

    pub(crate) fn publish(self) -> Result<()> {
        match self.prior {
            None => self.file.persist_new(self.path),
            Some(stamp) if stamp.matches(self.path) => self.file.persist(self.path),
            Some(_) => Err(Error::invalid("bitmap changed")),
        }
    }
}

#[cfg(test)]
#[test]
fn competing_sidecar_wins_creation_and_replacement() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = super::claim::Claimed::scratch(None)?;
    let path = dir.path().join("pack.bitmap");
    for data in [b"first".as_slice(), b"replacement"] {
        let prior = Stamp::get(&path)?;
        let stale = Sidecar::stage(&path, prior, b"stale", None)?;
        Sidecar::stage(&path, prior, data, Some(FsyncMethod::default()))?.publish()?;
        assert!(stale.publish().is_err());
        assert_eq!(std::fs::read(&path)?, data);
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}
