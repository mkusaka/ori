use fori_core::{Error, HashKind, RepoPath, Result, threads};
use fori_index::{Index, StatData, Timestamp};
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, statat},
    io::Errno,
};
use std::{collections::BTreeMap, ffi::OsStr, ops::Range, os::unix::ffi::OsStrExt, path::Path, thread};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub stat: StatData,
    pub mode: u32,
}
struct File {
    name: Range<usize>,
    position: usize,
    actual: Option<FileStat>,
    gitlink: bool,
}
#[derive(Default)]
pub(crate) struct Directory {
    names: Vec<u8>,
    files: Vec<File>,
    pub(crate) children: BTreeMap<Vec<u8>, Directory>,
}
impl Directory {
    pub(crate) fn build<H: HashKind>(index: &Index<H>) -> Result<Self> {
        if index.extension(b"link").is_some() || index.extension(b"sdir").is_some() {
            return Err(Error::unsupported("split or sparse worktree scan"));
        }
        let mut root = Self::default();
        let mut cursor = index.cursor();
        for position in 0..index.len() {
            let e = cursor.advance()?.ok_or_else(|| Error::corrupt("index cursor"))?;
            let mut path = RepoPath::new(e.path)?.as_bytes();
            let mut dir = &mut root;
            let mut depth = 0;
            while let Some(i) = memchr::memchr(b'/', path) {
                depth += 1;
                if depth > 256 {
                    return Err(Error::unsupported("deep worktree"));
                }
                let (name, rest) = path.split_at(i);
                path = rest.strip_prefix(b"/").ok_or_else(|| Error::invalid("directory"))?;
                let key = name;
                if !dir.children.contains_key(key) {
                    dir.children.insert(key.to_owned(), Self::default());
                }
                dir = dir.children.get_mut(key).ok_or_else(|| Error::corrupt("directory index"))?;
            }
            let start = dir.names.len();
            dir.names.extend_from_slice(path);
            let name = start..dir.names.len();
            dir.files.push(File { name, position, actual: None, gitlink: e.mode == 0o160000 });
        }
        Ok(root)
    }
    pub(crate) fn tracked(&self, name: &[u8]) -> Option<bool> {
        self.files.binary_search_by(|f| self.names[f.name.clone()].cmp(name)).ok().map(|i| self.files[i].gitlink)
    }
    pub(crate) fn stat(&mut self, fd: &OwnedFd, out: &mut [Option<FileStat>], fold: bool) -> Result<()> {
        let names = &self.names;
        let workers = threads(self.files.len() / 512);
        if workers <= 1 {
            measure(fd, names, &mut self.files)?
        } else {
            let chunk = self.files.len().div_ceil(workers);
            thread::scope(|scope| -> Result<()> {
                let mut jobs = Vec::new();
                for files in self.files.chunks_mut(chunk) {
                    jobs.push(
                        thread::Builder::new()
                            .spawn_scoped(scope, move || measure(fd, names, files))
                            .map_err(|e| Error::io("start stat worker", ".", e))?,
                    )
                }
                for job in jobs {
                    job.join().map_err(|_| Error::invalid("stat worker failed"))??
                }
                Ok(())
            })?
        }
        for f in &self.files {
            out[f.position] = f.actual
        }
        if fold {
            self.names.make_ascii_lowercase();
            let names = &self.names;
            self.files.sort_unstable_by(|a, b| names[a.name.clone()].cmp(&names[b.name.clone()]))
        }
        Ok(())
    }
}
fn measure(fd: &OwnedFd, names: &[u8], files: &mut [File]) -> Result<()> {
    for file in files {
        let name = &names[file.name.clone()];
        let s = match statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => s,
            Err(Errno::NOENT | Errno::NOTDIR) => continue,
            Err(e) => return Err(Error::io("lstat", Path::new(OsStr::from_bytes(name)), e.into())),
        };
        file.actual = Some(FileStat::from(s));
    }
    Ok(())
}
impl From<rustix::fs::Stat> for FileStat {
    // stat field widths differ between macOS and Linux.
    #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
    fn from(s: rustix::fs::Stat) -> Self {
        Self {
            mode: u32::from(s.st_mode),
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
