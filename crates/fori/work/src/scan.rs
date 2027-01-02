use crate::tracked::{Directory, FileStat};
use fori_core::{Error, HashKind, Result};
use fori_index::Index;
use fori_repo::{Ignore, Repository};
use rustix::fd::AsFd;
#[cfg(not(target_os = "linux"))]
use rustix::fs::Dir;
use rustix::{
    fd::{BorrowedFd, OwnedFd},
    fs::{self, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};
use std::{ffi::OsStr, fs::File, io::Read, os::unix::ffi::OsStrExt, path::Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Untracked {
    No,
    Normal,
    /// Collapse directories only below the invocation prefix.
    BelowPrefix,
    All,
    /// `ls-files --others` without any exclude sources.
    Unfiltered,
}
#[derive(Debug, Default)]
pub struct Scan {
    pub tracked: Vec<Option<FileStat>>,
    pub untracked: crate::Paths,
    /// A complete physical listing found no paths for ignore rules to classify.
    pub only_tracked: bool,
}
#[cfg(target_os = "macos")]
const DARWIN_O_NOFOLLOW_ANY: u32 = 0x2000_0000;
// Darwin sys/fcntl.h AT_SYMLINK_NOFOLLOW_ANY. Verify the running kernel
// rejects a leading symlink before using two-component statat. Older systems
// fall back to opening each directory with O_NOFOLLOW.
#[cfg(target_os = "macos")]
pub(crate) fn nofollow_any() -> Option<AtFlags> {
    static CHECK: std::sync::OnceLock<Option<AtFlags>> = std::sync::OnceLock::new();
    *CHECK.get_or_init(|| {
        let flags = AtFlags::from_bits_retain(0x0800) | AtFlags::SYMLINK_NOFOLLOW;
        // Also O_NOFOLLOW_ANY, which `open_beneath` passes to openat.
        let open = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::from_bits_retain(DARWIN_O_NOFOLLOW_ANY);
        if matches!(fs::statat(fs::CWD, "/var/.", flags), Err(Errno::LOOP))
            && matches!(fs::openat(fs::CWD, "/var/.", open, Mode::empty()), Err(Errno::LOOP))
            && fs::statat(fs::CWD, "/var/.", AtFlags::SYMLINK_NOFOLLOW).is_ok()
        {
            Some(flags)
        } else {
            None
        }
    })
}
/// Open a directory below `root` in one call that follows no link in `name`.
/// `None`: walk it component by component, which also gives the exact error.
pub fn open_beneath(root: impl AsFd, name: &[u8]) -> Option<rustix::io::Result<OwnedFd>> {
    let options = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY;
    #[cfg(target_os = "macos")]
    let opened = {
        nofollow_any()?;
        fs::openat(root, path(name), options | OFlags::from_bits_retain(DARWIN_O_NOFOLLOW_ANY), Mode::empty())
    };
    #[cfg(target_os = "linux")]
    let opened = {
        let mut resolve = fs::ResolveFlags::NO_SYMLINKS;
        // The kernel refuses this for a path from the root of the system.
        if path(name).is_relative() {
            resolve |= fs::ResolveFlags::BENEATH;
        }
        fs::openat2(root, path(name), options, Mode::empty(), resolve)
    };
    match opened {
        Ok(_) | Err(Errno::NOENT) => Some(opened),
        Err(_) => None,
    }
}
#[cfg(target_os = "macos")]
pub(crate) struct StatAnchor {
    pub(crate) fd: OwnedFd,
    pub(crate) stat: fs::Stat,
}

#[cfg(target_os = "macos")]
impl StatAnchor {
    pub(crate) fn open(parent: impl AsFd, name: &[u8]) -> rustix::io::Result<Self> {
        Self::from_fd(fs::openat(parent, name, flags() | OFlags::DIRECTORY, Mode::empty())?)
    }

    pub(crate) fn from_fd(fd: OwnedFd) -> rustix::io::Result<Self> {
        let stat = fs::fstat(&fd)?;
        Ok(Self { fd, stat })
    }

    pub(crate) fn recheck(&self, parent: impl AsFd, name: &[u8], flags: AtFlags) -> Option<fs::Stat> {
        let now = fs::statat(parent, name, flags).ok()?;
        ((now.st_dev, now.st_ino) == (self.stat.st_dev, self.stat.st_ino)).then_some(now)
    }
}

pub(crate) fn path(name: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(name))
}
pub(crate) fn flags() -> OFlags {
    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW
}
pub(crate) fn child(fd: impl rustix::fd::AsFd, name: &[u8]) -> Result<Option<OwnedFd>> {
    match fs::openat(fd, name, flags() | OFlags::DIRECTORY, Mode::empty()) {
        Ok(child) => Ok(Some(child)),
        Err(Errno::LOOP | Errno::NOTDIR | Errno::NOENT) => Ok(None),
        Err(e) => Err(Error::io("open directory", path(name), e.into())),
    }
}
pub(crate) fn read_ignore(fd: BorrowedFd<'_>) -> Result<Option<Vec<u8>>> {
    read_rules(fd, &mut None)
}
fn read_rules(fd: BorrowedFd<'_>, local: &mut Option<bool>) -> Result<Option<Vec<u8>>> {
    let file = match fs::openat(fd, ".gitignore", flags() | OFlags::NONBLOCK, Mode::empty()) {
        Ok(f) => File::from(f),
        Err(Errno::NOENT | Errno::LOOP) => return Ok(None),
        Err(e) => return Err(Error::io("open", ".gitignore", e.into())),
    };
    if let Some(local) = local {
        // Writes through another name may not generate a directory event.
        use std::os::unix::fs::MetadataExt;
        *local &= file.metadata().is_ok_and(|m| m.is_file() && m.nlink() == 1);
    }
    let mut data = Vec::with_capacity(1024);
    file.take(100 * 1024 * 1024 + 1).read_to_end(&mut data).map_err(|e| Error::io("read", ".gitignore", e))?;
    if data.len() > 100 * 1024 * 1024 {
        return Err(Error::unsupported("oversized .gitignore"));
    }
    Ok(Some(data))
}
fn marker(fd: &OwnedFd, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    let s = match fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => s,
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(Error::io("stat", name, e.into())),
    };
    if FileType::from_raw_mode(s.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    let file = fs::openat(fd, name, flags() | OFlags::NONBLOCK, Mode::empty())
        .map_err(|e| Error::io("open", name, e.into()))?;
    let mut bytes = Vec::with_capacity(limit.min(1024) as usize);
    File::from(file).take(limit).read_to_end(&mut bytes).map_err(|e| Error::io("read", name, e))?;
    while matches!(bytes.last(), Some(b'\r' | b'\n')) {
        bytes.pop();
    }
    Ok(Some(bytes))
}
pub(crate) fn nested_repo(fd: &OwnedFd, own: &Path) -> Result<bool> {
    // Most candidates have no .git at all. A single nofollow lookup rules
    // out both gitfiles and repositories before we open anything.
    let kind = match fs::statat(fd, ".git", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => {
            if FileType::from_raw_mode(s.st_mode) == FileType::Directory {
                let here = fs::stat(own).map_err(|e| Error::io("stat git directory", own, e.into()))?;
                if (here.st_dev, here.st_ino) == (s.st_dev, s.st_ino) {
                    return Ok(false);
                }
            }
            FileType::from_raw_mode(s.st_mode)
        }
        Err(Errno::NOENT) => return Ok(false),
        Err(e) => return Err(Error::io("stat", ".git", e.into())),
    };
    let git = if kind == FileType::Directory {
        let Some(git) = child(fd, b".git")? else { return Ok(false) };
        git
    } else if kind == FileType::RegularFile {
        // An unreadable gitfile may point to a live submodule. Do not
        // expose its contents as untracked paths to a recursive clean.
        let data = match marker(fd, ".git", (1 << 20) + 1) {
            Ok(Some(data)) => data,
            Ok(None) => return Ok(false),
            Err(e) if matches!(e.reason(), fori_core::Reason::Io { source, .. } if source.kind()==std::io::ErrorKind::PermissionDenied) =>
            {
                return Ok(true);
            }
            Err(e) => return Err(e),
        };
        let Some(target) = data.strip_prefix(b"gitdir: ").filter(|_| data.len() <= 1 << 20) else { return Ok(false) };
        let Some(git) = child(fd, target)? else { return Ok(false) };
        git
    } else {
        return Ok(false);
    };
    let valid = if let Some(head) = marker(&git, "HEAD", 255)? {
        head.strip_prefix(b"ref:").is_some_and(|r| r.trim_ascii_start().starts_with(b"refs/"))
            || matches!(head.len(), 40 | 64) && head.iter().all(u8::is_ascii_hexdigit)
    } else {
        fs::readlinkat(&git, "HEAD", Vec::new()).is_ok_and(|p| p.as_bytes().starts_with(b"refs/"))
    };
    if !valid {
        return Ok(false);
    }
    let common = if let Some(name) = marker(&git, "commondir", 4096)? {
        let Some(common) = child(&git, &name)? else { return Ok(false) };
        common
    } else {
        git
    };
    Ok(child(&common, b"objects")?.is_some() && child(&common, b"refs")?.is_some())
}
struct Group<'a, 'image> {
    dirs: &'a mut [Directory<'image>],
    slots: &'a mut [Option<FileStat>],
    start: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ignored {
    /// `ls-files --ignored` uses its own directory and empty-directory flags.
    Listed,
    Traditional,
    Matching,
}

#[derive(Clone, Copy, Default)]
pub struct Listing<'a> {
    pub paths: Option<&'a fori_repo::Pathspec>,
    pub ignored: Option<Ignored>,
    pub directory: bool,
    pub include_empty: bool,
}

/// Whole-component prefixes are an I/O bound, not a replacement for pathspec matching.
#[derive(Clone, Copy, Default)]
pub struct ScanScope<'a> {
    plan: Option<&'a crate::ScanPlan>,
    prefixes: &'a [Vec<u8>],
    leading: &'a [u8],
    all_tracked: bool,
    watch_paths: Option<&'a [Vec<u8>]>,
}

impl crate::ScanPlan {
    pub fn scope(&self) -> ScanScope<'_> {
        ScanScope { plan: self.active().then_some(self), ..Default::default() }
    }
}

impl<'a> ScanScope<'a> {
    pub(crate) fn mask(self) -> &'a [bool] {
        self.plan.filter(|_| !self.all_tracked).map_or(&[], |p| p.mask.as_slice())
    }

    pub fn selected<H: HashKind>(self, image: &fori_index::Image<H>, slot: fori_index::Slot) -> Result<bool> {
        match self.plan {
            Some(plan) => Ok(plan.selected(slot)),
            None => Ok(!self.active() || self.tracked(image.path(slot)?)),
        }
    }

    pub fn with_leading_directory(mut self, leading: &'a [u8]) -> Self {
        self.leading = leading;
        self
    }

    /// A directory reported by the common-prefix walk can bound a second
    /// traversal, because directory_name verifies any spelling substitution.
    pub fn anchor_directory(mut self, prefixes: &'a [Vec<u8>]) -> Self {
        if let [name] = prefixes
            && name.is_ascii()
            && fori_core::RepoPath::new(name).is_ok()
            && self.leading.strip_suffix(b"/") == Some(name.as_slice())
        {
            self.prefixes = prefixes;
        }
        self
    }

    /// Git opens the common directory prefix using the operand's spelling.
    /// A case variant is equivalent only if this filesystem resolves both names to the same directory.
    pub fn directory_name<'b>(self, fd: BorrowedFd<'_>, parent: &[u8], name: &'b [u8]) -> &'b [u8]
    where
        'a: 'b,
    {
        let Some(tail) = self.leading.strip_prefix(parent) else { return name };
        let tail = if parent.is_empty() { tail } else { tail.strip_prefix(b"/").unwrap_or_default() };
        let Some(split) = memchr::memchr(b'/', tail) else { return name };
        let alternate = &tail[..split];
        if alternate == name || !alternate.eq_ignore_ascii_case(name) {
            return name;
        }
        let stat = |path| fs::statat(fd, path, AtFlags::SYMLINK_NOFOLLOW).ok();
        if let (Some(a), Some(b)) = (stat(OsStr::from_bytes(name)), stat(OsStr::from_bytes(alternate)))
            && FileType::from_raw_mode(a.st_mode) == FileType::Directory
            && FileType::from_raw_mode(b.st_mode) == FileType::Directory
            && a.st_dev == b.st_dev
            && a.st_ino == b.st_ino
        {
            return alternate;
        }
        name
    }

    /// Stash refreshes the whole tracked index, even when it limits untracked paths.
    pub fn untracked_only(self) -> Self {
        Self { all_tracked: true, ..self }
    }

    /// Whole components for untracked listings; narrower prefixes for stat.
    pub fn watch_roots(prefixes: &'a [Vec<u8>], paths: &'a [Vec<u8>]) -> Self {
        Self { prefixes, watch_paths: Some(paths), ..Self::default() }
    }

    pub fn active(self) -> bool {
        self.plan.is_some() || !self.prefixes.is_empty()
    }

    pub fn contains(self, path: &[u8]) -> bool {
        if let Some(plan) = self.plan {
            return plan.covers(path, false);
        }
        if self.watch_paths.is_some() && self.active() {
            let root = watch_root(path);
            return !root.is_ascii() || crate::watch_reports(self.prefixes, root);
        }
        !self.active() || self.prefixes.iter().any(|p| Self::beneath(path, p))
    }

    pub fn tracked(self, path: &[u8]) -> bool {
        self.contains(path)
            && self
                .watch_paths
                .is_none_or(|paths| paths.is_empty() || !path.is_ascii() || crate::watch_reports(paths, path))
    }

    pub fn touches(self, path: &[u8]) -> bool {
        if let Some(plan) = self.plan {
            return plan.covers(path, true);
        }
        self.contains(path)
            || path.is_empty()
            || self.watch_paths.is_none() && self.prefixes.iter().any(|p| Self::beneath(p, path))
    }

    fn beneath(path: &[u8], prefix: &[u8]) -> bool {
        fori_repo::matches_literal(prefix.strip_suffix(b"/").unwrap_or(prefix), path)
    }
}

pub fn watch_root(path: &[u8]) -> &[u8] {
    &path[..memchr::memchr(b'/', path).unwrap_or(path.len())]
}

struct Walk<'r, 'a, H: HashKind> {
    scope: ScanScope<'r>,
    listing: Listing<'r>,
    visible: bool,
    layout: &'r fori_repo::Layout,
    index: &'a Index<H>,
    cache: Option<crate::cache::Recorder<'a, H>>,
    paths: crate::Paths,
    empty: Option<crate::Paths>,
    pending: Vec<u8>,
    candidates: Vec<(std::ops::Range<usize>, bool, bool)>,
    ignore: Ignore,
    local_rules: Option<bool>,
    only_tracked: bool,
    mode: Untracked,
    fold: bool,
    #[cfg(target_os = "macos")]
    unicode: fori_repo::Precompose,
    #[cfg(target_os = "macos")]
    composed: String,
    #[cfg(target_os = "macos")]
    anchors: bool,
    prefix: Vec<u8>,
    scratch: Vec<u8>,
    #[cfg(target_os = "linux")]
    dirbuf: Vec<std::mem::MaybeUninit<u8>>,
}
impl<H: HashKind> Walk<'_, '_, H> {
    fn children(&mut self, fd: BorrowedFd<'_>, group: Group<'_, '_>, depth: usize, budget: usize) -> Result<()> {
        let Group { mut dirs, slots, start } = group;
        let (Some(first), Some(last)) = (dirs.first(), dirs.last()) else { return Ok(()) };
        let end = last.end;
        let size = end - first.start;
        let budget = if !self.scope.all_tracked && !self.scope.contains(&self.prefix) {
            1
        } else if cfg!(target_os = "macos") && budget > 4 {
            budget.min((size / 512).max(1))
        } else {
            budget.min(fori_core::file_threads(size))
        };
        if budget > 1 && dirs.len() > 1 {
            // Split only between sibling directories. A dominant subtree keeps
            // its share of the worker budget to split again further down.
            let mid = first.start + size / budget * (budget / 2);
            let pivot = dirs.partition_point(|d| d.start + (d.end - d.start) / 2 < mid).clamp(1, dirs.len() - 1);
            let boundary = dirs[pivot].start;
            // A split just left of half still needs half the workers.
            let n = (((boundary - first.start) * budget + size / 2) / size).clamp(1, budget - 1);
            let (a, b) = dirs.split_at_mut(pivot);
            let (left, right) = slots.split_at_mut(if slots.is_empty() { 0 } else { boundary - start });
            let mut other = Self {
                layout: self.layout,
                index: self.index,
                cache: self.cache.as_ref().map(|c| c.fork()),
                paths: Default::default(),
                empty: self.empty.as_ref().map(|_| crate::Paths::default()),
                pending: Vec::new(),
                candidates: Vec::new(),
                scope: self.scope,
                listing: self.listing,
                visible: false,
                ignore: self.ignore.clone(),
                local_rules: self.local_rules,
                only_tracked: self.only_tracked,
                mode: self.mode,
                fold: self.fold,
                #[cfg(target_os = "macos")]
                unicode: self.unicode,
                #[cfg(target_os = "macos")]
                composed: String::new(),
                #[cfg(target_os = "macos")]
                anchors: self.anchors,
                prefix: self.prefix.clone(),
                scratch: Vec::new(),
                #[cfg(target_os = "linux")]
                dirbuf: Vec::new(),
            };
            crate::tracked::split(
                || self.children(fd, Group { dirs: a, slots: left, start }, depth, n),
                || other.children(fd, Group { dirs: b, slots: right, start: boundary }, depth, budget - n),
            )?;
            if let (Some(a), Some(b)) = (&mut self.cache, other.cache) {
                a.join(b)
            }
            if other.local_rules == Some(false) {
                self.local_rules = Some(false);
            }
            self.only_tracked &= other.only_tracked;
            self.paths.append(other.paths);
            if let (Some(left), Some(right)) = (&mut self.empty, other.empty) {
                left.append(right);
            }
            return Ok(());
        }
        let len = self.prefix.len();
        #[cfg(target_os = "macos")]
        let mut next = (depth == 1 && budget == 1 && self.layout.git_dir != self.layout.common_dir)
            .then_some(first.start.saturating_add(2048));
        while let Some(position) = dirs.first().map(|dir| dir.start) {
            #[cfg(target_os = "macos")]
            if next.is_some_and(|next| position >= next) && end - position >= 4096 {
                let workers = crate::tracked::scan_workers(self.layout, end - position);
                if workers.jobs > 1 {
                    // A faster peer can finish while this scan still has work.
                    return self.children(fd, Group { dirs, slots, start }, depth, workers.jobs.min(5));
                }
                next = Some(position.saturating_add(4096));
            }
            let Some((sub, rest)) = dirs.split_first_mut() else { break };
            dirs = rest;
            let name = self.scope.directory_name(fd, self.prefix.strip_suffix(b"/").unwrap_or(&self.prefix), sub.name);
            self.prefix.extend_from_slice(name);
            let selected = self.scope.plan.is_none_or(|plan| plan.descend(&self.prefix, depth))
                && self.scope.touches(&self.prefix);
            self.prefix.truncate(len);
            if !selected && !self.scope.all_tracked {
                continue;
            }
            #[cfg(target_os = "macos")]
            let replay = if let Some(cache) = &mut self.cache
                && let Some(flags) = nofollow_any()
            {
                match cache.clean_subtree(
                    fd,
                    sub,
                    &mut slots[sub.start - start..sub.end - start],
                    &mut self.scratch,
                    flags,
                    self.anchors,
                ) {
                    crate::cache::Subtree::Hit => continue,
                    crate::cache::Subtree::Miss => false,
                    crate::cache::Subtree::Replay => true,
                }
            } else {
                false
            };
            if let Some(child) = child(fd, name)? {
                self.prefix.extend_from_slice(name);
                let range = if slots.is_empty() { 0..0 } else { position - start..sub.end - start };
                #[cfg(target_os = "macos")]
                let anchors = {
                    let previous = self.anchors;
                    self.anchors &= !replay;
                    previous
                };
                let visited = self.visit(child, sub, &mut slots[range], depth, budget);
                #[cfg(target_os = "macos")]
                {
                    self.anchors = anchors;
                }
                visited?;
                self.prefix.truncate(len)
            }
        }
        Ok(())
    }
    fn visit(
        &mut self,
        fd: OwnedFd,
        tracked: &mut Directory,
        slots: &mut [Option<FileStat>],
        depth: usize,
        budget: usize,
    ) -> Result<()> {
        if depth > 256 {
            return Err(Error::unsupported("deep worktree"));
        }
        if self.scope.all_tracked
            || self.scope.plan.is_none() && self.scope.watch_paths.is_none() && self.scope.contains(&self.prefix)
        {
            tracked.stat(&fd, slots, self.fold, budget)?;
        } else {
            tracked.stat_selected(&fd, slots, &mut self.prefix, self.scope, self.fold)?;
        }
        let len = self.prefix.len();
        if !self.scope.touches(&self.prefix) {
            // A tracked refresh outside the listing scope does not read directories or ignore rules.
            self.prefix.push(b'/');
            let result = self.children(
                fd.as_fd(),
                Group { dirs: &mut tracked.children, slots, start: tracked.start },
                depth + 1,
                budget,
            );
            self.prefix.truncate(len);
            return result;
        }
        let mark = self.candidates.len();
        let offset = self.pending.len();
        let collapse = len != 0 && self.collapse() && tracked.start == tracked.end;
        // A wholly untracked directory can stop after one visible leaf. Read
        // its rules first, as readdir may return .gitignore after that leaf.
        let mut visit = self.cache.as_mut().map(|c| c.enter(&fd, &self.prefix, collapse)).transpose()?;
        let mut pushed = false;
        let rules = if let Some(v) = &mut visit {
            v.rules.take()
        } else if collapse {
            read_rules(fd.as_fd(), &mut self.local_rules)?
        } else {
            None
        };
        if let Some(data) = rules {
            self.ignore.push(&self.prefix, path(&self.prefix).join(".gitignore"), &data);
            pushed = true;
        }
        #[cfg(not(target_os = "linux"))]
        let mut entries;
        #[cfg(target_os = "linux")]
        let mut fd = fd;
        let (fd, has_rules) = if let Some(cache) = &self.cache
            && visit.as_ref().is_some_and(|v| v.hit)
        {
            let has_child = tracked.child_lookup(self.fold);
            cache.replay(|name, dir| {
                if dir && has_child(name) {
                    return Ok(());
                }
                if name.contains(&b'/') {
                    return Err(Error::corrupt("invalid UNTR component"));
                }
                fori_core::RepoPath::new(name)?;
                let start = self.pending.len();
                self.pending.extend_from_slice(name);
                self.candidates.push((start..self.pending.len(), dir, false));
                Ok(())
            })?;
            (fd.as_fd(), false)
        } else {
            #[cfg(not(target_os = "linux"))]
            {
                entries = Dir::new(fd).map_err(|e| Error::io("opendir", path(&self.prefix), e.into()))?;
                let found = self.list(&mut entries, tracked, collapse)?;
                (entries.fd().map_err(|e| Error::io("dirfd", ".", e.into()))?, found)
            }
            #[cfg(target_os = "linux")]
            {
                let found = self.list(&mut fd, tracked, collapse)?;
                (fd.as_fd(), found)
            }
        };
        let status_ignored = matches!(self.listing.ignored, Some(Ignored::Matching | Ignored::Traditional));
        if visit.is_none()
            && !collapse
            && has_rules
            && self.mode != Untracked::Unfiltered
            // Rules below an excluded directory cannot re-include its descendants.
            && !(status_ignored && len != 0 && self.ignore.check(&self.prefix, true).is_some_and(|m| m.ignored))
            && let Some(data) = read_rules(fd, &mut self.local_rules)?
        {
            self.ignore.push(&self.prefix, path(&self.prefix).join(".gitignore"), &data);
            pushed = true;
        }
        if len != 0 {
            self.prefix.push(b'/')
        }
        let base = self.prefix.len();
        self.children(fd, Group { dirs: &mut tracked.children, slots, start: tracked.start }, depth + 1, budget)?;
        // A collapsed directory was already checked before descent. Its own
        // rules cannot exclude it, only paths below it.
        let show_ignored = self.listing.ignored.is_some();
        if mark < self.candidates.len()
            && (show_ignored
                || collapse
                || len == 0
                || !self.ignore.check(&self.prefix[..len], true).is_some_and(|m| m.ignored))
        {
            // Normal mode only needs proof that a wholly untracked directory
            // is nonempty. Never stop at the root or in an indexed subtree.
            let before = self.paths.len();
            for i in mark..self.candidates.len() {
                let (range, directory, indexed) = self.candidates[i].clone();
                self.prefix.extend_from_slice(&self.pending[range]);
                // list stops at the first visible leaf; replayed names still need checking.
                let checked = collapse && !show_ignored && !directory && !visit.as_ref().is_some_and(|v| v.hit);
                let ignored = !checked
                    && if show_ignored {
                        self.ignore.check(&self.prefix, directory)
                    } else {
                        self.ignore.direct(&self.prefix, directory)
                    }
                    .is_some_and(|m| m.ignored);
                if status_ignored {
                    if let Some(paths) = self.listing.paths {
                        let selected = if directory {
                            self.prefix.push(b'/');
                            let possible = paths.may_match_directory(&self.prefix, ignored);
                            self.prefix.pop();
                            possible
                        } else {
                            paths.matches(&self.prefix, None)?
                        };
                        if !selected {
                            self.prefix.truncate(base);
                            continue;
                        }
                    }
                    // An explicitly ignored directory is a match even when empty.
                    // Tracked descendants were visited separately by children().
                    if directory && ignored && self.listing.ignored == Some(Ignored::Matching) {
                        if !indexed {
                            self.paths.push(&self.prefix, true);
                        }
                        self.prefix.truncate(base);
                        continue;
                    }
                }
                if show_ignored && !directory && !ignored {
                    self.visible = true;
                }
                if ignored == show_ignored || directory && show_ignored {
                    let visible = if directory {
                        if let Some(dir) = child(fd, &self.prefix[base..])? {
                            self.untracked_dir(dir, depth + 1, indexed, ignored)?
                        } else {
                            false
                        }
                    } else if !status_ignored
                        && self.listing.directory
                        && !self.listing.include_empty
                        && let Some(paths) = self.listing.paths
                        && !paths.needs_attributes()
                        && !paths.matches(&self.prefix, None)?
                    {
                        // A nonmatching leaf cannot make a --no-empty-directory result visible.
                        false
                    } else {
                        self.paths.push(&self.prefix, false);
                        true
                    };
                    if visible && let Some(v) = &mut visit {
                        v.add(&self.prefix[base..], directory)
                    }
                }
                self.prefix.truncate(base);
                if collapse && self.paths.len() != before {
                    break;
                }
            }
        }
        if let (Some(cache), Some(v)) = (&mut self.cache, visit) {
            cache.leave(v, mark < self.candidates.len())
        }
        self.candidates.truncate(mark);
        self.pending.truncate(offset);
        self.prefix.truncate(len);
        if pushed {
            self.ignore.pop()
        }
        Ok(())
    }
    fn list(
        &mut self,
        #[cfg(not(target_os = "linux"))] entries: &mut Dir,
        #[cfg(target_os = "linux")] entries: &mut OwnedFd,
        tracked: &Directory,
        collapse: bool,
    ) -> Result<bool> {
        let mut has_rules = false;
        let mut empty = tracked.start == tracked.end && !self.prefix.is_empty();
        let lookup = tracked.lookup();
        let has_child = tracked.child_lookup(self.fold);
        // DirEntry owns a CString on Linux. RawDir lends names from one
        // getdents buffer per worker, reused before descending.
        #[cfg(target_os = "linux")]
        let mut raw = {
            self.dirbuf.resize(32768, std::mem::MaybeUninit::uninit());
            fs::RawDir::new(entries.as_fd(), &mut self.dirbuf)
        };
        while let Some(entry) = {
            #[cfg(target_os = "linux")]
            {
                raw.next()
            }
            #[cfg(not(target_os = "linux"))]
            {
                entries.read()
            }
        } {
            #[cfg(target_os = "linux")]
            let fd = || -> Result<_> { Ok(entries.as_fd()) };
            #[cfg(not(target_os = "linux"))]
            let fd = || entries.fd().map_err(|e| Error::io("dirfd", ".", e.into()));
            let entry = entry.map_err(|e| Error::io("readdir", path(&self.prefix), e.into()))?;
            let name = entry.file_name().to_bytes();
            #[cfg(target_os = "macos")]
            let name = self.unicode.name(name, &mut self.composed);
            if matches!(name, b"." | b"..") {
                continue;
            }
            // An ignored file, special file or repository marker still
            // prevents rmdir. Count it before filtering the listing.
            empty = false;
            if name == b".git" || self.fold && name.eq_ignore_ascii_case(b".git") {
                continue;
            }
            let key = if self.fold && name.iter().any(u8::is_ascii_uppercase) {
                self.scratch.clear();
                self.scratch.extend_from_slice(name);
                self.scratch.make_ascii_lowercase();
                self.scratch.as_slice()
            } else {
                name
            };
            has_rules |= key == b".gitignore";
            let kind = match entry.file_type() {
                FileType::Unknown => match fs::statat(fd()?, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(s) => FileType::from_raw_mode(s.st_mode),
                    Err(Errno::NOENT) => continue,
                    Err(e) => return Err(Error::io("lstat", path(name), e.into())),
                },
                t => t,
            };
            let directory = kind == FileType::Directory;
            let indexed = lookup(key);
            if let Some(position) = indexed {
                if !directory {
                    continue;
                }
                if self.mode == Untracked::Normal {
                    // An ignored listing examines directories that replace tracked files.
                    self.only_tracked = false;
                    continue;
                }
                // Only a directory in place of a tracked file needs its mode.
                let mut cursor = self.index.cursor();
                cursor.seek(position)?;
                if cursor.advance()?.ok_or_else(|| Error::corrupt("short index"))?.mode == 0o160000 {
                    continue;
                }
            }
            let disk_name = name;
            let name = if directory && !self.scope.leading.is_empty() {
                self.scope.directory_name(fd()?, &self.prefix, name)
            } else {
                name
            };
            if self.scope.active() {
                let len = self.prefix.len();
                if len != 0 {
                    self.prefix.push(b'/');
                }
                self.prefix.extend_from_slice(name);
                let selected = self.scope.touches(&self.prefix);
                self.prefix.truncate(len);
                if !selected {
                    continue;
                }
            }
            if directory && has_child(disk_name) {
                continue;
            }
            if directory || matches!(kind, FileType::RegularFile | FileType::Symlink) {
                self.only_tracked = false;
                if collapse && !directory {
                    let len = self.prefix.len();
                    self.prefix.push(b'/');
                    self.prefix.extend_from_slice(name);
                    let ignored = self.ignore.direct(&self.prefix, false).is_some_and(|m| m.ignored);
                    self.prefix.truncate(len);
                    if ignored {
                        continue;
                    }
                    let start = self.pending.len();
                    self.pending.extend_from_slice(name);
                    self.candidates.push((start..self.pending.len(), false, false));
                    break;
                }
                let start = self.pending.len();
                self.pending.extend_from_slice(name);
                self.candidates.push((start..self.pending.len(), directory, indexed.is_some()))
            }
        }
        if empty && let Some(dirs) = &mut self.empty {
            dirs.push(&self.prefix, false);
        }
        Ok(has_rules)
    }
    fn untracked_dir(&mut self, fd: OwnedFd, depth: usize, indexed: bool, ignored: bool) -> Result<bool> {
        let nested = nested_repo(&fd, &self.layout.git_dir)?;
        let show_ignored = self.listing.ignored.is_some();
        if nested && (indexed || ignored != show_ignored) {
            self.visible |= !ignored;
            return Ok(false);
        }
        let before = self.paths.len();
        let traditional = self.listing.ignored == Some(Ignored::Traditional);
        let directory = self.listing.directory
            && match self.listing.paths {
                _ if traditional && ignored => true,
                Some(paths) => {
                    // ls-files --directory matches the emitted name, including the slash.
                    self.prefix.push(b'/');
                    let selected = paths.matches_directory(&self.prefix, false);
                    self.prefix.pop();
                    selected?
                }
                None => traditional || self.prefix.starts_with(&self.layout.prefix),
            };
        // A nested repository is an opaque leaf: a leading pathspec match only permits descent.
        if nested
            && traditional
            && let Some(paths) = self.listing.paths
        {
            self.prefix.push(b'/');
            let selected = paths.matches_directory(&self.prefix, false);
            self.prefix.pop();
            if !selected? {
                return Ok(false);
            }
        }
        let show = directory && self.listing.include_empty && ignored == show_ignored;
        let previous = std::mem::take(&mut self.visible);
        if !nested && !show {
            self.visit(fd, &mut Directory::default(), &mut [], depth, 1)?
        }
        let listed = before != self.paths.len();
        let only_ignored = show_ignored && !ignored && !self.visible && listed;
        self.visible |= previous || !listed && !ignored && self.listing.include_empty;
        // With empty directories enabled Git emits an all-ignored parent
        // alongside its matching leaves, not in place of them.
        if directory && only_ignored && self.listing.include_empty {
            if !indexed {
                self.paths.push(&self.prefix, true);
            }
            return Ok(true);
        }
        if nested || show || listed && (self.collapse() || directory && (ignored == show_ignored || only_ignored)) {
            self.paths.truncate(before);
            // A collapsed directory cannot be an "other" if its name is indexed.
            if indexed {
                return Ok(false);
            }
            self.paths.push(&self.prefix, true);
            return Ok(true);
        }
        Ok(false)
    }
}
pub fn scan<H: HashKind>(repo: &Repository, index: &Index<H>, untracked: Untracked) -> Result<Scan> {
    scan_scoped(repo, index, untracked, ScanScope::default())
}

pub fn scan_scoped<H: HashKind>(
    repo: &Repository,
    index: &Index<H>,
    untracked: Untracked,
    scope: ScanScope<'_>,
) -> Result<Scan> {
    scan_inner(repo, index, untracked, None, scope)
}
/// Return physically empty untracked leaf directories separately from files.
/// The caller must still check the directory identity before removal.
pub fn scan_with_empty<H: HashKind>(
    repo: &Repository,
    index: &Index<H>,
    untracked: Untracked,
) -> Result<(Scan, crate::Paths)> {
    if !matches!(untracked, Untracked::All | Untracked::Unfiltered) {
        return Err(Error::invalid("empty directories require a complete untracked scan"));
    }
    let mut empty = crate::Paths::default();
    let result = scan_inner(repo, index, untracked, Some(&mut empty), ScanScope::default())?;
    Ok((result, empty))
}
fn scan_inner<H: HashKind>(
    repo: &Repository,
    index: &Index<H>,
    untracked: Untracked,
    empty: Option<&mut crate::Paths>,
    scope: ScanScope<'_>,
) -> Result<Scan> {
    let _phase = fori_core::trace::region("worktree", "scan");
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let fd = fs::open(root, flags() | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open worktree", root, e.into()))?;
    if index.extension(b"link").is_some() {
        return Err(Error::unsupported("split worktree scan"));
    }
    let sparse = crate::tracked::sparse(index, &fd)?;
    let mut tracked = vec![None; index.len()];
    if untracked == Untracked::No {
        if scope.active() && !scope.all_tracked && scope.plan.is_none() {
            let mut parents = crate::tracked::Parents::default();
            let mut cursor = index.cursor();
            for stat in &mut tracked {
                let name = cursor.advance_path()?.ok_or_else(|| Error::corrupt("short index"))?;
                if scope.tracked(name) {
                    *stat = parents.stat(&fd, name)?;
                }
            }
        } else {
            let mask = scope.mask();
            let count = if mask.is_empty() { index.len() } else { mask.iter().filter(|&&take| take).count() };
            let workers = crate::tracked::scan_workers(&repo.layout, count);
            crate::tracked::tracked_only(index, &fd, 0, &mut tracked, workers.jobs, mask)?;
        }
        return Ok(Scan { tracked, ..Scan::default() });
    }
    let mut cursor = index.cursor();
    let dirs = Directory::build(
        (0..index.len()).map(|_| cursor.advance_path()?.ok_or_else(|| Error::corrupt("short index"))),
        sparse,
    )?;
    listing_scoped(repo, index, untracked, dirs, (fd, tracked), empty, scope)
}
pub(crate) fn listing<H: HashKind>(
    repo: &Repository,
    index: &Index<H>,
    untracked: Untracked,
    dirs: Directory<'_>,
    fd: OwnedFd,
    tracked: Vec<Option<FileStat>>,
    empty: Option<&mut crate::Paths>,
) -> Result<Scan> {
    listing_scoped(repo, index, untracked, dirs, (fd, tracked), empty, ScanScope::default())
}

fn listing_scoped<H: HashKind>(
    repo: &Repository,
    index: &Index<H>,
    untracked: Untracked,
    mut dirs: Directory<'_>,
    (fd, mut tracked): (OwnedFd, Vec<Option<FileStat>>),
    empty: Option<&mut crate::Paths>,
    scope: ScanScope<'_>,
) -> Result<Scan> {
    let rules = if untracked == Untracked::Unfiltered { Ignore::default() } else { Ignore::open(repo)? };
    let mut walk = Walk::new(repo, index, untracked, rules)?;
    walk.scope = scope;
    walk.empty = empty.as_ref().map(|_| crate::Paths::default());
    let workers = if scope.active() {
        crate::tracked::scan_workers(&repo.layout, index.len())
    } else {
        crate::tracked::listing_workers(&repo.layout, index.len())
    };
    walk.visit(fd, &mut dirs, &mut tracked, 0, workers.jobs)?;
    if let (Some(output), Some(mut dirs)) = (empty, walk.empty) {
        dirs.sort();
        *output = dirs;
    }
    walk.paths.sort();
    Ok(Scan { tracked, untracked: walk.paths, ..Scan::default() })
}
pub(crate) fn image_listing<'a, H: HashKind>(
    repo: &Repository,
    image: &'a fori_index::Image<H>,
    mode: Untracked,
    rules: Ignore,
    cache: Option<&mut crate::cache::Recorder<'a, H>>,
) -> Result<Scan> {
    image_walk(repo, image, mode, rules, cache, None, (None, ScanScope::default())).map(|(scan, _)| scan)
}

/// Clean needs index names to exclude tracked paths, not their current stats.
pub fn list_untracked<H: HashKind>(
    repo: &Repository,
    image: &fori_index::Image<H>,
    mode: Untracked,
    rules: Ignore,
    scope: ScanScope<'_>,
) -> Result<crate::Paths> {
    image_walk(repo, image, mode, rules, None, None, (Some(Listing::default()), scope)).map(|(scan, _)| scan.untracked)
}

/// Scan with the exact external rules the caller observed, without UNTR.
/// The flag excludes worktree rules with aliases outside the watched tree.
pub fn scan_with_ignore<H: HashKind>(
    repo: &Repository,
    image: &fori_index::Image<H>,
    mode: Untracked,
    rules: Ignore,
) -> Result<(Scan, bool)> {
    scan_scoped_with_ignore(repo, image, mode, rules, ScanScope::default())
}

pub fn scan_scoped_with_ignore<H: HashKind>(
    repo: &Repository,
    image: &fori_index::Image<H>,
    mode: Untracked,
    rules: Ignore,
    scope: ScanScope<'_>,
) -> Result<(Scan, bool)> {
    match mode {
        Untracked::No | Untracked::Unfiltered => Ok((scan_scoped(repo, image, mode, scope)?, false)),
        _ => image_walk(repo, image, mode, rules, None, Some(true), (None, scope)),
    }
}
pub fn scan_listing<H: HashKind>(
    repo: &Repository,
    image: &fori_index::Image<H>,
    rules: Ignore,
    per_directory: bool,
    listing: Listing<'_>,
) -> Result<Scan> {
    let mode = if per_directory { Untracked::All } else { Untracked::Unfiltered };
    let leading = listing.paths.map_or(b"".as_slice(), fori_repo::Pathspec::leading_directory);
    let prefix = [leading.to_vec()];
    let plan = if listing.ignored.is_none()
        && !listing.directory
        && !image.has_sparse_directories()
        && let Some(paths) = listing.paths.filter(|p| !p.needs_attributes())
    {
        crate::ScanPlan::listing_paths(repo, paths)?
    } else {
        Default::default()
    };
    let mut scope = plan.scope().with_leading_directory(leading);
    if image.is_empty()
        && listing.ignored.is_none()
        && fori_core::RepoPath::new(leading.strip_suffix(b"/").unwrap_or(leading)).is_ok()
    {
        scope.prefixes = &prefix;
    }
    image_walk(repo, image, mode, rules, None, None, (Some(listing), scope)).map(|(scan, _)| scan)
}

fn image_walk<'a, H: HashKind>(
    repo: &Repository,
    image: &'a fori_index::Image<H>,
    mode: Untracked,
    rules: Ignore,
    cache: Option<&mut crate::cache::Recorder<'a, H>>,
    local_rules: Option<bool>,
    (listing, scope): (Option<Listing<'_>>, ScanScope<'_>),
) -> Result<(Scan, bool)> {
    if image.extension(b"link").is_some() {
        return Err(Error::unsupported("split worktree scan"));
    }
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let fd = fs::open(root, flags() | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open worktree", root, e.into()))?;
    let sparse = crate::tracked::sparse(image, &fd)?;
    let paths = image.slots().map(|s| image.path(s));
    let mut dirs = if scope.watch_paths.is_some() && scope.active() {
        Directory::build_selected(paths, sparse, |p| scope.contains(p))?
    } else {
        Directory::build(paths, sparse)?
    };
    // Pure listings only need the index names and directory entry types.
    let mut tracked = if listing.is_some() { Vec::new() } else { vec![None; image.len()] };
    let mut walk = Walk::new(repo, image, mode, rules)?;
    walk.listing = listing.unwrap_or_default();
    walk.scope = scope;
    walk.local_rules = local_rules;
    walk.cache = cache.as_ref().map(|c| c.fork());
    walk.only_tracked = cache.is_none() && listing.is_none() && !scope.active();
    let workers = if scope.active() {
        crate::tracked::scan_workers(&repo.layout, image.len())
    } else {
        crate::tracked::listing_workers(&repo.layout, image.len())
    };
    walk.visit(fd, &mut dirs, &mut tracked, 0, workers.jobs)?;
    if let (Some(cache), Some(next)) = (cache, walk.cache) {
        cache.join(next)
    }
    walk.paths.sort();
    Ok((Scan { tracked, untracked: walk.paths, only_tracked: walk.only_tracked }, walk.local_rules == Some(true)))
}
impl<'r, 'a, H: HashKind> Walk<'r, 'a, H> {
    fn collapse(&self) -> bool {
        self.scope.contains(&self.prefix)
            && (self.mode == Untracked::Normal
                || self.mode == Untracked::BelowPrefix && self.prefix.starts_with(&self.layout.prefix))
    }
    fn new(repo: &'r Repository, index: &'a Index<H>, untracked: Untracked, ignore: Ignore) -> Result<Self> {
        Ok(Walk {
            scope: ScanScope::default(),
            listing: Listing::default(),
            visible: false,
            layout: &repo.layout,
            index,
            cache: None,
            paths: Default::default(),
            empty: None,
            pending: Vec::new(),
            candidates: Vec::new(),
            ignore,
            local_rules: None,
            only_tracked: false,
            mode: untracked,
            fold: repo.config.boolean("core.ignorecase", false)?,
            #[cfg(target_os = "macos")]
            unicode: fori_repo::Precompose::new(&repo.config)?,
            #[cfg(target_os = "macos")]
            composed: String::new(),
            #[cfg(target_os = "macos")]
            anchors: true,
            prefix: Vec::new(),
            scratch: Vec::new(),
            #[cfg(target_os = "linux")]
            dirbuf: Vec::new(),
        })
    }
}
