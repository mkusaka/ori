use crate::scan::{child, path};
use fori_core::{Error, HashKind, RepoPath, Result};
use fori_index::{Index, StatData, Timestamp};
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, statat},
    io::Errno,
};
use std::thread;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub stat: StatData,
    pub mode: u32,
    pub nlink: u64,
}
impl From<rustix::fs::Stat> for FileStat {
    // stat field widths differ between macOS and Linux.
    #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
    fn from(s: rustix::fs::Stat) -> Self {
        Self {
            mode: u32::from(s.st_mode),
            nlink: u64::from(s.st_nlink),
            stat: StatData {
                ctime: Timestamp { sec: s.st_ctime as u32, nsec: s.st_ctime_nsec as u32 },
                mtime: Timestamp { sec: s.st_mtime as u32, nsec: s.st_mtime_nsec as u32 },
                dev: s.st_dev as u32,
                ino: s.st_ino as u32,
                uid: s.st_uid,
                gid: s.st_gid,
                size: StatData::stored_size(s.st_size as u64),
            },
        }
    }
}
use fori_core::file_threads as workers;

pub(crate) struct ScanWorkers {
    pub(crate) jobs: usize,
    #[cfg(target_os = "macos")]
    _leader: Option<OwnedFd>,
}

pub(crate) fn scan_workers(layout: &fori_repo::Layout, files: usize) -> ScanWorkers {
    let linked = layout.git_dir != layout.common_dir;
    #[cfg(not(target_os = "macos"))]
    {
        ScanWorkers { jobs: workers(if linked { files / 3 } else { files }) }
    }
    #[cfg(target_os = "macos")]
    {
        let jobs = workers(files);
        let leader = if linked && jobs > 1 { lead_scan(&layout.common_dir) } else { None };
        let jobs = if leader.is_some() && jobs == 4 {
            // Only the elected scan may use the wider budget, and only when
            // there is enough metadata work to keep each helper occupied.
            files.div_ceil(4096).clamp(5, 8)
        } else if !linked || leader.is_some() {
            jobs
        } else {
            1
        };
        ScanWorkers { jobs, _leader: leader }
    }
}

pub(crate) fn listing_workers(layout: &fori_repo::Layout, files: usize) -> ScanWorkers {
    let mut workers = scan_workers(layout, files);
    if cfg!(target_os = "macos") && files >= 32768 && layout.git_dir == layout.common_dir {
        // Listing and metadata waits benefit more than a tracked-only scan.
        workers.jobs = fori_core::threads(6);
    }
    workers
}

#[cfg(target_os = "macos")]
fn lead_scan(common: &std::path::Path) -> Option<OwnedFd> {
    use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
    // Elect one linked scan to use helpers; never take a ref/index lock or
    // wait for another scan. Closing this directory releases the hint.
    let dir = open(common, crate::scan::flags() | OFlags::DIRECTORY, Mode::empty()).ok()?;
    flock(&dir, FlockOperation::NonBlockingLockExclusive).ok()?;
    Some(dir)
}
pub(crate) fn measure(fd: &OwnedFd, name: &[u8]) -> Result<Option<FileStat>> {
    match statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => Ok(Some(s.into())),
        Err(Errno::NOENT | Errno::NOTDIR) => Ok(None),
        Err(e) => Err(Error::io("lstat", path(name), e.into())),
    }
}

/// Divide the output itself, so workers never contend on a result queue and
/// failures are observed in index order. The caller takes the left half.
pub(crate) fn split<L: Send, R: Send>(
    left: impl FnOnce() -> Result<L>,
    right: impl FnOnce() -> Result<R> + Send,
) -> Result<(L, R)> {
    thread::scope(|scope| {
        let job =
            thread::Builder::new().spawn_scoped(scope, right).map_err(|e| Error::io("start stat worker", ".", e))?;
        let first = left();
        let second = job.join().map_err(|_| Error::invalid("stat worker failed"))?;
        Ok((first?, second?))
    })
}
/// A driver can expand and restart the listing before comparing any files.
pub const MATERIALIZED_SPARSE_DIRECTORY: &str = "materialized sparse directory";

/// A collapsed tree is not a file and cannot be listed as an untracked subtree.
pub(crate) fn sparse<H: HashKind>(index: &Index<H>, root: &OwnedFd) -> Result<bool> {
    if index.extension(b"sdir").is_none() {
        return Ok(false);
    }
    let mut cursor = index.cursor();
    let mut stack = Parents::default();
    while let Some(entry) = cursor.advance()? {
        if entry.mode != 0o040000 && !entry.path.ends_with(b"/") {
            continue;
        }
        if entry.mode != 0o040000 || entry.stage != 0 || !entry.flags.skip_worktree {
            return Err(bad());
        }
        let dir = entry.path.strip_suffix(b"/").ok_or_else(bad)?;
        if stack.stat(root, dir)?.is_some() {
            return Err(Error::unsupported(MATERIALIZED_SPARSE_DIRECTORY));
        }
    }
    Ok(true)
}
/// No directory listings requested: decode contiguous ranges directly. Keep
/// missing parents on the stack too, including a symlink in place of a dir.
pub(crate) fn tracked_only<H: HashKind>(
    index: &Index<H>,
    root: &OwnedFd,
    start: usize,
    out: &mut [Option<FileStat>],
    jobs: usize,
    mask: &[bool],
) -> Result<()> {
    if jobs > 1 {
        let n = jobs / 2;
        let mid = out.len() / jobs * n;
        let (a, b) = out.split_at_mut(mid);
        split(
            || tracked_only(index, root, start, a, n, mask),
            || tracked_only(index, root, start + mid, b, jobs - n, mask),
        )?;
        return Ok(());
    }
    let mut cursor = index.cursor();
    cursor.seek(start)?;
    let sparse = index.extension(b"sdir").is_some();
    #[cfg(target_os = "macos")]
    if let Some(flags) = crate::scan::nofollow_any() {
        return probe_anchored(root, out, flags, |n| {
            let n = start + n;
            if cursor.position() != n {
                cursor.seek(n)?;
            }
            let name = cursor.advance_path()?.ok_or_else(|| Error::corrupt("short index"))?;
            Ok(((mask.is_empty() || mask[n]) && (!sparse || !name.ends_with(b"/"))).then_some(name))
        });
    }
    let mut stack = Parents::default();
    for (offset, slot) in out.iter_mut().enumerate() {
        let name = cursor.advance_path()?.ok_or_else(|| Error::corrupt("short index"))?;
        // sparse() validated collapsed directories before starting workers.
        if (mask.is_empty() || mask[start + offset]) && (!sparse || !name.ends_with(b"/")) {
            *slot = stack.stat(root, name)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct ProbeGroup<'a> {
    head: Option<&'a [u8]>,
    start: usize,
    anchor: Option<crate::scan::StatAnchor>,
    retry: bool,
}

#[cfg(target_os = "macos")]
impl ProbeGroup<'_> {
    fn finish<'a>(
        self,
        root: &OwnedFd,
        out: &mut [Option<FileStat>],
        end: usize,
        flags: AtFlags,
        path_at: &mut impl FnMut(usize) -> Result<Option<&'a [u8]>>,
    ) -> Result<()> {
        let Some((anchor, name)) = self.anchor.zip(self.head) else { return Ok(()) };
        if !self.retry && anchor.recheck(root, name, flags).is_some() {
            return Ok(());
        }
        // Do not expose any of the stale group's observations. One ordinary
        // lookup per slot is enough, even when the parent keeps changing.
        drop(anchor);
        let mut fresh = Parents::default();
        for (i, dst) in out[self.start..end].iter_mut().enumerate() {
            *dst = match path_at(self.start + i)? {
                Some(path) => fresh.stat(root, path)?,
                None => None,
            };
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn probe_anchored<'a>(
    root: &OwnedFd,
    out: &mut [Option<FileStat>],
    flags: AtFlags,
    mut path_at: impl FnMut(usize) -> Result<Option<&'a [u8]>>,
) -> Result<()> {
    let parent = |path: &'a [u8]| memchr::memrchr(b'/', path).map(|slash| &path[..slash]);
    let mut direct = Parents::default();
    let mut group = ProbeGroup::default();
    let len = out.len();
    for i in 0..len {
        let path = path_at(i)?;
        let head = path.and_then(parent);
        if head != group.head {
            group.finish(root, out, i, flags, &mut path_at)?;
            group = ProbeGroup { head, start: i, ..ProbeGroup::default() };
            // Only wide sibling runs amortize opening, pinning and rechecking
            // a directory on APFS. Short runs use one rooted stat per path.
            if let Some((head, path)) = head.zip(path)
                && i + 127 < len
                && path_at(i + 127)?.and_then(parent) == Some(head)
            {
                RepoPath::new(path)?;
                group.anchor = crate::scan::open_beneath(root, head)
                    .and_then(|fd| crate::scan::StatAnchor::from_fd(fd.ok()?).ok());
            }
            direct = Parents::default();
        }
        let Some(path) = path else {
            out[i] = None;
            continue;
        };
        if let Some((anchor, head)) = group.anchor.as_ref().zip(head) {
            if group.retry {
                continue;
            }
            RepoPath::new(path)?;
            let name = path.get(head.len() + 1..).ok_or_else(bad)?;
            match statat(&anchor.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(s) => out[i] = Some(s.into()),
                Err(Errno::NOENT | Errno::NOTDIR) => out[i] = None,
                Err(Errno::LOOP) => match direct.stat(root, path) {
                    Ok(stat) => out[i] = stat,
                    Err(_) => group.retry = true,
                },
                Err(_) => group.retry = true,
            }
        } else {
            out[i] = direct.stat(root, path)?;
        }
    }
    group.finish(root, out, len, flags, &mut path_at)
}

#[derive(Default)]
pub(crate) struct Parents {
    prefix: Vec<u8>,
    parents: Vec<(usize, Option<OwnedFd>)>,
}
impl Parents {
    pub(crate) fn stat(&mut self, root: &OwnedFd, path: &[u8]) -> Result<Option<FileStat>> {
        // Opening a directory costs as much as many lookups on APFS. The kernel
        // can refuse links in the whole path; then the walk below decides.
        #[cfg(target_os = "macos")]
        if let Some(flags) = crate::scan::nofollow_any() {
            RepoPath::new(path)?;
            match statat(root, path, flags) {
                Ok(s) => return Ok(Some(s.into())),
                Err(Errno::NOENT | Errno::NOTDIR) => return Ok(None),
                Err(Errno::LOOP) => (),
                Err(e) => return Err(Error::io("lstat", crate::scan::path(path), e.into())),
            }
        }
        let Self { prefix, parents } = self;
        while !path.starts_with(prefix) {
            let (len, _) = parents.pop().ok_or_else(bad)?;
            prefix.truncate(len)
        }
        let mut tail = path.strip_prefix(prefix.as_slice()).ok_or_else(bad)?;
        while let Some(i) = memchr::memchr(b'/', tail) {
            let (name, rest) = tail.split_at(i);
            RepoPath::new(name)?;
            let parent = parents.last().map_or(Some(root), |(_, fd)| fd.as_ref());
            let fd = match parent {
                Some(fd) => child(fd, name)?,
                None => None,
            };
            parents.push((prefix.len(), fd));
            prefix.extend_from_slice(name);
            prefix.push(b'/');
            tail = rest.strip_prefix(b"/").ok_or_else(bad)?
        }
        RepoPath::new(tail)?;
        if let Some(fd) = parents.last().map_or(Some(root), |(_, fd)| fd.as_ref()) {
            return measure(fd, tail);
        }
        Ok(None)
    }
}
fn bad() -> Error {
    Error::corrupt("invalid index path")
}
fn bucket(name: &[u8]) -> usize {
    let hash = name.iter().fold(0u32, |h, &b| h.wrapping_mul(16777619) ^ u32::from(b));
    (hash ^ (hash >> 16)) as usize
}
struct File<'a> {
    name: &'a [u8],
    position: usize,
}
#[derive(Default)]
pub(crate) struct Directory<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) start: usize,
    pub(crate) end: usize,
    folded: bool,
    files: Vec<File<'a>>,
    pub(crate) children: Vec<Directory<'a>>,
}
impl<'a> Directory<'a> {
    /// An index is ordered by complete path. Finish a subtree on the first
    /// nonmatching prefix rather than looking up every component for every file.
    pub(crate) fn build(paths: impl ExactSizeIterator<Item = Result<&'a [u8]>>, sparse: bool) -> Result<Self> {
        Self::build_selected(paths, sparse, |_| true)
    }

    pub(crate) fn build_selected(
        paths: impl ExactSizeIterator<Item = Result<&'a [u8]>>,
        sparse: bool,
        selected: impl Fn(&[u8]) -> bool,
    ) -> Result<Self> {
        let count = paths.len();
        let mut prefix = Vec::new();
        let mut stack = Vec::new();
        let mut dir = Self::default();
        for (position, path) in paths.enumerate() {
            let path = path?;
            if sparse && path.ends_with(b"/") {
                continue;
            }
            while !path.starts_with(&prefix) {
                dir = dir.finish(&mut stack, &mut prefix, position)?
            }
            if !selected(path) {
                continue;
            }
            let mut rest = path.strip_prefix(prefix.as_slice()).ok_or_else(bad)?;
            while let Some(i) = memchr::memchr(b'/', rest) {
                if stack.len() >= 256 {
                    return Err(Error::unsupported("deep worktree"));
                }
                let (name, tail) = rest.split_at(i);
                RepoPath::new(name)?;
                stack.push((prefix.len(), dir));
                dir = Self { name, start: position, ..Self::default() };
                prefix.extend_from_slice(name);
                prefix.push(b'/');
                rest = tail.strip_prefix(b"/").ok_or_else(bad)?
            }
            RepoPath::new(rest)?;
            dir.files.push(File { name: rest, position });
        }
        while !stack.is_empty() {
            dir = dir.finish(&mut stack, &mut prefix, count)?
        }
        dir.end = count;
        Ok(dir)
    }
    fn finish(mut self, stack: &mut Vec<(usize, Self)>, prefix: &mut Vec<u8>, end: usize) -> Result<Self> {
        let (len, mut parent) = stack.pop().ok_or_else(bad)?;
        prefix.truncate(len);
        self.end = end;
        parent.children.push(self);
        Ok(parent)
    }
    /// Accelerate wide, sorted directories with a small table of ordinals.
    /// Always compare the actual name. Four probes followed by binary search
    /// bound collision costs even for deliberately clustered worktree names.
    pub(crate) fn lookup(&self) -> impl Fn(&[u8]) -> Option<usize> + '_ {
        let size = self.files.len().checked_mul(2).and_then(usize::checked_next_power_of_two);
        let table = size
            .filter(|_| !self.folded && self.files.len() >= 32 && self.files.len() < u32::MAX as usize)
            .map(|size| {
                let mut slots = vec![0u32; size];
                for (i, file) in self.files.iter().enumerate() {
                    let start = bucket(file.name);
                    for probe in 0..4 {
                        let slot = &mut slots[start.wrapping_add(probe) & (size - 1)];
                        if *slot == 0 {
                            *slot = (i + 1) as u32;
                            break;
                        }
                    }
                }
                slots
            });
        move |name| {
            if let Some(slots) = &table {
                let start = bucket(name);
                for probe in 0..4 {
                    let slot = slots[start.wrapping_add(probe) & (slots.len() - 1)];
                    let file = self.files.get(slot.checked_sub(1)? as usize)?;
                    if file.name == name {
                        return Some(file.position);
                    }
                }
            }
            self.tracked(name)
        }
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn cached_files(
        &self,
        parent: rustix::fd::BorrowedFd<'_>,
        out: &mut [Option<FileStat>],
        scratch: &mut Vec<u8>,
        flags: AtFlags,
    ) -> bool {
        let base = scratch.len();
        let flags = if base == 0 { AtFlags::SYMLINK_NOFOLLOW } else { flags };
        for file in &self.files {
            let name = if base == 0 {
                file.name
            } else {
                scratch.truncate(base);
                scratch.extend_from_slice(file.name);
                scratch.as_slice()
            };
            out[file.position - self.start] = match statat(parent, name, flags) {
                Ok(st) => Some(st.into()),
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => None,
                Err(_) => return false,
            };
        }
        scratch.truncate(base);
        true
    }
    pub(crate) fn tracked(&self, name: &[u8]) -> Option<usize> {
        self.files
            .binary_search_by(|f| {
                if self.folded {
                    f.name.iter().map(u8::to_ascii_lowercase).cmp(name.iter().copied())
                } else {
                    f.name.cmp(name)
                }
            })
            .ok()
            .map(|i| self.files[i].position)
    }
    pub(crate) fn child_lookup(&self, fold: bool) -> impl Fn(&[u8]) -> bool + '_ {
        // Keep children in index order for slot ranges. Sort only borrowed names for the listing.
        let cmp = |a: &[u8], b: &[u8]| a.iter().map(u8::to_ascii_lowercase).cmp(b.iter().map(u8::to_ascii_lowercase));
        let folded = (fold && self.children.len() >= 32).then(|| {
            let mut names: Vec<_> = self.children.iter().map(|d| d.name).collect();
            names.sort_unstable_by(|a, b| cmp(a, b));
            names
        });
        move |name| {
            if let Some(names) = &folded {
                names.binary_search_by(|n| cmp(n, name)).is_ok()
            } else if fold {
                self.children.iter().any(|d| d.name.eq_ignore_ascii_case(name))
            } else {
                self.children
                    .binary_search_by(|d| {
                        fori_diff::base_name_compare(d.name, fori_diff::DIRECTORY, name, fori_diff::DIRECTORY)
                    })
                    .is_ok()
            }
        }
    }
    pub(crate) fn stat_selected(
        &mut self,
        fd: &OwnedFd,
        out: &mut [Option<FileStat>],
        prefix: &mut Vec<u8>,
        scope: crate::ScanScope<'_>,
        fold: bool,
    ) -> Result<()> {
        let len = prefix.len();
        // A listing has no slots: it needs names only.
        let files = if out.is_empty() { &[][..] } else { &self.files };
        let mask = scope.mask();
        for file in files {
            let selected = if mask.is_empty() {
                if len != 0 {
                    prefix.push(b'/');
                }
                prefix.extend_from_slice(file.name);
                let take = scope.tracked(prefix);
                prefix.truncate(len);
                take
            } else {
                mask[file.position]
            };
            if selected {
                out[file.position - self.start] = measure(fd, file.name)?;
            }
        }
        self.fold(fold);
        Ok(())
    }

    pub(crate) fn stat(&mut self, fd: &OwnedFd, out: &mut [Option<FileStat>], fold: bool, budget: usize) -> Result<()> {
        if !out.is_empty() {
            let jobs = budget.min(workers(self.files.len()));
            measure_files(fd, &self.files, self.start, out, jobs)?;
        }
        self.fold(fold);
        Ok(())
    }

    fn fold(&mut self, fold: bool) {
        if fold && self.files.iter().any(|f| f.name.iter().any(u8::is_ascii_uppercase)) {
            self.folded = true;
            self.files.sort_unstable_by(|a, b| {
                a.name.iter().map(u8::to_ascii_lowercase).cmp(b.name.iter().map(u8::to_ascii_lowercase))
            })
        }
    }
}
#[test]
fn wide_lookup_collisions() -> Result<()> {
    // 64 tracked entries put the first bucket at the end of a 128-slot
    // table. Force wraparound, probe exhaustion, and colliding misses.
    let mut names: Vec<_> =
        (0..65536).map(|i| format!("file-{i}")).filter(|s| bucket(s.as_bytes()) & 127 == 127).take(128).collect();
    names.sort_unstable();
    assert_eq!(names.len(), 128);
    let dir = Directory::build(names.iter().step_by(2).map(|s| Ok(s.as_bytes())), false)?;
    let lookup = dir.lookup();
    for (i, name) in names.iter().enumerate().rev() {
        assert_eq!(lookup(name.as_bytes()), (i % 2 == 0).then_some(i / 2));
    }
    Ok(())
}

fn measure_files(
    fd: &OwnedFd,
    files: &[File<'_>],
    base: usize,
    out: &mut [Option<FileStat>],
    jobs: usize,
) -> Result<()> {
    if jobs > 1 {
        let n = jobs / 2;
        let (a, b) = files.split_at(files.len() / jobs * n);
        let mid = b.first().ok_or_else(bad)?.position;
        let (l, r) = out.split_at_mut(mid - base);
        split(|| measure_files(fd, a, base, l, n), || measure_files(fd, b, mid, r, jobs - n))?;
    } else {
        for f in files {
            out[f.position - base] = measure(fd, f.name)?
        }
    }
    Ok(())
}
