//! Retain clean merge inputs and local edits during path checkout.
use super::{Change, Plan, order};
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

pub(super) type Identity = (u64, u64);

#[allow(clippy::unnecessary_cast)]
pub(super) fn identity(stat: &fs::Stat) -> Identity {
    (stat.st_dev as u64, stat.st_ino as u64)
}

// The index representation truncates inode numbers and large file sizes.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Input {
    pub(super) metadata: FileStat,
    pub(super) identity: Identity,
    size: u64,
}

impl From<fs::Stat> for Input {
    fn from(stat: fs::Stat) -> Self {
        Self { identity: identity(&stat), size: stat.st_size as u64, metadata: FileStat::from(stat) }
    }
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
    proof: usize,
    deletion: bool,
    blob: bool,
    parent: OnceLock<Identity>,
    moved: OnceLock<Input>,
    opened: OnceLock<()>,
    restored: OnceLock<rustix::io::Result<()>>,
}

pub(super) struct Preimages {
    pub(super) local: bool,
    staging: Option<(File, PathBuf)>,
    slots: BTreeMap<Vec<u8>, Slot>,
    pruned: Mutex<BTreeMap<Vec<u8>, Pruned>>,
    // Only directories created in place of a retired blocker, never pre-existing parents.
    pub(super) created: Mutex<BTreeMap<Vec<u8>, (Identity, Identity)>>,
    // Earlier outputs removed by a folded collision: absent leaf or replacement directory.
    superseded: OnceLock<Mutex<BTreeMap<Vec<u8>, Option<Identity>>>>,
    // A rename or unlink changes the stat of every other name for the same input.
    links: Mutex<BTreeMap<Identity, Input>>,
}

impl Preimages {
    pub(super) fn new<H: HashKind>(
        staging: Option<(File, PathBuf)>,
        plan: &Plan<'_, H>,
        proven: impl IntoIterator<Item = bool>,
        blobs: &[bool],
        local: bool,
    ) -> Self {
        let mut slots = BTreeMap::new();
        // Preserve existing output slot numbers when the merge also deletes paths.
        let mut outputs = 0usize..;
        let mut deletions = plan.files.len()..;
        for (proof, ((path, change), keep)) in plan.edits.iter().zip(proven).enumerate() {
            let (index, deletion) = match change {
                Change::Replace(Some(item)) => {
                    let index = outputs.next();
                    if !(matches!(item.mode, 0o100644 | 0o100755) || local && item.mode == 0o120000) {
                        continue;
                    }
                    (index, false)
                }
                Change::Replace(None) => (deletions.next(), true),
                _ => continue,
            };
            if keep && let Some(i) = index {
                slots
                    .insert(path.as_bytes().to_vec(), Slot { leaf: i.to_string(), proof, deletion, ..Slot::default() });
            }
        }
        if local && staging.is_some() && slots.len() != plan.removals.len() {
            // Files below a displaced directory and blockers above outputs are not index edits.
            let mut next = plan.files.len() + plan.edits.len();
            for path in &plan.removals {
                if !slots.contains_key(path.as_bytes()) {
                    slots.insert(
                        path.as_bytes().to_vec(),
                        Slot { leaf: next.to_string(), deletion: true, ..Slot::default() },
                    );
                    next += 1;
                }
            }
        }
        for (name, &blob) in plan.removals.iter().zip(blobs) {
            if blob {
                if let Some(slot) = slots.get_mut(name.as_bytes()) {
                    slot.blob = true;
                } else {
                    slots.insert(name.as_bytes().to_vec(), Slot { blob: true, ..Slot::default() });
                }
            }
        }
        Self {
            local,
            staging,
            slots,
            pruned: Mutex::default(),
            created: Mutex::default(),
            superseded: OnceLock::new(),
            links: Mutex::default(),
        }
    }

    fn directory(&self) -> rustix::io::Result<&File> {
        self.staging.as_ref().map(|(dir, _)| dir).ok_or(Errno::INVAL)
    }

    fn stat(&self, slot: &Slot) -> rustix::io::Result<Input> {
        fs::statat(self.directory()?, slot.leaf.as_str(), AtFlags::SYMLINK_NOFOLLOW).map(Input::from)
    }

    pub(super) fn has_pruned(&self) -> bool {
        !self.pruned.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
    }

    pub(super) fn removed_directory(&self, name: &[u8]) -> bool {
        self.slots.get(name).is_some_and(|s| !s.blob && s.parent.get().is_some() && s.moved.get().is_none())
    }

    pub(super) fn saved(&self, name: &[u8]) -> bool {
        self.slots.get(name).is_some_and(|slot| slot.moved.get().is_some() || slot.blob && slot.parent.get().is_some())
    }

    pub(super) fn save(
        &self,
        name: &[u8],
        dir: BorrowedFd<'_>,
        leaf: &[u8],
        mut expected: Input,
        parent: &mut Option<Identity>,
    ) -> rustix::io::Result<bool> {
        let Some(slot) = self.slots.get(name) else {
            // Only a merge may deliberately omit unproven paths from its backup set.
            return if self.local { Err(Errno::INVAL) } else { Ok(false) };
        };
        // Siblings share the pinned descriptor, whose device and inode cannot change.
        let parent = match *parent {
            Some(id) => id,
            None => *parent.insert(identity(&fs::fstat(dir)?)),
        };
        if slot.blob {
            if Input::from(fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?) != expected {
                return Err(Errno::AGAIN);
            }
            fs::unlinkat(dir, leaf, AtFlags::empty())?;
            slot.parent.set(parent).map_err(|_| Errno::EXIST)?;
            return Ok(true);
        }
        let staging = self.directory()?;
        match fs::renameat_with(dir, leaf, staging, slot.leaf.as_str(), RenameFlags::NOREPLACE) {
            Ok(()) => (),
            // A linked worktree may be on another mount. Keep the blob-based recovery there.
            Err(e)
                if !self.local
                    && [Errno::XDEV, Errno::NOSYS, Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) =>
            {
                // The failed move may have raced a replacement. Recheck before fallback unlink.
                if Input::from(fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?) != expected {
                    return Err(Errno::AGAIN);
                }
                return Ok(false);
            }
            Err(e) => return Err(e),
        }
        let held = self.stat(slot)?;
        // A rename changes ctime. Do not accept a peer substitution between stat and rename.
        expected.metadata.stat.ctime = held.metadata.stat.ctime;
        if held != expected {
            fs::renameat_with(staging, slot.leaf.as_str(), dir, leaf, RenameFlags::NOREPLACE)?;
            return Err(Errno::AGAIN);
        }
        slot.parent.set(parent).map_err(|_| Errno::EXIST)?;
        slot.moved.set(held).map_err(|_| Errno::EXIST)?;
        if held.metadata.nlink > 1 {
            self.links.lock().map_err(|_| Errno::AGAIN)?.insert(held.identity, held);
        }
        Ok(true)
    }

    pub(super) fn opened(&self, name: &[u8]) {
        if let Some(slot) = self.slots.get(name) {
            slot.opened.get_or_init(|| ());
        }
    }

    pub(super) fn supersede(&self, name: &[u8], directory: Option<Identity>) {
        self.superseded
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(name.to_vec(), directory);
    }

    pub(super) fn replacement(&self, name: &[u8]) -> Option<Option<Identity>> {
        self.superseded.get()?.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(name).copied()
    }

    pub(super) fn unopened(&self) -> impl Iterator<Item = &[u8]> {
        self.slots
            .iter()
            .filter(|(name, s)| {
                !s.blob
                    && s.parent.get().is_some()
                    && (s.opened.get().is_none()
                        || self.replacement(name).is_some_and(|dir| dir.is_some())
                        || s.moved.get().is_none() && s.restored.get().is_some())
            })
            .map(|(name, _)| name.as_slice())
    }

    pub(super) fn pruned(&self, name: &[u8], parent: Identity, stat: &fs::Stat) {
        let mut dirs = self.pruned.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.local
            && let Some(slot) = self.slots.get(name)
        {
            // An explicit directory may have no children to trigger its reconstruction.
            slot.parent.get_or_init(|| parent);
        }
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

    pub(super) fn retired_blob(&self, name: &[u8]) -> Option<bool> {
        let slot = self.slots.get(name)?;
        (slot.blob && slot.parent.get().is_some())
            .then(|| slot.opened.get().is_none() || slot.restored.get() == Some(&Ok(())))
    }

    // Rebuild only the empty parents this checkout actually removed. A new
    // directory at a pruned name belongs to a peer, even if it is empty.
    pub(super) fn restore_missing(
        &self,
        root: BorrowedFd<'_>,
        name: &[u8],
        restore: impl FnOnce(BorrowedFd<'_>, &[u8]) -> rustix::io::Result<()>,
    ) -> rustix::io::Result<()> {
        let slot = self.slots.get(name).ok_or(Errno::INVAL)?;
        let mut expected = *slot.parent.get().ok_or(Errno::INVAL)?;
        let mut dirs = self.pruned.lock().map_err(|_| Errno::AGAIN)?;
        // Verify the original parent chain before creating even its first component.
        let mut chain = Vec::new();
        let directory = !slot.blob && slot.moved.get().is_none();
        if directory {
            chain.push(name);
        }
        let mut prefix = name;
        while let Some(i) = prefix.iter().rposition(|&c| c == b'/') {
            prefix = prefix.get(..i).ok_or(Errno::INVAL)?;
            let Some(dir) = dirs.get(prefix) else { break };
            if self.slots.get(prefix).is_some_and(|s| s.opened.get().is_some() && s.restored.get().is_none())
                || dir.original != expected
            {
                return Err(Errno::AGAIN);
            }
            expected = dir.parent;
            chain.push(prefix);
        }
        let mut parent: Option<OwnedFd> = None;
        let mut parts = name.split(|&c| c == b'/');
        let leaf = if directory { None } else { parts.next_back() };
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
        if let Some(leaf) = leaf {
            restore(fd, leaf)?;
        }
        Ok(())
    }

    pub(super) fn matches_link(&self, current: Input) -> rustix::io::Result<bool> {
        Ok(self.links.lock().map_err(|_| Errno::AGAIN)?.get(&current.identity) == Some(&current))
    }

    fn checked_input(&self, slot: &Slot) -> rustix::io::Result<Option<Input>> {
        let Some(&held) = slot.moved.get() else { return Ok(None) };
        let current = if held.metadata.nlink > 1 {
            let links = self.links.lock().map_err(|_| Errno::AGAIN)?;
            let current = self.stat(slot)?;
            if links.get(&held.identity) != Some(&current) {
                return Err(Errno::AGAIN);
            }
            current
        } else {
            if self.stat(slot)? != held {
                return Err(Errno::AGAIN);
            }
            held
        };
        Ok(Some(current))
    }

    pub(super) fn check(&self, name: &[u8]) -> rustix::io::Result<()> {
        if let Some(slot) = self.slots.get(name) {
            self.checked_input(slot)?;
        }
        Ok(())
    }

    pub(super) fn verify(&self) -> Result<()> {
        for (name, slot) in &self.slots {
            self.checked_input(slot)
                .map_err(|e| Error::io("verify saved checkout input", crate::scan::path(name), e.into()))?;
        }
        Ok(())
    }

    pub(super) fn attribute_file(&self, name: &[u8]) -> rustix::io::Result<Option<File>> {
        let Some(slot) = self.slots.get(name) else { return Ok(None) };
        let Some(current) = self.checked_input(slot)? else { return Ok(None) };
        // Missing and symbolic rule files use the original index, never the new output.
        if current.metadata.mode & 0o170000 != 0o100000 {
            return Ok(None);
        }
        self.pin(slot, current).map(|fd| Some(File::from(fd)))
    }

    fn pin(&self, slot: &Slot, expected: Input) -> rustix::io::Result<OwnedFd> {
        let options = if expected.metadata.mode & 0o170000 == 0o120000 {
            // Pin the link itself. Darwin rejects O_SYMLINK combined with O_NOFOLLOW.
            #[cfg(target_os = "macos")]
            let link = OFlags::SYMLINK | OFlags::NONBLOCK;
            #[cfg(target_os = "linux")]
            let link = OFlags::PATH | OFlags::NOFOLLOW;
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let link = OFlags::NOFOLLOW | OFlags::NONBLOCK;
            link | OFlags::CLOEXEC
        } else if expected.metadata.mode & 0o170000 == 0o100000 {
            flags() | OFlags::NONBLOCK
        } else {
            // Never open a device or FIFO for reading during sparse recovery.
            #[cfg(target_os = "linux")]
            {
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC
            }
            #[cfg(not(target_os = "linux"))]
            return Err(Errno::NOTSUP);
        };
        let pin = fs::openat(self.directory()?, slot.leaf.as_str(), options, Mode::empty())?;
        if Input::from(fs::fstat(&pin)?) != expected || self.stat(slot)? != expected {
            return Err(Errno::AGAIN);
        }
        Ok(pin)
    }

    // Failure callbacks can restore siblings concurrently. Serialize only linked
    // inputs and pin one inode across the change, not one descriptor per slot.
    fn change_link(
        &self,
        slot: &Slot,
        held: Input,
        remove: bool,
        change: impl FnOnce(Input) -> rustix::io::Result<()>,
    ) -> rustix::io::Result<()> {
        if held.metadata.nlink == 1 {
            let checked = if self.stat(slot)? == held { Ok(()) } else { Err(Errno::AGAIN) };
            return order::after(checked, || change(held));
        }
        let mut links = self.links.lock().map_err(|_| Errno::AGAIN)?;
        let prior = links.get_mut(&held.identity).ok_or(Errno::AGAIN)?;
        let pin = self.pin(slot, *prior)?;
        change(*prior)?;
        let current = Input::from(fs::fstat(&pin)?);
        let mut expected = *prior;
        expected.metadata.nlink -= u64::from(remove);
        expected.metadata.stat.ctime = current.metadata.stat.ctime;
        if current != expected {
            return Err(Errno::AGAIN);
        }
        *prior = current;
        Ok(())
    }

    // Report recovery errors at release, independently of whether the new
    // output was discarded. Never tell the user an unlinked file is still there.
    pub(super) fn restore(&self, name: &[u8], dir: BorrowedFd<'_>, leaf: &[u8]) {
        let Some(slot) = self.slots.get(name) else { return };
        let Some(&held) = slot.moved.get() else {
            // The replacement of a removed directory was verifiably discarded.
            // Only now may restore_missing rebuild it and its descendants.
            slot.restored.get_or_init(|| Ok(()));
            return;
        };
        slot.restored.get_or_init(|| {
            self.change_link(slot, held, false, |current| {
                match fs::renameat_with(self.directory()?, slot.leaf.as_str(), dir, leaf, RenameFlags::NOREPLACE) {
                    // Only compensate a known failed rename. An I/O error can have an ambiguous outcome.
                    Err(Errno::NOSPC) => self.relink(slot, current, dir, leaf),
                    result => result,
                }
            })
        });
    }

    // A directory entry can still fit when a cross-directory rename needs
    // more space. Never overwrite the destination or copy partially written data.
    fn relink(&self, slot: &Slot, mut held: Input, dir: BorrowedFd<'_>, leaf: &[u8]) -> rustix::io::Result<()> {
        let source = slot.leaf.as_str();
        let pin = self.pin(slot, held)?;
        let staging = self.directory()?;
        fs::linkat(staging, source, dir, leaf, AtFlags::empty())?;
        // Only ctime and the additional link may change. Keep both names on
        // disagreement, including an edit through a descriptor opened earlier.
        let linked = Input::from(fs::fstat(&pin)?);
        held.metadata.nlink += 1;
        held.metadata.stat.ctime = linked.metadata.stat.ctime;
        if linked != held
            || Input::from(fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?) != held
            || self.stat(slot)? != held
        {
            return Err(Errno::AGAIN);
        }
        fs::unlinkat(staging, source, AtFlags::empty())
    }

    pub(super) fn release(self, published: bool, mut backed: impl FnMut(usize) -> bool) -> Result<()> {
        let Some((dir, location)) = &self.staging else { return Ok(()) };
        let mut error = None;
        for (name, slot) in &self.slots {
            if slot.blob {
                continue;
            }
            let restored = slot.restored.get();
            let blocked = !self.local && matches!(restored, Some(Err(Errno::EXIST | Errno::AGAIN)));
            let result = match (restored, self.stat(slot)) {
                (Some(Err(e)), _) if self.local => Err(*e),
                (_, Err(Errno::NOENT)) => continue,
                (_, Ok(_))
                    if (blocked
                        || restored.is_none()
                            && order::release(self.local, published, slot.opened.get().is_some(), slot.deletion))
                        && let Some(&held) = slot.moved.get() =>
                {
                    retry_cleanup(|| {
                        self.change_link(slot, held, true, |current| {
                            // The editor may have changed the saved inode during the object read.
                            if blocked && (!backed(slot.proof) || self.stat(slot)? != current) {
                                return Err(Errno::AGAIN);
                            }
                            fs::unlinkat(dir, slot.leaf.as_str(), AtFlags::empty())
                        })
                    })
                }
                (Some(Err(e)), Ok(_)) => Err(*e),
                (_, Ok(_)) => Err(Errno::AGAIN),
                (_, Err(e)) => Err(e),
            };
            if let Err(e) = result {
                let file = location.join(&slot.leaf);
                let kind = if self.local { "checkout" } else { "merge" };
                let action = match (self.local, matches!(slot.restored.get(), Some(Err(_)))) {
                    (true, true) => "restore saved checkout input",
                    (true, false) => "release saved checkout input",
                    (false, true) => "restore saved merge input",
                    (false, false) => "release saved merge input",
                };
                eprintln!(
                    "error: inspect saved {kind} input for '{}' at '{}': {e}",
                    String::from_utf8_lossy(name),
                    file.display()
                );
                error = Some(Error::io(action, file, e.into()));
            }
        }
        let remove = || -> rustix::io::Result<()> {
            let pin = fs::fstat(dir)?;
            let current = fs::statat(fs::CWD, location, AtFlags::SYMLINK_NOFOLLOW)?;
            if (pin.st_dev, pin.st_ino) != (current.st_dev, current.st_ino) {
                return Err(Errno::AGAIN);
            }
            fs::unlinkat(fs::CWD, location, AtFlags::REMOVEDIR)
        };
        let action = if self.local { "remove checkout staging directory" } else { "remove merge staging directory" };
        let removed = retry_cleanup(remove);
        error.map_or_else(|| removed.map_err(|e| Error::io(action, location, e.into())), Err)
    }
}

fn retry_cleanup(mut checked: impl FnMut() -> rustix::io::Result<()>) -> rustix::io::Result<()> {
    match checked() {
        // Retry the identity check as well as the removal. A peer might occupy
        // the name if a failing syscall already removed its predecessor.
        Err(Errno::IO | Errno::NOSPC | Errno::DQUOT | Errno::ACCESS | Errno::INTR) => checked(),
        result => result,
    }
}

#[cfg(test)]
#[test]
fn retry_cleanup_rechecks_ownership() {
    let mut checks = 0;
    assert_eq!(
        retry_cleanup(|| {
            checks += 1;
            if checks == 1 { Err(Errno::DQUOT) } else { Err(Errno::AGAIN) }
        }),
        Err(Errno::AGAIN)
    );
    assert_eq!(checks, 2);
}

#[cfg(test)]
#[test]
fn release_cleans_verified_merge_inputs_but_preserves_a_peer_edit()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let stage = std::env::temp_dir().join(format!("fori-saved-merge-{}", std::process::id()));
    for (present, changed, restore_error, backed) in [
        (false, false, Errno::EXIST, false),
        (true, false, Errno::EXIST, true),
        (true, false, Errno::EXIST, false),
        (true, true, Errno::EXIST, true),
        (true, false, Errno::IO, true),
    ] {
        std::fs::create_dir(&stage)?;
        let super::Decision::Ready(plan) = super::plan::<fori_core::Sha1>([], super::Mode::Discard)? else {
            return Err("empty plan refused".into());
        };
        let mut saved = Preimages::new(Some((File::open(&stage)?, stage.clone())), &plan, [], &[], false);
        let slot = Slot { leaf: "0".into(), ..Slot::default() };
        assert!(slot.restored.set(Err(restore_error)).is_ok());
        let file = stage.join(&slot.leaf);
        if present {
            std::fs::write(&file, b"clean")?;
            assert!(slot.moved.set(saved.stat(&slot)?).is_ok());
        }
        saved.slots.insert(b"path".to_vec(), slot);
        if changed {
            std::fs::write(&file, b"different bytes")?;
        }
        let mut reads = 0;
        let released = saved.release(false, |proof| {
            assert_eq!(proof, 0);
            reads += 1;
            backed
        });
        assert_eq!(reads, usize::from(present && !changed && restore_error == Errno::EXIST));
        if present && (!backed || changed || restore_error == Errno::IO) {
            let error = released.expect_err("disputed input is retained");
            assert!(error.to_string().contains(stage.to_str().ok_or("test path")?));
            assert_eq!(std::fs::read(&file)?, if changed { b"different bytes".as_slice() } else { b"clean" });
            std::fs::remove_dir_all(&stage)?;
        } else {
            released?;
            assert!(!stage.exists());
        }
    }
    Ok(())
}

// The caller looked at the file a moment ago. A peer that replaced it since
// keeps it, whether it was about to be moved away or removed.
#[cfg(test)]
#[test]
fn a_file_replaced_since_it_was_looked_at_stays() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::os::fd::AsFd;
    let temp = std::env::temp_dir().join(format!("fori-preimage-{}", std::process::id()));
    for blob in [false, true] {
        std::fs::create_dir_all(temp.join("tree"))?;
        std::fs::create_dir_all(temp.join("staging"))?;
        std::fs::write(temp.join("tree/file"), b"planned")?;
        let dir = File::open(temp.join("tree"))?;
        let expected = Input::from(fs::statat(&dir, "file", AtFlags::SYMLINK_NOFOLLOW)?);
        std::fs::write(temp.join("peer"), b"peer")?;
        std::fs::rename(temp.join("peer"), temp.join("tree/file"))?;
        let name = fori_core::RepoPath::new(b"file")?;
        let plan = Plan::<fori_core::Sha1> {
            removals: vec![name],
            expected: vec![None],
            prune_only: Vec::new(),
            directories: Vec::new(),
            files: Vec::new(),
            edits: Vec::new(),
        };
        let staging = (!blob).then(|| File::open(temp.join("staging"))).transpose()?;
        let staging = staging.map(|dir| (dir, temp.join("staging")));
        let saved = Preimages::new(staging, &plan, [], if blob { &[true] } else { &[] }, true);
        assert!(saved.save(b"file", dir.as_fd(), b"file", expected, &mut None).is_err(), "{blob}");
        assert_eq!(std::fs::read(temp.join("tree/file"))?, b"peer");
        std::fs::remove_dir_all(&temp)?;
    }
    Ok(())
}
