//! Read the image under config.lock and publish only a parsed replacement.
use crate::config::{Matcher, Outcome, Request, edit};
use fori_core::{ClosedLock, Error, FileMode, Lock, Result};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

/// Keep the format change invisible until the replacement store is in place.
pub(super) fn format_lock(path: &Path, tables: bool, version_one: bool) -> Result<ClosedLock> {
    let mut lock = Lock::take(path, FileMode::Normal)?;
    let metadata = fs::symlink_metadata(path).map_err(|e| Error::io("stat config", path, e))?;
    if !metadata.is_file() {
        return Err(Error::invalid("migration needs a regular config file"));
    }
    lock.file().set_permissions(metadata.permissions()).map_err(|e| Error::io("chmod config", path, e))?;
    let mut bytes = fs::read(path).map_err(|e| Error::io("read config", path, e))?;
    let version = if version_one { b"1".as_slice() } else { b"0" };
    for (key, value) in [
        (b"core.repositoryformatversion".as_slice(), Some(version)),
        (b"extensions.refstorage", tables.then_some(b"reftable".as_slice())),
    ] {
        let mut out = Vec::new();
        let request = Request::Pair { key, value, matcher: Matcher::Any, all: true, append: false };
        match edit::rewrite(&bytes, request, &mut out)? {
            Outcome::Changed => bytes = out,
            Outcome::Missing if value.is_none() => (),
            _ => return Err(Error::invalid("cannot update repository format")),
        }
    }
    fori_repo::parse(&bytes, |_, _| Ok(()))?;
    lock.write_all(&bytes).map_err(|e| Error::io("write config", path, e))?;
    lock.close()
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
    let mut target = path.to_owned();
    for _ in 0..5 {
        if !target.is_symlink() {
            break;
        }
        let link = fs::read_link(&target).map_err(|e| Error::io("resolve config", path, e))?;
        target = target.with_file_name(link);
    }
    if target.is_symlink() {
        return Err(Error::invalid("too many symbolic links in config path"));
    }
    if let Ok(meta) = fs::metadata(&target) {
        if !meta.is_file() {
            return Err(Error::unsupported("non-regular config file"));
        }
        if matches!(request, Request::Pair { .. }) {
            let probe =
                fs::OpenOptions::new().write(true).open(&target).map_err(|e| Error::io("write config", display, e))?;
            fori_core::close(probe).map_err(|e| Error::io("close config", display, e))?;
        }
    }
    apply_locked(&target, request, timeout, display, comment, None)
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
    use crate::submodule::sync::read;
    let mut lock = fori_refs::LockTimeout::from_millis(timeout)?.take(path)?;
    let (bytes, mode) = if let Some(expected) = expected {
        let (bytes, mode) = read(path)?;
        if bytes != expected {
            return Err(Error::invalid("config changed before update"));
        }
        (bytes, Some(mode))
    } else {
        match fs::read(path) {
            Ok(bytes) => {
                let meta = fs::metadata(path).map_err(|e| Error::io("stat config", path, e))?;
                (bytes, Some(meta.permissions()))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => (Vec::new(), None),
            Err(e) => return Err(Error::io("read config", path, e)),
        }
    };
    if let Some(mode) = &mode {
        lock.file().set_permissions(mode.clone()).map_err(|e| Error::io("chmod config", path, e))?;
    }
    if !matches!(request, Request::Pair { .. })
        && let Some(index) = bytes.split_inclusive(|&b| b == b'\n').position(|line| line.len() >= 512 * 1024)
    {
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
        if expected.is_some() {
            let (current, permissions) = read(path)?;
            if current != bytes || Some(permissions) != mode {
                return Err(Error::invalid("config changed during update"));
            }
        }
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
    fs::remove_dir_all(dir)?;
    Ok(())
}
