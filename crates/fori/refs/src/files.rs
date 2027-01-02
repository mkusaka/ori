use crate::{LockTimeout, Peel, RefName, RefStore, Scope, Target};
use fori_core::{Error, HashKind, Id, Result};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read},
    marker::PhantomData,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Files<H: HashKind> {
    git: PathBuf,
    pub(crate) common: PathBuf,
    pub(crate) sync: Option<fori_core::FsyncMethod>,
    pub(crate) shared: i32,
    pub(crate) symlink_notice: Option<fn(bool)>,
    pub(crate) loose_timeout: LockTimeout,
    pub(crate) packed_timeout: LockTimeout,
    // The caller has validated this registration; other linked names stay read-only.
    linked: Option<Vec<u8>>,
    hash: PhantomData<H>,
}

pub(crate) fn os(bytes: &[u8]) -> Result<&OsStr> {
    #[cfg(unix)]
    {
        Ok(OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes).map(OsStr::new).map_err(|_| Error::invalid("non-UTF8 reference path"))
    }
}

// Compare a directory's children without first joining each leaf to the root.
// A partial final component can match siblings as well as a whole directory.
fn child_prefix<'a>(dir: &[u8], prefix: &'a [u8]) -> Option<&'a [u8]> {
    if dir.starts_with(prefix) {
        Some(b"")
    } else {
        prefix.strip_prefix(dir)?.strip_prefix(std::path::MAIN_SEPARATOR_STR.as_bytes())
    }
}

#[cfg(all(unix, test))]
#[test]
fn child_prefix_matches_full_path_tests_at_every_byte_boundary() {
    let paths: &[&[u8]] = &[
        b"refs",
        b"refs/heads",
        b"refs/heads/topic",
        b"refs/heads/topic/sub",
        b"refs/heads/topic-2",
        b"refs/replace",
        b"refs/replacements",
        b"refs/\xff",
    ];
    for &dir in paths {
        for leaf in [b"heads".as_slice(), b"topic", b"topic-2", b"sub", b"replace", b"\xff"] {
            let joined = [dir, b"/", leaf].concat();
            for path in paths.iter().copied().chain([joined.as_slice()]) {
                let longer = [path, b"/next"].concat();
                for end in 0..=longer.len() {
                    let prefix = &longer[..end];
                    let wanted = child_prefix(dir, prefix);
                    assert_eq!(wanted.is_some_and(|p| leaf.starts_with(p)), joined.starts_with(prefix));
                    assert_eq!(
                        wanted.is_some_and(|p| leaf.starts_with(p) || p.starts_with(leaf)),
                        joined.starts_with(prefix) || prefix.starts_with(&joined),
                    );
                }
            }
        }
    }
}

fn missing(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

pub fn parse_loose<H: HashKind>(data: &[u8]) -> Result<Target<H>> {
    let broken = || Error::corrupt("broken loose reference");
    if let Some(rest) = data.strip_prefix(b"ref:") {
        let name = RefName::new(rest.trim_ascii()).map_err(|_| broken())?;
        return Ok(Target::Symbolic(name.as_bytes().to_vec()));
    }
    let (digits, tail) = data.split_at_checked(H::LEN.checked_mul(2).ok_or_else(broken)?).ok_or_else(broken)?;
    if tail.first().is_some_and(|b| !b.is_ascii_whitespace() && *b != 0) {
        return Err(broken());
    }
    Ok(Target::Direct(Id::from_hex(digits).ok_or_else(broken)?, Peel::Unknown))
}

pub(crate) fn loose<H: HashKind>(path: &Path) -> Result<Option<Target<H>>> {
    Ok(loose_entry(path)?.map(|(value, _)| value))
}

fn loose_entry<H: HashKind>(path: &Path) -> Result<Option<(Target<H>, fs::Metadata)>> {
    let Some((source, meta)) = open_loose(path, false)? else { return Ok(None) };
    let value = match source {
        Loose::Link(bytes) => Some(Target::Symbolic(bytes)),
        Loose::File(file) => read_loose(file, path)?,
    };
    Ok(value.map(|target| (target, meta)))
}

enum Loose {
    Link(Vec<u8>),
    File(fs::File),
}

fn open_loose(path: &Path, report_blocker: bool) -> Result<Option<(Loose, fs::Metadata)>> {
    let err = |e| Error::io("read loose reference", path, e);
    for _ in 0..3 {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if report_blocker && e.kind() == io::ErrorKind::NotADirectory => return Err(err(e)),
            Err(e) if missing(&e) => return Ok(None),
            Err(e) => return Err(err(e)),
        };
        if meta.is_dir() {
            return Ok(None);
        }
        if meta.is_symlink() {
            let dest = match fs::read_link(path) {
                Ok(dest) => dest,
                Err(e) if missing(&e) || e.kind() == io::ErrorKind::InvalidInput => continue,
                Err(e) => return Err(err(e)),
            };
            let bytes = dest.as_os_str().as_encoded_bytes();
            if bytes.starts_with(b"refs/") && RefName::qualified(bytes).is_ok() {
                return Ok(Some((Loose::Link(bytes.to_vec()), meta)));
            }
        }
        if !meta.is_file() && !meta.is_symlink() {
            return Err(Error::corrupt("not a regular reference file"));
        }
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) if missing(&e) && !meta.is_symlink() => continue,
            Err(e) => return Err(err(e)),
        };
        return Ok(Some((Loose::File(file), meta)));
    }
    Err(Error::corrupt("reference changed repeatedly during read"))
}

const INLINE_RECORD: usize = 256;

fn read_loose<H: HashKind>(file: impl Read, path: &Path) -> Result<Option<Target<H>>> {
    read_record::<H, _>(file, path, |bytes| {
        if bytes.len() < INLINE_RECORD
            && let Some(name) = bytes.strip_prefix(b"ref:")
        {
            // Clone installs this sentinel before importing remote refs. It
            // is not a branch and must never be followed as a filesystem path.
            if path.file_name().is_some_and(|n| n == "HEAD") && name.trim_ascii() == b"refs/heads/.invalid" {
                return Ok(None);
            }
            return Ok(Some(Target::Symbolic(RefName::stored(name.trim_ascii())?.to_vec())));
        }
        parse_loose(bytes).map(Some)
    })
}

fn read_record<H: HashKind, T>(file: impl Read, path: &Path, parse: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    let err = |e| Error::io("read loose reference", path, e);
    // Normal OIDs and short symbolic refs fit without a heap buffer. Read
    // through short reads; only long symbolic targets need more bytes.
    let mut reader = file.take(65537);
    let mut buf = [0u8; INLINE_RECORD];
    let mut used = 0;
    while let Some(rest) = buf.get_mut(used..)
        && !rest.is_empty()
    {
        match reader.read(rest) {
            Ok(0) => break,
            Ok(n) => {
                used = used.saturating_add(n);
                // A direct ID is fully delimited once its first separator
                // arrives. Symbolic targets still require the entire file.
                if used > H::LEN * 2 && !buf.starts_with(b"ref:") {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(err(e)),
        }
    }
    let bytes = buf.get(..used).ok_or_else(|| Error::corrupt("invalid loose reference size"))?;
    if used < buf.len() || !bytes.starts_with(b"ref:") {
        return parse(bytes);
    }
    let mut data = bytes.to_vec();
    reader.read_to_end(&mut data).map_err(err)?;
    if data.len() > 65536 {
        return Err(Error::corrupt("oversized symbolic reference"));
    }
    parse(&data)
}

impl<H: HashKind> Files<H> {
    pub fn new(git_dir: impl Into<PathBuf>, common_dir: impl Into<PathBuf>) -> Self {
        let git = git_dir.into();
        crate::store::opened(&git);
        Self {
            git,
            common: common_dir.into(),
            sync: None,
            shared: 0,
            symlink_notice: None,
            loose_timeout: LockTimeout::REFERENCE,
            packed_timeout: LockTimeout::PACKED,
            linked: None,
            hash: PhantomData,
        }
    }

    #[must_use]
    pub fn with_lock_timeouts(mut self, loose: LockTimeout, packed: LockTimeout) -> Self {
        self.loose_timeout = loose;
        self.packed_timeout = packed;
        self
    }

    /// Accept qualified names of one other worktree as update destinations.
    #[must_use]
    pub fn with_linked_worktree(mut self, id: &[u8]) -> Self {
        self.linked = Some(id.to_vec());
        self
    }

    pub(crate) fn writable(&self, name: RefName<'_>) -> bool {
        match name.split_scope() {
            (Scope::Linked(id), bare) => {
                self.linked.as_deref() == Some(id) && (bare.is_root() || bare.as_bytes().starts_with(b"refs/"))
            }
            _ => crate::transaction::writable(name),
        }
    }

    #[must_use]
    pub fn prefer_symlinks(mut self, notice: fn(bool)) -> Self {
        self.symlink_notice = Some(notice);
        self
    }

    pub fn with_shared_repository(mut self, shared: i32) -> Self {
        self.shared = shared;
        self
    }

    #[must_use]
    pub fn with_fsync(self, reference: bool) -> Self {
        self.with_fsync_method(reference.then(fori_core::FsyncMethod::default))
    }

    pub fn with_fsync_method(mut self, method: Option<fori_core::FsyncMethod>) -> Self {
        self.sync = method;
        self
    }

    pub(crate) fn linked_root(&self) -> Option<&Path> {
        (self.git != self.common).then_some(self.git.as_path())
    }

    pub(crate) fn path(&self, name: RefName<'_>, log: bool) -> Result<PathBuf> {
        let (scope, bare) = name.split_scope();
        let mut path = match scope {
            Scope::Current => self.git.clone(),
            Scope::Shared | Scope::Main => self.common.clone(),
            Scope::Linked(id) => self.common.join("worktrees").join(os(id)?),
        };
        if log {
            path.push("logs");
        }
        path.push(os(bare.as_bytes())?);
        Ok(path)
    }
}

/// Resolve the storage link before choosing either the lock or the staging
/// name. Keep using this path through the final rename, not the link.
pub(crate) fn packed_destination(common: &Path) -> Result<PathBuf> {
    let mut path = common.join("packed-refs");
    for _ in 0..5 {
        match fs::read_link(&path) {
            Ok(target) => {
                path.pop();
                path.push(target);
            }
            Err(e) if missing(&e) || e.kind() == io::ErrorKind::InvalidInput => return Ok(path),
            Err(e) => return Err(Error::io("resolve packed references", path, e)),
        }
    }
    Err(Error::invalid("too many packed-refs symlinks"))
}

impl<H: HashKind> Files<H> {
    pub(crate) fn packed_view(&self) -> Result<crate::packed::View> {
        crate::packed::View::open(&packed_destination(&self.common)?, &self.common)
    }

    pub(crate) fn packed(&self) -> Result<Vec<u8>> {
        Self::packed_at(&self.common.join("packed-refs"))
    }

    pub(crate) fn packed_at(path: &Path) -> Result<Vec<u8>> {
        match fs::read(path) {
            Ok(bytes) => Ok(bytes),
            Err(e) if missing(&e) => Ok(Vec::new()),
            Err(e) => Err(Error::io("read packed references", path, e)),
        }
    }

    pub(crate) fn overlay(
        &self,
        prefix: &[u8],
        current: bool,
        result: &mut std::collections::BTreeMap<Vec<u8>, Target<H>>,
        broken: &mut std::collections::BTreeSet<Vec<u8>>,
    ) -> Result<()> {
        self.visit(prefix, current, |name, value| {
            if let Some(target) = value {
                result.insert(name.to_vec(), target);
            } else {
                broken.insert(name.to_vec());
            }
        })
    }
    fn visit(&self, prefix: &[u8], current: bool, mut emit: impl FnMut(&[u8], Option<Target<H>>)) -> Result<()> {
        self.visit_entries(prefix, current, |name, entry| emit(name, entry.map(|(value, _)| value)))
    }

    pub(crate) fn visit_entries(
        &self,
        prefix: &[u8],
        current: bool,
        emit: impl FnMut(&[u8], Option<(Target<H>, fs::Metadata)>),
    ) -> Result<()> {
        self.walk_entries(prefix, current, false, emit)
    }

    fn walk_entries(
        &self,
        prefix: &[u8],
        current: bool,
        names_only: bool,
        mut emit: impl FnMut(&[u8], Option<(Target<H>, fs::Metadata)>),
    ) -> Result<()> {
        let root = if current { &self.git } else { &self.common };
        let mut dirs = vec![root.join("refs")];
        let mut path = PathBuf::new();
        while let Some(dir) = dirs.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if missing(&e) => continue,
                Err(e) => return Err(Error::io("list references", dir, e)),
            };
            let relative = dir.strip_prefix(root).map_err(|_| Error::invalid("invalid reference path"))?;
            let wanted = child_prefix(relative.as_os_str().as_encoded_bytes(), prefix);
            // Still drain the iterator for errors even when no child can match.
            for item in entries {
                let entry = item.map_err(|e| Error::io("list references", &dir, e))?;
                let Some(wanted) = wanted else { continue };
                let leaf = entry.file_name();
                let name = leaf.as_encoded_bytes();
                let matches = name.starts_with(wanted);
                if name.starts_with(b".") || (!matches && !wanted.starts_with(name)) {
                    continue;
                }
                let kind = entry.file_type().map_err(|e| Error::io("inspect reference", entry.path(), e))?;
                if kind.is_dir() {
                    dirs.push(dir.join(leaf));
                    continue;
                }
                path.clear();
                path.push(&dir);
                path.push(&leaf);
                // The directory iterator follows links for classification; direct lookup
                // still interprets a normalized refs/... link even if it dangles on disk.
                if !names_only && kind.is_symlink() && !path.is_file() {
                    continue;
                }
                if !matches {
                    continue;
                }
                let relative = path.strip_prefix(root).map_err(|_| Error::invalid("invalid reference path"))?;
                let bytes = relative.as_os_str().as_encoded_bytes();
                let Ok(name) = RefName::qualified(bytes) else {
                    if !bytes.ends_with(b".lock") && kind.is_file() {
                        emit(bytes, None);
                    }
                    continue;
                };
                if self.git != self.common && (name.split_scope().0 == Scope::Current) != current {
                    continue;
                }
                if names_only {
                    // Even a dangling link blocks a parent. Never open its target.
                    emit(bytes, None);
                    continue;
                }
                match loose_entry(&path) {
                    Ok(Some(value)) => {
                        emit(bytes, Some(value));
                    }
                    Ok(None) => (),
                    Err(e) if matches!(e.reason(), fori_core::Reason::Corrupt(_)) => {
                        emit(bytes, None);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }
}

mod batch;
mod display;
pub(crate) use display::same as same_generation;
fn log_files(root: &Path, private: Option<bool>, out: &mut Vec<Vec<u8>>) -> Result<()> {
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if dir == root && e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("read log directory", &dir, e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("read log directory", &dir, e))?;
            let leaf = entry.file_name();
            let leaf = leaf.as_encoded_bytes();
            if leaf.starts_with(b".") || leaf.ends_with(b".lock") {
                continue;
            }
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| Error::io("stat reflog", &path, e))?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            // A dangling log link has no entries to expire. Never open or
            // rewrite a symlink pointing at a live file during enumeration.
            if kind.is_symlink() && matches!(path.metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                continue;
            }
            if !kind.is_file() {
                return Err(Error::corrupt("non-regular reflog"));
            }
            let relative = path.strip_prefix(root).map_err(|_| Error::corrupt("invalid reflog path"))?;
            let name = relative.as_os_str().as_encoded_bytes();
            if private.is_none_or(|scope| crate::name::local(name) == scope) {
                out.push(RefName::new(name)?.as_bytes().to_vec());
            }
        }
    }
    Ok(())
}

impl<H: HashKind> RefStore<H> for Files<H> {
    fn prune_log(&self, name: RefName<'_>, cut: crate::LogCut<H>, rewrite: bool) -> Result<()> {
        self.cut_log(name, crate::log::LogEdit::Fixed(cut), rewrite, false)
    }
    fn prune_log_update(&self, name: RefName<'_>, cut: crate::LogCut<H>, rewrite: bool) -> Result<()> {
        self.cut_log(name, crate::log::LogEdit::Fixed(cut), rewrite, true)
    }
    fn expire_log(&self, name: RefName<'_>, plan: &mut crate::LogPlanner<'_, H>) -> Result<()> {
        self.cut_log(name, crate::log::LogEdit::Expire(plan), false, false)
    }

    fn reflog_names(&self) -> Result<Vec<Vec<u8>>> {
        let mut names = Vec::new();
        let linked = self.linked_root().is_some();
        log_files(&self.common.join("logs"), linked.then_some(false), &mut names)?;
        if linked {
            log_files(&self.git.join("logs"), Some(true), &mut names)?;
        }
        names.sort_unstable();
        Ok(names)
    }

    fn reflog_exists(&self, name: RefName<'_>) -> Result<bool> {
        let path = self.path(name, true)?;
        match fs::metadata(&path) {
            Ok(meta) => Ok(meta.is_file()),
            Err(e) if missing(&e) => Ok(false),
            Err(e) => Err(Error::io("stat reflog", path, e)),
        }
    }
    fn read_batch(&self, query: crate::Query<'_>, page: &mut crate::RefPage<H>) -> Result<crate::Next> {
        self.batch(query, page)
    }
    fn display_pages(
        &self,
        prefix: &[u8],
        consume: &mut dyn FnMut(&mut crate::RefPage<H>) -> Result<()>,
    ) -> Result<()> {
        let mut image = display::Image::default();
        let query = crate::Query::Prefix { prefix, after: None };
        self.listing(prefix, consume, |unresolved| self.load(&mut image, query, unresolved))
    }
    fn prepare<'a>(&self, tx: crate::Transaction<'a, H>) -> Result<crate::PreparedUpdate<'a>> {
        self.prepare(tx).map(crate::PreparedUpdate::Files).inspect(crate::store::prepared)
    }
    fn prepare_partial<'a>(
        &self,
        tx: crate::Transaction<'a, H>,
    ) -> Result<(crate::PreparedUpdate<'a>, Vec<crate::Rejection>)> {
        let count = tx.edits.len();
        let mut locked = Vec::new();
        let prepared = self.prepare_inner(tx, count, Some(&mut locked), None, None)?;
        Ok((crate::PreparedUpdate::Files(prepared), locked))
    }
    fn reflog(&self, name: RefName<'_>) -> Result<crate::Reflog<H>> {
        self.reflog(name)
    }
    fn reflog_for_edit(&self, name: RefName<'_>) -> Result<crate::Reflog<H>> {
        let path = self.path(name, true)?;
        crate::publish::check_path(&path, name, true)?;
        let read = |e| Error::io("read reflog", &path, e);
        let (file, stamp) = fori_core::open_regular(&path).map_err(read)?;
        let mut bytes = Vec::new();
        file.take(stamp.len().saturating_add(1)).read_to_end(&mut bytes).map_err(read)?;
        if bytes.len() as u64 != stamp.len() {
            return Err(read(io::Error::new(io::ErrorKind::Interrupted, "reflog changed while reading")));
        }
        Ok(crate::Reflog::from_bytes(bytes))
    }
    fn first_descendant(
        &self,
        names: &[RefName<'_>],
        removed: &std::collections::BTreeSet<&[u8]>,
    ) -> Result<Option<Vec<u8>>> {
        let prefixes = crate::store::descendant_prefixes(names)?;
        let (Some(first), Some(last)) = (prefixes.first(), prefixes.last()) else { return Ok(None) };
        let shared = first.iter().zip(last).take_while(|(a, b)| a == b).count();
        let prefix = first.get(..shared).ok_or_else(|| Error::invalid("invalid reference prefix"))?;
        let mut found: Option<Vec<u8>> = None;
        let mut consider = |key: &[u8]| {
            let end = prefixes.partition_point(|p| p.as_slice() <= key);
            if prefixes.get(..end).and_then(|p| p.last()).is_some_and(|p| key.starts_with(p))
                && !removed.contains(key)
                && found.as_deref().is_none_or(|prior| key < prior)
            {
                found = Some(key.to_vec());
            }
        };
        self.walk_entries(prefix, false, true, |key, _| consider(key))?;
        if self.git != self.common {
            self.walk_entries(prefix, true, true, |key, _| consider(key))?;
        }
        // Read packed refs last: concurrent packing installs before pruning loose refs.
        let mut packed = self.packed_view()?;
        for prefix in &prefixes {
            if found.as_ref().is_some_and(|old| prefix >= old) {
                break;
            }
            let mut skip = None;
            while let Some((key, _, _)) = packed.first::<H>(prefix, skip.as_deref())? {
                if !removed.contains(key.as_slice()) && RefName::new(&key)?.split_scope().0 == Scope::Shared {
                    if found.as_ref().is_none_or(|old| &key < old) {
                        found = Some(key);
                    }
                    break;
                }
                skip = Some(key);
            }
        }
        Ok(found)
    }
    fn present(&self, names: &[RefName<'_>]) -> Result<Vec<bool>> {
        self.presence(names, || self.packed_view())
    }
    fn read_for_update(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        self.check_update_path(name)?;
        self.read(name)
    }

    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        self.read_with(name, || Ok(self.packed_view()?.lookup(name)?.map(|(id, peel)| Target::Direct(id, peel))))
    }
}

impl<H: HashKind> Files<H> {
    fn check_update_path(&self, name: RefName<'_>) -> Result<()> {
        if !self.writable(name) {
            return Err(Error::unsupported("updating special reference"));
        }
        crate::publish::check_path(&self.path(name, false)?, name, false)
    }

    fn read_with(
        &self,
        name: RefName<'_>,
        packed_lookup: impl FnOnce() -> Result<Option<Target<H>>>,
    ) -> Result<Option<Target<H>>> {
        if let Some(value) = self.read_loose(name)? {
            return Ok(crate::store::observed(name, Some(value), false));
        }
        let packed = if name.split_scope().0 == Scope::Shared { packed_lookup()? } else { None };
        Ok(crate::store::observed(name, packed, true))
    }

    /// Raw presence for `show-ref --exists` and `refs exists` only. A symbolic
    /// record exists even when its referent cannot be used as a path.
    pub fn raw_exists(&self, key: &[u8]) -> Result<bool> {
        // Extra separators are equivalent on disk but not in packed-refs.
        let mut normalized;
        let bytes = if key.starts_with(b"refs/") && (key.ends_with(b"/") || key.windows(2).any(|w| w == b"//")) {
            normalized = key.to_vec();
            normalized.dedup_by(|a, b| *a == b'/' && *b == b'/');
            if normalized == b"refs/" {
                return Ok(false);
            }
            normalized.strip_suffix(b"/").unwrap_or(&normalized)
        } else {
            key
        };
        let name = RefName::for_deletion(bytes).map_err(|_| Error::invalid("invalid lookup reference name"))?;
        let mut path = self.loose_path(name)?;
        if key.ends_with(b"/") {
            path.push("");
        }
        let value = match open_loose(&path, true)? {
            Some((Loose::Link(bytes), _)) => Some(Target::Symbolic(bytes)),
            Some((Loose::File(file), _)) => read_record::<H, _>(file, &path, |data| {
                if let Some(link) = data.strip_prefix(b"ref:") {
                    // Only trace valid targets; never expose invalid bytes as a path.
                    return Ok(RefName::stored(link.trim_ascii()).ok().map(|s| Target::Symbolic(s.to_vec())));
                }
                parse_loose(data).map(Some)
            })?,
            None => {
                let packed = if key == bytes && name.split_scope().0 == Scope::Shared {
                    self.packed_view()?.lookup::<H>(name)?.map(|(id, peel)| Target::Direct(id, peel))
                } else {
                    None
                };
                return Ok(crate::store::observed(name, packed, true).is_some());
            }
        };
        if let Some(value) = value {
            let _ = crate::store::observed::<H>(name, Some(value), false);
        }
        Ok(true)
    }

    fn read_loose(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        loose(&self.loose_path(name)?)
    }

    fn loose_path(&self, name: RefName<'_>) -> Result<PathBuf> {
        let path = self.path(name, false)?;
        let (_, bare) = name.split_scope();
        if !bare.as_bytes().starts_with(b"refs/") && (bare.as_bytes().contains(&b'/') || !bare.as_bytes().is_ascii()) {
            crate::publish::check_path(&path, bare, false)?;
            match path.symlink_metadata() {
                Ok(m) if m.is_symlink() => return Err(Error::invalid("symlink in literal reference path")),
                Err(e) if !missing(&e) => return Err(Error::io("inspect literal reference", &path, e)),
                _ => (),
            }
        }
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{Sha1, Sha256};

    struct Count<'a> {
        data: &'a [u8],
        positive: usize,
    }
    impl Read for Count<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.data.read(buf)?;
            if n != 0 {
                self.positive += 1;
            }
            Ok(n)
        }
    }
    fn check<H: HashKind>() -> Result<()> {
        let text = format!("{}\n", "ab".repeat(H::LEN));
        let mut input = Count { data: text.as_bytes(), positive: 0 };
        let path = Path::new("refs/heads/main");
        assert!(matches!(read_loose::<H>(&mut input, path)?, Some(Target::Direct(..))));
        assert_eq!(input.positive, 1);
        let long = format!("ref: refs/heads/{}\n", "a".repeat(400));
        assert!(matches!(read_loose::<H>(long.as_bytes(), path)?, Some(Target::Symbolic(_))));
        let placeholder = b"ref: refs/heads/.invalid\n".as_slice();
        assert!(read_loose::<H>(placeholder, Path::new("HEAD"))?.is_none());
        assert!(read_loose::<H>(placeholder, Path::new("other")).is_err());
        let oversized = format!("ref: refs/heads/{}\n", "b".repeat(65536));
        assert!(read_loose::<H>(oversized.as_bytes(), path).is_err());
        Ok(())
    }
    #[test]
    fn single_positive_read_for_41_and_65_byte_refs_and_bounded_symrefs() -> Result<()> {
        check::<Sha1>()?;
        check::<Sha256>()
    }
}
