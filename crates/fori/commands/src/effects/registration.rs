//! Registration ownership is checked again after hooks and before unlink or move.
pub(crate) mod ownership;
use crate::prune_packed::Stamp;
use crate::worktree::{Registration, read};
use fori_core::{Error, FileMode, Lock, Result, TempFile};
use std::{
    ffi::OsStr,
    fs,
    io::{ErrorKind, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
// Pin the identities of the new registration and gitfile across hooks and
// filters. Never remove a replacement, or recursively erase a checkout root
// that may now contain somebody else's files.
pub(crate) struct Pending {
    dir: PathBuf,
    registration: fs::File,
    lock: Option<fs::File>,
    link: Option<(PathBuf, fs::File)>,
    root: Option<(PathBuf, fs::File, bool)>,
    fixed: Vec<(PathBuf, fs::Metadata, Vec<u8>)>,
    active: bool,
}

pub(crate) fn pin(path: &Path) -> Result<fs::File> {
    fs::File::open(path).map_err(|e| Error::io("open worktree metadata", path, e))
}

pub(crate) fn unchanged(path: &Path, file: &fs::File) -> bool {
    ownership::same(&path.symlink_metadata(), &file.metadata(), |meta| (meta.dev(), meta.ino()))
}

impl Pending {
    fn owned(&self) -> bool {
        ownership::pending(
            unchanged(&self.dir, &self.registration),
            || self.root.as_ref().is_none_or(|(path, file, _)| unchanged(path, file)),
            || self.lock.as_ref().is_none_or(|file| unchanged(&self.dir.join("locked"), file)),
            || self.link.as_ref().is_none_or(|(path, file)| unchanged(path, file)),
        ) && self.fixed.iter().all(|(path, meta, bytes)| fori_core::verify_file(path, meta, bytes).is_ok())
    }

    // A peer may edit a marker or pointer in place without replacing the pinned inode.
    fn put_fixed(&mut self, path: PathBuf, bytes: Vec<u8>) -> Result<()> {
        put(&path, &bytes)?;
        let meta = path.symlink_metadata().map_err(|e| Error::io("inspect worktree metadata", &path, e))?;
        self.fixed.push((path, meta, bytes));
        Ok(())
    }

    fn vacant(&self) -> Result<()> {
        let (root, _, _) = self.root.as_ref().ok_or_else(|| Error::invalid("missing worktree root"))?;
        let inspect = |e| Error::io("inspect worktree", root, e);
        for entry in fs::read_dir(root).map_err(inspect)? {
            if entry.map_err(inspect)?.file_name() != ".git" {
                return Err(Error::invalid("worktree destination no longer empty"));
            }
        }
        Ok(())
    }

    pub(crate) fn check_checkout(&mut self, initial: bool, check_head: impl FnOnce() -> Result<()>) -> Result<()> {
        let check = || {
            if !self.owned() {
                return Err(Error::invalid("worktree registration changed"));
            }
            self.vacant()?;
            if Stamp::get(&self.dir.join("index.lock"))?.is_some()
                || initial && Stamp::get(&self.dir.join("index"))?.is_some()
            {
                return Err(Error::invalid("worktree index already in use"));
            }
            check_head()
        };
        check().map_err(|e| {
            self.active = false;
            Error::invalid(format!("{e}; incomplete worktree registration retained at {}", self.dir.display()))
        })
    }

    pub(crate) fn finish(mut self, locked: bool) -> Result<()> {
        self.active = false;
        if !self.owned() {
            return Err(Error::invalid("worktree registration changed"));
        }
        if !locked {
            use rustix::io::Errno;
            let lock = self.dir.join("locked");
            let removed = fs::remove_file(&lock);
            let removed = if removed.as_ref().is_err_and(|e| {
                e.raw_os_error().is_some_and(|n| {
                    matches!(
                        Errno::from_raw_os_error(n),
                        Errno::IO | Errno::NOSPC | Errno::DQUOT | Errno::ACCESS | Errno::INTR
                    )
                })
            }) && {
                crate::prune::at("unlock-retry");
                self.owned()
            } {
                fs::remove_file(&lock)
            } else {
                removed
            };
            removed.map_err(|e| Error::io("unlock worktree", lock, e))?;
        }
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.active || !self.owned() {
            return;
        }
        if let Some((path, _)) = &self.link
            && (self.vacant().is_err()
                || !matches!(Stamp::get(&self.dir.join("index.lock")), Ok(None))
                || fs::remove_file(path).is_err())
        {
            return;
        }
        if let Some((root, _, true)) = &self.root {
            let _ = fs::remove_dir(root);
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn put(file: &Path, bytes: &[u8]) -> Result<()> {
    let parent = file.parent().ok_or_else(|| Error::invalid("invalid worktree metadata path"))?;
    let mut tmp = TempFile::new(parent, FileMode::Normal)?;
    tmp.write_all(bytes).map_err(|e| Error::io("write worktree metadata", file, e))?;
    tmp.rename_new(file)
}
fn mkdir(dir: &Path) -> Result<()> {
    fs::create_dir(dir).map_err(|e| Error::io("create worktree directory", dir, e))
}

fn registrations(common: &Path) -> Result<PathBuf> {
    let parent = common.join("worktrees");
    match fs::create_dir(&parent) {
        Ok(()) => (),
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists && parent.symlink_metadata().is_ok_and(|m| m.is_dir()) => {
        }
        Err(e) => return Err(Error::io("create worktrees", parent, e)),
    }
    Ok(parent)
}

fn allocate(common: &Path, basename: &OsStr) -> Result<PathBuf> {
    let parent = registrations(common)?;
    for serial in 0..10000 {
        let mut name = basename.to_owned();
        if serial != 0 {
            name.push(serial.to_string());
        }
        let dir = parent.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Error::io("create worktree registration", dir, e)),
        }
    }
    Err(Error::invalid("too many worktrees of this name"))
}

impl Pending {
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn begin(common: &Path, basename: &OsStr, reason: &[u8]) -> Result<Self> {
        let dir = allocate(common, basename)?;
        let registration = pin(&dir)?;
        let mut pending =
            Self { dir, registration, lock: None, link: None, root: None, fixed: Vec::new(), active: true };
        let lock = pending.dir.join("locked");
        let mut bytes = reason.to_vec();
        if needs_lf(reason) {
            bytes.push(b'\n');
        }
        pending.put_fixed(lock.clone(), bytes)?;
        pending.lock = Some(pin(&lock)?);
        Ok(pending)
    }
    pub(crate) fn prepare(&mut self, parent: &Path, path: &Path, existing: Option<fs::Metadata>) -> Result<PathBuf> {
        if let Some(saved) = &existing {
            let current = path.symlink_metadata().map_err(|e| Error::io("inspect worktree", path, e))?;
            if (saved.dev(), saved.ino()) != (current.dev(), current.ino())
                || fs::read_dir(path).map_err(|e| Error::io("inspect worktree", path, e))?.next().is_some()
            {
                return Err(Error::invalid("worktree directory changed"));
            }
        } else {
            fs::create_dir_all(parent).map_err(|e| Error::io("create worktree parent", parent, e))?;
            mkdir(path)?;
        }
        let root = path.canonicalize().map_err(|e| Error::io("resolve worktree", path, e))?;
        self.root = Some((root.clone(), pin(&root)?, existing.is_none()));
        mkdir(&self.dir.join("refs"))?;
        self.put_fixed(self.dir.join("commondir"), b"../..\n".to_vec())?;
        Ok(root)
    }
    // Finish the index and HEAD writes before any checked-out name becomes visible.
    pub(crate) fn publish_checkout(&mut self, mut staged: super::claim::Claimed) -> Result<()> {
        let (root, handle, created) = self.root.as_ref().ok_or_else(|| Error::invalid("missing worktree root"))?;
        let inspect = |e| Error::io("inspect worktree", root, e);
        if !self.owned() || linked_dir(root)? != self.dir {
            return Err(Error::invalid("worktree changed during checkout"));
        }
        self.vacant()?;
        let source = staged.directory_handle()?;
        if *created {
            // Publish the whole tree so renames don't invalidate the index's file ctimes.
            let dot = Path::new(".git");
            let new_root = source.try_clone().map_err(inspect)?;
            let destination = root.clone();
            let (gitfile, link) = self.link.as_ref().ok_or_else(|| Error::invalid("missing worktree link"))?;
            let (_, meta, bytes) = self
                .fixed
                .iter()
                .find(|(name, _, _)| name == gitfile)
                .ok_or_else(|| Error::invalid("missing worktree link receipt"))?;
            let staged_link = staged.path().join(dot);
            super::claim::move_new_at(handle, dot, source, dot).map_err(|e| inspect(e.into()))?;
            crate::prune::at("publish");
            let publish = (|| {
                fori_core::verify_file(&staged_link, meta, bytes)?;
                if !unchanged(root, handle) || !unchanged(&staged_link, link) {
                    return Err(Error::invalid("worktree changed during publication"));
                }
                fs::remove_dir(root).map_err(inspect)?;
                staged.move_to(root)
            })();
            if let Err(error) = publish {
                let restore = (|| {
                    let source = staged.directory_handle()?;
                    fori_core::verify_file(&staged_link, meta, bytes)?;
                    let replacement;
                    let handle = if unchanged(&destination, handle) {
                        handle
                    } else {
                        // Claim and publish an empty directory exclusively, not
                        // a path that a peer might have created in the gap.
                        let parent = destination.parent().ok_or_else(|| Error::invalid("missing worktree parent"))?;
                        let empty = super::claim::Claimed::create(parent)?;
                        replacement = empty.directory_handle()?.try_clone().map_err(inspect)?;
                        empty.publish(&destination)?;
                        &replacement
                    };
                    if !unchanged(&destination, handle) || !unchanged(&staged_link, link) {
                        return Err(Error::invalid("worktree changed during rollback"));
                    }
                    super::claim::move_new_at(source, dot, handle, dot).map_err(|e| inspect(e.into()))?;
                    handle.try_clone().map_err(inspect)
                })();
                match restore {
                    Ok(root) => self.root = Some((destination, root, true)),
                    Err(cleanup) => {
                        self.active = false;
                        let location = staged.path().to_owned();
                        staged.retain();
                        return Err(Error::invalid(format!(
                            "{error}; {cleanup}; worktree staging retained at {}",
                            location.display()
                        )));
                    }
                }
                return Err(error);
            }
            staged.retain();
            self.active = false;
            self.root = Some((destination, new_root, true));
            return Ok(());
        }
        // Preserve a pre-existing empty directory's identity, ownership and permissions.
        for entry in fs::read_dir(staged.path()).map_err(inspect)? {
            let name = entry.map_err(inspect)?.file_name();
            super::claim::move_new_at(source, name.as_ref(), handle, name.as_ref())
                .map_err(|e| Error::io("publish checkout", root.join(name), e.into()))?;
        }
        Ok(())
    }
    pub(crate) fn connect(&mut self, link: PathBuf, backlink: &[u8], target: &[u8]) -> Result<()> {
        self.put_fixed(self.dir.join("gitdir"), [backlink, b"\n"].concat())?;
        self.put_fixed(link.clone(), [b"gitdir: ".as_slice(), target, b"\n"].concat())?;
        let handle = pin(&link)?;
        self.link = Some((link, handle));
        Ok(())
    }
    pub(crate) fn alternate(&mut self, common: &Path, payload: &Path) -> Result<PathBuf> {
        let id = self.dir.file_name().ok_or_else(|| Error::invalid("missing worktree id"))?;
        let dir = registrations(common)?.join(id);
        // Never adopt or remove an existing private stack, even after a failed checkout.
        mkdir(&dir)?;
        mkdir(&dir.join("refs"))?;
        let location = payload.join("worktrees").join(id);
        self.put_fixed(
            self.dir.join("refs/heads"),
            [b"this worktree stores references in ", location.as_os_str().as_bytes(), b"\n"].concat(),
        )?;
        self.put_fixed(self.dir.join("HEAD"), b"ref: refs/heads/.invalid\n".to_vec())?;
        Ok(dir)
    }
    pub(crate) fn reftable(&mut self, dir: &Path) -> Result<()> {
        mkdir(&dir.join("reftable"))?;
        put(&dir.join("reftable/tables.list"), b"")?;
        self.put_fixed(dir.join("refs/heads"), b"this repository uses the reftable format\n".to_vec())?;
        self.put_fixed(dir.join("HEAD"), b"ref: refs/heads/.invalid\n".to_vec())?;
        Ok(())
    }
    pub(crate) fn sparse_patterns(&self, bytes: &[u8]) -> Result<()> {
        let info = self.dir.join("info");
        mkdir(&info)?;
        put(&info.join("sparse-checkout"), bytes)
    }
    pub(crate) fn config(&self, bytes: &[u8]) -> Result<()> {
        put(&self.dir.join("config.worktree"), bytes)
    }
}
pub(crate) fn canonical(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|e| Error::io("resolve worktree", path, e))
}
pub(crate) fn link_data(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => read(path),
        Ok(_) => Err(Error::invalid("expected a regular worktree link")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect worktree link", path, e)),
    }
}
pub(crate) fn linked_dir(root: &Path) -> Result<PathBuf> {
    let file = root.join(".git");
    if !file.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(Error::invalid("expected worktree gitfile"));
    }
    let data = read(&file)?.ok_or_else(|| Error::invalid("missing worktree gitfile"))?;
    let dir = data.strip_prefix(b"gitdir: ").ok_or_else(|| Error::invalid("invalid worktree gitfile"))?;
    canonical(&root.join(OsStr::from_bytes(dir)))
}

// A moved checkout can still use its gitfile. An index reservation alone does
// not protect a detached HEAD, private refs, reflogs or in-progress operations.
#[derive(PartialEq, Eq)]
enum Entry {
    Directory(u64, u64),
    File(Stamp),
}

#[derive(PartialEq, Eq)]
struct Inventory(std::collections::HashMap<PathBuf, Entry>);

impl Inventory {
    fn capture(root: &Path) -> Result<Self> {
        let mut entries = std::collections::HashMap::new();
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            let dir = root.join(&relative);
            let inspect = |e| Error::io("inspect worktree registration", &dir, e);
            let mut children = fs::read_dir(&dir).map_err(inspect)?.peekable();
            // Empty directories can be removed through their parent alone.
            if children.peek().is_some() {
                crate::worktree::writable(&dir)?;
            }
            for item in children {
                let item = item.map_err(inspect)?;
                let name = relative.join(item.file_name());
                if name == Path::new("modules") {
                    return Err(Error::invalid("worktree registration contains submodules"));
                }
                let meta = item.metadata().map_err(inspect)?;
                let entry = if meta.is_dir() {
                    pending.push(name.clone());
                    // Taking a reftable lock changes the containing directory's times.
                    Entry::Directory(meta.dev(), meta.ino())
                } else if meta.is_file() {
                    Entry::File(Stamp::from_metadata(&meta))
                } else {
                    return Err(Error::invalid("unexpected worktree registration entry"));
                };
                entries.insert(name, entry);
            }
        }
        Ok(Self(entries))
    }

    fn check_file(&self, root: &Path, file: &Path) -> Result<()> {
        let name = file.strip_prefix(root).map_err(|_| Error::invalid("unexpected worktree file"))?;
        if self.0.get(name) != Stamp::get(file)?.map(Entry::File).as_ref() {
            return Err(Error::invalid("worktree registration changed during retirement"));
        }
        Ok(())
    }

    fn include(&mut self, root: &Path, lock: &Lock) -> Result<()> {
        let name = lock.path().strip_prefix(root).map_err(|_| Error::invalid("unexpected worktree lock"))?;
        let meta = lock.file().metadata().map_err(|e| Error::io("inspect", lock.path(), e))?;
        if self.0.insert(name.to_owned(), Entry::File(Stamp::from_metadata(&meta))).is_some() {
            return Err(Error::invalid("worktree registration is busy"));
        }
        Ok(())
    }
}

// The backlink is the stable end of a move, even for relative links.
pub(crate) struct OwnedRegistration<'a> {
    wt: &'a Registration,
    directory: fs::File,
    pointer: Lock,
    force: u8,
}

impl<'a> OwnedRegistration<'a> {
    pub(crate) fn take(wt: &'a Registration, directory: fs::File, force: u8) -> Result<Self> {
        if wt.is_main() || canonical(&wt.dir)? != wt.dir || !unchanged(&wt.dir, &directory) {
            return Err(Error::invalid("unsafe worktree registration"));
        }
        let pointer = Lock::take(&wt.dir.join("gitdir"), FileMode::Normal)?;
        let owned = Self { wt, directory, pointer, force };
        owned.check()?;
        Ok(owned)
    }

    fn check(&self) -> Result<()> {
        let dir = &self.wt.dir;
        if !unchanged(dir, &self.directory)
            || canonical(dir)? != *dir
            || !unchanged(self.pointer.path(), self.pointer.file())
        {
            return Err(Error::invalid("worktree registration changed"));
        }
        Self::check_links(self.wt, self.force)
    }

    fn check_links(wt: &Registration, force: u8) -> Result<()> {
        let dir = &wt.dir;
        let link = wt.root.join(".git");
        // A superproject backlink alone does not establish ownership of child repositories.
        if !dir.join("modules").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Err(Error::invalid("worktree registration contains submodules"));
        }
        if ownership::blocked(force, || Ok::<_, Error>(link_data(&dir.join("locked"))?.is_some()))?
            || link_data(&dir.join("commondir"))?.as_deref() != Some(b"../..")
            || link_data(&dir.join("gitdir"))?.is_none_or(|back| {
                back != link.as_os_str().as_bytes() && back != crate::rev_parse::relative(dir, &link)
            })
        {
            return Err(Error::invalid("worktree registration changed"));
        }
        Ok(())
    }

    fn link_absent(wt: &Registration) -> bool {
        wt.root
            .join(".git")
            .symlink_metadata()
            .is_err_and(|e| matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory))
    }

    fn disconnected(&self) -> Result<()> {
        // Prune revalidates the index separately; explicit removal has no age gate.
        if !crate::deletion::registration(Self::link_absent(self.wt), None) {
            return Err(Error::invalid("worktree link still present"));
        }
        self.check()
    }
}

pub(crate) struct Retirement<'a> {
    wt: &'a Registration,
    directory: fs::File,
    expected: Inventory,
    storage: fori_repo::RefStorage,
}

pub(crate) struct Reserved<'a> {
    source: OwnedRegistration<'a>,
    expected: Inventory,
    locks: [fori_core::ClosedLock; 2],
}

impl<'a> Retirement<'a> {
    pub(crate) fn plan(wt: &'a Registration, directory: fs::File, storage: fori_repo::RefStorage) -> Result<Self> {
        let dir = &wt.dir;
        if !unchanged(dir, &directory) || canonical(dir)? != *dir {
            return Err(Error::invalid("unsafe worktree registration"));
        }
        let expected = Inventory::capture(dir)?;
        if expected.0.keys().any(|path| path.as_os_str().as_bytes().ends_with(b".lock")) {
            return Err(Error::invalid("worktree registration is busy"));
        }
        if link_data(&dir.join("HEAD"))?.is_none_or(|head| head.is_empty()) {
            return Err(Error::invalid("missing worktree HEAD"));
        }
        if storage == fori_repo::RefStorage::Reftable {
            crate::worktree::writable(&dir.join("reftable"))?;
        }
        Ok(Self { wt, directory, expected, storage })
    }

    // Status may publish refreshed stat data and run post-index-change. Only
    // the index gets a new baseline; check cleanliness again under reservation.
    pub(crate) fn refreshed(&mut self) -> Result<()> {
        if let Some(index) = Stamp::get(&self.wt.dir.join("index"))? {
            self.expected.0.insert(PathBuf::from("index"), Entry::File(index));
        }
        Ok(())
    }

    pub(crate) fn prepare_prune(self, index: Option<Stamp>) -> Result<impl FnOnce() -> Result<()> + 'a> {
        let Self { wt, directory, expected, storage } = self;
        if expected.0.get(Path::new("index")) != index.map(Entry::File).as_ref() {
            return Err(Error::invalid("worktree index changed during prune"));
        }
        OwnedRegistration::check_links(wt, 0)?;
        // Keep the original inventory across the batch, not one open descriptor per checkout.
        let stamp = move |file: &fs::File| {
            file.metadata().map(|m| Stamp::from_metadata(&m)).map_err(|e| Error::io("inspect registration", &wt.dir, e))
        };
        let original = stamp(&directory)?;
        Ok(move || {
            let directory = pin(&wt.dir)?;
            if stamp(&directory)? != original {
                return Err(Error::invalid("worktree registration changed during prune"));
            }
            Self { wt, directory, expected, storage }.reserve(0)?.erase()
        })
    }

    pub(crate) fn reserve(self, force: u8) -> Result<Reserved<'a>> {
        let dir = &self.wt.dir;
        let source = OwnedRegistration::take(self.wt, self.directory, force)?;
        let mut expected = self.expected;
        expected.include(dir, &source.pointer)?;
        let mut reserve = |name: &str| {
            let lock = Lock::take(&dir.join(name), FileMode::Private)?;
            expected.include(dir, &lock)?;
            lock.close()
        };
        let index = reserve("index")?;
        let refs = match self.storage {
            fori_repo::RefStorage::Files => "HEAD",
            fori_repo::RefStorage::Reftable => {
                if canonical(&dir.join("reftable"))? != dir.join("reftable") {
                    return Err(Error::invalid("unsafe worktree reference storage"));
                }
                "reftable/tables.list"
            }
        };
        let locks = [index, reserve(refs)?];
        Ok(Reserved { source, expected, locks })
    }
}

impl Reserved<'_> {
    fn check(&self) -> Result<()> {
        if Inventory::capture(&self.source.wt.dir)? != self.expected {
            return Err(Error::invalid("worktree registration changed during removal"));
        }
        self.source.check()
    }

    pub(crate) fn erase(self) -> Result<()> {
        self.erase_if(|| Ok(()))
    }

    pub(crate) fn erase_if(self, check: impl Fn() -> Result<()>) -> Result<()> {
        self.source.disconnected()?;
        let wt = self.source.wt;
        let dir = &wt.dir;
        let invalid = || Error::invalid("invalid registration");
        let parent = dir.parent().ok_or_else(invalid)?;
        let name = dir.file_name().ok_or_else(invalid)?;
        let registrations =
            fori_core::open_parent_nofollow(parent).map_err(|e| Error::io("pin registrations", parent, e))?;
        // Never expose a half-deleted reftable stack to readers of worktrees/.
        let common = parent.parent().ok_or_else(invalid)?;
        let stage = super::claim::Claimed::create(common)?;
        let retired = stage.path().join("retired");
        self.check()?;
        self.source.disconnected()?;
        let guard = self.source.pointer.close()?;
        check()?;
        // Check the closed locks and expiry input again after the directory walk.
        for lock in self.locks.iter().chain([&guard]) {
            self.expected.check_file(dir, lock.path())?;
        }
        self.expected.check_file(dir, &dir.join("index"))?;
        if !unchanged(parent, &registrations) {
            return Err(Error::invalid("worktree registration parent changed"));
        }
        fs::rename(dir, &retired).map_err(|e| Error::io("retire worktree registration", dir, e))?;
        let changed = check().is_err();
        // Files-backed private refs have independent locks. A writer may
        // have completed between the last scan and the directory rename.
        let intact = unchanged(&retired, &self.source.directory)
            && Inventory::capture(&retired).is_ok_and(|actual| actual == self.expected)
            && unchanged(&retired, &self.source.directory)
            && unchanged(parent, &registrations)
            && dir.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        // A returned checkout can still point at the original name. Restore
        // only a whole reservation, never over a peer or after cleanup starts.
        let conflict = changed || !OwnedRegistration::link_absent(wt);
        let container = stage.directory_handle().ok();
        if intact
            && conflict
            && let Some(pin) = container
            && super::claim::move_new_at(pin, Path::new("retired"), &registrations, name.as_ref()).is_ok()
        {
            stage.release_container();
            // Drop the original guards normally now that their paths are back.
            return Err(Error::invalid("worktree changed during retirement; registration restored"));
        }
        guard.parent_removed();
        for lock in self.locks {
            lock.parent_removed();
        }
        if !intact || conflict || container.is_none() {
            stage.retain();
            return Err(Error::invalid(format!("worktree registration changed; retained {}", retired.display())));
        }
        // Retirement is already visible. Retry cleanup here, never re-register partial metadata.
        if let Err(error) = fs::remove_dir_all(&retired)
            && (!unchanged(&retired, &self.source.directory) || fs::remove_dir_all(&retired).is_err())
        {
            stage.retain();
            return Err(Error::invalid(format!(
                "worktree removed; inspect and remove retired metadata at '{}': {error}",
                retired.display()
            )));
        }
        fs::remove_dir(stage.path()).map_err(|e| Error::io("remove staging directory", stage.path(), e))?;
        stage.retain();
        if unchanged(parent, &registrations) {
            let _ = fs::remove_dir(parent);
        }
        Ok(())
    }
}

pub(crate) struct LinkedRoot {
    root: fs::File,
    gitfile: fs::File,
}

impl LinkedRoot {
    pub(crate) fn contents(&self, registration: &Retirement<'_>) -> Result<super::clean::Contents> {
        let dir = self.root.try_clone().map_err(|e| Error::io("pin worktree", &registration.wt.root, e))?.into();
        super::clean::Contents::linked(&dir, &registration.directory)
    }

    pub(crate) fn check(&self, wt: &Registration) -> Result<()> {
        if canonical(&wt.root)? != wt.root
            || !unchanged(&wt.root, &self.root)
            || !unchanged(&wt.root.join(".git"), &self.gitfile)
            || linked_dir(&wt.root)? != wt.dir
            || !wt.root.join(".git.lock").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(Error::invalid("worktree changed or locked"));
        }
        Ok(())
    }
}

struct MoveLinks<'a> {
    wt: &'a Registration,
    directory: fs::File,
    pins: LinkedRoot,
    force: u8,
    file: RepairLink,
    back: RepairLink,
    draft: RepairLink,
}

impl MoveLinks<'_> {
    fn check(&self, root: &Path) -> Result<()> {
        if !unchanged(root, &self.pins.root)
            || canonical(root)? != root
            || !unchanged(&self.wt.dir, &self.directory)
            || (root != self.wt.root
                && !OwnedRegistration::link_absent(self.wt)
                && linked_dir(&self.wt.root)? == self.wt.dir)
        {
            return Err(Error::invalid("worktree changed during move"));
        }
        OwnedRegistration::check_links(self.wt, self.force)?;
        self.back.check()?;
        self.draft.check()
    }

    fn original(&self, root: &Path) -> Result<()> {
        self.check(root)?;
        if !unchanged(&self.file.path, &self.pins.gitfile) {
            return Err(Error::invalid("worktree gitfile replaced during move"));
        }
        self.file.check()
    }
}

pub(crate) struct MoveSource<'a> {
    links: MoveLinks<'a>,
    pointer: fori_core::ClosedLock,
}

pub(crate) struct MovedRoot<'a> {
    source: MoveSource<'a>,
    target: PathBuf,
}

impl MovedRoot<'_> {
    pub(crate) fn publish(self, link: &[u8]) -> Result<()> {
        let MoveSource { links, pointer } = self.source;
        let root = &self.target;
        let unlocked = || {
            if !root.join(".git.lock").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                || linked_dir(root)? != links.wt.dir
            {
                return Err(Error::invalid("worktree changed or locked"));
            }
            Ok(())
        };
        links.original(root)?;
        let contents = [b"gitdir: ".as_slice(), link].concat();
        if links.file.data() == Some(&contents) {
            unlocked()?;
            // Roll back only while the original pair and reservation are still ours.
            return pointer.commit_or_rollback(|| {
                unlocked()?;
                links.original(root)?;
                super::claim::move_new(root, &links.wt.root).map_err(|e| Error::io("restore worktree", root, e.into()))
            });
        }
        let file = &links.file.path;
        let mut lock = Lock::take(file, FileMode::Normal)?;
        lock.protect_empty()?;
        let front = [contents.as_slice(), b"\n"].concat();
        let written = lock.write_all(&front);
        let (lock, meta) = super::seal_draft(lock, &front, "inspect move gitfile")?;
        written.map_err(|e| Error::io("move worktree link", file, e))?;
        let _published = fori_core::pin_verified_file(lock.path(), &meta, &front)?;
        links.original(root)?;
        lock.commit()?;
        // After rewriting a relative gitfile it cannot safely travel back.
        let finish = || {
            unlocked()?;
            links.check(root)?;
            fori_core::verify_file(file, &meta, &front)?;
            pointer.commit()
        };
        finish().map_err(|e| {
            Error::invalid(format!("gitfile published; check backlink {}: {e}", links.back.path.display()))
        })
    }
}
impl LinkedRoot {
    pub(crate) fn pin(wt: &Registration) -> Result<Self> {
        Ok(Self { root: pin(&wt.root)?, gitfile: pin(&wt.root.join(".git"))? })
    }
}
impl<'a> MoveSource<'a> {
    pub(crate) fn take(
        wt: &'a Registration,
        directory: fs::File,
        pins: LinkedRoot,
        force: u8,
        backlink: &[u8],
    ) -> Result<Self> {
        let file = RepairLink::read(&wt.root.join(".git"))?;
        let back = RepairLink::read(&wt.dir.join("gitdir"))?;
        let OwnedRegistration { mut pointer, directory, .. } = OwnedRegistration::take(wt, directory, force)?;
        pointer.protect_empty()?;
        let bytes = [backlink, b"\n"].concat();
        let written = pointer.write_all(&bytes);
        let (pointer, meta) = super::seal_draft(pointer, &bytes, "inspect move backlink")?;
        written.map_err(|e| Error::io("write worktree link", &wt.dir, e))?;
        let draft = RepairLink {
            path: pointer.path().to_owned(),
            parent: back.parent,
            original: Some((Stamp::from_metadata(&meta), bytes)),
        };
        let links = MoveLinks { wt, directory, pins, force, file, back, draft };
        Ok(Self { links, pointer })
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.links.pins.check(self.links.wt)?;
        self.links.original(&self.links.wt.root)
    }

    pub(crate) fn relocate(
        mut self,
        target: &Path,
        stale: Option<Reserved<'_>>,
        destination: impl Fn() -> Result<Option<fs::Metadata>>,
    ) -> Result<MovedRoot<'a>> {
        let wt = self.links.wt;
        let validate = || {
            self.check()?;
            destination()
        };
        if let Some(stale) = stale {
            stale.erase_if(|| validate().map(drop))?;
        }
        let moved = if validate()?.is_some() {
            fs::rename(&wt.root, target)
        } else {
            super::claim::move_new(&wt.root, target).map_err(Into::into)
        };
        moved.map_err(|e| Error::io("move worktree", target, e))?;
        self.links.file.path = target.join(".git");
        Ok(MovedRoot { source: self, target: target.to_owned() })
    }
}
impl Reserved<'_> {
    pub(crate) fn remove(
        self,
        pins: LinkedRoot,
        contents: super::clean::Contents,
        // False if the check can run a hook or a filter that edits the checkout.
        listing: bool,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let wt = self.source.wt;
        self.check()?;
        pins.check(wt)?;
        let dir = pins.root.try_clone().map_err(|e| Error::io("pin", &wt.root, e))?.into();
        check()?;
        // Refuse a changed inventory before deleting any approved siblings,
        // including ignored or forced files that the index cannot restore.
        contents.verify_linked(&dir, &self.source.directory, listing)?;
        self.check()?;
        pins.check(wt)?;
        // Keep the gitfile until every inventoried checkout entry is gone.
        let clear = || -> Result<()> {
            #[cfg(target_os = "macos")]
            {
                contents.clear_linked(&dir)?;
                // A new root entry was never on the approved list. Leave the
                // gitfile in place if the checkout is already known to remain.
                for entry in
                    rustix::fs::Dir::read_from(&dir).map_err(|e| Error::io("read worktree", &wt.root, e.into()))?
                {
                    let entry = entry.map_err(|e| Error::io("read worktree", &wt.root, e.into()))?;
                    if !matches!(entry.file_name().to_bytes(), b"." | b".." | b".git") {
                        return Err(Error::invalid("worktree contents changed during removal"));
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            contents.clear_submodule(&dir, &mut |_, _| Err(Error::invalid("unexpected nested repository")))?;
            self.check()?;
            pins.check(wt)?;
            rustix::fs::unlinkat(&dir, ".git", rustix::fs::AtFlags::empty())
                .map_err(|e| Error::io("remove gitfile", &wt.root, e.into()))
        };
        clear().map_err(|e| {
            Error::invalid(format!(
                "{e}; check remaining files before running 'git worktree remove --force' on '{}'",
                wt.root.display()
            ))
        })?;
        if !unchanged(&wt.root, &pins.root) {
            return Err(Error::invalid("worktree replaced during removal"));
        }
        fs::remove_dir(&wt.root).map_err(|e| {
            Error::invalid(format!(
                "could not remove '{}': {e}; inspect the directory, then run 'git worktree prune --expire now'",
                wt.root.display()
            ))
        })?;
        self.erase()
    }
}
// Parsing trims trailing whitespace, but publication must compare the exact
// image and generation originally inspected, including an absent target.
#[derive(PartialEq, Eq)]
pub(crate) struct RepairLink {
    path: PathBuf,
    parent: (u64, u64),
    original: Option<(Stamp, Vec<u8>)>,
}

impl RepairLink {
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let parent = path.parent().ok_or_else(|| Error::invalid("missing repair directory"))?;
        let dir = parent.symlink_metadata().map_err(|e| Error::io("inspect repair directory", parent, e))?;
        if !dir.is_dir() || canonical(parent)? != parent {
            return Err(Error::invalid("unsafe repair directory"));
        }
        let original = if let Some(stamp) = Stamp::get(path)? {
            let (bytes, meta) = crate::bounded::Budget::new((1 << 20) - 1).regular_file(path)?;
            if bytes.contains(&0) || Stamp::from_metadata(&meta) != stamp || !stamp.matches(path) {
                return Err(Error::invalid("invalid or changed worktree link"));
            }
            Some((stamp, bytes))
        } else {
            None
        };
        Ok(Self { path: path.to_owned(), parent: (dir.dev(), dir.ino()), original })
    }

    pub(crate) fn data(&self) -> Option<&[u8]> {
        self.original.as_ref().map(|(_, bytes)| bytes.trim_ascii_end())
    }

    pub(crate) fn preflight(&self) -> Result<()> {
        let parent = self.path.parent().ok_or_else(|| Error::invalid("missing repair directory"))?;
        crate::worktree::writable(parent)?;
        let lock = self.path.with_added_extension("lock");
        match lock.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("inspect repair lock", &lock, e)),
            Ok(_) => Err(fori_core::Reason::Locked(lock).into()),
        }
    }

    fn check(&self) -> Result<()> {
        if Self::read(&self.path)? != *self {
            return Err(Error::invalid("worktree link changed during repair"));
        }
        Ok(())
    }

    fn install(&self, lock: fori_core::ClosedLock) -> Result<()> {
        self.check()?;
        if self.original.is_none() { lock.commit_new() } else { lock.commit() }
    }
}

pub(crate) struct Repair {
    lock: Lock,
    registration: Lock,
    file: RepairLink,
    pointer: RepairLink,
}
impl Repair {
    pub(crate) fn take(file: RepairLink, pointer: RepairLink) -> Result<Self> {
        file.check()?;
        pointer.check()?;
        let lock = Lock::take(&file.path, FileMode::Normal)?;
        lock.protect_empty()?;
        let registration = Lock::take(&pointer.path, FileMode::Normal)?;
        registration.protect_empty()?;
        file.check()?;
        pointer.check()?;
        Ok(Self { lock, registration, file, pointer })
    }
    pub(crate) fn publish(self, backlink: Vec<u8>, target: Vec<u8>) -> Result<()> {
        let Self { mut lock, mut registration, file, pointer } = self;
        let front = [b"gitdir: ".as_slice(), &target, b"\n"].concat();
        let back = [backlink.as_slice(), b"\n"].concat();
        lock.protect_empty()?;
        let written = lock.file_mut().write_all(&front);
        let (lock, front_meta) = super::seal_draft(lock, &front, "inspect repair draft")?;
        written.map_err(|e| Error::io("repair worktree link", &file.path, e))?;
        registration.protect_empty()?;
        let written = registration.file_mut().write_all(&back);
        let (registration, back_meta) = super::seal_draft(registration, &back, "inspect repair draft")?;
        written.map_err(|e| Error::io("repair worktree link", &pointer.path, e))?;
        let _published = fori_core::pin_verified_file(lock.path(), &front_meta, &front)?;
        fori_core::verify_file(registration.path(), &back_meta, &back)?;
        pointer.check()?;
        file.install(lock)?;
        // Do not roll back over a peer that took ownership after the first rename.
        fori_core::verify_file(&file.path, &front_meta, &front)
            .and_then(|()| pointer.install(registration))
            .map_err(|e| Error::invalid(format!("gitfile published; check backlink {}: {e}", pointer.path.display())))
    }
}
pub(crate) fn sibling_checkout_busy(dir: &Path) -> bool {
    let Some((parent, own)) = dir.parent().zip(dir.file_name()) else { return true };
    // Pending additions have already written `locked`. A permanent lock is
    // also a conservative reason to keep the default serial.
    // shortcut: inspect at most 64 registrations; larger sets stay serial.
    !fs::read_dir(parent).is_ok_and(|entries| {
        entries.enumerate().all(|(n, entry)| {
            n < 64
                && entry.is_ok_and(|entry| {
                    entry.file_name() == own
                        || entry
                            .path()
                            .join("locked")
                            .symlink_metadata()
                            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
                })
        })
    })
}

fn needs_lf(reason: &[u8]) -> bool {
    !reason.is_empty() && !reason.ends_with(b"\n")
}

#[test]
fn pending_lock_completes_only_unterminated_lines() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stage = super::claim::Claimed::scratch(None)?;
    for (reason, expected) in [("", ""), ("abc", "abc\n"), ("abc\n", "abc\n"), ("abc\n\n", "abc\n\n")] {
        let pending = Pending::begin(stage.path(), OsStr::new("new"), reason.as_bytes())?;
        assert_eq!(fs::read(pending.dir.join("locked"))?, expected.as_bytes());
    }
    Ok(())
}

#[test]
fn a_foreign_lock_pin_stops_both_finish_and_cleanup() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stage = super::claim::Claimed::scratch(None)?;
    let mut first = Pending::begin(stage.path(), OsStr::new("first"), b"same reason")?;
    assert!(!sibling_checkout_busy(&first.dir));
    let mut second = Pending::begin(stage.path(), OsStr::new("second"), b"same reason")?;
    assert!(sibling_checkout_busy(&first.dir));
    let locks = [first.dir.join("locked"), second.dir.join("locked")];
    assert!(first.owned() && second.owned());
    // Simulate stale handles without depending on inode reuse or timestamp resolution.
    std::mem::swap(&mut first.lock, &mut second.lock);
    assert!(first.finish(false).is_err());
    drop(second);
    for lock in locks {
        assert_eq!(fs::read(lock)?, b"same reason\n");
    }
    Ok(())
}

// A failed `worktree add` takes its registration back only while it is still
// all its own and nobody is at work in it.
#[test]
fn rollback_keeps_a_registration_that_a_peer_uses() -> std::result::Result<(), Box<dyn std::error::Error>> {
    for peer in ["none", "file", "index.lock", "gitdir"] {
        let stage = super::claim::Claimed::scratch(None)?;
        let mut pending = Pending::begin(stage.path(), OsStr::new("linked"), b"")?;
        let path = stage.path().join("checkout");
        let root = pending.prepare(stage.path(), &path, None)?;
        pending.connect(root.join(".git"), b"backlink", b"target")?;
        let admin = pending.dir.clone();
        match peer {
            "file" => fs::write(root.join("peer"), b"peer")?,
            "index.lock" => fs::write(admin.join("index.lock"), b"")?,
            "gitdir" => fs::write(admin.join("gitdir"), b"elsewhere\n")?,
            _ => (),
        }
        drop(pending);
        assert_eq!(admin.exists(), peer != "none", "{peer}");
        assert_eq!(root.join(".git").exists(), peer != "none", "{peer}");
    }
    Ok(())
}

#[test]
fn repair_preserves_a_draft_edited_before_sealing() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stage = super::claim::Claimed::scratch(None)?;
    let mut lock = Lock::take(&stage.path().join("gitdir"), FileMode::Normal)?;
    lock.protect_empty()?;
    lock.write_all(b"ours\n")?;
    let path = lock.path().to_owned();
    fs::write(&path, b"peer\n")?;
    assert!(super::seal_draft(lock, b"ours\n", "inspect repair draft").is_err());
    assert_eq!(fs::read(path)?, b"peer\n");
    Ok(())
}

#[test]
fn repair_rechecks_backlink_under_lock() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stage = super::claim::Claimed::scratch(None)?;
    let root = stage.path();
    let admin = root.join("admin");
    fs::create_dir(&admin)?;
    let repair = Repair::take(RepairLink::read(&root.join(".git"))?, RepairLink::read(&admin.join("gitdir"))?)?;
    fs::write(admin.join("gitdir"), b"peer\n")?;
    assert!(repair.publish(b".git".to_vec(), b"admin".to_vec()).is_err());
    assert!(!root.join(".git").exists());
    assert_eq!(fs::read(admin.join("gitdir"))?, b"peer\n");
    Ok(())
}

impl Registration {
    pub(crate) fn marker(&self, acquire: bool, reason: &[u8], label: &str) -> Result<()> {
        let wt = self;
        if wt.is_main() {
            return Err(Error::invalid("The main working tree cannot be locked or unlocked"));
        }
        let path = wt.dir.join("locked");
        let old = read(&path)?;
        if acquire {
            if let Some(old) = old.as_deref().map(<[u8]>::trim_ascii) {
                let extra =
                    if old.is_empty() { String::new() } else { format!(", reason: {}", String::from_utf8_lossy(old)) };
                return Err(Error::invalid(format!("'{label}' is already locked{extra}")));
            }
            let mut file = TempFile::new(&wt.dir, FileMode::Normal)?;
            file.write_all(reason).map_err(|e| Error::io("write worktree lock", &path, e))?;
            if needs_lf(reason) {
                file.write_all(b"\n").map_err(|e| Error::io("write worktree lock", &path, e))?;
            }
            file.persist_new(&path)?;
        } else {
            if old.is_none() {
                return Err(Error::invalid(format!("'{label}' is not locked")));
            }
            fs::remove_file(&path).map_err(|e| Error::io("unlock worktree", &path, e))?;
        }
        Ok(())
    }
}
