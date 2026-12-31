//! Private staging directories. Keep the directory open so its inode cannot
//! be reused even if another process removes or replaces the staging name.
use fori_core::{Error, Result};
use rustix::{
    fd::AsFd,
    fs::{self as at, AtFlags, CWD, FileType, Mode, RenameFlags},
    io::Errno,
};
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) fn move_new(from: &Path, to: &Path) -> rustix::io::Result<()> {
    move_new_at(CWD, from, CWD, to)
}

pub(crate) fn move_new_at(src: impl AsFd, from: &Path, dst: impl AsFd, to: &Path) -> rustix::io::Result<()> {
    move_exclusive(src, from, dst, to, false).map(|_| ())
}

/// Return the actual location, which may be inside a private parent at `to`.
pub(crate) fn retire(from: &Path, to: &Path) -> rustix::io::Result<PathBuf> {
    let child = move_exclusive(CWD, from, CWD, to, true)?;
    Ok(child.map_or_else(|| to.to_owned(), |name| to.join(name)))
}

/// Require an atomic no-replace move when a link/unlink fallback could
/// remove a peer's replacement at the source name.
pub(crate) fn rename_new_at(src: impl AsFd, from: &Path, dst: impl AsFd, to: &Path) -> rustix::io::Result<()> {
    at::renameat_with(src, from, dst, to, RenameFlags::NOREPLACE)
}

fn move_exclusive(
    src: impl AsFd,
    from: &Path,
    dst: impl AsFd,
    to: &Path,
    private: bool,
) -> rustix::io::Result<Option<String>> {
    let result = rename_new_at(&src, from, &dst, to);
    finish_move(src, from, dst, to, private, result)
}

fn finish_move(
    src: impl AsFd,
    from: &Path,
    dst: impl AsFd,
    to: &Path,
    private: bool,
    result: rustix::io::Result<()>,
) -> rustix::io::Result<Option<String>> {
    let Err(error) = result else { return Ok(None) };
    if ![Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS].contains(&error) {
        return Err(error);
    }
    let stat = at::statat(&src, from, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        // linkat creates exclusively and does not follow the source symlink.
        at::linkat(&src, from, &dst, to, AtFlags::empty())?;
        let linked = at::statat(&dst, to, AtFlags::SYMLINK_NOFOLLOW)?;
        let now = at::statat(&src, from, AtFlags::SYMLINK_NOFOLLOW)?;
        if (linked.st_dev, linked.st_ino) != (now.st_dev, now.st_ino) {
            return Err(Errno::EXIST);
        }
        return at::unlinkat(src, from, AtFlags::empty()).map(|_| None);
    }
    // Plain rename could overwrite a directory substituted for a reservation.
    // Only internal moves can choose a fresh child of a pinned private parent.
    if !private {
        return Err(error);
    }
    at::mkdirat(&dst, to, Mode::RWXU)?;
    move_inside(src, from, dst, to).map(Some)
}

fn move_inside(src: impl AsFd, from: &Path, dst: impl AsFd, to: &Path) -> rustix::io::Result<String> {
    use std::io::Read;
    let pin = at::openat(
        &dst,
        to,
        at::OFlags::DIRECTORY | at::OFlags::NOFOLLOW | at::OFlags::RDONLY | at::OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let reservation = at::fstat(&pin)?;
    // The name may have been substituted between mkdirat and openat. Reject
    // non-private or populated parents, then choose a never-advertised child.
    if reservation.st_uid != rustix::process::geteuid().as_raw() || reservation.st_mode & 0o077 != 0 {
        return Err(Errno::ACCESS);
    }
    for entry in at::Dir::read_from(&pin)? {
        if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
            return Err(Errno::EXIST);
        }
    }
    let mut nonce = [0; 16];
    File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut nonce)).map_err(|_| Errno::IO)?;
    let child = format!("retired-{:032x}", u128::from_ne_bytes(nonce));
    let moved = at::renameat(src, from, &pin, child.as_str());
    if moved.is_err()
        && at::statat(&dst, to, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|now| (now.st_dev, now.st_ino) == (reservation.st_dev, reservation.st_ino))
    {
        let _ = at::unlinkat(dst, to, AtFlags::REMOVEDIR);
    }
    moved.map(|_| child)
}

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

    pub(crate) fn directory_handle(&self) -> Result<&File> {
        if !self.ours() {
            return Err(Error::invalid("staging directory changed"));
        }
        Ok(&self.pin)
    }

    pub(crate) fn packs(&self) -> Result<()> {
        if !self.ours() {
            return Err(Error::invalid("staging directory changed"));
        }
        fs::create_dir(self.path.join("pack")).map_err(|e| Error::io("create pack directory", &self.path, e))
    }

    // An inner checkout can be retained on an ownership dispute. In that
    // case dropping its container must not recursively remove it.
    pub(crate) fn release_container(mut self) {
        self.published = true;
        if self.ours() {
            let _ = fs::remove_dir(&self.path);
        }
    }

    pub(crate) fn retain(mut self) {
        self.published = true;
    }

    pub(crate) fn move_to(&mut self, destination: &Path) -> Result<()> {
        if !self.ours() {
            return Err(Error::invalid("staging directory changed"));
        }
        move_new(&self.path, destination).map_err(|e| Error::io("publish staging directory", destination, e.into()))?;
        self.path = destination.to_owned();
        Ok(())
    }

    pub(crate) fn publish(mut self, destination: &Path) -> Result<()> {
        self.move_to(destination)?;
        self.retain();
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
    fn unsupported_exclusive_rename() -> std::result::Result<(), Box<dyn std::error::Error>> {
        for error in [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS] {
            let root = Claimed::scratch(None)?;
            let source = Claimed::create(root.path())?;
            let dst = root.path().join("target");
            let mv = |from: &Path, to: &Path| finish_move(CWD, from, CWD, to, false, Err(error));
            assert_eq!(finish_move(CWD, source.path(), CWD, &dst, false, Err(Errno::ACCESS)), Err(Errno::ACCESS));
            assert!(!dst.exists());
            let child = source.path().join("child");
            assert!(finish_move(CWD, source.path(), CWD, &child, true, Err(error)).is_err());
            assert!(source.path().is_dir() && !child.exists());
            assert_eq!(mv(source.path(), &dst), Err(error));
            assert!(source.path().is_dir() && !dst.exists());
            fs::create_dir(&dst)?;
            let original = dst.metadata()?.ino();
            assert_eq!(mv(source.path(), &dst), Err(error));
            assert_eq!(original, dst.metadata()?.ino());
            let file = source.path().join("entry");
            File::create_new(&file)?;
            assert_eq!(mv(&file, &dst), Err(Errno::EXIST));
            mv(&file, &source.path().join("moved"))?;
            assert!(!file.exists());
            let retired = root.path().join("private");
            // Simulate a substituted 0700 parent containing an empty victim.
            let foreign = Claimed::create(root.path())?;
            let victim = foreign.path().join("retired");
            fs::create_dir(&victim)?;
            let ino = victim.metadata()?.ino();
            assert_eq!(move_inside(CWD, source.path(), CWD, foreign.path()), Err(Errno::EXIST));
            assert_eq!(victim.metadata()?.ino(), ino);
            assert!(source.path().join("moved").is_file());
            let child = finish_move(CWD, source.path(), CWD, &retired, true, Err(error))?.ok_or("missing child")?;
            assert!(!source.path().exists() && retired.join(child).join("moved").is_file());
            assert_eq!(finish_move(CWD, &dst, CWD, &retired, true, Err(error)), Err(Errno::EXIST));
        }
        Ok(())
    }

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
