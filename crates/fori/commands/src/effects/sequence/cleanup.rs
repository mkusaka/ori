//! Journal retirement must never recurse through another writer's locks.
use fori_core::{Error, HashKind, Hex, Id, Lock, Reason, Result};
use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, Stat, fstat, openat, statat, unlinkat};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Catch outstanding writers before recovery changes the index or HEAD.
/// A skip resets the conflicted pick before trying to publish the next
/// command, so its todo lock is checked at that publication boundary.
pub(crate) fn check_journal(dir: &Path, skip_todo: Option<&str>) -> Result<()> {
    let meta = match dir.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("stat", dir, e)),
        Ok(meta) => meta,
    };
    if !meta.is_dir() {
        return Err(Error::invalid("invalid sequencer directory"));
    }
    for entry in fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))? {
        let entry = entry.map_err(|e| Error::io("read", dir, e))?;
        let name = entry.file_name();
        if name.as_encoded_bytes().ends_with(b".lock") && !skip_todo.is_some_and(|s| name == s) {
            return Err(Reason::Locked(entry.path()).into());
        }
    }
    Ok(())
}

// Editors can save in place. Retain full-width identity and length in addition to index stat fields.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp(i128, u64, i64, fori_work::FileStat);

impl Stamp {
    fn of(stat: Stat) -> Self {
        Self(i128::from(stat.st_dev), stat.st_ino, stat.st_size, stat.into())
    }

    fn check(self, dir: impl std::os::fd::AsFd, path: &Path) -> std::io::Result<()> {
        if Self::of(statat(dir, path, AtFlags::SYMLINK_NOFOLLOW)?) != self {
            return Err(std::io::Error::other("journal entry changed"));
        }
        Ok(())
    }
}

// Compare with the descriptor generation sealed for cleanup, not a fresh path snapshot.
fn check_reservation(path: &Path, draft: &fs::Metadata) -> Result<()> {
    let current = path.symlink_metadata().map_err(|e| Error::io("verify lock", path, e))?;
    let stamp = |m: &fs::Metadata| (crate::prune_packed::Stamp::from_metadata(m), m.mode(), m.uid(), m.gid());
    if current.nlink() != 1 || stamp(&current) != stamp(draft) {
        return Err(Error::invalid(format!("operation lock changed: {}", path.display())));
    }
    Ok(())
}

/// Pin the input before parsing, not just when its replacement refs are ready.
pub(crate) struct GraftFile {
    info: PathBuf,
    dir: File,
    _source: File,
    meta: fs::Metadata,
    stamp: Stamp,
    pub(crate) data: Vec<u8>,
}

impl GraftFile {
    pub(crate) fn read(info: PathBuf) -> Result<Self> {
        use std::io::Read;
        let path = info.join("grafts");
        let inspect = |e| Error::io("read grafts", &path, e);
        let dir = fori_core::open_parent_nofollow(&info).map_err(inspect)?;
        let (source, meta) = fori_core::open_regular(&path).map_err(inspect)?;
        let stamp = Stamp::of(fstat(&source).map_err(|e| inspect(e.into()))?);
        let mut data = Vec::new();
        (&source).take(meta.len().saturating_add(1)).read_to_end(&mut data).map_err(inspect)?;
        let file = Self { info, dir, _source: source, meta, stamp, data };
        file.check_binding()?;
        Ok(file)
    }

    fn check_binding(&self) -> Result<()> {
        let info = &self.info;
        let inspect = |e| Error::io("verify graft directory", info, e);
        let held = self.dir.metadata().map_err(inspect)?;
        let now = info.symlink_metadata().map_err(inspect)?;
        if !now.is_dir() || (now.dev(), now.ino()) != (held.dev(), held.ino()) {
            return Err(Error::invalid("graft directory changed during conversion"));
        }
        self.stamp
            .check(&self.dir, Path::new("grafts"))
            .map_err(|e| Error::io("verify graft file", info.join("grafts"), e))
    }

    pub(crate) fn convert(self, publish: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<bool>) -> Result<()> {
        let path = self.info.join("grafts");
        self.check_binding()?;
        let (lock, draft) = Lock::take(&path, 0o666)?.close_empty_sealed()?;
        let _pin = fori_core::pin_verified_file(lock.path(), &draft, b"")?;
        let check = || {
            fori_core::verify_file(&path, &self.meta, &self.data)?;
            fori_core::verify_file(lock.path(), &draft, b"")?;
            check_reservation(lock.path(), &draft)?;
            self.check_binding()
        };
        check()?;
        let published = publish(&check)?;
        let retire = check().and_then(|()| {
            unlinkat(&self.dir, "grafts", AtFlags::empty()).map_err(|e| Error::io("remove", &path, e.into()))
        });
        retire.and_then(|()| lock.unlock()).map_err(|error| {
            if !published {
                return error;
            }
            eprintln!("warning: replacement refs were published; inspect the graft file before retrying");
            error.after_ref_publication()
        })
    }
}

/// Lock the complete set before the first unlink. Never delete a newly arrived marker.
pub(super) fn remove(files: impl IntoIterator<Item = PathBuf>) -> Result<()> {
    remove_checked(files, || Ok(()))
}

pub(in crate::effects) fn remove_checked(
    files: impl IntoIterator<Item = PathBuf>,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut held = Vec::new();
    for file in files {
        let stat = match statat(CWD, &file, AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => continue,
            Err(e) => return Err(Error::io("inspect", file, e.into())),
            Ok(stat) => stat,
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(Error::invalid("unexpected operation marker"));
        }
        let (lock, draft) = Lock::take(&file, 0o666)?.close_empty_sealed()?;
        held.push((file, Stamp::of(stat), lock, draft));
    }
    let check = |(file, original, lock, draft): &(PathBuf, Stamp, fori_core::ClosedLock, fs::Metadata)| {
        check_reservation(lock.path(), draft)?;
        original.check(CWD, file).map_err(|e| Error::io("verify marker", file, e))
    };
    verify()?;
    held.iter().try_for_each(check)?;
    crate::prune::at("markers");
    for entry in &held {
        fori_core::retry_checked_unlink(|| {
            check(entry).map_err(std::io::Error::other)?;
            fs::remove_file(&entry.0)
        })
        .map_err(|e| Error::io("remove verified marker", &entry.0, e))?;
    }
    for (_, _, lock, _) in held {
        lock.unlock()?;
    }
    Ok(())
}

// Every marker was checked; one changes before its own turn comes.
#[cfg(test)]
#[test]
fn a_marker_changed_during_removal_is_kept() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let first = root.path().join("first");
    let second = root.path().join("second");
    fs::write(&first, b"operation state")?;
    fs::write(&second, b"operation state")?;
    let peer = second.clone();
    crate::prune::PEERS.with_borrow_mut(|peers| {
        peers.push(("markers", Box::new(move || fs::write(peer, b"a newer operation").expect("peer"))));
    });
    assert!(remove([first, second.clone()]).is_err());
    assert_eq!(fs::read(second)?, b"a newer operation");
    Ok(())
}

#[cfg(test)]
#[test]
fn marker_cleanup_refuses_non_regular_inputs_before_removing_anything()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let first = root.path().join("first");
    let second = root.path().join("second");
    fs::write(&first, b"operation state")?;
    std::os::unix::fs::symlink(&first, &second)?;
    assert!(remove([first.clone(), second.clone()]).is_err());
    assert_eq!(fs::read(first)?, b"operation state");
    assert!(second.symlink_metadata()?.is_symlink());
    Ok(())
}

// A path-based lock guard would unlink a new session's lock after rename.
struct Locks<'a> {
    dir: &'a File,
    names: Vec<(OsString, Stamp)>,
}
impl Locks<'_> {
    fn release_one(&mut self) -> std::io::Result<()> {
        let Some((name, stamp)) = self.names.pop() else { return Ok(()) };
        fori_core::retry_checked_unlink(|| {
            stamp.check(self.dir, Path::new(&name))?;
            unlinkat(self.dir, &name, AtFlags::empty())?;
            Ok(())
        })
    }
}
impl Drop for Locks<'_> {
    fn drop(&mut self) {
        while !self.names.is_empty() {
            if let Err(error) = self.release_one() {
                eprintln!("warning: cannot release journal lock: {error}");
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn retire_rebase(dir: &Path) -> Result<()> {
    retire(dir, None)
}

#[cfg(test)]
pub(super) fn retire(dir: &Path, allowed: Option<&[&str]>) -> Result<()> {
    inspect(dir, allowed)?.retire()
}

pub(crate) fn retire_rebase_checked<H: HashKind>(dir: &Path, saved: Option<Id<H>>) -> Result<()> {
    retire_rebase_with(dir, saved, || Ok(()))
}

pub(crate) fn retire_rebase_with<H: HashKind>(
    dir: &Path,
    saved: Option<Id<H>>,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    // Pin the inventory first so retirement cannot adopt edits made after verification.
    let journal = inspect(dir, None)?.with_autostash(saved);
    verify()?;
    journal.retire()
}

enum Receipt {
    Unchecked,
    Absent,
    Saved(Hex),
}

fn check_receipt(pin: &File, dir: &Path, stamp: Stamp, id: &Hex) -> Result<()> {
    use std::io::Read;
    let path = dir.join("autostash");
    let io = |e| Error::io("verify autostash", &path, e);
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(openat(pin, "autostash", flags, Mode::empty()).map_err(|e| io(e.into()))?);
    let verify = || -> Result<()> {
        if Stamp::of(fstat(&file).map_err(|e| io(e.into()))?) != stamp {
            return Err(Error::invalid("autostash replaced during retirement"));
        }
        Ok(())
    };
    verify()?;
    // Match the sequencer reader's bound and accepted trailing whitespace.
    let mut bytes = Vec::new();
    (&file).take((64 << 20) + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() > 64 << 20 || !bytes.trim_ascii_end().eq_ignore_ascii_case(id.as_bytes()) {
        return Err(Error::invalid(format!("autostash changed; verify the original commit {}", id.as_str())));
    }
    verify()
}

// Keep the exact directory and entry versions used to decide whether retirement is safe.
pub(super) struct Journal<'a> {
    dir: &'a Path,
    pin: File,
    files: Vec<(OsString, Stamp)>,
    receipt: Receipt,
}

impl Journal<'_> {
    pub(super) fn with_autostash<H: HashKind>(mut self, saved: Option<Id<H>>) -> Self {
        self.receipt = saved.map_or(Receipt::Absent, |id| Receipt::Saved(id.hex()));
        self
    }

    pub(super) fn entries(&self) -> impl ExactSizeIterator<Item = (&[u8], i64)> {
        self.files.iter().map(|(name, stamp)| (name.as_encoded_bytes(), stamp.2))
    }

    pub(super) fn retire(self) -> Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let private = self.dir.with_file_name(format!(
            ".fori-retired-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        retire_to(self, &private, fori_core::close, |_| Ok(()))
    }
}

pub(super) fn inspect<'a>(dir: &'a Path, allowed: Option<&[&str]>) -> Result<Journal<'a>> {
    let io = |e| Error::io("inspect journal", dir, e);
    let pin = File::from(
        rustix::fs::open(dir, OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| io(e.into()))?,
    );
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name();
        if name.as_encoded_bytes().ends_with(b".lock") {
            return Err(Reason::Locked(entry.path()).into());
        }
        let stat = statat(&pin, &name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| io(e.into()))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || allowed.is_some_and(|names| !names.iter().any(|s| name == *s))
        {
            return Err(Error::invalid("unexpected journal entry"));
        }
        files.push((name, Stamp::of(stat)));
    }
    Ok(Journal { dir, pin, files, receipt: Receipt::Unchecked })
}

fn retire_to(
    journal: Journal<'_>,
    private: &Path,
    mut close: impl FnMut(File) -> std::io::Result<()>,
    mut before_remove: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let Journal { dir, pin, files, receipt } = journal;
    let io = |e| Error::io("inspect journal", dir, e);
    let original = pin.metadata().map_err(io)?;
    let same = |path: &Path| -> Result<()> {
        let found = path.symlink_metadata().map_err(io)?;
        if (original.dev(), original.ino()) != (found.dev(), found.ino()) {
            return Err(Error::invalid("journal changed"));
        }
        Ok(())
    };
    same(dir)?;
    let mut locks = Locks { dir: &pin, names: Vec::new() };
    let saved = files.iter().find(|(name, _)| name == "autostash");
    let absent = match (&receipt, saved) {
        (Receipt::Absent, Some(_)) => return Err(Error::invalid("unexpected autostash during retirement")),
        (Receipt::Saved(id), None) => {
            return Err(Error::invalid(format!("missing autostash; verify the original commit {}", id.as_str())));
        }
        (Receipt::Absent, None) => Some(OsString::from("autostash")),
        _ => None,
    };
    // A checked absence needs its own reservation, but no marker to remove.
    for mut lock in files.iter().map(|(name, _)| name.clone()).chain(absent) {
        lock.push(".lock");
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
        let fd = openat(&pin, &lock, flags, Mode::RUSR | Mode::WUSR)
            .map_err(|e| Error::io("lock", dir.join(&lock), e.into()))?;
        let file = File::from(fd);
        let path = dir.join(&lock);
        let inspected = fstat(&file).map(Stamp::of);
        // A peer may already have written through the new name. Never adopt
        // its edit for cleanup, even on a failed stat or close.
        let owned = inspected
            .ok()
            .or_else(|| fstat(&file).ok().map(Stamp::of))
            .filter(|stamp| stamp.2 == 0 && stamp.3.nlink == 1);
        if let Some(stamp) = owned {
            locks.names.push((lock, stamp));
        } else {
            eprintln!("warning: cannot verify new journal lock '{}'; leaving it in place", path.display());
        }
        close(file).map_err(|e| Error::io("close journal lock", &path, e))?;
        inspected.map_err(|e| Error::io("inspect lock", &path, e.into()))?;
        if owned.is_none() {
            return Err(Error::invalid("journal lock changed during creation"));
        }
    }
    same(dir)?;
    if let (Receipt::Saved(id), Some((_, stamp))) = (&receipt, saved) {
        check_receipt(&pin, dir, *stamp, id)?;
    }
    let verify = |path: &Path, locks: &Locks<'_>| -> Result<()> {
        let mut expected: std::collections::BTreeMap<_, _> =
            files.iter().chain(&locks.names).map(|(n, s)| (n, s)).collect();
        for entry in fs::read_dir(path).map_err(io)? {
            let name = entry.map_err(io)?.file_name();
            let stat = statat(&pin, &name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| io(e.into()))?;
            if expected.remove(&name) != Some(&Stamp::of(stat)) {
                return Err(Error::invalid("journal changed while locking"));
            }
        }
        if !expected.is_empty() {
            return Err(Error::invalid("journal entry disappeared"));
        }
        same(path)
    };
    verify(dir, &locks)?;
    let parent = private;
    let retired = crate::effects::claim::retire(dir, parent).map_err(|e| Error::io("retire journal", dir, e.into()))?;
    let private = retired.as_path();
    // A writer with an open descriptor can change any entry across the move.
    let mut cleanup = || -> Result<()> {
        same(private)?;
        verify(private, &locks)?;
        let absent_autostash = locks.names.get(files.len());
        for ((name, stamp), (lock, guard)) in files.iter().zip(&locks.names) {
            let path = private.join(name);
            before_remove(&path)?;
            fori_core::retry_checked_unlink(|| {
                same(private).map_err(std::io::Error::other)?;
                if let Some((name, held)) = absent_autostash {
                    held.check(&pin, Path::new(name))?;
                    match statat(&pin, "autostash", AtFlags::SYMLINK_NOFOLLOW) {
                        Err(rustix::io::Errno::NOENT) => (),
                        Err(e) => return Err(e.into()),
                        Ok(_) => return Err(std::io::Error::other("unexpected autostash during retirement")),
                    }
                }
                guard.check(&pin, Path::new(lock))?;
                stamp.check(&pin, Path::new(name))?;
                unlinkat(&pin, name, AtFlags::empty())?;
                Ok(())
            })
            .map_err(|e| Error::io("remove verified journal marker", path, e))?;
        }
        while let Some((name, _)) = locks.names.last() {
            before_remove(&private.join(name))?;
            same(private)?;
            locks.release_one().map_err(|e| Error::io("unlock", private, e))?;
        }
        before_remove(private)?;
        fori_core::retry_checked_unlink(|| {
            same(private).map_err(std::io::Error::other)?;
            fs::remove_dir(private)
        })
        .map_err(|e| Error::io("remove", private, e))
    };
    cleanup().inspect_err(|_| {
        if same(private).is_ok() {
            eprintln!("warning: journal cleanup incomplete; inspect '{}'", private.display());
        }
    })?;
    if private != parent {
        fs::remove_dir(parent).map_err(|e| Error::io("remove", parent, e))?;
    }
    Ok(())
}

#[test]
fn retire_only_expected_autostash() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use fori_core::{Sha1, Sha256};
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let saved = Id::<Sha1>::parse(&[b'a'; 40])?;
    let peer = Id::<Sha1>::parse(&[b'b'; 40])?;
    let allowed = &["autostash"][..];
    for name in ["rebase-apply", "rebase-merge"] {
        let dir = root.path().join(name);
        fs::create_dir(&dir)?;
        let path = dir.join("autostash");
        let lock = dir.join("autostash.lock");
        let todo = dir.join("todo");
        let only = || inspect(&dir, Some(allowed))?.with_autostash(Some(saved)).retire();
        assert!(only().is_err());
        fs::write(&path, format!("{peer}\n"))?;
        assert!(only().is_err());
        assert!(retire_rebase_checked::<Sha1>(&dir, None).is_err());
        assert_eq!(fs::read(&path)?, format!("{peer}\n").as_bytes());
        assert!(!lock.exists());
        fs::write(&path, format!("{saved}\n"))?;
        fs::write(&todo, b"keep")?;
        assert!(only().is_err());
        let journal = inspect(&dir, None)?.with_autostash(Some(saved));
        let mut edited = false;
        let result = retire_to(
            journal,
            &root.path().join("private"),
            |file| {
                fori_core::close(file)?;
                if lock.exists() && !edited {
                    edited = true;
                    fs::write(&path, format!("{peer}\n"))?;
                }
                Ok(())
            },
            |_| Ok(()),
        );
        assert!(edited && result.is_err());
        assert_eq!(fs::read(&todo)?, b"keep");
        assert_eq!(fs::read(&path)?, format!("{peer}\n").as_bytes());
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        retire_rebase_checked(&dir, Some(peer))?;
        fs::create_dir(&dir)?;
        let journal = inspect(&dir, None)?.with_autostash::<Sha1>(None);
        let result = retire_to(
            journal,
            &root.path().join("private"),
            |file| {
                fori_core::close(file)?;
                assert!(lock.exists());
                fs::write(&path, format!("{saved}\n"))
            },
            |_| Ok(()),
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&path)?, format!("{saved}\n").as_bytes());
        only()?;
        fs::create_dir(&dir)?;
        fs::write(&path, [b'A'; 64])?;
        retire_rebase_checked(&dir, Some(Id::<Sha256>::parse(&[b'a'; 64])?))?;
        assert!(!dir.exists());
    }
    Ok(())
}

#[test]
fn preserve_replaced_markers() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-peer-markers-{}", std::process::id()));
    fs::create_dir(&root)?;
    let head = root.join("MERGE_HEAD");
    let msg = root.join("MERGE_MSG");
    let lock = root.join("MERGE_MSG.lock");
    let peer = root.join("peer");
    fs::write(&head, b"original")?;
    fs::write(&msg, b"message")?;
    for target in [&msg, &lock] {
        fs::write(&peer, b"updated")?;
        let files = [head.clone(), msg.clone()].into_iter().chain(std::iter::once_with(|| {
            assert!(lock.exists());
            fs::rename(&peer, target).unwrap();
            root.join("MERGE_MODE")
        }));
        assert!(remove(files).is_err());
        assert_eq!(fs::read(target)?, b"updated");
        assert_eq!(fs::read(&head)?, b"original");
        assert_eq!(fs::read(&msg)?, b"updated");
    }
    fs::remove_file(lock)?;
    remove([head, msg])?;
    fs::remove_dir(root)?;
    Ok(())
}

#[test]
fn preserve_disputed_marker_reservations_on_every_exit() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("fori-reservations-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let head = dir.join("MERGE_HEAD");
    let msg = dir.join("MERGE_MSG");
    let first = head.with_extension("lock");
    let last = msg.with_extension("lock");
    let peer = dir.join("alias");
    fs::write(&head, b"head")?;
    fs::write(&msg, b"message")?;
    for disputed in [&first, &last] {
        for linked in [false, true] {
            for veto in [false, true] {
                let mut observed = None;
                let result = remove_checked([head.clone(), msg.clone()], || {
                    assert!(first.exists() && last.exists());
                    observed = Some(disputed.metadata().unwrap().ino());
                    if linked {
                        fs::hard_link(disputed, &peer).unwrap();
                    } else {
                        fs::write(disputed, b"peer").unwrap();
                    }
                    if veto { Err(Error::invalid("marker check failed")) } else { Ok(()) }
                });
                let error = result.unwrap_err().to_string();
                assert!(error.contains(if veto { "marker check failed" } else { "operation lock changed" }));
                assert_eq!(observed, Some(disputed.metadata()?.ino()));
                assert_eq!(first.exists(), disputed == &first);
                assert_eq!(last.exists(), disputed == &last);
                assert_eq!(fs::read(&head)?, b"head");
                assert_eq!(fs::read(&msg)?, b"message");
                if linked {
                    assert_eq!(observed, Some(peer.metadata()?.ino()));
                    fs::remove_file(&peer)?;
                } else {
                    assert_eq!(fs::read(disputed)?, b"peer");
                }
                fs::remove_file(disputed)?;
            }
        }
    }
    remove([head, msg])?;
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn preserve_edited_journal() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-edited-journal-{}", std::process::id()));
    fs::create_dir(&root)?;
    let dir = root.join("sequencer");
    let private = root.join("private");
    fs::create_dir(&dir)?;
    fs::write(dir.join("todo"), b"pick")?;
    let result = retire_rebase_with::<fori_core::Sha1>(&dir, None, || {
        fs::write(dir.join("draft"), b"peer").map_err(|e| Error::io("edit", &dir, e))
    });
    assert!(result.is_err());
    assert_eq!(fs::read(dir.join("draft"))?, b"peer");
    assert_eq!(fs::read(dir.join("todo"))?, b"pick");
    fs::remove_file(dir.join("draft"))?;
    let result = retire_to(
        inspect(&dir, None)?,
        &private,
        |file| {
            fori_core::close(file)?;
            fs::write(dir.join("todo"), b"peer edit")
        },
        |_| Ok(()),
    );
    assert!(result.is_err());
    assert_eq!(fs::read(dir.join("todo"))?, b"peer edit");
    assert_eq!(fs::read_dir(&dir)?.count(), 1);
    let mut changed = None;
    let result = retire_to(inspect(&dir, None)?, &private, fori_core::close, |path| {
        if path.ends_with("todo") {
            fs::write(path, b"later edit").map_err(|e| Error::io("edit", path, e))?;
            changed = Some(path.to_owned());
        }
        Ok(())
    });
    assert!(result.is_err());
    let file = changed.unwrap();
    assert_eq!(fs::read(&file)?, b"later edit");
    assert_eq!(fs::read_dir(file.parent().unwrap())?.count(), 1);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn recheck_absent_autostash_before_each_marker() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    for peer in ["autostash", "autostash.lock"] {
        let dir = root.path().join("rebase-merge");
        fs::create_dir(&dir)?;
        for name in ["done", "onto", "head-name"] {
            fs::write(dir.join(name), b"saved")?;
        }
        let journal = inspect(&dir, None)?.with_autostash::<fori_core::Sha1>(None);
        let mut count = 0;
        let mut blocked = None;
        let private = root.path().join(format!("private-{peer}"));
        let result = retire_to(journal, &private, fori_core::close, |path| {
            count += 1;
            if count == 2 {
                let other = path.with_file_name(peer);
                fs::write(&other, b"peer").map_err(|e| Error::io("edit", other, e))?;
                blocked = Some(path.to_owned());
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(count, 2);
        let path = blocked.unwrap();
        assert_eq!(fs::read(&path)?, b"saved");
        assert_eq!(fs::read(path.with_file_name(peer))?, b"peer");
        assert_eq!(fs::read_dir(path.parent().unwrap())?.count(), 3);
    }
    Ok(())
}

#[test]
fn journal_retirement_boundaries() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-retire-{}", std::process::id()));
    fs::create_dir(&root)?;
    for (session, names) in [
        ("rebase-merge", ["head-name", "onto", "orig-head"]),
        ("rebase-apply", ["next", "last", "rebasing"]),
        ("sequencer", ["head", "todo", "opts"]),
    ] {
        let dir = root.join(session);
        let private = root.join("private");
        for fail in 0..=names.len().saturating_mul(2) {
            fs::create_dir(&dir)?;
            for name in names {
                fs::write(dir.join(name), b"saved")?;
            }
            fs::create_dir(&private)?;
            assert!(retire_to(inspect(&dir, None)?, &private, fori_core::close, |_| Ok(())).is_err());
            for name in names {
                assert_eq!(fs::read(dir.join(name))?, b"saved");
            }
            fs::remove_dir(&private)?;
            let foreign = Lock::take(&dir.join(names[0]), 0o600)?;
            assert!(retire_rebase(&dir).is_err());
            assert!(foreign.path().exists());
            drop(foreign);
            if fail < names.len() {
                let mut closed = 0;
                let close = |file| {
                    fori_core::close(file)?;
                    closed += 1;
                    if closed == fail + 1 {
                        return Err(std::io::ErrorKind::Other.into());
                    }
                    Ok(())
                };
                assert!(retire_to(inspect(&dir, None)?, &private, close, |_| Ok(())).is_err());
                assert_eq!(closed, fail + 1);
                assert!(!private.exists());
                assert_eq!(fs::read_dir(&dir)?.count(), names.len());
                for name in names {
                    assert_eq!(fs::read(dir.join(name))?, b"saved");
                }
            }
            let mut step = 0;
            let result = retire_to(inspect(&dir, None)?, &private, fori_core::close, |_| {
                assert!(!dir.exists());
                if step == fail {
                    return Err(Error::invalid("injected removal failure"));
                }
                step += 1;
                Ok(())
            });
            assert_eq!(step, fail);
            assert!(result.is_err() && !dir.exists() && private.is_dir());
            let child = fs::read_dir(&private)?.next().transpose()?.map(|e| e.path()).filter(|p| p.is_dir());
            let actual = child.as_ref().unwrap_or(&private);
            assert_eq!(fs::read_dir(actual)?.count(), names.len().saturating_sub(fail));
            retire_rebase(actual)?;
            if child.is_some() {
                fs::remove_dir(&private)?;
            }
        }
    }
    fs::remove_dir(root)?;
    Ok(())
}
