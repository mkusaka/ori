//! Private staging directories. Keep the directory open so its inode cannot
//! be reused even if another process removes or replaces the staging name.
use fori_core::{Error, Result};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) struct Claimed {
    path: PathBuf,
    pin: File,
    published: bool,
}

impl Claimed {
    pub(crate) fn create(parent: &Path) -> Result<Self> {
        Self::directory(parent, 0o700)
    }

    /// Let the kernel apply the caller's umask and inherited ACLs without
    /// exposing the unfinished checkout outside its private parent.
    pub(crate) fn checkout(&self) -> Result<Self> {
        if !self.ours() {
            return Err(Error::invalid("staging directory changed"));
        }
        Self::directory(&self.path, 0o777)
    }

    fn directory(parent: &Path, mode: u32) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let path =
                parent.join(format!(".fori-stage-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            match fs::DirBuilder::new().mode(mode).create(&path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io("create staging directory", path, e)),
            }
            let flags = rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW;
            let pin = rustix::fs::open(
                &path,
                flags | rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(|e| Error::io("pin staging directory", &path, e.into()))?
            .into();
            return Ok(Self { path, pin, published: false });
        }
        Err(Error::invalid("cannot claim staging directory"))
    }

    pub(crate) fn scratch(worktree: Option<&Path>) -> Result<Self> {
        let temp = std::env::temp_dir();
        let base = temp.canonicalize().map_err(|e| Error::io("resolve staging directory", &temp, e))?;
        if let Some(root) = worktree
            && base.starts_with(root.canonicalize().map_err(|e| Error::io("resolve worktree", root, e))?)
        {
            return Err(Error::unsupported("temporary directory inside worktree"));
        }
        Self::create(&base)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn ours(&self) -> bool {
        match (self.pin.metadata(), self.path.symlink_metadata()) {
            (Ok(pin), Ok(found)) => found.is_dir() && (pin.dev(), pin.ino()) == (found.dev(), found.ino()),
            _ => false,
        }
    }

    pub(crate) fn packs(&self) -> Result<()> {
        if !self.ours() {
            return Err(Error::invalid("staging directory changed"));
        }
        fs::create_dir(self.path.join("pack")).map_err(|e| Error::io("create pack directory", &self.path, e))
    }

    pub(crate) fn retain(mut self) {
        self.published = true;
    }

    pub(crate) fn publish(mut self, destination: &Path) -> Result<()> {
        if !self.ours() {
            return Err(Error::invalid("staging directory changed"));
        }
        renameat_with(CWD, &self.path, CWD, destination, RenameFlags::NOREPLACE)
            .map_err(|e| Error::io("publish staging directory", destination, e.into()))?;
        self.published = true;
        Ok(())
    }
}

impl Drop for Claimed {
    fn drop(&mut self) {
        if !self.published && self.ours() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_is_never_published_or_removed() -> Result<()> {
        let parent = Claimed::scratch(None)?;
        let stage = Claimed::create(parent.path())?;
        let original = stage.path().to_owned();
        fs::rename(&original, parent.path().join("moved")).map_err(|e| Error::io("rename", &original, e))?;
        fs::create_dir(&original).map_err(|e| Error::io("create", &original, e))?;
        assert!(stage.publish(&parent.path().join("destination")).is_err());
        assert!(original.is_dir());
        let other = Claimed::create(parent.path())?;
        assert!(other.publish(&original).is_err());
        assert!(original.is_dir());
        Ok(())
    }
}
