//! Keep clean merge inputs on their original filesystem until publication.
use super::Plan;
use crate::FileStat;
use fori_core::{Error, HashKind, Result};
use rustix::{
    fd::BorrowedFd,
    fs::{self, AtFlags, RenameFlags},
    io::Errno,
};
use std::{collections::BTreeMap, fs::File, path::PathBuf, sync::OnceLock};

#[derive(Default)]
struct Slot {
    leaf: String,
    moved: OnceLock<FileStat>,
    opened: OnceLock<()>,
    restoring: OnceLock<()>,
}

pub(super) struct Preimages {
    directory: File,
    location: PathBuf,
    slots: BTreeMap<Vec<u8>, Slot>,
}

impl Preimages {
    pub(super) fn new<H: HashKind>(directory: File, location: PathBuf, plan: &Plan<'_, H>, proven: &[bool]) -> Self {
        let slots = plan
            .files
            .iter()
            .zip(proven)
            .enumerate()
            .filter(|(_, ((_, target), keep))| **keep && matches!(target.mode, 0o100644 | 0o100755))
            .map(|(i, ((path, _), _))| (path.as_bytes().to_vec(), Slot { leaf: i.to_string(), ..Slot::default() }))
            .collect();
        Self { directory, location, slots }
    }

    fn stat(&self, slot: &Slot) -> rustix::io::Result<FileStat> {
        fs::statat(&self.directory, slot.leaf.as_str(), AtFlags::SYMLINK_NOFOLLOW).map(FileStat::from)
    }

    pub(super) fn saved(&self, name: &[u8]) -> bool {
        self.slots.get(name).is_some_and(|slot| slot.moved.get().is_some())
    }

    pub(super) fn save(
        &self,
        name: &[u8],
        dir: BorrowedFd<'_>,
        leaf: &[u8],
        mut expected: FileStat,
    ) -> rustix::io::Result<bool> {
        let Some(slot) = self.slots.get(name) else { return Ok(false) };
        match fs::renameat_with(dir, leaf, &self.directory, slot.leaf.as_str(), RenameFlags::NOREPLACE) {
            Ok(()) => (),
            // A linked worktree may be on another mount. Keep the blob-based recovery there.
            Err(e) if [Errno::XDEV, Errno::NOSYS, Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) => {
                // The failed move may have raced a replacement. Recheck before fallback unlink.
                if FileStat::from(fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?) != expected {
                    return Err(Errno::AGAIN);
                }
                return Ok(false);
            }
            Err(e) => return Err(e),
        }
        let held = self.stat(slot)?;
        // A rename changes ctime. Do not accept a peer substitution between stat and rename.
        expected.stat.ctime = held.stat.ctime;
        if held != expected {
            fs::renameat_with(&self.directory, slot.leaf.as_str(), dir, leaf, RenameFlags::NOREPLACE)?;
            return Err(Errno::AGAIN);
        }
        slot.moved.set(held).map_err(|_| Errno::EXIST)?;
        Ok(true)
    }

    pub(super) fn opened(&self, name: &[u8]) {
        if let Some(slot) = self.slots.get(name) {
            slot.opened.get_or_init(|| ());
        }
    }

    pub(super) fn unopened(&self) -> impl Iterator<Item = &[u8]> {
        self.slots
            .iter()
            .filter(|(_, s)| s.moved.get().is_some() && s.opened.get().is_none())
            .map(|(name, _)| name.as_slice())
    }

    pub(super) fn check(&self, name: &[u8]) -> rustix::io::Result<()> {
        if let Some(slot) = self.slots.get(name)
            && let Some(held) = slot.moved.get()
            && self.stat(slot)? != *held
        {
            return Err(Errno::AGAIN);
        }
        Ok(())
    }

    pub(super) fn restore(&self, name: &[u8], dir: BorrowedFd<'_>, leaf: &[u8]) -> rustix::io::Result<()> {
        let Some(slot) = self.slots.get(name) else { return Ok(()) };
        if slot.moved.get().is_none() {
            return Ok(());
        }
        slot.restoring.set(()).map_err(|_| Errno::AGAIN)?;
        self.check(name)?;
        fs::renameat_with(&self.directory, slot.leaf.as_str(), dir, leaf, RenameFlags::NOREPLACE)
    }

    pub(super) fn release(self) -> Result<()> {
        let mut error = None;
        for (name, slot) in &self.slots {
            let result = match self.stat(slot) {
                Err(Errno::NOENT) => continue,
                Ok(stat)
                    if slot.opened.get().is_some()
                        && slot.restoring.get().is_none()
                        && slot.moved.get() == Some(&stat) =>
                {
                    fs::unlinkat(&self.directory, slot.leaf.as_str(), AtFlags::empty())
                }
                Ok(_) => Err(Errno::AGAIN),
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                let file = self.location.join(&slot.leaf);
                eprintln!(
                    "error: inspect saved merge input for '{}' at '{}'",
                    String::from_utf8_lossy(name),
                    file.display()
                );
                error = Some(Error::io("release saved merge input", file, e.into()));
            }
        }
        if let Some(error) = error {
            return Err(error);
        }
        let remove = || -> rustix::io::Result<()> {
            let pin = fs::fstat(&self.directory)?;
            let current = fs::statat(fs::CWD, &self.location, AtFlags::SYMLINK_NOFOLLOW)?;
            if (pin.st_dev, pin.st_ino) != (current.st_dev, current.st_ino) {
                return Err(Errno::AGAIN);
            }
            fs::unlinkat(fs::CWD, &self.location, AtFlags::REMOVEDIR)
        };
        remove().map_err(|e| Error::io("remove merge staging directory", self.location, e.into()))
    }
}
