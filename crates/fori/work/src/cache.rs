//! Git UNTR is evidence about a directory listing, never file contents.
use crate::{FileStat, Scan, Untracked, scan};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_index::{Image, StatData, Timestamp, UntrackedBuilder, UntrackedCache, UntrackedDir, UntrackedHeader};
use fori_repo::{Ignore, Repository, Scope, UntrackedPolicy};
use rustix::{
    fd::{AsFd, OwnedFd},
    fs,
};
use std::os::unix::ffi::OsStrExt;

#[derive(Debug, Default)]
pub enum CacheUpdate {
    #[default]
    Keep,
    Remove,
    Replace(Vec<u8>),
    /// Carry fresh observations only when another edit already requires a write.
    IfWriting(Vec<u8>),
}
// dir.c:add_patterns appends a newline to a nonempty on-disk source
// before hashing it, even if the source already ended in one.
fn ignore_id<H: HashKind>(data: &[u8]) -> Result<Id<H>> {
    let mut digest =
        fori_core::ObjectHasher::<H>::new(ObjectKind::Blob, data.len() as u64 + u64::from(!data.is_empty()));
    digest.update(data);
    if !data.is_empty() {
        digest.update(b"\n")
    }
    digest.finish()
}
fn flags(mode: Untracked) -> u32 {
    if mode == Untracked::Normal { 6 } else { 0 }
}
fn ident(repo: &Repository) -> Result<Vec<u8>> {
    let root = repo.layout.worktree.as_ref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let system = if cfg!(target_os = "macos") {
        b"Darwin".as_slice()
    } else if cfg!(target_os = "linux") {
        b"Linux"
    } else {
        return Err(Error::unsupported("untracked cache platform"));
    };
    Ok([b"Location ".as_slice(), root.as_os_str().as_bytes(), b", system ", system, b"\0"].concat())
}
/// Only a whole-worktree status can consume the cache. The caller decides
/// whether to publish the payload under its optional index lock.
pub fn status_scan<H: HashKind>(
    repo: &Repository,
    image: &Image<H>,
    mode: Untracked,
    time: Timestamp,
) -> Result<(Scan, CacheUpdate)> {
    CacheUpdate::scan(repo, image, mode, time, &|_, _| Err(Error::unsupported("sparse ignore blob")))
}

type ReadBlob<'a, H> = &'a (dyn Fn(Id<H>, &mut Vec<u8>) -> Result<()> + Sync);

impl CacheUpdate {
    pub fn scan<H: HashKind>(
        repo: &Repository,
        image: &Image<H>,
        mode: Untracked,
        time: Timestamp,
        read: ReadBlob<'_, H>,
    ) -> Result<(Scan, Self)> {
        Self::scan_status(repo, image, mode, time, false, read)
    }

    pub fn scan_status<H: HashKind>(
        repo: &Repository,
        image: &Image<H>,
        mode: Untracked,
        time: Timestamp,
        show_ignored: bool,
        read: ReadBlob<'_, H>,
    ) -> Result<(Scan, Self)> {
        let listing = mode != Untracked::No;
        let _status = listing.then(|| fori_core::trace::region("status", "untracked"));
        let _dir = listing.then(|| fori_core::trace::region("dir", "read_directory"));
        if listing {
            // This routine always lists from the worktree root.
            fori_core::trace::data("read_directory", "path", "");
        }
        // UNTR only records paths that survived ignore processing.
        if mode == Untracked::Unfiltered {
            return Ok((scan(repo, image, mode)?, CacheUpdate::Keep));
        }
        let policy = repo.untracked_policy()?;
        // Even without UNTR, the image already has the names needed to build
        // the directory tree. Don't decode stat data and object IDs a second time.
        let plain = |update| {
            let result = if mode == Untracked::No {
                scan(repo, image, mode)?
            } else {
                scan::image_listing(repo, image, mode, Ignore::open(repo)?, None)?
            };
            Ok((result, update))
        };
        let present = image.extension(b"UNTR").is_some();
        if policy.setting == UntrackedPolicy::Remove {
            return plain(if present { CacheUpdate::Remove } else { CacheUpdate::Keep });
        }
        if !present && policy.setting == UntrackedPolicy::Keep {
            return plain(CacheUpdate::Keep);
        }
        let ident = ident(repo)?;
        let mut stored = image.untracked()?;
        let write = policy.setting == UntrackedPolicy::Write;
        if stored.as_ref().is_some_and(|c| {
            c.header.ident.split(|&b| b == 0).next() != Some(&ident[..ident.len() - 1])
                || c.header.exclude_per_dir != b".gitignore"
        }) {
            if !write {
                eprintln!("warning: untracked cache is disabled on this system or location");
                return plain(CacheUpdate::Keep);
            }
            stored = None;
        }
        let configured = if policy.all { 0 } else { 6 };
        let previous = stored.as_ref().map_or(configured, |c| c.header.dir_flags);
        let mut header = UntrackedHeader {
            ident: &ident,
            dir_flags: configured,
            exclude_per_dir: b".gitignore",
            info_exclude: (StatData::default(), Id::<H>::null()),
            excludes_file: (StatData::default(), Id::null()),
        };
        // wt-status.c never attaches UNTR to an ignored listing. Index policy
        // still initializes an empty extension or removes a disabled one.
        let incompatible = previous != flags(mode) && previous == configured;
        if show_ignored || policy.disabled || mode == Untracked::No || incompatible {
            return plain(if stored.is_none() {
                CacheUpdate::Replace(UntrackedBuilder::new(header)?.finish()?)
            } else {
                CacheUpdate::Keep
            });
        }
        header.dir_flags = flags(mode);
        let rules = Ignore::open_with(repo, |scope, stat, bytes| {
            let pair = (StatData::from(stat), ignore_id(bytes)?);
            if scope == Scope::Global {
                header.excludes_file = pair
            } else {
                header.info_exclude = pair
            }
            Ok(())
        })?;
        let old = stored.as_ref().filter(|c| c.header.dir_flags == header.dir_flags);
        let initialize =
            stored.as_ref().is_none_or(|c| c.directories.is_empty() || c.header.dir_flags != header.dir_flags);
        // Skip-worktree bits survive disabling sparse checkout. Only v2 excludes them.
        let sparse = image.version() >= 3;
        let mut cache = Recorder::new(old, time, repo.policies()?.stat.nanoseconds, image, read, sparse);
        cache.stats.ignores = usize::from(old.map_or(Id::null(), |c| c.header.info_exclude.1) != header.info_exclude.1)
            + usize::from(old.map_or(Id::null(), |c| c.header.excludes_file.1) != header.excludes_file.1);
        cache.invalid = cache.stats.ignores != 0;
        let mut result = scan::image_listing(repo, image, mode, rules.clone(), Some(&mut cache))?;
        if cache.lost_witness {
            // A normal-mode directory may have stopped after one child supplied
            // proof of non-emptiness. If that proof disappeared, siblings that
            // were never visited may still contain files. Rebuild before output.
            let stats = cache.stats;
            cache = Recorder::new(None, time, repo.policies()?.stat.nanoseconds, image, read, sparse);
            cache.stats = stats;
            result = scan::image_listing(repo, image, mode, rules, Some(&mut cache))?;
        }
        cache.stats.report();
        if !cache.changed && !initialize {
            return Ok((result, CacheUpdate::Keep));
        }
        let mut builder = UntrackedBuilder::new(header)?;
        for row in cache.rows {
            row.write(&mut builder)?
        }
        let bytes = builder.finish()?;
        Ok((
            result,
            if initialize || policy.force { CacheUpdate::Replace(bytes) } else { CacheUpdate::IfWriting(bytes) },
        ))
    }
}

struct Row<H: HashKind> {
    name: Vec<u8>,
    stat: StatData,
    ignore: Option<Id<H>>,
    check_only: bool,
    files: Vec<u8>,
    children: Vec<Row<H>>,
}
impl<H: HashKind> Row<H> {
    fn write(mut self, builder: &mut UntrackedBuilder<H>) -> Result<()> {
        builder.push(UntrackedDir {
            name: &self.name,
            children: self.children.len(),
            stat: Some(self.stat),
            check_only: self.check_only,
            ignore: self.ignore,
            untracked: &self.files,
        })?;
        self.children.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        for child in self.children {
            child.write(builder)?
        }
        Ok(())
    }
}
#[derive(Default)]
struct Stats {
    nodes: usize,
    ignores: usize,
    directories: usize,
    opened: usize,
}

impl Stats {
    fn report(&self) {
        for (key, value) in [
            ("node-creation", self.nodes),
            ("gitignore-invalidation", self.ignores),
            ("directory-invalidation", self.directories),
            ("opendir", self.opened),
        ] {
            fori_core::trace::number("read_directory", key, value);
        }
    }
}

#[cfg(target_os = "macos")]
struct CachedProbe<'a> {
    fd: rustix::fd::BorrowedFd<'a>,
    flags: fs::AtFlags,
    anchored: Option<&'a mut bool>,
}

#[cfg(target_os = "macos")]
pub(crate) enum Subtree {
    Hit,
    Miss,
    Replay,
}

pub(crate) struct Recorder<'a, H: HashKind> {
    stats: Stats,
    image: &'a Image<H>,
    read: ReadBlob<'a, H>,
    sparse: bool,
    invalid: bool,
    old: Option<&'a UntrackedCache<'a, H>>,
    parent: Option<usize>,
    time: Timestamp,
    nanos: bool,
    rows: Vec<Row<H>>,
    changed: bool,
    lost_witness: bool,
}
pub(crate) struct Visit<H: HashKind> {
    invalid: bool,
    tracked: bool,
    previous: Option<Id<H>>,
    parent: Option<usize>,
    siblings: Vec<Row<H>>,
    row: Row<H>,
    pub(crate) hit: bool,
    pub(crate) rules: Option<Vec<u8>>,
}
impl<H: HashKind> Visit<H> {
    pub(crate) fn add(&mut self, name: &[u8], directory: bool) {
        self.row.files.extend_from_slice(name);
        if directory {
            self.row.files.push(b'/')
        }
        self.row.files.push(0)
    }
}
impl<'a, H: HashKind> Recorder<'a, H> {
    fn new(
        old: Option<&'a UntrackedCache<'a, H>>,
        time: Timestamp,
        nanos: bool,
        image: &'a Image<H>,
        read: ReadBlob<'a, H>,
        sparse: bool,
    ) -> Self {
        Self {
            image,
            read,
            sparse,
            invalid: false,
            old,
            time,
            nanos,
            parent: None,
            rows: Vec::new(),
            changed: false,
            lost_witness: false,
            stats: Stats::default(),
        }
    }
    pub(crate) fn fork(&self) -> Self {
        Self {
            parent: self.parent,
            invalid: self.invalid,
            ..Self::new(self.old, self.time, self.nanos, self.image, self.read, self.sparse)
        }
    }
    pub(crate) fn join(&mut self, other: Self) {
        self.stats.nodes = self.stats.nodes.saturating_add(other.stats.nodes);
        self.stats.ignores = self.stats.ignores.saturating_add(other.stats.ignores);
        self.stats.directories = self.stats.directories.saturating_add(other.stats.directories);
        self.stats.opened = self.stats.opened.saturating_add(other.stats.opened);
        self.changed |= other.changed;
        self.lost_witness |= other.lost_witness;
        self.rows.extend(other.rows)
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn clean_subtree(
        &mut self,
        fd: rustix::fd::BorrowedFd<'_>,
        dir: &crate::tracked::Directory<'_>,
        slots: &mut [Option<FileStat>],
        scratch: &mut Vec<u8>,
        flags: fs::AtFlags,
        anchor: bool,
    ) -> Subtree {
        let Some(parent) = self.parent.filter(|_| self.old.is_some() && !self.invalid) else { return Subtree::Miss };
        scratch.clear();
        let mut anchored = false;
        let probe =
            CachedProbe { fd, flags, anchored: (anchor && dir.end - dir.start >= 1024).then_some(&mut anchored) };
        if let Some(row) = self.cached_subtree(parent, probe, dir, slots, scratch) {
            self.rows.push(row);
            Subtree::Hit
        } else {
            // The ordinary walk may find a directory gone after an earlier probe.
            slots.fill(None);
            if anchored { Subtree::Replay } else { Subtree::Miss }
        }
    }

    #[cfg(target_os = "macos")]
    fn cached_subtree(
        &self,
        parent: usize,
        probe: CachedProbe<'_>,
        dir: &crate::tracked::Directory<'_>,
        slots: &mut [Option<FileStat>],
        scratch: &mut Vec<u8>,
    ) -> Option<Row<H>> {
        let cache = self.old?;
        let pos = cache.child(parent, dir.name)?;
        let saved = cache.directories.get(pos)?;
        let stat = saved.stat?;
        if self.sparse && dir.tracked(b".gitignore").is_some()
            || saved.check_only
            || saved.children != dir.children.len()
            || !saved.untracked.is_empty()
            || stat.is_racy(0o040000, self.time, self.nanos)
        {
            return None;
        }
        let CachedProbe { fd, flags, anchored } = probe;
        let base = scratch.len();
        if let Some(ignore) = saved.ignore {
            // An empty cached leaf needs to prove its rules still match, but
            // does not need the rule stack or a directory stream.
            if self.sparse || !dir.children.is_empty() {
                return None;
            }
            scratch.extend_from_slice(dir.name);
            let leaf = scan::open_beneath(fd, scratch)?.ok()?;
            let initial = fs::fstat(&leaf).ok()?;
            if FileStat::from(initial).stat != stat {
                return None;
            }
            let bytes = scan::read_ignore(leaf.as_fd()).ok()??;
            let indexed = if let Some(n) = dir.tracked(b".gitignore") {
                let e = self.image.entry(self.image.slot(n)?).ok()?;
                (e.stage == 0 && matches!(e.mode, 0o100644 | 0o100755) && !e.flags.intent_to_add).then_some(e.id)
            } else {
                None
            };
            let raw = hash_object(ObjectKind::Blob, &bytes).ok()?;
            let actual = if indexed == Some(raw) { raw } else { ignore_id(&bytes).ok()? };
            if actual != ignore || !dir.cached_files(leaf.as_fd(), slots, &mut Vec::new(), flags) {
                return None;
            }
            let current = fs::statat(fd, scratch.as_slice(), flags).ok()?;
            if (initial.st_dev, initial.st_ino) != (current.st_dev, current.st_ino)
                || FileStat::from(current).stat != stat
            {
                return None;
            }
            scratch.truncate(base);
            return Some(Row {
                name: dir.name.into(),
                stat,
                ignore: Some(ignore),
                check_only: false,
                files: Vec::new(),
                children: Vec::new(),
            });
        }
        // Many concurrent lookups contend on the starting vnode. Pin wide
        // subtrees once to avoid walking their common prefix for every file.
        let bound = anchored.and_then(|used| {
            let bound = scan::StatAnchor::open(fd, dir.name).ok()?;
            *used = true;
            Some(bound)
        });
        let s = if let Some(bound) = &bound {
            bound.stat
        } else {
            scratch.extend_from_slice(dir.name);
            let s = fs::statat(fd, scratch.as_slice(), flags).ok()?;
            scratch.push(b'/');
            s
        };
        if fs::FileType::from_raw_mode(s.st_mode) != fs::FileType::Directory || FileStat::from(s).stat != stat {
            return None;
        }
        let child_fd = bound.as_ref().map_or(fd, |bound| bound.fd.as_fd());
        if !dir.cached_files(child_fd, slots, scratch, flags) {
            return None;
        }
        let mut children = Vec::with_capacity(dir.children.len());
        for child in &dir.children {
            let range = child.start - dir.start..child.end - dir.start;
            let probe = CachedProbe { fd: child_fd, flags, anchored: None };
            children.push(self.cached_subtree(pos, probe, child, &mut slots[range], scratch)?);
        }
        if let Some(bound) = bound
            && FileStat::from(bound.recheck(fd, dir.name, flags)?).stat != stat
        {
            return None;
        }
        scratch.truncate(base);
        Some(Row { name: dir.name.into(), stat, ignore: None, check_only: false, files: Vec::new(), children })
    }
    pub(crate) fn enter(&mut self, fd: &OwnedFd, path: &[u8], check_only: bool) -> Result<Visit<H>> {
        let name = path.rsplit(|&b| b == b'/').next().unwrap_or_default();
        let stat =
            FileStat::from(fs::fstat(fd).map_err(|e| Error::io("stat directory", scan::path(path), e.into()))?).stat;
        let parent = self.parent;
        let pos = self.old.and_then(|c| {
            if path.is_empty() { (!c.directories.is_empty()).then_some(0) } else { c.child(parent?, name) }
        });
        let saved = self.old.and_then(|c| c.directories.get(pos?));
        let valid = saved.is_some_and(|d| {
            d.stat == Some(stat) && d.check_only == check_only && !stat.is_racy(0o040000, self.time, self.nanos)
        });
        let invalid = self.invalid;
        let previous = saved.and_then(|d| d.ignore);
        let mut rules =
            if valid && !invalid && previous.is_none() && !self.sparse { None } else { scan::read_ignore(fd.as_fd())? };
        let entry = if rules.is_some() || self.sparse {
            let file = if path.is_empty() { b".gitignore".to_vec() } else { [path, b"/.gitignore"].concat() };
            self.image
                .cursor()
                .get(&file, 0)?
                .filter(|e| matches!(e.mode, 0o100644 | 0o100755) && !e.flags.intent_to_add)
        } else {
            None
        };
        let ignore = if let Some(bytes) = &rules {
            let id = hash_object(ObjectKind::Blob, bytes)?;
            Some(if entry.is_some_and(|e| e.id == id) { id } else { ignore_id(bytes)? })
        } else if let Some(e) = entry.filter(|e| e.flags.skip_worktree) {
            let mut bytes = Vec::new();
            (self.read)(e.id, &mut bytes)?;
            rules = Some(bytes);
            Some(e.id)
        } else {
            None
        };
        // Keep directory identities for accounting, but invalidate all descendant listings.
        self.parent = pos;
        self.invalid |= previous != ignore;
        let hit = valid && !self.invalid;
        // Every miss in a successful listing opens the directory stream;
        // a hit replays the saved names instead. The root is not a child node.
        if !hit {
            self.stats.opened = self.stats.opened.saturating_add(1);
            if saved.is_none() && !path.is_empty() {
                self.stats.nodes = self.stats.nodes.saturating_add(1);
            }
            if !invalid && !valid && saved.is_some_and(|row| row.stat.is_some()) {
                self.stats.directories = self.stats.directories.saturating_add(1);
            }
        }
        self.changed |= !hit;
        Ok(Visit {
            invalid,
            previous,
            tracked: entry.is_some(),
            parent,
            siblings: std::mem::take(&mut self.rows),
            row: Row { name: name.into(), stat, ignore, check_only, files: Vec::new(), children: Vec::new() },
            hit,
            rules,
        })
    }
    pub(crate) fn leave(&mut self, mut visit: Visit<H>, had_candidates: bool) {
        if visit.hit
            && visit.row.check_only
            && visit.row.files.is_empty()
            && self
                .old
                .and_then(|old| old.directories.get(self.parent?))
                .is_some_and(|d| d.names().any(|s| s.ends_with(b"/")))
        {
            self.lost_witness = true;
        }
        self.parent = visit.parent;
        self.invalid = visit.invalid;
        visit.row.children = std::mem::replace(&mut self.rows, visit.siblings);
        // Git does not record an unused tracked rule in a fully tracked leaf.
        if visit.tracked && !visit.hit && !had_candidates && visit.row.children.is_empty() {
            visit.row.ignore = None;
        }
        if visit.previous != visit.row.ignore {
            self.stats.ignores = self.stats.ignores.saturating_add(1);
        }
        self.rows.push(visit.row)
    }
    pub(crate) fn replay(&self, mut emit: impl FnMut(&[u8], bool) -> Result<()>) -> Result<()> {
        let Some((old, i)) = self.old.zip(self.parent) else { return Err(Error::corrupt("missing cached directory")) };
        let dir = old.directories.get(i).ok_or_else(|| Error::corrupt("invalid cached directory"))?;
        for child in old.children(i) {
            let d = old.directories.get(child).ok_or_else(|| Error::corrupt("invalid cached child"))?;
            emit(d.name, true)?;
        }
        for name in dir.names() {
            if let Some(sub) = name.strip_suffix(b"/") {
                if old.child(i, sub).is_none() {
                    emit(sub, true)?
                }
            } else {
                emit(name, false)?
            }
        }
        Ok(())
    }
}
