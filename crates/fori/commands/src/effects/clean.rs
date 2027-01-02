//! Only a selected, wholly untracked child may cross the usual `.git`
//! boundary. Never follow a gitfile, symlink or new name during removal.
#[cfg(target_os = "macos")]
mod parallel;

use fori_core::{Error, Result};
use fori_repo::Layout;
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{self, AtFlags, Dir, Mode, OFlags},
};
use std::{ffi::OsStr, io::Read, ops::Range, os::unix::ffi::OsStrExt};

const OPEN: OFlags = OFlags::RDONLY.union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC).union(OFlags::NONBLOCK);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: i128,
    inode: u64,
    file: fori_work::FileStat,
}
impl Identity {
    fn of(s: fs::Stat) -> Self {
        Self { device: i128::from(s.st_dev), inode: s.st_ino, file: s.into() }
    }
    fn at(fd: impl AsFd, name: &OsStr) -> Result<Self> {
        fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW).map(Self::of).map_err(|e| Error::io("inspect", name, e.into()))
    }
    fn check(self, fd: &OwnedFd) -> Result<()> {
        let now = fs::fstat(fd).map_err(|e| Error::io("inspect", ".", e.into()))?;
        if Self::of(now) != self {
            return Err(Error::invalid("nested directory changed during clean"));
        }
        Ok(())
    }
    fn open(self, fd: impl AsFd, name: &OsStr, flags: OFlags) -> Result<OwnedFd> {
        let child = fs::openat(fd, name, OPEN | flags, Mode::empty()).map_err(|e| Error::io("open", name, e.into()))?;
        self.check(&child)?;
        Ok(child)
    }
}

struct Entry {
    name: Range<usize>,
    id: Identity,
    directory: bool,
    nested: Option<usize>,
}

/// Preorder, with a terminator for each directory. Names are single
/// components from readdir, not paths supplied by the user.
pub(crate) struct Contents {
    root: Identity,
    names: Vec<u8>,
    entries: Vec<Option<Entry>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Scope<'a> {
    InvalidMarker,
    DoubleForce,
    // The caller owns the top-level gitfile and absorbs embedded storage first.
    Submodule(&'a [&'a [u8]]),
    Linked,
}

impl Contents {
    pub(crate) fn inspect(layout: &Layout, dir: &OwnedFd, scope: Scope<'_>) -> Result<Option<Self>> {
        let work = layout.worktree.as_ref().ok_or_else(|| Error::invalid("missing worktree"))?;
        if layout.git_dir != work.join(".git")
            || layout.common_dir != layout.git_dir
            || layout.objects_dir != layout.git_dir.join("objects")
            || layout.index_file != layout.git_dir.join("index")
            || !layout.alternates.is_empty()
        {
            return Ok(None);
        }
        let root = Identity::of(fs::fstat(dir).map_err(|e| Error::io("stat", ".", e.into()))?);
        if i128::from(fs::stat(work).map_err(|e| Error::io("stat", work, e.into()))?.st_dev) != root.device {
            return Ok(None);
        }
        let git = fs::stat(&layout.git_dir).map_err(|e| Error::io("stat", &layout.git_dir, e.into()))?;
        Self::inventory(dir, root, scope, git)
    }

    pub(super) fn linked(dir: &OwnedFd, registration: &std::fs::File) -> Result<Self> {
        let root = Identity::of(fs::fstat(dir).map_err(|e| Error::io("stat", ".", e.into()))?);
        let git = fs::fstat(registration).map_err(|e| Error::io("stat", "worktree registration", e.into()))?;
        Self::inventory(dir, root, Scope::Linked, git)?
            .ok_or_else(|| Error::invalid("unsafe or busy worktree contents"))
    }

    fn inventory(dir: &OwnedFd, root: Identity, scope: Scope<'_>, git: fs::Stat) -> Result<Option<Self>> {
        let mut plan = Self { root, names: Vec::new(), entries: Vec::new() };
        let mut complete = true;
        let safe = scan(dir, root, scope, git, false, |entry| {
            plan.entries.push(entry.and_then(|(bytes, id, directory, nested)| {
                let start = plan.names.len();
                plan.names.extend_from_slice(bytes);
                complete &= id.is_some();
                Some(Entry { name: start..plan.names.len(), id: id?, directory, nested })
            }));
        })?;
        Ok((safe && complete).then_some(plan))
    }

    /// Find new, missing and replaced names. With `listing` files are not
    /// compared here: nothing but our own removal follows, and it compares each
    /// file immediately before it unlinks it.
    pub(super) fn verify_linked(&self, dir: &OwnedFd, registration: &std::fs::File, listing: bool) -> Result<()> {
        let root = Identity::of(fs::fstat(dir).map_err(|e| Error::io("stat", ".", e.into()))?);
        let git = fs::fstat(registration).map_err(|e| Error::io("stat", "worktree registration", e.into()))?;
        let mut expected = self.entries.iter();
        let mut unchanged = self.root == root;
        let safe = scan(dir, root, Scope::Linked, git, listing, |entry| {
            unchanged &= match (expected.next(), entry) {
                (Some(None), None) => true,
                (Some(Some(before)), Some((name, id, directory, nested))) => {
                    self.names.get(before.name.clone()) == Some(name)
                        && id.is_none_or(|id| before.id == id)
                        && before.directory == directory
                        && before.nested == nested
                }
                _ => false,
            };
        })?;
        if !safe {
            return Err(Error::invalid("unsafe or busy worktree contents"));
        }
        if !unchanged || expected.next().is_some() {
            return Err(Error::invalid("worktree contents changed during removal"));
        }
        Ok(())
    }
}

/// A listing has no identity for what the directory itself says is no directory.
type Observed<'a> = Option<(&'a [u8], Option<Identity>, bool, Option<usize>)>;

fn scan(
    dir: &OwnedFd,
    root: Identity,
    scope: Scope<'_>,
    git: fs::Stat,
    listing: bool,
    mut record: impl FnMut(Observed<'_>),
) -> Result<bool> {
    let cwd = fs::stat(".").map_err(|e| Error::io("stat", ".", e.into()))?;
    let protected = [(i128::from(cwd.st_dev), cwd.st_ino), (i128::from(git.st_dev), git.st_ino)];
    let entries = Dir::read_from(dir).map_err(|e| Error::io("read directory", ".", e.into()))?;
    let mut scan = Scan { device: root.device, scope, protected, listing, count: 0 };
    if !scan.collect(entries, root, 0, &mut Vec::new(), &mut record)?
        || scan.count <= 1 && !matches!(scope, Scope::Submodule(_) | Scope::Linked)
    {
        return Ok(false);
    }
    root.check(dir)?;
    Ok(true)
}

struct Scan<'a> {
    device: i128,
    scope: Scope<'a>,
    protected: [(i128, u64); 2],
    listing: bool,
    count: usize,
}

impl Scan<'_> {
    fn collect(
        &mut self,
        mut entries: Dir,
        id: Identity,
        depth: usize,
        prefix: &mut Vec<u8>,
        record: &mut impl FnMut(Observed<'_>),
    ) -> Result<bool> {
        let scope = self.scope;
        if depth > 128 || self.protected.contains(&(id.device, id.inode)) || id.device != self.device {
            return Ok(false);
        }
        let mut marker = depth != 0;
        let git = prefix.split(|&b| b == b'/').any(|part| part.eq_ignore_ascii_case(b".git"));
        let mut check_access = matches!(scope, Scope::Linked);
        while let Some(entry) = entries.read() {
            let entry = entry.map_err(|e| Error::io("read directory", ".", e.into()))?;
            let dir = entries.fd().map_err(|e| Error::io("inspect directory", ".", e.into()))?;
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            // A lock of a repository means that Git is at work there. Elsewhere
            // it is an ordinary file, such as Cargo.lock.
            if self.count >= 10_000_000 || git && bytes.ends_with(b".lock") {
                return Ok(false);
            }
            // Only a nonempty directory needs write access to unlink its children.
            if check_access {
                fs::accessat(dir, ".", fs::Access::WRITE_OK | fs::Access::EXEC_OK, AtFlags::EACCESS)
                    .map_err(|e| Error::io("clear worktree directory", OsStr::from_bytes(prefix), e.into()))?;
                check_access = false;
            }
            if let Scope::Submodule(_) | Scope::Linked = scope {
                if depth == 0 && bytes == b".git" {
                    marker = true;
                    continue;
                }
                // As in Git, a linked worktree goes with every repository in it.
                // One inside a submodule, even a bare one, is not absorbed: refuse.
                if matches!(scope, Scope::Submodule(_))
                    && (bytes.eq_ignore_ascii_case(b".git")
                        || bytes.eq_ignore_ascii_case(b"HEAD")
                            && fs::statat(dir, "objects", AtFlags::SYMLINK_NOFOLLOW).is_ok())
                {
                    return Ok(false);
                }
            }
            if depth == 0 {
                if bytes == b".git" {
                    marker = true;
                } else if matches!(scope, Scope::InvalidMarker) {
                    return Ok(false);
                }
            }
            let name = OsStr::from_bytes(bytes);
            let listed = self.listing && matches!(entry.file_type(), fs::FileType::RegularFile | fs::FileType::Symlink);
            let child = if listed { None } else { Some(Identity::at(dir, name)?) };
            let kind = child.map_or(0o100000, |child| child.file.mode & 0o170000);
            let directory = kind == 0o040000;
            if !directory {
                if !matches!(kind, 0o100000 | 0o120000) {
                    return Ok(false);
                }
                // A malformed HEAD does not justify removing any other
                // payload, even in an otherwise unrecognizable repository.
                if matches!(scope, Scope::InvalidMarker)
                    && let Some(child) = child
                {
                    if child.file.nlink != 1 || kind != 0o100000 || !(depth == 0 || depth == 1 && bytes == b"HEAD") {
                        return Ok(false);
                    }
                    let Ok(file) = child.open(dir, name, OFlags::empty()) else { return Ok(false) };
                    let mut data = Vec::new();
                    std::fs::File::from(file)
                        .take(257)
                        .read_to_end(&mut data)
                        .map_err(|e| Error::io("read", name, e))?;
                    let value = data.trim_ascii();
                    if data.len() > 256
                        || value.starts_with(b"gitdir:")
                        || value.starts_with(b"ref:")
                        || value.len() >= 40 && value.iter().take(40).all(u8::is_ascii_hexdigit)
                    {
                        return Ok(false);
                    }
                }
            }
            let nested = match scope {
                Scope::Submodule(paths) => {
                    paths.iter().position(|path| path.strip_prefix(prefix.as_slice()) == Some(bytes))
                }
                _ => None,
            };
            if nested.is_some() && !directory {
                return Ok(false);
            }
            record(Some((bytes, child, directory, nested)));
            self.count += 1;
            if let Some(child) = child
                && directory
                && nested.is_none()
            {
                let sub = child.open(dir, name, OFlags::DIRECTORY)?;
                let len = prefix.len();
                prefix.extend_from_slice(bytes);
                prefix.push(b'/');
                // The checked child is a fresh descriptor with its own cursor.
                let children = Dir::new(sub).map_err(|e| Error::io("read directory", name, e.into()))?;
                if !self.collect(children, child, depth + 1, prefix, record)? {
                    return Ok(false);
                }
                prefix.truncate(len);
            }
        }
        record(None);
        self.count += 1;
        Ok(marker)
    }
}

impl Contents {
    // A local clone may share object files with its source. Removing one
    // name is safe; removing two would invalidate our ctime observation.
    pub(crate) fn links(&self) -> impl Iterator<Item = (i128, u64)> + '_ {
        self.entries.iter().flatten().filter(|e| !e.directory && e.id.file.nlink > 1).map(|e| (e.id.device, e.id.inode))
    }

    pub(super) fn clear_submodule(
        &self,
        dir: &OwnedFd,
        nested: &mut dyn FnMut(usize, &OwnedFd) -> Result<()>,
    ) -> Result<()> {
        let now = Identity::of(fs::fstat(dir).map_err(|e| Error::io("stat", ".", e.into()))?);
        if (now.device, now.inode) != (self.root.device, self.root.inode) {
            return Err(Error::invalid("submodule replaced"));
        }
        self.unlink(dir, &mut self.entries.iter(), nested)
    }

    pub(crate) fn remove(&self, parent: &OwnedFd, leaf: &OsStr) -> Result<()> {
        let dir = self.root.open(parent, leaf, OFlags::DIRECTORY)?;
        self.unlink(&dir, &mut self.entries.iter(), &mut |_, _| Err(Error::invalid("unexpected nested repository")))
    }

    fn unlink(
        &self,
        dir: &OwnedFd,
        entries: &mut std::slice::Iter<'_, Option<Entry>>,
        nested: &mut dyn FnMut(usize, &OwnedFd) -> Result<()>,
    ) -> Result<()> {
        while let Some(Some(entry)) = entries.next() {
            let name =
                OsStr::from_bytes(self.names.get(entry.name.clone()).ok_or_else(|| Error::invalid("clean component"))?);
            let flags = if entry.directory {
                let child = entry.id.open(dir, name, OFlags::DIRECTORY)?;
                // A populated gitlink owns a separate inventory, never traverse its gitfile here.
                if let Some(slot) = entry.nested {
                    nested(slot, &child)?;
                } else {
                    self.unlink(&child, entries, nested)?;
                }
                let now = Identity::at(dir, name)?;
                if (now.device, now.inode) != (entry.id.device, entry.id.inode) {
                    return Err(Error::invalid("nested directory replaced"));
                }
                AtFlags::REMOVEDIR
            } else {
                if Identity::at(dir, name)? != entry.id {
                    return Err(Error::invalid("nested file replaced"));
                }
                AtFlags::empty()
            };
            fs::unlinkat(dir, name, flags).map_err(|e| Error::io("remove", name, e.into()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn keeps_what_changed_after_the_inventory() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::fs::File;
    let root = std::env::temp_dir().join(format!("fori-clean-peers-{}", std::process::id()));
    let (tree, sub) = (root.join("tree"), root.join("tree/sub"));
    std::fs::create_dir_all(root.join("admin"))?;
    let parent = OwnedFd::from(File::open(&root)?);
    let plan = || -> std::result::Result<_, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(&sub)?;
        std::fs::write(sub.join("file"), b"old")?;
        std::fs::write(tree.join(".git"), b"gitdir: ../admin\n")?;
        let dir = OwnedFd::from(File::open(&tree)?);
        Ok((Contents::linked(&dir, &File::open(root.join("admin"))?)?, dir))
    };
    let remove = |plan: &Contents| plan.remove(&parent, OsStr::new("tree"));

    // Even an empty inventory belongs only to the directory it examined.
    let empty = root.join("empty");
    std::fs::create_dir(&empty)?;
    let stat = Identity::of(fs::stat(&empty)?);
    let wrong = OwnedFd::from(File::open(root.join("admin"))?);
    let empty = Contents { root: stat, names: Vec::new(), entries: Vec::new() };
    assert!(empty.clear_submodule(&wrong, &mut |_, _| unreachable!()).is_err());

    // A replaced file.
    let (contents, dir) = plan()?;
    let registration = File::open(root.join("admin"))?;
    contents.verify_linked(&dir, &registration, false)?;
    std::fs::write(root.join("peer"), b"peer")?;
    std::fs::rename(root.join("peer"), sub.join("file"))?;
    assert!(contents.verify_linked(&dir, &registration, false).is_err());
    assert!(remove(&contents).is_err());
    assert_eq!(std::fs::read(sub.join("file"))?, b"peer");

    // Directory times are too coarse on some file systems to show a change, so
    // each recorded part has to count by itself. Alter the record, not the tree.
    let (mut contents, dir) = plan()?;
    contents.verify_linked(&dir, &registration, false)?;
    contents.names[0] ^= 1;
    assert!(contents.verify_linked(&dir, &registration, false).is_err(), "another name");
    assert!(contents.verify_linked(&dir, &registration, true).is_err(), "a listing finds another name");
    contents.names[0] ^= 1;
    contents.entries.push(None);
    assert!(contents.verify_linked(&dir, &registration, false).is_err(), "a recorded entry is gone");
    contents.entries.pop();
    contents.root = Identity::of(fs::stat(root.join("admin"))?);
    assert!(contents.verify_linked(&dir, &registration, false).is_err(), "another root");

    // A new name in a directory: nothing in it may go.
    let (contents, _) = plan()?;
    std::fs::write(sub.join("late"), b"peer")?;
    assert!(remove(&contents).is_err());
    assert_eq!(std::fs::read(sub.join("file"))?, b"old");
    std::fs::remove_file(sub.join("late"))?;

    // Peers that act while the nested repository is being cleared. Clear the
    // directory first, then its sibling file.
    let during = |peer: &dyn Fn() -> std::io::Result<()>| -> std::result::Result<bool, Box<dyn std::error::Error>> {
        std::fs::write(tree.join("late"), b"old")?;
        let (mut contents, dir) = plan()?;
        contents.entries.retain(Option::is_some);
        contents
            .entries
            .retain(|e| e.as_ref().is_some_and(|e| e.directory || &contents.names[e.name.clone()] == b"late"));
        contents.entries.sort_by_key(|e| e.as_ref().is_some_and(|e| !e.directory));
        for entry in contents.entries.iter_mut().flatten().filter(|e| e.directory) {
            entry.nested = Some(0);
        }
        contents.entries.push(None);
        let clear = || {
            std::fs::remove_file(sub.join("file"))?;
            peer()
        };
        Ok(contents.clear_submodule(&dir, &mut |_, _| clear().map_err(|e| Error::io("peer", &sub, e))).is_err())
    };
    // A replaced sibling.
    assert!(during(&|| {
        std::fs::write(root.join("peer"), b"peer")?;
        std::fs::rename(root.join("peer"), tree.join("late"))
    })?);
    assert_eq!(std::fs::read(tree.join("late"))?, b"peer");
    // The cleared directory itself replaced.
    assert!(during(&|| {
        std::fs::rename(&sub, root.join("moved"))?;
        std::fs::create_dir(&sub)
    })?);
    assert!(sub.is_dir());
    std::fs::remove_dir_all(root)?;
    Ok(())
}
