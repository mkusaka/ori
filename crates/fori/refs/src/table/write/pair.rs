//! Publish the first stack without releasing its conventional list lock.
use super::{Addition, Installed, Pending, Settings, adjust};
use fori_core::{Error, FileDigest, FileMode, HashKind, Result, Sha256, TempFile, pin_verified_file, verify_file};
use std::{
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

// Publication order can reverse between attempts. A recovery link on either
// side can be the only surviving copy of the pre-transaction list.
fn require_clear(dir: &Path) -> Result<()> {
    let path = dir.join("tables.list.prev");
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("inspect saved tables.list", &path, e)),
        Ok(_) => Err(Error::invalid(format!("check linked stack recovery at {} before updating", path.display()))),
    }
}

fn inspect(path: &Path) -> Result<fs::Metadata> {
    path.symlink_metadata().map_err(|e| Error::io("inspect tables.list", path, e))
}

fn unchanged(path: &Path, expected: &fs::Metadata) -> Result<()> {
    if !crate::files::same_generation(&inspect(path)?, expected) {
        return Err(Error::invalid(format!("{} changed after preparing linked update", path.display())));
    }
    Ok(())
}

pub(super) struct Bases([fs::Metadata; 2]);

impl Bases {
    // Capture under both locks, before a prepared hook or a streamed commit can yield to a peer.
    pub(super) fn capture(pending: &[Pending]) -> Result<Option<Box<Self>>> {
        let [Pending::Write { dir: a, .. }, Pending::Write { dir: b, .. }] = pending else {
            return Ok(None);
        };
        require_clear(a)?;
        require_clear(b)?;
        Ok(Some(Box::new(Self([inspect(&a.join("tables.list"))?, inspect(&b.join("tables.list"))?]))))
    }

    pub(super) fn check(&self, pending: &[Pending]) -> Result<()> {
        for (item, stamp) in pending.iter().zip(&self.0) {
            let Pending::Write { dir, prefix, .. } = item else { return Err(Error::invalid("missing linked update")) };
            require_clear(dir)?;
            let path = dir.join("tables.list");
            unchanged(&path, stamp)?;
            verify_file(&path, stamp, prefix)?;
        }
        Ok(())
    }
}

pub(super) struct Previous {
    path: PathBuf,
    stamp: fs::Metadata,
}

impl Previous {
    fn save(list: &Path, stamp: fs::Metadata, original: &[u8]) -> Result<Self> {
        let path = list.with_file_name("tables.list.prev");
        verify_file(list, &stamp, original)?;
        unchanged(list, &stamp)?;
        fs::hard_link(list, &path).map_err(|e| Error::io("save tables.list", &path, e))?;
        Ok(Self { path, stamp })
    }

    fn check(&self, original: &[u8]) -> Result<()> {
        verify_file(&self.path, &self.stamp, original)
    }

    pub(super) fn discard(self, original: &[u8]) -> Result<()> {
        self.check(original)?;
        fs::remove_file(&self.path).map_err(|e| Error::io("remove saved tables.list", &self.path, e))
    }
}

impl Addition {
    fn manifest(&self) -> Result<Vec<u8>> {
        let (member, _) = self.stack.member()?;
        let name = member.file_name().ok_or_else(|| Error::invalid("missing linked table name"))?;
        Ok([&self.original[..], name.as_encoded_bytes(), b"\n"].concat())
    }
}

// Only the two participants in a paired move need these, never one per ref.
pub(super) struct Pins {
    member: fs::File,
    lock: fs::File,
}

impl Pins {
    // Restoration requires the same private inode, not intact draft contents.
    // Publication and removal of an unlisted member still use their full checks.
    fn check(pin: &fs::File, path: &Path, owner: &fs::Metadata) -> Result<()> {
        let held = pin.metadata().map_err(|e| Error::io("inspect linked draft", path, e))?;
        let current = path.symlink_metadata().map_err(|e| Error::io("inspect linked draft", path, e))?;
        if held.nlink() != 1 || held.mode() != owner.mode() || !crate::files::same_generation(&held, &current) {
            return Err(Error::invalid(format!("linked draft replaced or shared: {}", path.display())));
        }
        Ok(())
    }

    pub(super) fn check_lock(&self, stack: &Installed) -> Result<()> {
        Self::check(&self.lock, &stack.lock_path, &stack.owner)
    }
}

impl Installed {
    fn member(&self) -> Result<&(PathBuf, fs::Metadata)> {
        let [member] = self.tables.as_slice() else { return Err(Error::invalid("expected one linked addition")) };
        Ok(member)
    }

    fn verify(&self, data: &[u8], manifest: &[u8]) -> Result<Pins> {
        let (path, stamp) = self.member()?;
        Ok(Pins {
            member: pin_verified_file(path, stamp, data)?,
            lock: pin_verified_file(&self.lock_path, &self.owner, manifest)?,
        })
    }
}

fn receipt(path: &Path, stamp: &fs::Metadata, bytes: &[u8]) {
    let mut digest = <Sha256 as HashKind>::File::default();
    digest.update(bytes);
    eprintln!(
        "warning: expected {} dev={} ino={} sha256={}",
        path.display(),
        stamp.dev(),
        stamp.ino(),
        digest.finish()
    );
}

pub(super) fn commit(
    first: &mut Addition,
    second: &mut Addition,
    bases: Bases,
    settings: Settings,
) -> Result<Previous> {
    let list = first.dir.join("tables.list");
    let other_list = second.dir.join("tables.list");
    let original = &first.original;
    let other = &second.original;
    let Bases([prior, other_stamp]) = bases;
    // Do not hard-link a live list to a lock file that a user might edit or remove.
    let bytes = first.manifest()?;
    let other_bytes = second.manifest()?;
    let mut next = TempFile::create(list.with_file_name("tables.list.new"), FileMode::Normal)?;
    adjust(next.file(), next.path(), settings.shared)?;
    next.write_all(&bytes).map_err(|e| Error::io("write paired tables.list", next.path(), e))?;
    if let Some(method) = settings.sync {
        fori_core::fsync_with(next.file(), method).map_err(|e| Error::io("sync paired tables.list", next.path(), e))?;
    }
    let stamp = next.file().metadata().map_err(|e| Error::io("inspect paired tables.list", next.path(), e))?;
    // Finish the fallible close before validating either stack for the rename.
    let next = next.close()?;
    let previous = Previous::save(&list, prior, original)?;
    let verify_other = || {
        verify_file(&other_list, &other_stamp, other)?;
        unchanged(&other_list, &other_stamp)
    };
    let verify = |left: &Installed, right: &Installed| {
        let pins = (left.verify(&first.bytes, &bytes)?, right.verify(&second.bytes, &other_bytes)?);
        verify_other()?;
        require_clear(&second.dir)?;
        previous.check(original)?;
        Ok::<_, Error>(pins)
    };
    let publish = || {
        let (left, right) = verify(&first.stack, &second.stack)?;
        first.stack.pins = Some(left);
        second.stack.pins = Some(right);
        verify_file(&list, &previous.stamp, original)?;
        verify_file(next.path(), &stamp, &bytes)?;
        fs::rename(next.path(), &list).map_err(|e| Error::io("rename to", &list, e))?;
        next.keep();
        Ok(())
    };
    if let Err(error) = publish() {
        // A failed rename can have an ambiguous outcome. Keep the recovery
        // link unless the old inode is still at the live list path.
        if let Err(cleanup) = verify_file(&list, &previous.stamp, original).and_then(|()| previous.discard(original)) {
            eprintln!("warning: check {}: {cleanup}", list.with_file_name("tables.list.prev").display());
        }
        return Err(error);
    }
    crate::published();

    // Both locks must still exclude writers. Never undo an adopted second list
    // or overwrite an intervening first list, even one with identical contents.
    let validate = |stack: &Installed| {
        verify(&first.stack, stack)?;
        verify_file(&list, &stamp, &bytes)
    };
    let restored = std::cell::Cell::new(false);
    let restore = |stack: &Installed| {
        // Damaged private bytes veto publication, not restoration. Replacements veto both.
        for installed in [&first.stack, stack] {
            let (path, owner) = installed.member()?;
            let pins = installed.pins.as_ref().ok_or_else(|| Error::invalid("missing linked draft pins"))?;
            Pins::check(&pins.member, path, owner)?;
            pins.check_lock(installed)?;
        }
        verify_other()?;
        previous.check(original)?;
        verify_file(&list, &stamp, &bytes)?;
        fs::rename(&previous.path, &list).map_err(|e| Error::io("restore tables.list", &list, e))?;
        restored.set(true);
        Ok(())
    };
    second.stack.commit_with(validate, restore).inspect_err(|_| {
        if !restored.get() {
            eprintln!(
                "warning: linked update may be split; do not retry; check linked stack recovery at {}",
                previous.path.display()
            );
            receipt(&previous.path, &previous.stamp, original);
            receipt(&list, &stamp, &bytes);
            receipt(&other_list, &other_stamp, other);
            if let Ok((path, owner)) = first.stack.member() {
                receipt(path, owner, &first.bytes);
            }
        }
    })?;
    Ok(previous)
}
