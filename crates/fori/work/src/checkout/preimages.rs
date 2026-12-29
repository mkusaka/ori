//! Keep clean merge inputs on their original filesystem until publication.
use super::{Change, Plan};
use crate::FileStat;
use crate::scan::flags;
use fori_core::{Error, HashKind, Result};
use rustix::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    fs::{self, AtFlags, Mode, OFlags, RenameFlags},
    io::Errno,
};
use std::{
    collections::BTreeMap,
    fs::File,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

type Identity = (u64, u64);

#[allow(clippy::unnecessary_cast)]
pub(super) fn identity(stat: &fs::Stat) -> Identity {
    (stat.st_dev as u64, stat.st_ino as u64)
}

struct Pruned {
    parent: Identity,
    original: Identity,
    mode: Mode,
    recreated: Option<Identity>,
}

#[derive(Default)]
struct Slot {
    leaf: String,
    deletion: bool,
    parent: OnceLock<Identity>,
    moved: OnceLock<FileStat>,
    opened: OnceLock<()>,
    restoring: OnceLock<()>,
}

pub(super) struct Preimages {
    directory: File,
    location: PathBuf,
    slots: BTreeMap<Vec<u8>, Slot>,
    pruned: Mutex<BTreeMap<Vec<u8>, Pruned>>,
}

impl Preimages {
    pub(super) fn new<H: HashKind>(directory: File, location: PathBuf, plan: &Plan<'_, H>, proven: &[bool]) -> Self {
        let mut slots = BTreeMap::new();
        // Preserve existing output slot numbers when the merge also deletes paths.
        let mut outputs = 0usize..;
        let mut deletions = plan.files.len()..;
        for ((path, change), &keep) in plan.edits.iter().zip(proven) {
            let (index, deletion) = match change {
                Change::Replace(Some(item)) => {
                    let index = outputs.next();
                    if !matches!(item.mode, 0o100644 | 0o100755) {
                        continue;
                    }
                    (index, false)
                }
                Change::Replace(None) => (deletions.next(), true),
                _ => continue,
            };
            if keep && let Some(i) = index {
                slots.insert(path.as_bytes().to_vec(), Slot { leaf: i.to_string(), deletion, ..Slot::default() });
            }
        }
        Self { directory, location, slots, pruned: Mutex::default() }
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
        slot.parent.set(identity(&fs::fstat(dir)?)).map_err(|_| Errno::EXIST)?;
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

    pub(super) fn pruned(&self, name: &[u8], parent: Identity, stat: &fs::Stat) {
        let mut dirs = self.pruned.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        dirs.insert(
            name.to_vec(),
            Pruned {
                parent,
                original: identity(stat),
                mode: Mode::from_raw_mode(stat.st_mode & 0o777),
                recreated: None,
            },
        );
    }

    // Rebuild only the empty parents this checkout actually removed. A new
    // directory at a pruned name belongs to a peer, even if it is empty.
    pub(super) fn restore_missing(&self, root: BorrowedFd<'_>, name: &[u8]) -> rustix::io::Result<()> {
        let slot = self.slots.get(name).ok_or(Errno::INVAL)?;
        let mut expected = *slot.parent.get().ok_or(Errno::INVAL)?;
        let mut dirs = self.pruned.lock().map_err(|_| Errno::AGAIN)?;
        // Verify the original parent chain before creating even its first component.
        let mut chain = Vec::new();
        let mut prefix = name;
        while let Some(i) = prefix.iter().rposition(|&c| c == b'/') {
            prefix = prefix.get(..i).ok_or(Errno::INVAL)?;
            let Some(dir) = dirs.get(prefix) else { break };
            if dir.original != expected {
                return Err(Errno::AGAIN);
            }
            expected = dir.parent;
            chain.push(prefix);
        }
        let mut parent: Option<OwnedFd> = None;
        let mut parts = name.split(|&c| c == b'/');
        let leaf = parts.next_back().ok_or(Errno::INVAL)?;
        let mut length = 0;
        for part in parts {
            let fd = parent.as_ref().map_or(root, AsFd::as_fd);
            length += part.len();
            let key = name.get(..length).ok_or(Errno::INVAL)?;
            length += 1;
            let removed = if chain.last() == Some(&key) {
                chain.pop();
                if identity(&fs::fstat(fd)?) != expected {
                    return Err(Errno::AGAIN);
                }
                let dir = dirs.get_mut(key).ok_or(Errno::AGAIN)?;
                if dir.recreated.is_none() {
                    fs::mkdirat(fd, part, dir.mode)?;
                }
                Some(dir)
            } else {
                None
            };
            let opened = fs::openat(fd, part, flags() | OFlags::DIRECTORY, Mode::empty())?;
            if let Some(dir) = removed {
                expected = identity(&fs::fstat(&opened)?);
                if *dir.recreated.get_or_insert(expected) != expected {
                    return Err(Errno::AGAIN);
                }
            }
            parent = Some(opened);
        }
        let fd = parent.as_ref().map_or(root, AsFd::as_fd);
        if identity(&fs::fstat(fd)?) != expected {
            return Err(Errno::AGAIN);
        }
        self.restore(name, fd, leaf)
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

    pub(super) fn release(self, published: bool) -> Result<()> {
        let mut error = None;
        for (name, slot) in &self.slots {
            let result = match self.stat(slot) {
                Err(Errno::NOENT) => continue,
                Ok(stat)
                    if (slot.opened.get().is_some() || (published && slot.deletion))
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
