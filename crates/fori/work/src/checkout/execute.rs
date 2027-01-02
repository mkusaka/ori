use super::{Plan, order};
use crate::scan::{flags, path};
use fori_core::{Error, HashKind, Id, RepoPath, Result};
use fori_diff::Item;
use fori_index::StatData;
use fori_repo::Config;
use rustix::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};
use std::{fs::File, io::Write, os::unix::fs::MetadataExt, path::Path, sync::OnceLock};

type Retired = OnceLock<super::preimages::Identity>;

/// The only pathname opened relative to the process is the worktree itself.
/// A component replaced by a link can never redirect a later unlink or create.
pub struct Worktree {
    root: OwnedFd,
    preimages: Option<super::preimages::Preimages>,
    clean_replacements: Vec<Retired>,
    directory_aliases: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    cwd: fs::Stat,
    symlinks: bool,
    ignore_case: bool,
    cloning: bool,
    bulk: bool,
    precompose: fori_repo::Precompose,
    workers: Option<usize>,
    population_workers: usize,
    threshold: usize,
}

type WriteSet<'a, H> = [(RepoPath<'a>, Item<H>)];

fn checkout_writer_lease() -> Option<OwnedFd> {
    let uid = rustix::process::geteuid().as_raw();
    // Use the system temporary directory, not a per-process TMPDIR. The
    // private directory itself is the lease; neither abort nor exit leaves a held lock.
    let tmp = fs::open("/tmp", (flags() - OFlags::NOFOLLOW) | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let name = format!("fori-checkout-writers-{uid}");
    match fs::mkdirat(&tmp, &name, Mode::from_raw_mode(0o700)) {
        Ok(()) | Err(Errno::EXIST) => (),
        Err(_) => return None,
    }
    let dir = fs::openat(&tmp, &name, flags() | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let stat = fs::fstat(&dir).ok()?;
    if stat.st_uid != uid || stat.st_mode & 0o777 != 0o700 {
        return None;
    }
    fs::flock(&dir, fs::FlockOperation::NonBlockingLockExclusive).ok()?;
    Some(dir)
}

#[test]
fn collision_keys_share_lowercase_paths() -> Result<()> {
    let tree = Worktree::open(Path::new("."), &Config::default())?;
    let key = tree.collision_key(RepoPath::new(b"dir/file")?);
    assert!(matches!(key, std::borrow::Cow::Borrowed(_)));
    assert_eq!(key, tree.collision_key(RepoPath::new(b"Dir/FILE")?));
    Ok(())
}

fn inspect(
    fd: OwnedFd,
    name: &mut Vec<u8>,
    removing: &mut impl FnMut(&[u8], crate::FileStat) -> bool,
    disconnect: Option<fs::FileType>,
    depth: u8,
    precompose: fori_repo::Precompose,
) -> Result<bool> {
    if depth >= 128 {
        return Err(Error::unsupported("checkout directory nesting"));
    }
    let dir = fs::Dir::read_from(&fd).map_err(|e| Error::io("inspect directory", path(name), e.into()))?;
    let prefix = name.len();
    super::observe::all(&mut (dir, name, removing, String::new()), |(dir, name, removing, scratch)| {
        let Some(entry) = dir.read() else { return Ok(None) };
        let entry = entry.map_err(|e| Error::io("read directory", path(name), e.into()))?;
        let child = entry.file_name().to_bytes();
        if matches!(child, b"." | b"..") {
            return Ok(Some(true));
        }
        if child.eq_ignore_ascii_case(b".git") {
            if let Some(expected) = disconnect
                && depth == 0
                && child == b".git"
            {
                let st = fs::statat(&fd, child, AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(|e| Error::io("inspect gitfile", path(name), e.into()))?;
                if fs::FileType::from_raw_mode(st.st_mode) == expected {
                    return Ok(Some(true));
                }
            }
            return Ok(Some(false));
        }
        name.truncate(prefix);
        name.push(b'/');
        name.extend_from_slice(precompose.name(child, scratch));
        let st =
            fs::statat(&fd, child, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| Error::io("stat", path(name), e.into()))?;
        if fs::FileType::from_raw_mode(st.st_mode) == fs::FileType::Directory {
            let Some(next) = crate::scan::child(&fd, child)? else { return Ok(Some(false)) };
            let size = name.len();
            if !inspect(next, name, *removing, None, depth + 1, precompose)? {
                return Ok(Some(false));
            }
            name.truncate(size);
        }
        Ok(Some(removing(name, st.into())))
    })
}

/// A command can lend a page of object data for exactly the duration of the
/// scoped writes. Only a successful writer produces a completion token.
pub struct BatchWriter<'a, H: HashKind> {
    tree: &'a Worktree,
    directories: &'a std::collections::HashSet<Vec<u8>>,
    files: &'a WriteSet<'a, H>,
    stats: &'a mut [StatData],
    workers: usize,
    failures: Vec<Error>,
}

pub struct Written(Vec<Error>);

// Keep adjacent siblings together when a nearby directory boundary
// permits it. One very large directory must still use all writers.
fn cut<H: HashKind>(files: &WriteSet<'_, H>, workers: usize) -> usize {
    let middle = files.len() / workers * (workers / 2);
    let boundary = |i: usize| {
        let Some((a, b)) = i.checked_sub(1).and_then(|p| files.get(p).zip(files.get(i))) else { return false };
        directory(a.0.as_bytes()) != directory(b.0.as_bytes())
    };
    for d in 0..=files.len() / 8 {
        if let Some(left) = middle.checked_sub(d).filter(|&i| boundary(i)) {
            return left;
        }
        if boundary(middle + d) {
            return middle + d;
        }
    }
    middle
}

#[test]
fn pages_and_workers_prefer_sibling_runs() -> Result<()> {
    let tree = Worktree::open(Path::new("."), &Config::default())?;
    let names = ["a/0", "a/1", "a/2", "a/3", "a/4", "a/5", "a/6", "b/0", "b/1", "b/2", "b/3", "b/4"];
    let mut plan = Plan::<fori_core::Sha1> {
        files: Vec::new(),
        directories: Vec::new(),
        removals: Vec::new(),
        expected: Vec::new(),
        prune_only: Vec::new(),
        edits: Vec::new(),
    };
    for name in names {
        plan.files.push((RepoPath::new(name.as_bytes())?, Item { mode: 0o100644, id: fori_core::Id::null() }));
    }
    assert_eq!(cut(&plan.files, 2), 7);
    let unset = Config::default();
    let automatic = Worktree::open(Path::new("."), &unset)?;
    assert_eq!(automatic.writers(511), 1);
    let expected = if cfg!(target_os = "macos") { fori_core::threads(4) } else { 1 };
    assert_eq!(automatic.writers(512), expected);
    assert_eq!(automatic.writers(2000), expected);
    assert_eq!(automatic.writers(15000), expected);
    assert_eq!(Worktree::open(Path::new("."), &unset)?.initial_population(&unset, 4).writers(512), 4);
    assert_eq!(Worktree::open(Path::new("."), &unset)?.initial_population(&unset, 2).writers(512), 2);
    assert_eq!(Worktree::open(Path::new("."), &unset)?.initial_population(&unset, 1).writers(512), 1);
    let mut config = Config::default();
    config.parse(
        fori_repo::Source { scope: fori_repo::Scope::Local, file: None },
        b"[checkout]\nworkers = 2\nthresholdForParallelism = 12\n",
    )?;
    let parallel = Worktree::open(Path::new("."), &config)?.initial_population(&config, 1);
    assert_eq!(parallel.writers(11), 1);
    assert_eq!(parallel.writers(12), 2);
    let threads = std::sync::Mutex::new(std::collections::HashSet::new());
    parallel.execute_pages(
        &plan,
        |_| {},
        |_, writer| {
            let Written(errors) = writer.populate(&|files, _| {
                threads.lock().map_err(|_| Error::invalid("worker lock"))?.insert(std::thread::current().id());
                Ok(Written(
                    files.iter().map(|(path, _)| Error::invalid(String::from_utf8_lossy(path.as_bytes()))).collect(),
                ))
            })?;
            assert_eq!(errors.len(), names.len());
            for (error, name) in errors.iter().zip(names) {
                assert!(error.to_string().contains(name));
            }
            Ok(Written(Vec::new()))
        },
    )?;
    assert_eq!(threads.into_inner().map_err(|_| Error::invalid("worker lock"))?.len(), 2);
    let mut pages = Vec::new();
    tree.execute_sized(
        &plan,
        8,
        |_| {},
        |files, _| {
            pages.push(files.len());
            Ok(Written(Vec::new()))
        },
    )?;
    assert_eq!(pages, [7, 5]);
    Ok(())
}

fn directory(name: &[u8]) -> &[u8] {
    name.iter().rposition(|&b| b == b'/').and_then(|i| name.get(..i)).unwrap_or_default()
}

impl<H: HashKind> BatchWriter<'_, H> {
    fn populate(
        self,
        load: &(impl Fn(&WriteSet<'_, H>, BatchWriter<'_, H>) -> Result<Written> + Sync),
    ) -> Result<Written> {
        if self.workers == 1 || self.files.len() < self.workers {
            return load(self.files, self);
        }
        let middle = cut(self.files, self.workers);
        let (a, b) = self.files.split_at(middle);
        let (x, y) = self.stats.split_at_mut(middle);
        let right = Self { files: b, stats: y, workers: self.workers.div_ceil(2), failures: Vec::new(), ..self };
        let left = Self { files: a, stats: x, workers: self.workers / 2, ..self };
        let (mut first, second) = crate::tracked::split(|| left.populate(load), || right.populate(load))?;
        first.0.extend(second.0);
        Ok(first)
    }

    /// Flush an oversized prefix without retaining all streamed blobs until
    /// the end of a page. Return the writer for the remaining suffix only.
    pub fn write_prefix(mut self, bodies: &[impl AsRef<[u8]> + Sync]) -> Result<Self> {
        let bad = || Error::invalid("checkout batch length");
        let (files, rest) = super::order::prefix(self.files, bodies.len()).ok_or_else(bad)?;
        let (stats, remaining) = self.stats.split_at_mut_checked(bodies.len()).ok_or_else(bad)?;
        let error = self.tree.write_batch(files, bodies, stats, self.workers, self.directories)?;
        self.failures.extend(error);
        self.files = rest;
        self.stats = remaining;
        Ok(self)
    }

    /// Keep delayed slots empty until the process reports them available.
    pub fn write_ready(self, bodies: &[impl AsRef<[u8]> + Sync], delayed: &[usize]) -> Result<Written> {
        fori_core::check_interrupt();
        if delayed.is_empty() {
            return self.write(bodies);
        }
        if bodies.len() != self.files.len() {
            return Err(Error::invalid("checkout batch length"));
        }
        let mut start = 0;
        let mut failures = self.failures;
        for end in delayed.iter().copied().chain(std::iter::once(bodies.len())) {
            let range = start..end;
            let bad = || Error::invalid("delayed checkout slot");
            let files = self.files.get(range.clone()).ok_or_else(bad)?;
            let data = bodies.get(range.clone()).ok_or_else(bad)?;
            let stats = self.stats.get_mut(range).ok_or_else(bad)?;
            let error = self.tree.write_batch(files, data, stats, self.workers, self.directories)?;
            failures.extend(error);
            start = end.saturating_add(1);
        }
        Ok(Written(failures))
    }
    pub fn write(self, bodies: &[impl AsRef<[u8]> + Sync]) -> Result<Written> {
        if bodies.len() != self.files.len() {
            return Err(Error::invalid("checkout batch length"));
        }
        Ok(Written(self.write_prefix(bodies)?.failures))
    }
}

impl Worktree {
    /// A clone keeps a directory when a tree symlink aliases it and
    /// reports collisions only after checking actual disk identities.
    pub fn for_clone(mut self) -> Self {
        self.cloning = true;
        // A clone may explicitly disable ignoreCase for attribute matching
        // even on a case-insensitive volume. Detect aliasing independently;
        // replace_alias still verifies the actual file identities.
        if !self.ignore_case
            && let (Ok(a), Ok(b)) = (
                fs::statat(&self.root, ".git", AtFlags::SYMLINK_NOFOLLOW),
                fs::statat(&self.root, ".GIT", AtFlags::SYMLINK_NOFOLLOW),
            )
        {
            self.ignore_case = (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino);
        }
        self
    }

    /// Initial population has no removals or already-installed files. Amortize
    /// worker startup across larger contiguous runs, respecting explicit limits.
    pub fn initial_population(mut self, config: &Config, workers: usize) -> Self {
        self.bulk = true;
        self.population_workers = workers.max(1);
        if config.get("checkout.workers").is_none() && config.get("checkout.thresholdforparallelism").is_none() {
            self.threshold = 100;
        }
        self
    }

    pub fn open(root: &Path, config: &Config) -> Result<Self> {
        Self::open_root(root, config, flags())
    }

    /// Follow the caller's directory operand, then address all entries relative
    /// to the pinned directory with the usual no-follow checks.
    pub fn open_prefix(root: &Path, config: &Config) -> Result<Self> {
        Self::open_root(root, config, flags() - OFlags::NOFOLLOW)
    }

    fn open_root(root: &Path, config: &Config, flags: OFlags) -> Result<Self> {
        let root = fs::open(root, flags | OFlags::DIRECTORY, Mode::empty())
            .map_err(|e| Error::io("open worktree", root, e.into()))?;
        let workers = if config.get("checkout.workers").is_some() {
            let count = config.integer("checkout.workers", 1)?;
            Some(if count < 1 { fori_core::threads(usize::MAX) } else { usize::try_from(count).unwrap_or(usize::MAX) })
        } else {
            None
        };
        let default_threshold = if workers.is_some() { 100 } else { 512 };
        let threshold =
            usize::try_from(config.integer("checkout.thresholdforparallelism", default_threshold)?).unwrap_or(0);
        let cwd = fs::stat(".").map_err(|e| Error::io("stat current directory", ".", e.into()))?;
        Ok(Self {
            root,
            preimages: None,
            clean_replacements: Vec::new(),
            directory_aliases: Default::default(),
            cwd,
            symlinks: config.boolean("core.symlinks", true)?,
            ignore_case: config.boolean("core.ignorecase", false)?,
            cloning: false,
            bulk: false,
            precompose: fori_repo::Precompose::new(config)?,
            workers,
            population_workers: 1,
            threshold,
        })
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
        self.candidates(false)(name)
    }

    /// Check for late additions before removing any siblings. Creation is still exclusive.
    pub fn verify_absent(&self, names: &[RepoPath<'_>]) -> Result<()> {
        let mut probe = self.candidates(true);
        for &name in names {
            if probe(name)?.is_some() {
                return Err(Error::invalid(format!(
                    "path '{}' appeared during checkout",
                    String::from_utf8_lossy(name.as_bytes())
                )));
            }
        }
        Ok(())
    }

    /// Share a no-follow parent only within a read-only planning pass.
    /// Disable reuse if a filter or recursive checkout can change the tree.
    pub fn candidates<'a>(&self, reuse: bool) -> impl FnMut(RepoPath<'a>) -> Result<Option<crate::FileStat>> {
        let mut parent = None;
        let mut missing = b"".as_slice();
        move |name| {
            let bytes = name.as_bytes();
            if !missing.is_empty() && bytes.starts_with(missing) {
                return Ok(None);
            }
            // One call instead of opening each parent. Anything but a file or
            // its absence is looked at again below, which gives the exact error.
            #[cfg(target_os = "macos")]
            if let Some(flags) = crate::scan::nofollow_any() {
                match fs::statat(&self.root, bytes, flags) {
                    Ok(stat) => return Ok(Some(stat.into())),
                    Err(Errno::NOENT) => return Ok(None),
                    Err(_) => (),
                }
            }
            let result = match self.sibling(bytes, &mut parent) {
                Ok((dir, leaf)) => fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW),
                Err(Errno::NOENT) if reuse => {
                    missing = bytes.get(..=directory(bytes).len()).ok_or_else(|| Error::invalid("checkout parent"))?;
                    return Ok(None);
                }
                Err(e) => Err(e),
            };
            if !reuse {
                parent = None;
            }
            match result {
                Ok(stat) => Ok(Some(stat.into())),
                Err(Errno::NOENT) => Ok(None),
                Err(e) => Err(Error::io("inspect checkout path", path(bytes), e.into())),
            }
        }
    }

    /// Locate the first non-directory parent without following it. Only a
    /// forced checkout may replace such a component with a directory.
    pub fn blocker<'a>(&self, name: RepoPath<'a>) -> Result<Option<RepoPath<'a>>> {
        let bytes = name.as_bytes();
        for (i, _) in bytes.iter().enumerate().filter(|(_, b)| **b == b'/') {
            let (prefix, _) = bytes.split_at_checked(i).ok_or_else(|| Error::invalid("checkout prefix"))?;
            let parent = RepoPath::new(prefix)?;
            match self.stat(parent)? {
                Some(file) if file.mode & 0o170000 != 0o040000 => return Ok(Some(parent)),
                None => break,
                _ => (),
            }
        }
        Ok(None)
    }

    /// Consult ignore files only for an actual obstruction. A directory
    /// excluded by its parent cannot re-include children from below.
    pub fn ignored(&self, global: &fori_repo::Ignore, name: RepoPath<'_>, directory: bool) -> Result<bool> {
        self.ignored_with(global, name, directory, |_, _| Ok(()))
    }

    /// Include absent layers: a newly created .gitignore can undo an inherited match.
    pub fn ignored_with(
        &self,
        global: &fori_repo::Ignore,
        name: RepoPath<'_>,
        directory: bool,
        mut observe: impl FnMut(&[u8], Option<&[u8]>) -> Result<()>,
    ) -> Result<bool> {
        let bytes = name.as_bytes();
        let mut rules = global.clone();
        let mut parent = None::<OwnedFd>;
        let mut base = b"".as_slice();
        let mut components = bytes.split(|&b| b == b'/').peekable();
        while let Some(part) = components.next() {
            let fd = parent.as_ref().unwrap_or(&self.root);
            let contents = crate::scan::read_ignore(fd.as_fd())?;
            observe(base, contents.as_deref())?;
            if let Some(contents) = contents {
                rules.push(base, path(base).join(".gitignore"), &contents);
            }
            let last = components.peek().is_none();
            let length = base.len().saturating_add(usize::from(!base.is_empty())).saturating_add(part.len());
            base = bytes.get(..length).ok_or_else(|| Error::invalid("checkout prefix"))?;
            if rules.direct(base, !last || directory).is_some_and(|rule| rule.ignored) {
                return Ok(true);
            }
            if !last {
                parent = crate::scan::child(fd, part)?;
                if parent.is_none() {
                    // Absent sparse ancestors have no worktree rules to load, but
                    // inherited rules still match the remaining index path.
                    return Ok(rules.check(bytes, directory).is_some_and(|hit| hit.ignored));
                }
            }
        }
        Ok(false)
    }

    /// Reopen a previously observed layer without following a replaced parent.
    pub fn ignore_file(&self, base: &[u8]) -> Result<Option<Vec<u8>>> {
        if base.is_empty() {
            return crate::scan::read_ignore(self.root.as_fd());
        }
        let dir = match self.open_parent(RepoPath::new(base)?.as_bytes()) {
            Ok(dir) => dir,
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(Error::io("open ignore directory", path(base), e.into())),
        };
        crate::scan::read_ignore(dir.as_fd())
    }

    /// A directory can give way to a file only after accounting for all
    /// leaves. Never descend through a symlink, including after readdir.
    pub fn vacant_after(&self, name: RepoPath<'_>, mut removing: impl FnMut(&[u8]) -> bool) -> Result<bool> {
        self.inspect_removals(name, |p, dir| dir || removing(p))
    }

    /// As for vacant_after, but also visit directories after their children.
    /// A move can plan rmdir without retaining a copy of every file name.
    pub fn inspect_removals(&self, name: RepoPath<'_>, mut removing: impl FnMut(&[u8], bool) -> bool) -> Result<bool> {
        self.inspect_entries(name, |p, stat| removing(p, stat.mode & 0o170000 == 0o040000))
    }

    /// Keep the observation that authorized removal, not a later lookup by name.
    pub fn inspect_entries(
        &self,
        name: RepoPath<'_>,
        mut removing: impl FnMut(&[u8], crate::FileStat) -> bool,
    ) -> Result<bool> {
        let bytes = name.as_bytes();
        let fd = self
            .at(bytes, |dir, leaf| fs::openat(dir, leaf, flags() | OFlags::DIRECTORY, Mode::empty()))
            .map_err(|e| Error::io("inspect directory", path(bytes), e.into()))?;
        inspect(fd, &mut bytes.to_vec(), &mut removing, None, 0, self.precompose)
    }

    /// Only the planned absorption or gitfile disconnect accounts for the
    /// root .git. Never descend into it or skip a nested repository.
    pub fn vacating_child(
        &self,
        name: RepoPath<'_>,
        absorb: bool,
        mut removing: impl FnMut(&[u8], bool) -> bool,
    ) -> Result<bool> {
        let bytes = name.as_bytes();
        let fd = self
            .at(bytes, |dir, leaf| fs::openat(dir, leaf, flags() | OFlags::DIRECTORY, Mode::empty()))
            .map_err(|e| Error::io("inspect submodule", path(bytes), e.into()))?;
        let expected = if absorb { fs::FileType::Directory } else { fs::FileType::RegularFile };
        inspect(
            fd,
            &mut bytes.to_vec(),
            &mut |p, stat| removing(p, stat.mode & 0o170000 == 0o040000),
            Some(expected),
            0,
            self.precompose,
        )
    }

    /// Enumerate forced D/F replacements before taking the index lock. A
    /// newly appeared file at execution time must not be deleted recursively.
    pub fn displace(&self, name: RepoPath<'_>, out: &mut Vec<(Vec<u8>, crate::FileStat)>) -> Result<()> {
        let collect = |child: &[u8], stat| {
            if RepoPath::new(child).is_err() {
                return false;
            }
            out.push((child.to_vec(), stat));
            true
        };
        if !self.inspect_entries(name, collect)? {
            return Err(Error::unsupported("nested repository or nonportable checkout obstruction"));
        }
        Ok(())
    }

    // Git preserves the caller's real cwd, not the effective -C prefix.
    // Compare identities so linked paths and case aliases work, too.
    /// Two case variants must actually refer to the same directory entry.
    /// Matching only folded names would lose unrelated paths on a case-
    /// sensitive volume, and hard links have distinct names even on APFS.
    pub fn same_file(&self, old: RepoPath<'_>, new: RepoPath<'_>) -> Result<bool> {
        let stat = |name: RepoPath<'_>| {
            self.at(name.as_bytes(), |dir, leaf| fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW))
                .map_err(|e| Error::io("check checkout alias", path(name.as_bytes()), e.into()))
        };
        let first = stat(old)?;
        let second = stat(new)?;
        Ok(first.st_nlink == 1
            && second.st_nlink == 1
            && (first.st_dev, first.st_ino) == (second.st_dev, second.st_ino))
    }

    /// Check the actual startup directory, not the command's -C prefix.
    /// Compare full-width identities rather than the truncated index stat.
    pub fn is_cwd(&self, name: RepoPath<'_>) -> Result<bool> {
        let st = self
            .at(name.as_bytes(), |dir, leaf| fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW))
            .map_err(|e| Error::io("inspect checkout directory", path(name.as_bytes()), e.into()))?;
        Ok((st.st_dev, st.st_ino) == (self.cwd.st_dev, self.cwd.st_ino))
    }

    fn rmdir(&self, dir: BorrowedFd<'_>, leaf: &[u8]) -> rustix::io::Result<()> {
        self.prune(dir, leaf, None, None)
    }

    fn prune(
        &self,
        dir: BorrowedFd<'_>,
        leaf: &[u8],
        name: Option<&[u8]>,
        expected: Option<(u64, u64)>,
    ) -> rustix::io::Result<()> {
        let record = match (&self.preimages, name) {
            (Some(saved), Some(name)) => Some((saved, name, super::preimages::identity(&fs::fstat(dir)?))),
            _ => None,
        };
        let candidate = fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
        if expected.is_some_and(|id| id != super::preimages::identity(&candidate)) {
            return Err(Errno::AGAIN);
        }
        if (candidate.st_dev, candidate.st_ino) == (self.cwd.st_dev, self.cwd.st_ino) {
            return Err(Errno::BUSY);
        }
        fs::unlinkat(dir, leaf, AtFlags::REMOVEDIR)?;
        if let Some((saved, name, parent)) = record {
            saved.pruned(name, parent, &candidate);
        }
        Ok(())
    }

    /// Stash -u cleans empty directories as well as the files saved in its
    /// third parent. Never unlink a non-directory replacement or a new child.
    pub fn prune_empty(&self, path: RepoPath<'_>, expected: crate::FileStat) -> Result<()> {
        let name = path.as_bytes();
        let result = self.at(name, |dir, leaf| {
            let stat = fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
            if fs::FileType::from_raw_mode(stat.st_mode) != fs::FileType::Directory
                || crate::FileStat::from(stat) != expected
            {
                return Err(Errno::AGAIN);
            }
            self.rmdir(dir, leaf)
        });
        match result {
            Ok(()) => self.prune_parents(name),
            Err(Errno::NOENT | Errno::BUSY | Errno::NOTEMPTY | Errno::EXIST | Errno::AGAIN) => (),
            Err(e) => return Err(Error::io("remove empty directory", crate::scan::path(name), e.into())),
        }
        Ok(())
    }

    /// The caller owns the private staging directory and keeps it pinned until release.
    pub fn save_merge_inputs<H: HashKind>(
        &mut self,
        dir: File,
        location: &Path,
        plan: &Plan<'_, H>,
        proven: &[Option<Id<H>>],
    ) {
        let proved = proven.iter().map(Option::is_some);
        self.preimages =
            Some(super::preimages::Preimages::new(Some((dir, location.to_owned())), plan, proved, &[], false));
    }

    /// Local edits need not exist in any blob. Never fall back to unlinking
    /// their only copy when a private move fails.
    pub fn save_local_inputs<H: HashKind>(&mut self, dir: File, location: &Path, plan: &Plan<'_, H>, keep: &[bool]) {
        self.save_checkout_inputs(Some((dir, location.to_owned())), plan, keep, &[]);
    }

    pub fn save_checkout_inputs<H: HashKind>(
        &mut self,
        staging: Option<(File, std::path::PathBuf)>,
        plan: &Plan<'_, H>,
        keep: &[bool],
        blobs: &[bool],
    ) {
        self.preimages = Some(super::preimages::Preimages::new(staging, plan, keep.iter().copied(), blobs, true));
    }

    /// Same-name replacements need no slot lookup or directory recreation.
    pub fn track_clean_replacements(&mut self, count: usize) {
        self.clean_replacements = (0..count).map(|_| OnceLock::new()).collect();
    }

    pub fn restore_retired_blob(
        &self,
        slot: usize,
        name: RepoPath<'_>,
        load: impl FnOnce() -> Result<(u32, Vec<u8>)>,
    ) -> Result<()> {
        let name = name.as_bytes();
        let parent = self.clean_replacements.get(slot).and_then(OnceLock::get);
        let saved = self.preimages.as_ref();
        if parent.is_none() {
            match saved.and_then(|saved| saved.retired_blob(name)) {
                None => return Ok(()),
                Some(false) => return Err(Error::invalid("checkout output could not be safely removed")),
                Some(true) => (),
            }
        }
        let (mode, data) = load()?;
        let mut result = Ok(());
        let mut write = |dir: BorrowedFd<'_>, leaf: &[u8]| {
            if mode == 0o120000 && self.symlinks {
                fs::symlinkat(data.as_slice(), dir, leaf)?;
            } else {
                result = self.regular_at(name, mode, &data, dir, leaf).map(drop);
            }
            Ok(())
        };
        let restored = if let Some(&parent) = parent {
            self.at(name, |dir, leaf| {
                if super::preimages::identity(&fs::fstat(dir)?) != parent {
                    return Err(Errno::AGAIN);
                }
                write(dir, leaf)
            })
        } else {
            saved.ok_or_else(|| Error::invalid("missing checkout preimage"))?.restore_missing(
                self.root.as_fd(),
                name,
                write,
            )
        };
        restored.map_err(|e| Error::io("restore checkout path", path(name), e.into()))?;
        result
    }

    /// Match an output to its proven displaced input without folding unrelated names.
    pub fn record_directory_alias(&mut self, name: &[u8], old: RepoPath<'_>) {
        self.directory_aliases.insert(name.to_vec(), old.as_bytes().to_vec());
    }

    fn input_name<'a>(&'a self, name: &'a [u8]) -> &'a [u8] {
        self.directory_aliases.get(name).map_or(name, Vec::as_slice)
    }

    /// A later removal or directory creation can fail before any output is
    /// opened. Never recreate a previously installed file a peer has removed.
    pub fn restore_unopened(&self) {
        if let Some(saved) = &self.preimages {
            let created = std::mem::take(&mut *saved.created.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            // Children sort after their parent. Never recursively clear a peer obstruction.
            for (name, (parent, child)) in created.into_iter().rev() {
                let result = self.at(&name, |dir, leaf| {
                    if super::preimages::identity(&fs::fstat(dir)?) != parent {
                        return Err(Errno::AGAIN);
                    }
                    self.prune(dir, leaf, None, Some(child))
                });
                if let Err(error) = result {
                    eprintln!("error: cannot remove checkout directory '{}': {error}", String::from_utf8_lossy(&name));
                }
            }
            for name in saved.unopened() {
                if let Err(e) = saved.restore_missing(self.root.as_fd(), name, |dir, leaf| {
                    saved.restore(name, dir, leaf);
                    Ok(())
                }) {
                    eprintln!("error: cannot restore '{}': {e}", String::from_utf8_lossy(name));
                }
            }
        }
    }

    // The index lock cannot prevent an editor moving an entire output directory.
    fn verify_replacements<H: HashKind>(&self, plan: &Plan<'_, H>, stats: &[StatData]) -> Result<()> {
        let Some(saved) = self.preimages.as_ref().filter(|s| s.local) else { return Ok(()) };
        let created = saved.created.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if created.is_empty() && !saved.has_pruned() {
            return Ok(());
        }
        let changed =
            |name: &[u8]| Error::invalid(format!("path '{}' changed during checkout", String::from_utf8_lossy(name)));
        for (name, &(parent, child)) in created.iter() {
            let current = self.at(name, |dir, leaf| {
                Ok((
                    super::preimages::identity(&fs::fstat(dir)?),
                    super::preimages::identity(&fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?),
                ))
            });
            if current != Ok((parent, child)) {
                return Err(changed(name));
            }
        }
        for ((path, _), &stat) in plan.files.iter().zip(stats) {
            let name = path.as_bytes();
            if stat != StatData::default()
                && (created.contains_key(directory(name)) || saved.removed_directory(self.input_name(name)))
                && self.stat(*path)?.is_none_or(|f| f.stat != stat)
            {
                return Err(changed(name));
            }
        }
        Ok(())
    }

    pub fn release_inputs(&mut self, published: bool) -> Result<()> {
        self.release_merge_inputs(published, |_| false)
    }

    /// A failed merge rollback may discard a preimage only with a still-readable blob.
    pub fn release_merge_inputs(&mut self, published: bool, backed: impl FnMut(usize) -> bool) -> Result<()> {
        self.clean_replacements.clear();
        self.preimages.take().map_or(Ok(()), |saved| saved.release(published, backed))
    }

    /// A hard reset can restore a missing tracked file, or replace a local
    /// input at the same name or one of its parent directories.
    pub fn replaced_input(&self, name: &[u8]) -> bool {
        self.preimages.as_ref().is_some_and(|saved| {
            saved.local
                && (saved.saved(name)
                    || saved.removed_directory(self.input_name(name))
                    || saved
                        .created
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains_key(directory(name)))
        })
    }

    /// An ordered collision can retire an output without changing its index stat.
    pub fn superseded(&self, name: &[u8]) -> Result<bool> {
        let Some(expected) = self.preimages.as_ref().and_then(|saved| saved.replacement(name)) else {
            return Ok(false);
        };
        let current = self.at(name, |dir, leaf| fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW));
        match (expected, current) {
            (None, Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP)) => Ok(true),
            (Some(id), Ok(stat))
                if super::preimages::identity(&stat) == id
                    && fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::Directory =>
            {
                Ok(true)
            }
            _ => Err(Error::invalid(format!("checkout alias '{}' changed", String::from_utf8_lossy(name)))),
        }
    }

    /// An editor may still hold a writable descriptor or another link to a retired file.
    pub fn verify_saved_inputs(&self) -> Result<()> {
        if let Some(saved) = &self.preimages {
            saved.verify()?;
        }
        Ok(())
    }

    pub(crate) fn saved_attributes(&self, base: &[u8]) -> Result<Option<File>> {
        let Some(saved) = &self.preimages else { return Ok(None) };
        let name = path(base).join(".gitattributes");
        saved
            .attribute_file(name.as_os_str().as_encoded_bytes())
            .map_err(|e| Error::io("open saved attributes", name, e.into()))
    }

    pub fn has_merge_input(&self, path: RepoPath<'_>) -> bool {
        self.preimages.as_ref().is_some_and(|saved| saved.saved(path.as_bytes()))
    }

    /// Only an exclusive checkout creation with the same stat and exact output
    /// bytes may be discarded when its index could not be published.
    pub fn discard_written(&self, name: RepoPath<'_>, written: StatData, data: &[u8]) -> bool {
        use std::io::Read;
        if self.superseded(name.as_bytes()).unwrap_or(false) {
            return true;
        }
        self.at(name.as_bytes(), |dir, leaf| {
            let current = || fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW).map(crate::FileStat::from);
            let before = current()?;
            if before.nlink != 1 || before.stat != written || written == StatData::default() {
                return Ok(false);
            }
            match before.mode & 0o170000 {
                0o100000 => {
                    let mut file = File::from(fs::openat(dir, leaf, flags() | OFlags::NONBLOCK, Mode::empty())?);
                    if crate::FileStat::from(fs::fstat(&file)?) != before {
                        return Ok(false);
                    }
                    let mut buf = [0; 8192];
                    for chunk in data.chunks(buf.len()) {
                        let out = &mut buf[..chunk.len()];
                        if file.read_exact(out).is_err() || out != chunk {
                            return Ok(false);
                        }
                    }
                    if !matches!(file.read(&mut buf), Ok(0)) {
                        return Ok(false);
                    }
                }
                0o120000 if fs::readlinkat(dir, leaf, Vec::new())?.as_bytes() == data => (),
                _ => return Ok(false),
            }
            let saved = self.preimages.as_ref();
            order::after(saved.map_or(Ok(()), |s| s.check(name.as_bytes())), || {
                #[cfg(test)]
                pause();
                if current()? != before {
                    return Ok(false);
                }
                fs::unlinkat(dir, leaf, AtFlags::empty())?;
                if let Some(saved) = saved {
                    saved.restore(name.as_bytes(), dir, leaf);
                }
                Ok(true)
            })
        })
        .unwrap_or(false)
    }

    fn remove_cached<'a>(
        &self,
        name: &'a [u8],
        parent: &mut Option<(&'a [u8], OwnedFd)>,
        parent_id: &mut Option<super::preimages::Identity>,
        expected: Option<crate::FileStat>,
        removed_links: u64,
        record: Option<&Retired>,
    ) -> Result<bool> {
        let result = self.sibling(name, parent).and_then(|(dir, leaf)| {
            if let Some(record) = record {
                let parent = match *parent_id {
                    Some(id) => id,
                    None => *parent_id.insert(super::preimages::identity(&fs::fstat(dir)?)),
                };
                let current = crate::FileStat::from(fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?);
                if expected != Some(current) {
                    return Ok(false);
                }
                fs::unlinkat(dir, leaf, AtFlags::empty())?;
                record.set(parent).map_err(|_| Errno::EXIST)?;
                return Ok(true);
            }
            if let Some(mut before) = expected {
                let saved = self.preimages.as_ref().filter(|_| before.mode & 0o170000 != 0o040000);
                // Pin the sibling directory's identity before the last check of its leaf.
                if saved.is_some() && parent_id.is_none() {
                    *parent_id = Some(super::preimages::identity(&fs::fstat(dir)?));
                }
                let input = super::preimages::Input::from(fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?);
                let current = input.metadata;
                // Earlier removals change the containing directory and other links to the same file.
                if before.mode & 0o170000 == 0o040000 {
                    if (before.mode, before.stat.dev, before.stat.ino)
                        != (current.mode, current.stat.dev, current.stat.ino)
                    {
                        return Ok(false);
                    }
                    return self.prune(dir, leaf, Some(name), Some(input.identity)).map(|()| true);
                } else {
                    if removed_links != 0 {
                        if let Some(saved) = &self.preimages
                            && saved.local
                        {
                            // A private rename preserves the count but advances every alias's ctime.
                            if !saved.matches_link(input)? {
                                return Ok(false);
                            }
                        } else {
                            before.nlink = before.nlink.saturating_sub(removed_links);
                        }
                        before.stat.ctime = current.stat.ctime;
                    }
                    if current != before {
                        return Ok(false);
                    }
                    if let Some((saved, parent)) = saved.zip(*parent_id)
                        && saved.save(name, dir, leaf, input, parent)?
                    {
                        return Ok(true);
                    }
                }
            }
            match fs::unlinkat(dir, leaf, AtFlags::empty()) {
                Err(Errno::ISDIR | Errno::PERM) if expected.is_none() => self.rmdir(dir, leaf),
                other => other,
            }?;
            Ok(true)
        });
        match result {
            Ok(removed) => Ok(removed),
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Ok(false),
            Err(e) => Err(Error::io("remove", path(name), e.into())),
        }
    }

    fn prune_parents(&self, name: &[u8]) {
        self.prune_until(name, |_| false);
    }

    fn prune_until(&self, name: &[u8], planned: impl Fn(&[u8]) -> bool) {
        let mut parent = name;
        while let Some(i) = parent.iter().rposition(|&b| b == b'/') {
            let Some(prefix) = parent.get(..i) else { break };
            if planned(prefix) || self.at(prefix, |dir, leaf| self.prune(dir, leaf, Some(prefix), None)).is_err() {
                break;
            }
            parent = prefix;
        }
    }

    fn mkdir<'a>(&self, name: &'a [u8], parent: &mut Option<(&'a [u8], OwnedFd)>) -> Result<()> {
        let failed = |e: Errno| Error::io("create directory", path(name), e.into());
        let (dir, leaf) = self.sibling(name, parent).map_err(failed)?;
        let mut created = None;
        if let Some(saved) = self.preimages.as_ref().filter(|s| s.local) {
            let dirs = saved.created.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(&(_, expected)) = dirs.get(directory(name)) {
                if super::preimages::identity(&fs::fstat(dir).map_err(failed)?) != expected {
                    return Err(failed(Errno::AGAIN));
                }
                created = Some(dirs);
            } else if saved.saved(self.input_name(name)) {
                created = Some(dirs);
            }
        }
        match fs::mkdirat(dir, leaf, Mode::from_raw_mode(0o777)) {
            Ok(()) if let Some(created) = &mut created => {
                let child = fs::openat(dir, leaf, flags() | OFlags::DIRECTORY, Mode::empty()).map_err(failed)?;
                let parent = super::preimages::identity(&fs::fstat(dir).map_err(failed)?);
                let id = super::preimages::identity(&fs::fstat(&child).map_err(failed)?);
                created.insert(name.to_vec(), (parent, id));
                Ok(())
            }
            Err(Errno::EXIST) if created.is_none() => {
                fs::openat(dir, leaf, flags() | OFlags::DIRECTORY, Mode::empty()).map(drop)
            }
            result => result,
        }
        .map_err(failed)
    }

    pub fn write_delayed<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        slot: usize,
        stats: &[StatData],
        data: &[u8],
    ) -> Result<StatData> {
        let &(path, item) = plan.files.get(slot).ok_or_else(|| Error::invalid("delayed checkout slot"))?;
        let mode = item.mode;
        if self.ignore_case
            && let Some(parent) = self.blocker(path)?
        {
            let key = self.fold(parent);
            let Some(((prior, _), stat)) = plan.files.iter().zip(stats).find(|((p, _), _)| self.fold(*p) == key) else {
                return Err(Error::invalid("delayed checkout parent changed"));
            };
            if !self.replace_alias(*prior, parent, *stat)? {
                return Err(Error::invalid("delayed checkout parent changed"));
            }
            self.mkdir(parent.as_bytes(), &mut None)?;
            if let Some(saved) = &self.preimages
                && let Some(&(_, child)) =
                    saved.created.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(parent.as_bytes())
            {
                saved.supersede(prior.as_bytes(), Some(child));
            }
        }
        if !matches!(mode, 0o100644 | 0o100755) {
            return Err(Error::invalid("delayed checkout mode"));
        }
        self.write(path.as_bytes(), mode, data)
    }

    fn write(&self, name: &[u8], mode: u32, data: &[u8]) -> Result<StatData> {
        if mode == 0o160000 {
            // Without recursion an existing submodule directory is opaque.
            // Only refresh the stat of directories we created ourselves.
            return self
                .at(name, |dir, leaf| match fs::mkdirat(dir, leaf, Mode::from_raw_mode(0o777)) {
                    Ok(()) => {
                        let fd = fs::openat(dir, leaf, flags() | OFlags::DIRECTORY, Mode::empty())?;
                        Ok(crate::FileStat::from(fs::fstat(&fd)?).stat)
                    }
                    Err(Errno::EXIST) => {
                        fs::openat(dir, leaf, flags() | OFlags::DIRECTORY, Mode::empty())?;
                        Ok(StatData::default())
                    }
                    Err(e) => Err(e),
                })
                .map_err(|e| Error::io("create submodule directory", path(name), e.into()));
        }
        if self.symlinks && mode == 0o120000 {
            // A link has no portable open descriptor. Validate both the target
            // and identity under the same parent before caching its stat.
            return self
                .at(name, |dir, leaf| {
                    fs::symlinkat(data, dir, leaf)?;
                    if let Some(saved) = &self.preimages {
                        saved.opened(name);
                    }
                    let before = fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
                    let actual = fs::readlinkat(dir, leaf, Vec::new())?;
                    let after = fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
                    if actual.as_bytes() != data
                        || before.st_ino != after.st_ino
                        || before.st_dev != after.st_dev
                        || fs::FileType::from_raw_mode(after.st_mode) != fs::FileType::Symlink
                    {
                        return Err(Errno::AGAIN);
                    }
                    Ok(crate::FileStat::from(after).stat)
                })
                .map_err(|e| Error::io("create symbolic link", path(name), e.into()));
        }
        self.regular(name, mode, data, &mut None)
    }

    fn open_parent(&self, prefix: &[u8]) -> rustix::io::Result<OwnedFd> {
        let options = flags() | OFlags::DIRECTORY;
        // Ask the kernel to check every component in one walk. Old kernels,
        // restricted containers and paths longer than PATH_MAX still use
        // one no-follow descriptor per component, never plain openat(path).
        if prefix.contains(&b'/')
            && let Some(opened) = crate::scan::open_beneath(&self.root, prefix)
        {
            return opened;
        }
        self.at(prefix, |dir, part| fs::openat(dir, part, options, Mode::empty()))
    }

    // Share one no-follow parent among adjacent siblings. Never carry it
    // across pruning, a filter callback or a delayed response.
    fn sibling<'a, 'fd>(
        &'fd self,
        name: &'a [u8],
        parent: &'fd mut Option<(&'a [u8], OwnedFd)>,
    ) -> rustix::io::Result<(BorrowedFd<'fd>, &'a [u8])> {
        let Some(split) = name.iter().rposition(|&b| b == b'/') else {
            return Ok((self.root.as_fd(), name));
        };
        let (prefix, tail) = name.split_at(split);
        let leaf = tail.strip_prefix(b"/").ok_or(Errno::INVAL)?;
        if parent.as_ref().is_none_or(|(p, _)| *p != prefix) {
            *parent = Some((prefix, self.open_parent(prefix)?));
        }
        let (_, fd) = parent.as_ref().ok_or(Errno::INVAL)?;
        Ok((fd.as_fd(), leaf))
    }

    /// Prove that a planned removal can be reconstructed from the raw index
    /// blob without invoking a clean or smudge driver during recovery.
    pub fn match_blobs<'a, H: HashKind>(
        &self,
    ) -> impl FnMut(RepoPath<'a>, crate::FileStat, fori_core::Id<H>) -> Result<bool> {
        use std::io::Read;
        let mut parent = None;
        move |name, expected, id| {
            let fail = |e| Error::io("read merge preimage", path(name.as_bytes()), e);
            let (dir, leaf) = self.sibling(name.as_bytes(), &mut parent).map_err(|e| fail(e.into()))?;
            let fd = fs::openat(dir, leaf, flags() | OFlags::NONBLOCK, Mode::empty()).map_err(|e| fail(e.into()))?;
            let mut file = File::from(fd);
            let stat = fs::fstat(&file).map_err(|e| fail(e.into()))?;
            if crate::FileStat::from(stat) != expected || expected.mode & 0o170000 != 0o100000 {
                return Ok(false);
            }
            let mut left = stat.st_size as u64;
            let mut hash = fori_core::ObjectHasher::<H>::new(fori_core::ObjectKind::Blob, left);
            let mut data = [0; 8192];
            while left > 0 {
                let size = left.min(data.len() as u64) as usize;
                file.read_exact(&mut data[..size]).map_err(fail)?;
                hash.update(&data[..size]);
                left -= size as u64;
            }
            Ok(file.read(&mut data).map_err(fail)? == 0
                && hash.finish()? == id
                && crate::FileStat::from(fs::fstat(&file).map_err(|e| fail(e.into()))?) == expected)
        }
    }

    /// Recovery must never replace a peer that filled the gap after discard.
    pub fn restore_regular(&self, name: RepoPath<'_>, mode: u32, data: &[u8]) -> Result<()> {
        self.regular(name.as_bytes(), mode, data, &mut None).map(|_| ())
    }

    fn regular<'a>(
        &self,
        name: &'a [u8],
        mode: u32,
        data: &[u8],
        parent: &mut Option<(&'a [u8], OwnedFd)>,
    ) -> Result<StatData> {
        let (dir, leaf) = self.sibling(name, parent).map_err(|e| Error::io("create file", path(name), e.into()))?;
        self.regular_at(name, mode, data, dir, leaf)
    }

    fn regular_at(&self, name: &[u8], mode: u32, data: &[u8], dir: BorrowedFd<'_>, leaf: &[u8]) -> Result<StatData> {
        let perms = Mode::from_raw_mode(if mode == 0o100755 { 0o777 } else { 0o666 });
        let create = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let fd = fs::openat(dir, leaf, create, perms).map_err(|e| Error::io("create file", path(name), e.into()))?;
        if let Some(saved) = &self.preimages {
            saved.opened(name);
        }
        let mut file = File::from(fd);
        let discard = |stat, bytes: &[u8]| {
            if !RepoPath::new(name).is_ok_and(|path| self.discard_written(path, stat, bytes)) {
                eprintln!(
                    "error: checkout left '{}' in the worktree; inspect it before retrying",
                    String::from_utf8_lossy(name)
                );
            }
        };
        if let Err(error) = file.write_all(data) {
            // The descriptor offset, unlike file size, excludes a peer's writes.
            use std::io::Seek;
            if let Ok(offset) = file.stream_position()
                && let Ok(metadata) = file.metadata()
                && let Some(bytes) = data.get(..offset as usize)
            {
                discard(StatData::from(&metadata), bytes);
            }
            return Err(Error::io("write file", path(name), error));
        }
        let metadata = file.metadata().map_err(|e| Error::io("stat file", path(name), e))?;
        fori_core::close(file).map_err(|e| {
            discard(StatData::from(&metadata), data);
            Error::io("close file", path(name), e)
        })?;
        if metadata.nlink() == 0 || metadata.len() != data.len() as u64 {
            return Err(Error::invalid(format!("path '{}' changed during checkout", String::from_utf8_lossy(name))));
        }
        Ok(StatData::from(&metadata))
    }

    fn write_batch<H: HashKind>(
        &self,
        files: &WriteSet<'_, H>,
        bodies: &[impl AsRef<[u8]> + Sync],
        stats: &mut [StatData],
        workers: usize,
        directories: &std::collections::HashSet<Vec<u8>>,
    ) -> Result<Vec<Error>> {
        let workers = workers.min(files.len());
        if workers > 1 {
            let mid = cut(files, workers);
            let (a, b) = files.split_at(mid);
            let (left, right) = bodies.split_at(mid);
            let (x, y) = stats.split_at_mut(mid);
            let (mut first, second) = crate::tracked::split(
                || self.write_batch(a, left, x, workers / 2, directories),
                || self.write_batch(b, right, y, workers.div_ceil(2), directories),
            )?;
            first.extend(second);
            return Ok(first);
        }
        // A per-file error must not cancel later checkout-index requests.
        // Keep the earliest failure in input order regardless of worker count.
        let mut failures = Vec::new();
        let mut parent = None;
        for (((name, item), body), stat) in files.iter().zip(bodies).zip(stats) {
            if item.mode == 0o120000
                && (self.cloning || (self.ignore_case && directories.contains(&self.fold(*name))))
                && self.stat(*name)?.is_some_and(|file| file.mode & 0o170000 == 0o040000)
            {
                continue;
            }
            let result = if matches!(item.mode, 0o100644 | 0o100755) {
                self.regular(name.as_bytes(), item.mode, body.as_ref(), &mut parent)
            } else {
                self.write(name.as_bytes(), item.mode, body.as_ref())
            };
            match result {
                Ok(written) => *stat = written,
                Err(error) => failures.push(error),
            }
        }
        Ok(failures)
    }

    fn collision_key<'a>(&self, name: RepoPath<'a>) -> std::borrow::Cow<'a, [u8]> {
        let bytes = name.as_bytes();
        if bytes.is_ascii() && !bytes.iter().any(u8::is_ascii_uppercase) {
            std::borrow::Cow::Borrowed(bytes)
        } else {
            std::borrow::Cow::Owned(self.fold(name))
        }
    }

    fn fold(&self, name: RepoPath<'_>) -> Vec<u8> {
        let mut scratch = String::new();
        self.precompose.name(name.as_bytes(), &mut scratch).to_ascii_lowercase()
    }

    fn below(&self, path: RepoPath<'_>, prefix: &[u8], scratch: &mut String) -> bool {
        self.precompose
            .name(path.as_bytes(), scratch)
            .get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    }

    // Only remove children we have already written. In particular, never
    // traverse a symlink provided in place of the colliding directory.
    fn replace_directory<H: HashKind>(
        &self,
        current: RepoPath<'_>,
        plan: &Plan<'_, H>,
        stats: &[StatData],
    ) -> Result<()> {
        let Some(dir) = self.stat(current)? else { return Ok(()) };
        if dir.mode & 0o170000 != 0o040000 {
            return Ok(());
        }
        let mut prefix = self.fold(current);
        let depth = memchr::memchr_iter(b'/', &prefix).count();
        prefix.push(b'/');
        let mut scratch = String::new();
        let identity = |name: &[u8]| {
            self.at(name, |dir, leaf| fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW))
                .map(|s| super::preimages::identity(&s))
                .map_err(|e| Error::io("inspect checkout directory", path(name), e.into()))
        };
        let expected = identity(current.as_bytes())?;
        let mut created = self
            .preimages
            .as_ref()
            .map(|saved| saved.created.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let original = plan.directories.iter().find(|p| self.input_name(p.as_bytes()) == current.as_bytes());
        if let Some(name) = original
            && let Some(&(_, child)) = created.as_ref().and_then(|dirs| dirs.get(name.as_bytes()))
            && child != expected
        {
            return Err(Error::invalid("checkout directory changed"));
        }
        for ((path, _), &stat) in plan.files.iter().zip(stats) {
            if stat == StatData::default() || !self.below(*path, &prefix, &mut scratch) {
                continue;
            }
            // Check the actual ancestor, not just the folded key, before
            // removing anything on a case-sensitive filesystem.
            let slash = memchr::memchr_iter(b'/', path.as_bytes())
                .nth(depth)
                .ok_or_else(|| Error::invalid("checkout alias depth"))?;
            let (parent, _) = path.as_bytes().split_at(slash);
            if identity(parent)? != expected {
                continue;
            }
            if !self.replace_alias(*path, *path, stat)? {
                return Err(Error::invalid("checkout alias changed"));
            }
            if let Some(saved) = &self.preimages {
                saved.supersede(path.as_bytes(), None);
            }
            self.prune_until(path.as_bytes(), |dir| dir == parent);
        }
        // Do not let pruning the last child remove the parent before its identity check.
        self.at(current.as_bytes(), |dir, leaf| self.prune(dir, leaf, None, Some(expected)))
            .map_err(|e| Error::io("remove checkout directory", path(current.as_bytes()), e.into()))?;
        if let (Some(dirs), Some(name)) = (&mut created, original) {
            dirs.remove(name.as_bytes());
        }
        Ok(())
    }

    /// An earlier worker may have created the same disk name under another
    /// spelling. The config is a hint, not authority to unlink: verify the
    /// open-file stat and both names on disk, under nofollow parents.
    fn replace_alias(&self, prior: RepoPath<'_>, current: RepoPath<'_>, written: StatData) -> Result<bool> {
        if written == StatData::default() {
            return Ok(false);
        }
        let Some(old) = self.stat(prior)? else { return Ok(false) };
        if old.stat != written {
            return Err(Error::invalid("checkout alias changed"));
        }
        self.at(current.as_bytes(), |dir, leaf| {
            let found = match fs::statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => return Ok(false),
                result => result?,
            };
            let previous = self.at(prior.as_bytes(), |fd, name| fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW))?;
            if (found.st_dev, found.st_ino) != (previous.st_dev, previous.st_ino)
                || found.st_nlink != 1
                || crate::FileStat::from(found).stat != written
            {
                return Err(Errno::EXIST);
            }
            fs::unlinkat(dir, leaf, AtFlags::empty())?;
            Ok(true)
        })
        .map_err(|e| Error::io("replace checkout alias", path(current.as_bytes()), e.into()))
    }

    /// `load` reads by pack and converts in request order, never on writer threads.
    /// The caller publishes stats only after every batch has succeeded.
    pub fn execute<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        mut load: impl FnMut(&WriteSet<'_, H>) -> Result<Vec<Vec<u8>>>,
    ) -> Result<Vec<StatData>> {
        self.execute_pages(plan, |_| {}, |files, writer| writer.write(&load(files)?))
    }

    /// For a fresh, case-sensitive population the loader can read and
    /// write each range independently. The caller must exclude filters.
    pub fn populate_plain<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        failed: impl FnOnce(&[StatData]),
        load: impl Fn(&WriteSet<'_, H>, BatchWriter<'_, H>) -> Result<Written> + Sync,
    ) -> Option<Result<Vec<StatData>>> {
        if !self.bulk
            || self.ignore_case
            || plan.files.len() < 512
            || !(2..=4).contains(&self.writers(plan.files.len()))
        {
            return None;
        }
        // Larger pools use paged writes rather than allocating a reader per worker.
        Some(self.execute_sized(plan, usize::MAX, failed, |_, writer| writer.populate(&load)))
    }

    fn writers(&self, files: usize) -> usize {
        if files < self.threshold {
            return 1;
        }
        let workers = self.workers.unwrap_or_else(|| {
            if self.bulk {
                self.population_workers
            } else if cfg!(target_os = "macos") {
                // Eight reduced wall time on APFS but exceeded the CPU budget.
                fori_core::threads(4)
            } else {
                // Parallel replacement increased both wall and CPU time on btrfs.
                1
            }
        });
        files.max(1).min(workers)
    }

    pub fn execute_pages<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        failed: impl FnOnce(&[StatData]),
        load: impl FnMut(&WriteSet<'_, H>, BatchWriter<'_, H>) -> Result<Written>,
    ) -> Result<Vec<StatData>> {
        self.execute_sized(plan, if self.bulk { 1024 } else { 128 }, failed, load)
    }

    fn execute_sized<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        page_size: usize,
        failed: impl FnOnce(&[StatData]),
        load: impl FnMut(&WriteSet<'_, H>, BatchWriter<'_, H>) -> Result<Written>,
    ) -> Result<Vec<StatData>> {
        let mut stats = vec![StatData::default(); plan.files.len()];
        let mut cleanup =
            !self.clean_replacements.is_empty() || self.preimages.as_ref().is_some_and(|saved| saved.local);
        self.execute_into(plan, page_size, load, &mut stats, &mut cleanup).inspect_err(|_| {
            if cleanup {
                failed(&stats);
            }
        })?;
        Ok(stats)
    }

    fn execute_into<H: HashKind>(
        &self,
        plan: &Plan<'_, H>,
        page_size: usize,
        mut load: impl FnMut(&WriteSet<'_, H>, BatchWriter<'_, H>) -> Result<Written>,
        stats: &mut [StatData],
        cleanup: &mut bool,
    ) -> Result<()> {
        if plan.files.iter().any(|(_, item)| !matches!(item.mode, 0o100644 | 0o100755 | 0o120000 | 0o160000)) {
            return Err(Error::unsupported("checkout file mode"));
        }
        fori_core::check_interrupt();
        // Editors do not take the index lock. Recheck the whole set before the first unlink.
        if !plan.expected.is_empty() && plan.expected.len() != plan.removals.len()
            || !self.clean_replacements.is_empty() && self.clean_replacements.len() != plan.removals.len()
        {
            return Err(Error::invalid("checkout removal count changed"));
        }
        let changed = |name: RepoPath<'_>| {
            Error::invalid(format!("path '{}' changed during checkout", String::from_utf8_lossy(name.as_bytes())))
        };
        let mut probe = self.candidates(true);
        let mut directories = std::collections::HashSet::new();
        for (&name, &expected) in plan.removals.iter().zip(&plan.expected) {
            if expected.is_some_and(|f| f.mode & 0o170000 == 0o040000) {
                directories.insert(name.as_bytes());
            }
            if expected.is_some() && probe(name)? != expected {
                return Err(changed(name));
            }
        }
        drop(probe);
        let mut expected = plan.expected.iter().copied();
        let mut retired = self.clean_replacements.iter();
        let mut removed_links = std::collections::HashMap::new();
        // Keep the original parent when a sibling will be written beneath it.
        // Recovery cannot treat a newly created directory as the retired input's parent.
        if self.preimages.is_some() {
            directories.extend(plan.directories.iter().map(|p| p.as_bytes()));
        }
        // An explicitly planned directory must reach its own identity check.
        let planned = |parent: &[u8]| directories.contains(parent);
        for name in plan.prune_only.iter().rev() {
            self.prune_until(name.as_bytes(), planned);
        }
        // A nonempty parent cannot be pruned until its last child is gone.
        // Keep depth order, opening and pruning each sibling run just once.
        for siblings in plan.removals.chunk_by(|a, b| directory(a.as_bytes()) == directory(b.as_bytes())) {
            let mut parent = None;
            let mut parent_id = None;
            let mut last_removed = None;
            for name in siblings {
                let observed = expected.next().flatten();
                let links = observed
                    .filter(|f| f.nlink > 1 && f.mode & 0o170000 != 0o040000)
                    .map(|f| removed_links.entry((f.stat.dev, f.stat.ino)).or_insert(0u64));
                if self.remove_cached(
                    name.as_bytes(),
                    &mut parent,
                    &mut parent_id,
                    observed,
                    links.as_deref().copied().unwrap_or(0),
                    retired.next(),
                )? {
                    if let Some(n) = links {
                        *n += 1;
                    }
                    last_removed = Some(name);
                } else if observed.is_some() {
                    return Err(changed(*name));
                }
            }
            drop(parent);
            if let Some(name) = last_removed
                && plan.files.binary_search_by_key(name, |(path, _)| *path).is_err()
            {
                self.prune_until(name.as_bytes(), planned);
            }
        }
        // Same-name clean replacements have only parents that retirement
        // already opened. The writer opens them again without following links.
        if self.clean_replacements.is_empty() {
            let mut parent = None;
            for name in &plan.directories {
                self.mkdir(name.as_bytes(), &mut parent)?;
            }
        }
        let mut workers = self.writers(plan.files.len());
        let _lease = if workers > 1 && self.workers.is_none() && !self.bulk {
            let lease = checkout_writer_lease();
            if lease.is_none() {
                workers = 1;
            }
            lease
        } else {
            None
        };
        let mut failures = Vec::new();
        let mut collisions = Vec::new();
        let mut folded = std::collections::HashMap::new();
        let mut directories = std::collections::HashSet::new();
        if self.ignore_case {
            directories.extend(plan.directories.iter().map(|p| self.fold(*p)));
        }
        let mut begin = 0;
        for (i, (name, item)) in plan.files.iter().enumerate() {
            let key = self.ignore_case.then(|| self.collision_key(*name));
            let is_dir = key.as_ref().is_some_and(|k| directories.contains(k.as_ref()));
            let prior = key.and_then(|k| folded.insert(k, i));
            // Finish a nearly full page between directories, not mid-run.
            let boundary = i - begin >= page_size - page_size / 8
                && plan
                    .files
                    .get(i - 1)
                    .is_some_and(|(prev, _)| directory(prev.as_bytes()) != directory(name.as_bytes()));
            if begin < i && (i - begin == page_size || boundary || prior.is_some() || is_dir) {
                let files = plan.files.get(begin..i).ok_or_else(|| Error::invalid("checkout batch"))?;
                let out = stats.get_mut(begin..i).ok_or_else(|| Error::invalid("checkout stats"))?;
                let Written(error) = load(
                    files,
                    BatchWriter { tree: self, directories: &directories, files, stats: out, workers, failures },
                )?;
                failures = error;
                begin = i;
            }
            if is_dir {
                if self.cloning && self.stat(*name)?.is_some_and(|file| file.mode & 0o170000 == 0o040000) {
                    let mut prefix = self.fold(*name);
                    prefix.push(b'/');
                    collisions.push(*name);
                    collisions
                        .extend(plan.files.iter().map(|pair| pair.0).filter(|p| self.fold(*p).starts_with(&prefix)));
                }
                // Switching (unlike cloning) writes the later symlink over
                // the directory. Delayed children will recheck that link's
                // identity before replacing it. Never follow a folded name
                // alone: the directory may be distinct on this volume.
                let replace_link = if item.mode == 0o120000 && !self.cloning {
                    let mut prefix = self.fold(*name);
                    prefix.push(b'/');
                    let (before, after) = plan.files.split_at(i);
                    let mut scratch = String::new();
                    before.iter().any(|(p, _)| self.below(*p, &prefix, &mut scratch))
                        && !after.iter().any(|(p, _)| self.below(*p, &prefix, &mut scratch))
                } else {
                    false
                };
                if item.mode != 0o120000 || replace_link {
                    self.replace_directory(
                        *name,
                        plan,
                        stats.get(..i).ok_or_else(|| Error::invalid("checkout stats"))?,
                    )?;
                }
            }
            if let Some(previous) = prior {
                let (old, _) = plan.files.get(previous).ok_or_else(|| Error::invalid("checkout alias"))?;
                if self.replace_alias(
                    *old,
                    *name,
                    *stats.get(previous).ok_or_else(|| Error::invalid("checkout stat"))?,
                )? && self.cloning
                {
                    collisions.extend([*old, *name]);
                }
            }
        }
        if begin < plan.files.len() {
            let files = plan.files.get(begin..).ok_or_else(|| Error::invalid("checkout batch"))?;
            let out = stats.get_mut(begin..).ok_or_else(|| Error::invalid("checkout stats"))?;
            let Written(error) = load(
                files,
                BatchWriter { tree: self, directories: &directories, files, stats: out, workers, failures },
            )?;
            failures = error;
        }
        if !collisions.is_empty() {
            collisions.sort_by_cached_key(|p| (self.fold(*p), *p));
            collisions.dedup();
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(
                stderr,
                "warning: the following paths have collided (e.g. case-sensitive paths\non a case-insensitive filesystem) and only one from the same\ncolliding group is in the working tree:\n"
            );
            for name in collisions {
                let _ = stderr.write_all(b"  '");
                let _ = stderr.write_all(name.as_bytes());
                let _ = stderr.write_all(b"'\n");
            }
        }
        if failures.is_empty()
            && let Err(error) = self.verify_replacements(plan, stats)
        {
            failures.push(error);
        }
        // A peer can fill a retired path before exclusive create. Recover
        // the other proven outputs even when no write or close was attempted there.
        *cleanup |= failures
            .iter()
            .any(|error| matches!(error.reason(), fori_core::Reason::Io { action: "write file" | "close file", .. }));
        let mut failures = failures.into_iter();
        let first = failures.next();
        for error in failures {
            eprintln!("error: {error}");
        }
        first.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
thread_local!(static PEER: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default());
#[cfg(test)]
fn pause() {
    if let Some(peer) = PEER.take() {
        peer();
    }
}

#[cfg(test)]
// A failed checkout writes an old blob back only where it took the file from.
#[test]
fn rollback_restores_only_what_it_removed() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = std::env::temp_dir().join(format!("fori-restore-{}", std::process::id()));
    let missing = || "missing test path";
    for tracked in [true, false] {
        std::fs::create_dir_all(temp.join("dir"))?;
        std::fs::write(temp.join("dir/file"), b"planned")?;
        let mut tree = Worktree::open(&temp, &Config::default())?;
        let name = RepoPath::new(b"dir/file")?;
        let planned = tree.stat(name)?.ok_or_else(missing)?;
        if tracked {
            tree.track_clean_replacements(1);
        } else {
            let plan = Plan::<fori_core::Sha1> {
                removals: vec![name],
                expected: vec![Some(planned)],
                prune_only: Vec::new(),
                directories: Vec::new(),
                files: Vec::new(),
                edits: Vec::new(),
            };
            tree.save_checkout_inputs(None, &plan, &[], &[true]);
        }
        let record = tree.clean_replacements.first();
        std::fs::write(temp.join("dir/file"), b"editor change")?;
        let (mut parent, mut id) = (None, None);
        assert!(!tree.remove_cached(b"dir/file", &mut parent, &mut id, Some(planned), 0, record)?);
        assert_eq!(std::fs::read(temp.join("dir/file"))?, b"editor change");
        let planned = tree.stat(name)?.ok_or_else(missing)?;
        assert!(tree.remove_cached(b"dir/file", &mut parent, &mut id, Some(planned), 0, record)?);
        // A peer replaces the directory: the blob does not belong in the new one.
        std::fs::rename(temp.join("dir"), temp.join("moved"))?;
        std::fs::create_dir(temp.join("dir"))?;
        assert!(tree.restore_retired_blob(0, name, || Ok((0o100644, b"old".to_vec()))).is_err());
        assert!(!temp.join("dir/file").exists());
        std::fs::remove_dir_all(&temp)?;
    }
    Ok(())
}

// An output that a peer deleted again is not brought back from the old blob.
#[test]
fn rollback_does_not_recreate_an_output_a_peer_removed() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let temp = std::env::temp_dir().join(format!("fori-reopened-{}", std::process::id()));
    std::fs::create_dir_all(&temp)?;
    std::fs::write(temp.join("file"), b"planned")?;
    let mut tree = Worktree::open(&temp, &Config::default())?;
    let name = RepoPath::new(b"file")?;
    let planned = tree.stat(name)?.ok_or("missing test path")?;
    let plan = Plan::<fori_core::Sha1> {
        removals: vec![name],
        expected: vec![Some(planned)],
        prune_only: Vec::new(),
        directories: Vec::new(),
        files: Vec::new(),
        edits: Vec::new(),
    };
    tree.save_checkout_inputs(None, &plan, &[], &[true]);
    assert!(tree.remove_cached(b"file", &mut None, &mut None, Some(planned), 0, None)?);
    // The checkout wrote its output here, and a peer removed it.
    tree.preimages.as_ref().ok_or("missing preimages")?.opened(b"file");
    assert!(tree.restore_retired_blob(0, name, || Ok((0o100644, b"old".to_vec()))).is_err());
    assert!(!temp.join("file").exists());
    std::fs::remove_dir_all(temp)?;
    Ok(())
}

#[test]
fn removals_keep_the_startup_directory_and_changed_files() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-removals-{}", std::process::id()));
    std::fs::create_dir_all(root.join("dir"))?;
    let mut tree = Worktree::open(&root, &Config::default())?;
    let missing = || "missing test path";
    let dir = RepoPath::new(b"dir")?;
    let stat = tree.stat(dir)?.ok_or_else(missing)?;
    tree.cwd = fs::stat(root.join("dir"))?;
    tree.prune_empty(dir, stat)?;
    assert!(root.join("dir").is_dir());
    std::fs::write(root.join("file"), b"planned")?;
    let planned = tree.stat(RepoPath::new(b"file")?)?.ok_or_else(missing)?;
    std::fs::write(root.join("file"), b"editor change")?;
    assert!(!tree.remove_cached(b"file", &mut None, &mut None, Some(planned), 0, None)?);
    assert_eq!(std::fs::read(root.join("file"))?, b"editor change");
    let file = root.join("file");
    let written = fori_index::StatData::from(&std::fs::metadata(&file)?);
    PEER.set(Some(Box::new(move || {
        let _ = std::fs::write(file, b"peer");
    })));
    assert!(!tree.discard_written(RepoPath::new(b"file")?, written, b"editor change"));
    assert_eq!(std::fs::read(root.join("file"))?, b"peer");
    std::fs::remove_dir_all(root)?;
    Ok(())
}
