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

pub(crate) fn scan_workers(repo: &fori_repo::Repository, files: usize) -> usize {
    // Linked checkouts commonly run in parallel. Leave small scans to the caller
    // while keeping the normal worker budget for large scans.
    let files = if repo.layout.git_dir == repo.layout.common_dir { files } else { files / 3 };
    workers(files)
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
) -> Result<()> {
    if jobs > 1 {
        let n = jobs / 2;
        let mid = out.len() / jobs * n;
        let (a, b) = out.split_at_mut(mid);
        split(|| tracked_only(index, root, start, a, n), || tracked_only(index, root, start + mid, b, jobs - n))?;
        return Ok(());
    }
    let mut cursor = index.cursor();
    cursor.seek(start)?;
    let mut stack = Parents::default();
    let sparse = index.extension(b"sdir").is_some();
    for slot in out {
        let name = cursor.advance_path()?.ok_or_else(|| Error::corrupt("short index"))?;
        // sparse() validated collapsed directories before starting workers.
        if !sparse || !name.ends_with(b"/") {
            *slot = stack.stat(root, name)?;
        }
    }
    Ok(())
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
        for file in &self.files {
            scratch.truncate(base);
            scratch.extend_from_slice(file.name);
            out[file.position - self.start] = match statat(parent, scratch.as_slice(), flags) {
                Ok(st) => Some(st.into()),
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => None,
                Err(_) => return false,
            };
        }
        scratch.truncate(base);
        true
    }
    fn tracked(&self, name: &[u8]) -> Option<usize> {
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
    pub(crate) fn has_child(&self, name: &[u8], fold: bool) -> bool {
        if fold {
            self.children.iter().any(|d| d.name.eq_ignore_ascii_case(name))
        } else {
            self.children
                .binary_search_by(|d| {
                    fori_diff::base_name_compare(d.name, fori_diff::DIRECTORY, name, fori_diff::DIRECTORY)
                })
                .is_ok()
        }
    }
    pub(crate) fn stat(&mut self, fd: &OwnedFd, out: &mut [Option<FileStat>], fold: bool, budget: usize) -> Result<()> {
        let jobs = budget.min(workers(self.files.len()));
        measure_files(fd, &self.files, self.start, out, jobs)?;
        if fold && self.files.iter().any(|f| f.name.iter().any(u8::is_ascii_uppercase)) {
            self.folded = true;
            self.files.sort_unstable_by(|a, b| {
                a.name.iter().map(u8::to_ascii_lowercase).cmp(b.name.iter().map(u8::to_ascii_lowercase))
            })
        }
        Ok(())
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
