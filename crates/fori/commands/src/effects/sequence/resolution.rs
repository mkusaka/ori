//! A replayed resolution must not leave half of the old conflict after a
//! short write. Hold the parent directory across both checks and publication.
use fori_core::{Error, RepoPath, Result};
use rustix::fs::{AtFlags, Mode, OFlags, open, openat, renameat, unlinkat};
use std::{
    ffi::OsStr,
    fs::{File, Metadata, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::Path,
};

const FLAGS: OFlags = OFlags::NOFOLLOW.union(OFlags::CLOEXEC);

struct Prepared<'a> {
    dir: &'a OwnedFd,
    name: String,
    identity: (u64, u64),
    published: bool,
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        if !self.published && self.unchanged().unwrap_or(false) {
            let _ = unlinkat(self.dir, self.name.as_str(), AtFlags::empty());
        }
    }
}

impl<'a> Prepared<'a> {
    fn unchanged(&self) -> io::Result<bool> {
        let file =
            File::from(openat(self.dir, self.name.as_str(), FLAGS | OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty())?);
        let meta = file.metadata()?;
        Ok(meta.is_file() && meta.nlink() == 1 && (meta.dev(), meta.ino()) == self.identity)
    }

    fn write(dir: &'a OwnedFd, mode: u32, data: &[u8]) -> io::Result<Self> {
        for attempt in 0..64 {
            let name = format!(".fori-resolution-{}-{attempt}", std::process::id());
            let flags = FLAGS | OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY;
            let fd = match openat(dir, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::EXIST) => continue,
                Err(err) => return Err(err.into()),
            };
            let mut file = File::from(fd);
            let meta = file.metadata()?;
            let prepared = Self { dir, name, identity: (meta.dev(), meta.ino()), published: false };
            file.write_all(data)?;
            file.set_permissions(Permissions::from_mode(mode & 0o777))?;
            fori_core::close(file)?;
            return Ok(prepared);
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    fn publish(mut self, leaf: &OsStr, original: &Metadata, expected: &[u8]) -> io::Result<()> {
        let mut current = File::from(openat(self.dir, leaf, FLAGS | OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty())?);
        let meta = current.metadata()?;
        if meta.dev() != original.dev()
            || meta.ino() != original.ino()
            || meta.mode() != original.mode()
            || meta.nlink() != 1
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut buf = [0u8; 8192];
        for chunk in expected.chunks(buf.len()) {
            let part = buf.get_mut(..chunk.len()).ok_or(ErrorKind::InvalidData)?;
            current.read_exact(part)?;
            if part != chunk {
                return Err(ErrorKind::InvalidData.into());
            }
        }
        if current.read(&mut buf)? != 0 || !self.unchanged()? {
            return Err(ErrorKind::InvalidData.into());
        }
        fori_core::check_interrupt();
        renameat(self.dir, self.name.as_str(), self.dir, leaf)?;
        self.published = true;
        Ok(())
    }
}

pub(crate) fn replace(root: &Path, name: RepoPath<'_>, expected: &[u8], data: &[u8]) -> Result<()> {
    let path = Path::new(OsStr::from_bytes(name.as_bytes()));
    let change = || -> io::Result<()> {
        let directory = FLAGS | OFlags::DIRECTORY | OFlags::RDONLY;
        let mut dir = open(root, directory, Mode::empty())?;
        for part in path.parent().into_iter().flat_map(Path::iter) {
            dir = openat(&dir, part, directory, Mode::empty())?;
        }
        let leaf = path.file_name().ok_or(ErrorKind::InvalidInput)?;
        // Keep the original descriptor alive to prevent inode reuse. Require
        // write permission on the leaf even though publication uses rename.
        let file = File::from(openat(&dir, leaf, FLAGS | OFlags::RDWR | OFlags::NONBLOCK, Mode::empty())?);
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(ErrorKind::InvalidInput.into());
        }
        Prepared::write(&dir, meta.mode(), data)?.publish(leaf, &meta, expected)?;
        fori_core::close(file)
    };
    change().map_err(|e| Error::io("publish recorded resolution", path, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn replay_only_replaces_the_checked_regular_leaf() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("fori-resolution-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let leaf = root.join("conflict");
        let alias = root.join("other");
        let path = RepoPath::new(b"conflict")?;
        fs::write(&leaf, b"unresolved")?;
        fs::set_permissions(&leaf, Permissions::from_mode(0o751))?;
        let original = File::open(&leaf)?;
        let dir = open(&root, FLAGS | OFlags::DIRECTORY | OFlags::RDONLY, Mode::empty())?;
        let draft = Prepared::write(&dir, 0o600, b"new")?;
        let reserved = root.join(&draft.name);
        fs::write(&alias, b"peer")?;
        fs::rename(&alias, &reserved)?;
        drop(draft);
        assert_eq!(fs::read(&reserved)?, b"peer");
        fs::remove_file(reserved)?;
        assert!(replace(&root, path, b"stale", b"new").is_err());
        assert_eq!(fs::read_dir(&root)?.count(), 1);
        fs::hard_link(&leaf, &alias)?;
        assert!(replace(&root, path, b"unresolved", b"new").is_err());
        fs::remove_file(&leaf)?;
        symlink(&alias, &leaf)?;
        assert!(replace(&root, path, b"unresolved", b"new").is_err());
        fs::remove_file(&leaf)?;
        fs::rename(&alias, &leaf)?;
        replace(&root, path, b"unresolved", b"new")?;
        assert_eq!(fs::read(&leaf)?, b"new");
        assert_eq!(fs::metadata(&leaf)?.mode() & 0o777, 0o751);
        assert_ne!(original.metadata()?.ino(), fs::metadata(&leaf)?.ino());
        assert_eq!(original.metadata()?.len(), 10);
        fs::remove_file(leaf)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
