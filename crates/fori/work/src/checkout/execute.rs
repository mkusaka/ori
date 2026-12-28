use super::Plan;
use crate::scan::{flags, path};
use fori_core::{Error, HashKind, RepoPath, Result};
use fori_diff::Item;
use fori_index::StatData;
use fori_repo::Config;
use rustix::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};
use std::{fs::File, io::Write, path::Path};

/// The only pathname opened relative to the process is the worktree itself.
/// A component replaced by a link can never redirect a later unlink or create.
pub struct Worktree {
    root: OwnedFd,
    symlinks: bool,
    workers: usize,
    threshold: usize,
}

type WriteSet<'a, H> = [(RepoPath<'a>, Item<H>)];

/// A command can lend a page of object data for exactly the duration of the
/// scoped writes. Only a successful writer produces a completion token.
pub struct BatchWriter<'a, H: HashKind> {
    tree: &'a Worktree,
    files: &'a WriteSet<'a, H>,
    stats: &'a mut [StatData],
    workers: usize,
}

pub struct Written(());

impl<H: HashKind> BatchWriter<'_, H> {
    pub fn write(self, bodies: &[impl AsRef<[u8]> + Sync]) -> Result<Written> {
        if bodies.len() != self.files.len() {
            return Err(Error::invalid("checkout batch length"));
        }
        self.tree.write_batch(self.files, bodies, self.stats, self.workers)?;
        Ok(Written(()))
    }
}

impl Worktree {
    pub fn open(root: &Path, config: &Config) -> Result<Self> {
        let root = fs::open(root, flags() | OFlags::DIRECTORY, Mode::empty())
            .map_err(|e| Error::io("open worktree", root, e.into()))?;
        let count = config.integer("checkout.workers", 1)?;
        let workers = if count < 1 { usize::MAX } else { usize::try_from(count).unwrap_or(usize::MAX) };
        let threshold = usize::try_from(config.integer("checkout.thresholdforparallelism", 100)?).unwrap_or(0);
        Ok(Self { root, symlinks: config.boolean("core.symlinks", true)?, workers, threshold })
    }

    fn at<T>(
        &self,
        name: &[u8],
        op: impl FnOnce(BorrowedFd<'_>, &[u8]) -> rustix::io::Result<T>,
    ) -> rustix::io::Result<T> {
        let mut parent = None::<OwnedFd>;
        let mut parts = name.split(|&b| b == b'/');
        let leaf = parts.next_back().ok_or(Errno::INVAL)?;
        for part in parts {
            let fd = parent.as_ref().unwrap_or(&self.root);
            parent = Some(fs::openat(fd, part, flags() | OFlags::DIRECTORY, Mode::empty())?);
        }
        op(parent.as_ref().unwrap_or(&self.root).as_fd(), leaf)
    }

    /// Observe the same leaf that `execute` will address. A blocking parent
    /// isn't a missing file: the driver must plan its removal separately.
    pub fn stat(&self, name: RepoPath<'_>) -> Result<Option<crate::FileStat>> {
        let bytes = name.as_bytes();
        match self.at(bytes, |dir, leaf| fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)) {
            Ok(stat) => Ok(Some(stat.into())),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(Error::io("inspect checkout path", path(bytes), e.into())),
        }
    }

    fn remove(&self, name: &[u8], prune: bool) -> Result<()> {
        let result = self.at(name, |dir, leaf| match fs::unlinkat(dir, leaf, AtFlags::empty()) {
            Err(Errno::ISDIR | Errno::PERM) => fs::unlinkat(dir, leaf, AtFlags::REMOVEDIR),
            other => other,
        });
        match result {
            Ok(()) => (),
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(()),
            Err(e) => return Err(Error::io("remove", path(name), e.into())),
        }
        if !prune {
            return Ok(());
        }
        let mut parent = name;
        while let Some(i) = parent.iter().rposition(|&b| b == b'/') {
            let Some(prefix) = parent.get(..i) else { break };
            if self.at(prefix, |dir, leaf| fs::unlinkat(dir, leaf, AtFlags::REMOVEDIR)).is_err() {
                break;
            }
            parent = prefix;
        }
        Ok(())
    }

    fn mkdir(&self, name: &[u8]) -> Result<()> {
        self.at(name, |dir, leaf| match fs::mkdirat(dir, leaf, Mode::from_raw_mode(0o777)) {
            Err(Errno::EXIST) => fs::openat(dir, leaf, flags() | OFlags::DIRECTORY, Mode::empty()).map(drop),
            result => result,
        })
        .map_err(|e| Error::io("create directory", path(name), e.into()))
    }

    fn write(&self, name: &[u8], mode: u32, data: &[u8]) -> Result<StatData> {
        if mode == 0o160000 {
            self.mkdir(name)?;
            return Ok(StatData::default());
        }
        if self.symlinks && mode == 0o120000 {
            self.at(name, |dir, leaf| fs::symlinkat(data, dir, leaf))
                .map_err(|e| Error::io("create symbolic link", path(name), e.into()))?;
            // There is no portable open descriptor for the new link. Force
            // validation instead of caching the stat of a possible replacement.
            return Ok(StatData::default());
        }
        let perms = Mode::from_raw_mode(if mode == 0o100755 { 0o777 } else { 0o666 });
        let create = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let fd = self
            .at(name, |dir, leaf| fs::openat(dir, leaf, create, perms))
            .map_err(|e| Error::io("create file", path(name), e.into()))?;
        let mut file = File::from(fd);
        file.write_all(data).map_err(|e| Error::io("write file", path(name), e))?;
        let metadata = file.metadata().map_err(|e| Error::io("stat file", path(name), e))?;
        fori_core::close(file).map_err(|e| Error::io("close file", path(name), e))?;
        Ok(StatData::from(&metadata))
    }

    fn write_batch<H: HashKind>(
        &self,
        files: &WriteSet<'_, H>,
        bodies: &[impl AsRef<[u8]> + Sync],
        stats: &mut [StatData],
        workers: usize,
    ) -> Result<()> {
        if workers > 1 && files.len() > 1 {
            let mid = files.len() / 2;
            let (a, b) = files.split_at(mid);
            let (left, right) = bodies.split_at(mid);
            let (x, y) = stats.split_at_mut(mid);
            crate::tracked::split(
                || self.write_batch(a, left, x, workers / 2),
                || self.write_batch(b, right, y, workers.div_ceil(2)),
            )?;
        } else {
            for (((name, item), body), stat) in files.iter().zip(bodies).zip(stats) {
                *stat = self.write(name.as_bytes(), item.mode, body.as_ref())?;
            }
        }
        Ok(())
    }

    /// `load` reads by pack and converts in request order, never on writer threads.
    /// The caller publishes stats only after every batch has succeeded.
    pub fn execute<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        mut load: impl FnMut(&WriteSet<'_, H>) -> Result<Vec<Vec<u8>>>,
    ) -> Result<Vec<StatData>> {
        self.execute_pages(plan, |files, writer| writer.write(&load(files)?))
    }

    pub fn execute_pages<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        mut load: impl FnMut(&WriteSet<'_, H>, BatchWriter<'_, H>) -> Result<Written>,
    ) -> Result<Vec<StatData>> {
        if plan.files.iter().any(|(_, item)| !matches!(item.mode, 0o100644 | 0o100755 | 0o120000 | 0o160000)) {
            return Err(Error::unsupported("checkout file mode"));
        }
        let mut stats = vec![StatData::default(); plan.files.len()];
        for name in &plan.removals {
            let deleted = plan.files.binary_search_by_key(name, |(path, _)| *path).is_err();
            self.remove(name.as_bytes(), deleted)?;
        }
        for name in &plan.directories {
            self.mkdir(name.as_bytes())?;
        }
        let workers =
            if plan.files.len() < self.threshold { 1 } else { fori_core::threads(plan.files.len()).min(self.workers) };
        for (files, out) in plan.files.chunks(128).zip(stats.chunks_mut(128)) {
            load(files, BatchWriter { tree: self, files, stats: out, workers })?;
        }
        Ok(stats)
    }
}
