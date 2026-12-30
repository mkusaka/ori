//! Read the image under config.lock and publish only a parsed replacement.
use crate::config::{Matcher, Outcome, Request, edit};
use fori_core::{ClosedLock, Error, FileMode, Lock, Result};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// The format switch can be separated from preparation by an entire store copy.
pub(super) struct FormatLock {
    lock: ClosedLock,
    original: Vec<u8>,
    metadata: fs::Metadata,
    replacement: Vec<u8>,
    owner: (u64, u64),
}

impl FormatLock {
    pub(super) fn finish(
        self,
        path: &Path,
        installed: Result<()>,
        rollback: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let checked = installed.and_then(|()| {
            check_draft(&self.lock, &self.replacement)?;
            verify(path, path, &self.original, Some(&self.metadata))
        });
        // Keep config.lock through the last reverse move. A peer can also have
        // selected the newly installed store directly, in which case it must stay.
        let undo = || {
            let limit = (self.original.len() as u64).max(16 << 20);
            let (current, _) = image(path, Some(limit))?;
            if current != self.original && format_keys(&current)? != format_keys(&self.original)? {
                return Err(Error::invalid("repository format changed; keeping both reference stores"));
            }
            rollback()
        };
        if let Err(error) = checked {
            if !self.lock.path().symlink_metadata().is_ok_and(|m| (m.dev(), m.ino()) == self.owner) {
                eprintln!("warning: lost config lock; keeping both reference stores");
            } else if let Err(why) = undo() {
                eprintln!("warning: rollback failed: {why}");
            }
            return Err(error);
        }
        self.lock.commit_or_rollback(undo)
    }
}

type FormatKey = (Vec<u8>, Option<Vec<u8>>);

fn format_keys(bytes: &[u8]) -> Result<Vec<FormatKey>> {
    let mut keys = Vec::new();
    fori_repo::parse(bytes, |key, value| {
        if matches!(key, b"extensions.refstorage" | b"core.repositoryformatversion") {
            keys.push((key.to_vec(), value.map(<[u8]>::to_vec)));
        }
        Ok(())
    })?;
    Ok(keys)
}

fn check_draft(lock: &ClosedLock, expected: &[u8]) -> Result<()> {
    let (draft, metadata) = image(lock.path(), Some(expected.len() as u64))?;
    if draft != expected || metadata.is_none_or(|m| m.nlink() != 1) {
        return Err(Error::invalid("config draft changed before publication"));
    }
    Ok(())
}

pub(super) fn format_lock(path: &Path, tables: bool, version_one: bool) -> Result<FormatLock> {
    let mut lock = Lock::take(path, FileMode::Normal)?;
    let (original, metadata) = crate::bounded::Budget::new(usize::MAX).regular_file(path)?;
    lock.file().set_permissions(metadata.permissions()).map_err(|e| Error::io("chmod config", path, e))?;
    let mut bytes = std::borrow::Cow::Borrowed(original.as_slice());
    let version = if version_one { b"1".as_slice() } else { b"0" };
    for (key, value) in [
        (b"core.repositoryformatversion".as_slice(), Some(version)),
        (b"extensions.refstorage", tables.then_some(b"reftable".as_slice())),
    ] {
        let mut out = Vec::new();
        let request = Request::Pair { key, value, matcher: Matcher::Any, all: true, append: false };
        match edit::rewrite(&bytes, request, &mut out)? {
            Outcome::Changed => bytes = std::borrow::Cow::Owned(out),
            Outcome::Missing if value.is_none() => (),
            _ => return Err(Error::invalid("cannot update repository format")),
        }
    }
    fori_repo::parse(&bytes, |_, _| Ok(()))?;
    lock.write_all(&bytes).map_err(|e| Error::io("write config", path, e))?;
    let meta = lock.file().metadata().map_err(|e| Error::io("stat config lock", lock.path(), e))?;
    let owner = (meta.dev(), meta.ino());
    Ok(FormatLock { lock: lock.close()?, replacement: bytes.into_owned(), original, metadata, owner })
}

/// Retire only the file read by the migration, never a replacement at its old name.
pub(crate) fn retire_legacy(
    dir: &std::os::fd::OwnedFd,
    name: &[u8],
    file: &fs::File,
    original: &fs::Metadata,
) -> Result<()> {
    use rustix::fs::{AtFlags, RenameFlags, renameat_with, statat, unlinkat};
    use std::os::unix::fs::MetadataExt;
    let private = format!(".migrated-{}-{}", std::process::id(), original.ino());
    let io = |e: rustix::io::Errno| Error::io("retire legacy remote", &private, e.into());
    let unchanged = |path: &[u8]| -> Result<bool> {
        let named = statat(dir, path, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
        let now = file.metadata().map_err(|e| Error::io("stat legacy remote", &private, e))?;
        Ok(named.st_ino == original.ino()
            && i128::from(named.st_dev) == i128::from(original.dev())
            && now.nlink() == 1
            && now.len() == original.len()
            && now.mtime() == original.mtime()
            && now.mtime_nsec() == original.mtime_nsec())
    };
    if !unchanged(name)? {
        return Err(Error::invalid("legacy remote changed during migration"));
    }
    renameat_with(dir, name, dir, private.as_str(), RenameFlags::NOREPLACE).map_err(io)?;
    if !unchanged(private.as_bytes())? {
        renameat_with(dir, private.as_str(), dir, name, RenameFlags::NOREPLACE).map_err(io)?;
        return Err(Error::invalid("legacy remote changed during migration"));
    }
    unlinkat(dir, private.as_str(), AtFlags::empty()).map_err(io)
}

pub(crate) fn apply(
    path: &Path,
    request: Request<'_>,
    timeout: i64,
    display: &Path,
    comment: Option<&[u8]>,
) -> Result<Outcome> {
    apply_locked(path, request, timeout, display, comment, None)
}

fn resolve(path: &Path) -> Result<PathBuf> {
    let mut target = path.to_owned();
    for _ in 0..=5 {
        match target.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                let link = fs::read_link(&target).map_err(|e| Error::io("resolve config", path, e))?;
                target = target.with_file_name(link);
            }
            Ok(meta) if meta.is_file() => return Ok(target),
            Ok(_) => return Err(Error::unsupported("non-regular config file")),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(target),
            Err(e) => return Err(Error::io("inspect config", path, e)),
        }
    }
    Err(Error::invalid("too many symbolic links in config path"))
}

fn image(path: &Path, limit: Option<u64>) -> Result<(Vec<u8>, Option<fs::Metadata>)> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let input = match open(path, flags, Mode::empty()) {
        Ok(fd) => fs::File::from(fd),
        Err(rustix::io::Errno::NOENT) if limit.is_none() => return Ok((Vec::new(), None)),
        Err(e) => return Err(Error::io("read config", path, e.into())),
    };
    let meta = input.metadata().map_err(|e| Error::io("stat config", path, e))?;
    if !meta.is_file() {
        return Err(Error::unsupported("non-regular config file"));
    }
    let limit = limit.unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    input.take(limit.saturating_add(1)).read_to_end(&mut bytes).map_err(|e| Error::io("read config", path, e))?;
    if bytes.len() as u64 > limit {
        return Err(Error::invalid("oversized repository config"));
    }
    Ok((bytes, Some(meta)))
}

fn verify(path: &Path, alias: &Path, bytes: &[u8], original: Option<&fs::Metadata>) -> Result<()> {
    let identity = |m: &fs::Metadata| (m.dev(), m.ino(), m.mode(), m.ctime(), m.ctime_nsec());
    if let Some(original) = original {
        let (current, found) = image(path, Some(bytes.len() as u64))?;
        if current != bytes || found.as_ref().map(identity) != Some(identity(original)) {
            return Err(Error::invalid("config changed during update"));
        }
    }
    let found = match path.symlink_metadata() {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(Error::io("inspect config", path, e)),
    };
    if found.as_ref().map(identity) != original.map(identity) || resolve(alias)? != path {
        return Err(Error::invalid("config changed during update"));
    }
    Ok(())
}

/// Pass the inspected image for a conditional update of an existing regular file, never a symlink.
pub(crate) fn apply_locked(
    path: &Path,
    request: Request<'_>,
    timeout: i64,
    display: &Path,
    comment: Option<&[u8]>,
    expected: Option<&[u8]>,
) -> Result<Outcome> {
    use rustix::fs::{Mode, OFlags, open};
    let alias = path;
    let target = if expected.is_some() { path.to_owned() } else { resolve(path)? };
    let path = target.as_path();
    let mut lock = fori_refs::LockTimeout::from_millis(timeout)?.take(path)?;
    let (bytes, original) = image(path, expected.map(|_| 16 << 20))?;
    if expected.is_some_and(|prior| prior != bytes) {
        return Err(Error::invalid("config changed before update"));
    }
    let section = matches!(request, Request::Section { .. } | Request::Copy { .. } | Request::AddSection { .. });
    if let Some(meta) = &original {
        if !section && expected.is_none() {
            let flags = OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let probe = open(path, flags, Mode::empty()).map_err(|e| Error::io("write config", display, e.into()))?;
            fori_core::close(fs::File::from(probe)).map_err(|e| Error::io("close config", display, e))?;
        }
        lock.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod config", path, e))?;
    }
    if section && let Some(index) = bytes.split_inclusive(|&b| b == b'\n').position(|line| line.len() >= 512 * 1024) {
        return Err(Error::invalid(format!(
            "refusing to work with overly long line in '{}' on line {}",
            display.display(),
            index + 1
        )));
    }
    let mut output = Vec::with_capacity(bytes.len());
    let result = edit::rewrite_annotated(&bytes, request, &mut output, comment)?;
    if result == Outcome::Changed {
        fori_repo::parse(&output, |_, _| Ok(()))?;
        lock.write_all(&output).map_err(|e| Error::io("write config", path, e))?;
        let lock = lock.close()?;
        check_draft(&lock, &output)?;
        verify(path, alias, &bytes, original.as_ref())?;
        lock.commit()?;
    }
    Ok(result)
}

#[test]
fn conditional_config_preserves_peer_version() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = std::env::temp_dir().join(format!("fori-config-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let path = dir.join("config");
    let original = b"[core]\n\tbare = true\n";
    let peer = b"[core]\n\trepositoryformatversion = 2\n";
    let set = |expected: &[u8]| {
        let request = Request::Pair {
            key: b"core.repositoryformatversion",
            value: Some(b"1"),
            matcher: Matcher::Any,
            all: false,
            append: false,
        };
        apply_locked(&path, request, 0, &path, None, Some(expected))
    };
    fs::write(&path, peer)?;
    assert!(set(original).is_err());
    assert_eq!(fs::read(&path)?, peer);
    fs::rename(&path, dir.join("peer"))?;
    symlink("peer", &path)?;
    assert!(set(peer).is_err());
    assert!(path.is_symlink());
    fs::remove_file(&path)?;
    fs::write(&path, original)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
    assert_eq!(set(original)?, Outcome::Changed);
    assert_eq!(fs::read(&path)?, b"[core]\n\tbare = true\n\trepositoryformatversion = 1\n");
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o640);
    assert!(!dir.join("config.lock").exists());
    let alias = dir.join("alias");
    symlink("config", &alias)?;
    let (bytes, meta) = image(&path, None)?;
    verify(&path, &alias, &bytes, meta.as_ref())?;
    fs::remove_file(&alias)?;
    symlink("peer", &alias)?;
    assert!(verify(&path, &alias, &bytes, meta.as_ref()).is_err());
    fs::write(dir.join("same"), &bytes)?;
    fs::set_permissions(dir.join("same"), meta.as_ref().unwrap().permissions())?;
    fs::rename(dir.join("same"), &path)?;
    assert!(verify(&path, &path, &bytes, meta.as_ref()).is_err());
    assert!(verify(&path, &path, b"", None).is_err());
    let request =
        Request::Pair { key: b"core.bare", value: Some(b"false"), matcher: Matcher::Any, all: false, append: false };
    assert_eq!(apply(&alias, request, 0, &alias, None)?, Outcome::Changed);
    assert!(alias.is_symlink());
    assert_eq!(fs::read(&path)?, bytes);
    assert_eq!(fs::read(dir.join("peer"))?, b"[core]\n\trepositoryformatversion = 2\n\tbare = false\n");
    fs::remove_dir_all(dir)?;
    Ok(())
}
