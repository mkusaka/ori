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
    owner: fs::Metadata,
}

impl FormatLock {
    pub(super) fn verify(&self, path: &Path) -> Result<fs::File> {
        let pin = check_draft(&self.lock, &self.owner, &self.replacement)?;
        verify(path, path, &self.original, Some(&self.metadata))?;
        Ok(pin)
    }

    pub(super) fn finish(
        self,
        path: &Path,
        installed: Result<()>,
        rollback: impl FnOnce() -> Result<()>,
    ) -> Result<PublishedFormat> {
        let checked = installed.and_then(|()| self.verify(path));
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
        let pin = match checked {
            Ok(pin) => pin,
            Err(error) => {
                let id = (self.owner.dev(), self.owner.ino());
                if !self.lock.path().symlink_metadata().is_ok_and(|m| (m.dev(), m.ino()) == id) {
                    eprintln!("warning: lost config lock; keeping both reference stores");
                } else if let Err(why) = undo() {
                    eprintln!("warning: rollback failed: {why}");
                }
                return Err(error);
            }
        };
        self.lock.commit_or_rollback(undo)?;
        // Publication released the lock. A peer may have selected the old store again.
        let (lock, reservation) = Lock::take(path, FileMode::Normal)?.close_empty_sealed()?;
        let published = pin.metadata().map_err(|e| Error::io("inspect published config", path, e))?;
        fori_core::verify_file(path, &self.owner, &self.replacement)?;
        let format = PublishedFormat { lock, reservation, published, _pin: pin };
        format.check(path)?;
        Ok(format)
    }
}

pub(super) struct PublishedFormat {
    lock: ClosedLock,
    reservation: fs::Metadata,
    published: fs::Metadata,
    _pin: fs::File,
}

impl PublishedFormat {
    pub(super) fn check(&self, path: &Path) -> Result<()> {
        if !unchanged(self.lock.path(), &self.reservation) || !unchanged(path, &self.published) {
            return Err(Error::invalid("config changed after migration; keeping both reference stores"));
        }
        Ok(())
    }

    pub(super) fn unlock(self) -> Result<()> {
        self.lock.unlock()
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

fn unchanged(path: &Path, owner: &fs::Metadata) -> bool {
    path.symlink_metadata().is_ok_and(|m| {
        m.nlink() == 1
            && m.mode() == owner.mode()
            && super::Stamp::from_metadata(&m) == super::Stamp::from_metadata(owner)
    })
}

fn check_draft(lock: &ClosedLock, owner: &fs::Metadata, expected: &[u8]) -> Result<fs::File> {
    let pin = fori_core::pin_verified_file(lock.path(), owner, expected)?;
    if !unchanged(lock.path(), owner) {
        return Err(Error::invalid("config draft changed before publication"));
    }
    Ok(pin)
}

fn write_draft(
    mut lock: Lock,
    path: &Path,
    original: Option<&fs::Metadata>,
    bytes: &[u8],
) -> Result<(ClosedLock, fs::Metadata)> {
    // Our chmod changes ctime. Check the original reservation first, then seal the empty file again.
    if let Some(meta) = original {
        lock.resume_empty()?;
        lock.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod config", path, e))?;
    }
    lock.protect_empty()?;
    let written = lock.write_all(bytes);
    let sealed = super::seal_draft(lock, bytes, "inspect config draft")?;
    written.map_err(|e| Error::io("write config", path, e))?;
    Ok(sealed)
}

pub(super) fn format_lock(path: &Path, tables: bool, version_one: bool) -> Result<FormatLock> {
    let lock = Lock::take(path, FileMode::Normal)?;
    lock.protect_empty()?;
    let (original, metadata) = crate::bounded::Budget::new(usize::MAX).regular_file(path)?;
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
    let (lock, owner) = write_draft(lock, path, Some(&metadata), &bytes)?;
    Ok(FormatLock { lock, replacement: bytes.into_owned(), original, metadata, owner })
}

/// A successful config rename releases config.lock. Reacquire it and prove the
/// converted section is still there before retiring the only legacy copy.
pub(crate) fn migrate_legacy(
    ctx: &crate::Context<'_>,
    request: Request<'_>,
    parent: &Path,
    dir: &std::os::fd::OwnedFd,
    name: &[u8],
    file: &fs::File,
    (original, source): (&fs::Metadata, &[u8]),
) -> Result<()> {
    use rustix::fs::{AtFlags, RenameFlags, fstat, renameat_with, statat, unlinkat};
    use std::os::unix::fs::FileExt;
    let Request::AddSection { name: section, fields } = request else {
        return Err(Error::invalid("expected a legacy remote section"));
    };
    let private = format!(".migrated-{}-{}", std::process::id(), original.ino());
    let saved = parent.join(&private);
    let io = |e: rustix::io::Errno| Error::io("retire legacy remote", &saved, e.into());
    let changed = || Error::invalid("legacy remote changed during migration");
    let pin = fstat(dir).map_err(io)?;
    let owns = |leaf: &[u8]| -> Result<bool> {
        let named = statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
        Ok(named.st_ino == original.ino() && i128::from(named.st_dev) == i128::from(original.dev()))
    };
    let stamp = |m: &fs::Metadata| (m.ctime(), m.ctime_nsec());
    let check = |leaf: &[u8], before: &fs::Metadata| -> Result<()> {
        let current = statat(rustix::fs::CWD, parent, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
        let now = file.metadata().map_err(|e| Error::io("stat legacy remote", parent, e))?;
        if (current.st_dev, current.st_ino) != (pin.st_dev, pin.st_ino)
            || now.nlink() != 1
            || now.len() != original.len()
            || now.mode() != original.mode()
            || (now.mtime(), now.mtime_nsec()) != (original.mtime(), original.mtime_nsec())
            || stamp(&now) != stamp(before)
            || !owns(leaf)?
        {
            return Err(changed());
        }
        Ok(())
    };
    // Compare with the actual parser input, not a fresh snapshot taken after parsing.
    let verify_source = |path: &Path| -> Result<()> {
        if original.len() != source.len() as u64 {
            return Err(changed());
        }
        let mut buffer = [0; 8192];
        for (i, chunk) in source.chunks(buffer.len()).enumerate() {
            let offset = (i * buffer.len()) as u64;
            file.read_exact_at(&mut buffer[..chunk.len()], offset)
                .map_err(|e| Error::io("verify legacy remote", path, e))?;
            if chunk != &buffer[..chunk.len()] {
                return Err(changed());
            }
        }
        Ok(())
    };
    verify_source(parent)?;
    check(name, original)?;
    let alias = ctx.repo.layout.common_dir.join("config");
    let timeout = ctx.repo.config.integer("core.configlocktimeout", 1000)?;
    apply(&alias, request, timeout, alias.strip_prefix(&ctx.cwd).unwrap_or(&alias), None)?;
    let retire = || {
        let target = resolve(&alias)?;
        let lock = fori_refs::LockTimeout::from_millis(timeout)?.take(&target)?;
        let owner = lock.file().metadata().map_err(|e| Error::io("stat config lock", lock.path(), e))?;
        let lock = lock.close()?;
        let (bytes, meta) = image(&target, None)?;
        let mut expected = fields.iter().flat_map(|(key, values)| values.iter().map(move |v| (*key, v.as_slice())));
        let missing = || Error::invalid("migrated remote changed in config");
        fori_repo::parse(&bytes, |key, value| {
            if let Some(field) = key.strip_prefix(section).and_then(|key| key.strip_prefix(b"."))
                && !field.contains(&b'.')
                && Some((field, value.ok_or_else(missing)?)) != expected.next()
            {
                return Err(missing());
            }
            Ok(())
        })?;
        if expected.next().is_some() {
            return Err(missing());
        }
        check(name, original)?;
        renameat_with(dir, name, dir, private.as_str(), RenameFlags::NOREPLACE).map_err(io)?;
        let remove = || {
            // Rename changes ctime. Compare the bytes and check the new stamp across the read.
            let moved = file.metadata().map_err(|e| Error::io("stat legacy remote", &saved, e))?;
            verify_source(&saved)?;
            verify(&target, &alias, &bytes, meta.as_ref())?;
            verify(lock.path(), lock.path(), &[], Some(&owner))?;
            match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(rustix::io::Errno::NOENT) => (),
                Err(e) => return Err(io(e)),
                Ok(_) => return Err(changed()),
            }
            check(private.as_bytes(), &moved)?;
            unlinkat(dir, private.as_str(), AtFlags::empty()).map_err(io)
        };
        remove().inspect_err(|_| {
            if !matches!(owns(private.as_bytes()), Ok(true))
                || renameat_with(dir, private.as_str(), dir, name, RenameFlags::NOREPLACE).is_err()
            {
                eprintln!("warning: inspect legacy remote at '{}'", saved.display());
            }
        })?;
        lock.unlock()
    };
    retire().inspect_err(|_| {
        eprintln!("warning: remote config was published; inspect config and legacy remote before retrying")
    })
}

pub(crate) fn apply(
    path: &Path,
    request: Request<'_>,
    timeout: i64,
    display: &Path,
    comment: Option<&[u8]>,
) -> Result<Outcome> {
    update(path, request, timeout, display, comment, Expected::Command)
}

fn resolve(path: &Path) -> Result<PathBuf> {
    resolve_file(path, "config")
}

pub(super) fn resolve_file(path: &Path, kind: &str) -> Result<PathBuf> {
    let mut target = path.to_owned();
    for _ in 0..=5 {
        match target.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                let link = fs::read_link(&target).map_err(|e| Error::io("resolve symbolic link", &target, e))?;
                target = target.with_file_name(link);
            }
            Ok(meta) if meta.is_file() => return Ok(target),
            Ok(_) => return Err(Error::unsupported(format!("non-regular {kind} file"))),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(target),
            Err(e) => return Err(Error::io("inspect", &target, e)),
        }
    }
    Err(Error::invalid(format!("too many symbolic links in {kind} path")))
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
    if let Some(original) = original {
        let (current, found) = image(path, Some(bytes.len() as u64))?;
        if current != bytes || found.as_ref().map(config_stamp) != Some(config_stamp(original)) {
            return Err(Error::invalid("config changed during update"));
        }
    }
    verify_name(path, alias, original)
}

fn config_stamp(meta: &fs::Metadata) -> (super::Stamp, u32) {
    (super::Stamp::from_metadata(meta), meta.mode())
}

fn verify_name(path: &Path, alias: &Path, original: Option<&fs::Metadata>) -> Result<()> {
    let found = match path.symlink_metadata() {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(Error::io("inspect config", path, e)),
    };
    if found.as_ref().map(config_stamp) != original.map(config_stamp) || alias != path && resolve(alias)? != path {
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
    update(path, request, timeout, display, comment, expected.map_or(Expected::Any, Expected::Existing))
}

/// Create a previously absent config without following or replacing a late owner.
pub(crate) fn apply_absent(path: &Path, request: Request<'_>, timeout: i64) -> Result<Outcome> {
    update(path, request, timeout, path, None, Expected::Absent)
}

enum Expected<'a> {
    Any,
    Command,
    Existing(&'a [u8]),
    Absent,
}

fn require_absent(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("inspect config", path, e)),
        Ok(_) => Err(Error::invalid("config appeared before update")),
    }
}

fn update(
    alias: &Path,
    request: Request<'_>,
    timeout: i64,
    display: &Path,
    comment: Option<&[u8]>,
    expected: Expected<'_>,
) -> Result<Outcome> {
    use rustix::fs::{Mode, OFlags, open};
    let target = if matches!(expected, Expected::Any | Expected::Command) { resolve(alias)? } else { alias.to_owned() };
    let path = target.as_path();
    let lock = fori_refs::LockTimeout::from_millis(timeout)?.take(path)?;
    lock.protect_empty()?;
    let (bytes, original) = match expected {
        Expected::Any | Expected::Command => image(path, None)?,
        Expected::Existing(prior) => {
            let (bytes, original) = image(path, Some(16 << 20))?;
            if prior != bytes {
                return Err(Error::invalid("config changed before update"));
            }
            (bytes, original)
        }
        Expected::Absent => {
            require_absent(path)?;
            (Vec::new(), None)
        }
    };
    let section = matches!(
        request,
        Request::Section { .. } | Request::Copy { .. } | Request::AddSection { .. } | Request::RemoveBranches { .. }
    );
    if original.is_some() && !section {
        let flags = OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let probe = open(path, flags, Mode::empty()).map_err(|e| Error::io("write config", display, e.into()))?;
        fori_core::close(fs::File::from(probe)).map_err(|e| Error::io("close config", display, e))?;
    }
    if section && let Some(index) = bytes.split_inclusive(|&b| b == b'\n').position(|line| line.len() >= 512 * 1024) {
        return Err(Error::invalid(format!(
            "refusing to work with overly long line in '{}' on line {}",
            display.display(),
            index + 1
        )));
    }
    let mut output = Vec::with_capacity(bytes.len());
    let create_empty =
        matches!(expected, Expected::Command) && original.is_none() && matches!(request, Request::Section { .. });
    let result = edit::rewrite_annotated(&bytes, request, &mut output, comment)?;
    // Git publishes the empty lockfile before reporting a missing section.
    if result == Outcome::Changed || create_empty && result == Outcome::Missing {
        if result == Outcome::Changed {
            fori_repo::parse(&output, |_, _| Ok(()))?;
        }
        let (lock, owner) = write_draft(lock, path, original.as_ref(), &output)?;
        check_draft(&lock, &owner, &output)?;
        verify_name(path, alias, original.as_ref())?;
        if original.is_none() {
            lock.commit_new()?;
        } else {
            lock.commit()?;
        }
    }
    Ok(result)
}

#[test]
fn config_seal_checks_the_entire_written_prefix() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("fori-config-prefix-{}", std::process::id()));
    let mut bytes = vec![b'x'; 32769];
    for written in [0, 16384, 16385, bytes.len()] {
        let mut lock = Lock::take(&path, FileMode::Private)?;
        lock.protect_empty()?;
        lock.write_all(&bytes[..written])?;
        let (sealed, _) = super::seal_draft(lock, &bytes, "inspect config draft")?;
        let draft = sealed.path().to_owned();
        sealed.unlock()?;
        assert!(!draft.exists());
    }
    let mut lock = Lock::take(&path, FileMode::Private)?;
    lock.protect_empty()?;
    lock.write_all(&bytes)?;
    let draft = lock.path().to_owned();
    bytes[16384] = b'y';
    assert!(super::seal_draft(lock, &bytes, "inspect config draft").is_err());
    assert_eq!(fs::read(&draft)?, vec![b'x'; bytes.len()]);
    fs::remove_file(draft)?;
    Ok(())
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
    let create = || {
        let request =
            Request::Pair { key: b"core.bare", value: Some(b"true"), matcher: Matcher::Any, all: false, append: false };
        apply_absent(&path, request, 0)
    };
    assert!(set(b"").is_err());
    symlink("peer", &path)?;
    assert!(create().is_err());
    assert!(path.is_symlink() && !dir.join("peer").exists());
    fs::remove_file(&path)?;
    fs::write(&path, b"")?;
    assert!(create().is_err());
    assert!(fs::read(&path)?.is_empty());
    fs::remove_file(&path)?;
    assert_eq!(create()?, Outcome::Changed);
    assert_eq!(fs::read(&path)?, original);
    fs::write(&path, peer)?;
    assert!(set(original).is_err());
    assert_eq!(fs::read(&path)?, peer);
    fs::rename(&path, dir.join("peer"))?;
    symlink("peer", &path)?;
    assert!(set(peer).is_err());
    assert!(create().is_err());
    assert_eq!(fs::read(dir.join("peer"))?, peer);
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
