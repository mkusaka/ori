mod batch;
mod compact;
mod decode;
mod encode;
mod migrate;
mod point;
pub use migrate::Migration;
#[cfg(test)]
mod mutations;
mod write;
use crate::{RefName, RefStore, Reflog, Scope, Target};
use fori_core::{Error, HashKind, Id, Result};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
pub use write::TablePrepared;

// Pin the generation actually read, without following a replacement or chasing a growing file.
fn read_regular(path: &Path) -> std::io::Result<(Vec<u8>, fs::Metadata)> {
    let (input, stamp) = fori_core::open_regular(path)?;
    Ok((read_sized(&input, &stamp)?, stamp))
}

fn read_sized(input: &fs::File, stamp: &fs::Metadata) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    input.take(stamp.len().saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != stamp.len() {
        return Err(std::io::Error::other("reftable changed while reading"));
    }
    Ok(bytes)
}

fn read_list(path: &Path) -> Result<(Vec<u8>, fs::Metadata)> {
    reload(|| list_generation(path))
}

fn list_generation(path: &Path) -> Result<Option<(Vec<u8>, fs::Metadata)>> {
    let read = |e| Error::io("read tables.list", path, e);
    let (input, stamp) = fori_core::open_regular(path).map_err(read)?;
    #[cfg(test)]
    mutations::after_list_open(path);
    let bytes = read_sized(&input, &stamp);
    let current = match path.symlink_metadata() {
        Ok(current) => current,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(read(e)),
    };
    if !current.is_file() {
        return Err(Error::corrupt("invalid reftable list file type"));
    }
    if (current.dev(), current.ino()) != (stamp.dev(), stamp.ino()) {
        return Ok(None);
    }
    let bytes = bytes.map_err(read)?;
    // Appending to an incomplete record would concatenate two table names.
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        return Err(Error::corrupt("unterminated reftable list"));
    }
    Ok(Some((bytes, stamp)))
}

fn list_names(bytes: &[u8], verify: bool) -> Result<impl Iterator<Item = &str>> {
    let invalid = || Error::corrupt("invalid table name");
    let list = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let names = list.split('\n').filter(|name| !name.is_empty());
    for name in names.clone() {
        if (!verify && !name.ends_with(".ref"))
            || matches!(name, "." | ".." | "tables.list")
            || name.contains(['/', '\\', ':', '\0'])
        {
            return Err(invalid());
        }
    }
    Ok(names)
}

// Git reftable/stack.c:reftable_stack_reload_maybe_reuse gives concurrent compaction
// three seconds. Retry a replaced list or a missing member from an older list.
fn reload<T>(mut attempt: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let budget = Duration::from_secs(3);
    let mut delay = Duration::from_millis(1);
    let mut tries = 0u32;
    while tries < 3 || start.elapsed() < budget {
        if let Some(value) = attempt()? {
            return Ok(value);
        }
        tries = tries.saturating_add(1);
        std::thread::sleep(delay.min(budget.saturating_sub(start.elapsed())));
        delay = delay.saturating_mul(2).min(Duration::from_millis(100));
    }
    Err(Error::invalid("reftable stack changed repeatedly"))
}

#[derive(Default)]
struct Snapshot<H: HashKind> {
    list: Vec<u8>,
    members: Vec<(PathBuf, fs::Metadata)>,
    min: Option<u64>,
    max: u64,
    validation_only: bool,
    #[cfg(test)]
    tombstones: Option<encode::Delta<H>>,
    refs: BTreeMap<Vec<u8>, (u64, Target<H>)>,
    logs: BTreeMap<Vec<u8>, LogEntries>,
}

// Most short-lived branches have only their creation log. Avoid allocating
// a B-tree node for each of them, but keep log update costs bounded as they grow.
#[derive(Default)]
enum LogEntries {
    #[default]
    Empty,
    One(u64, Vec<u8>),
    Many(BTreeMap<u64, Vec<u8>>),
}

impl LogEntries {
    fn insert(&mut self, index: u64, line: Vec<u8>) {
        match self {
            Self::Empty => *self = Self::One(index, line),
            Self::One(old, value) if *old == index => *value = line,
            Self::One(old, value) => {
                *self = Self::Many(BTreeMap::from([(*old, std::mem::take(value)), (index, line)]));
            }
            Self::Many(entries) => {
                entries.insert(index, line);
            }
        }
    }

    fn remove(&mut self, index: &u64) {
        match self {
            Self::One(old, _) if old == index => *self = Self::Empty,
            Self::Many(entries) => {
                entries.remove(index);
            }
            _ => (),
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty) || matches!(self, Self::Many(entries) if entries.is_empty())
    }

    fn iter(&self) -> impl Iterator<Item = (&u64, &Vec<u8>)> + Clone {
        let (one, many) = match self {
            Self::Empty => (None, None),
            Self::One(index, line) => (Some((index, line)), None),
            Self::Many(entries) => (None, Some(entries)),
        };
        one.into_iter().chain(many.into_iter().flat_map(BTreeMap::iter))
    }
}

impl<H: HashKind> Snapshot<H> {
    fn check_members(&self, other: &Self) -> Result<()> {
        if self.members.len() != other.members.len()
            || self
                .members
                .iter()
                .zip(&other.members)
                .any(|((name, old), (other, new))| name != other || !crate::files::same_generation(old, new))
        {
            return Err(Error::invalid("reftable member changed"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Settings {
    shared: i32,
    block_size: usize,
    restart_interval: usize,
    index_objects: bool,
    sync: Option<fori_core::FsyncMethod>,
    timeout: crate::LockTimeout,
    factor: u8,
    auto_compact: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            shared: 0,
            block_size: 4096,
            restart_interval: 16,
            index_objects: true,
            sync: None,
            timeout: crate::LockTimeout::REFERENCE,
            factor: 2,
            auto_compact: true,
        }
    }
}

pub struct Reftable<H: HashKind> {
    dir: PathBuf,
    common: Option<Box<Self>>,
    settings: Settings,
    cache: Mutex<Arc<Snapshot<H>>>,
    point_cache: Mutex<Option<Arc<point::Stack<H>>>>,
}

impl<H: HashKind> Reftable<H> {
    pub fn new(git_dir: impl Into<PathBuf>) -> Self {
        let git_dir = git_dir.into();
        crate::store::opened(&git_dir);
        Self {
            dir: git_dir.join("reftable"),
            common: None,
            settings: Settings::default(),
            cache: Mutex::default(),
            point_cache: Mutex::default(),
        }
    }

    pub fn with_common_dir(git_dir: impl Into<PathBuf>, common_dir: impl Into<PathBuf>) -> Self {
        let mut store = Self::new(git_dir);
        let shared = Self::new(common_dir);
        if store.dir != shared.dir {
            store.common = Some(Box::new(shared));
        }
        store
    }

    fn point_view(&self, writing: bool) -> Result<Arc<point::Stack<H>>> {
        let unavailable = || Error::invalid("reftable cache unavailable");
        let mut point_cache = self.point_cache.lock().map_err(|_| unavailable())?;
        let points = point::Stack::<H>::open(&self.dir, point_cache.as_ref())?;
        let mut cached = self.cache.lock().map_err(|_| unavailable())?;
        if cached.list != points.meta.list {
            // Remember read generations for a later write, without caching unrelated rows.
            *cached = Arc::new(Snapshot {
                list: points.meta.list.clone(),
                members: points.meta.members.clone(),
                validation_only: true,
                ..Snapshot::default()
            });
        } else if writing {
            cached.check_members(&points.meta)?;
        }
        *point_cache = Some(Arc::clone(&points));
        Ok(points)
    }

    fn points(&self, scope: Scope<'_>) -> Result<Arc<point::Stack<H>>> {
        let main = self.common.as_deref().unwrap_or(self);
        match scope {
            Scope::Current => self.point_view(false),
            Scope::Main | Scope::Shared => main.point_view(false),
            Scope::Linked(id) => {
                let root = main.dir.parent().ok_or_else(|| Error::invalid("missing common directory"))?;
                point::Stack::open(&root.join("worktrees").join(crate::files::os(id)?).join("reftable"), None)
            }
        }
    }

    #[must_use]
    pub fn with_fsync(self, reference: bool) -> Self {
        self.with_fsync_method(reference.then(fori_core::FsyncMethod::default))
    }

    pub fn with_fsync_method(mut self, method: Option<fori_core::FsyncMethod>) -> Self {
        self.settings.sync = method;
        self
    }

    #[must_use]
    pub fn with_lock_timeout(mut self, timeout: crate::LockTimeout) -> Self {
        self.settings.timeout = timeout;
        self
    }

    #[must_use]
    pub fn with_geometric_factor(mut self, factor: u8) -> Self {
        self.settings.factor = if factor == 0 { 2 } else { factor };
        self
    }

    /// Control opportunistic compaction after publication, independently of
    /// explicit pack-refs and maintenance requests.
    #[must_use]
    pub fn with_auto_compaction(mut self, enabled: bool) -> Self {
        self.settings.auto_compact = enabled;
        self
    }

    pub fn with_write_options(mut self, shared: i32, size: i64, restart: i64, index: bool) -> Result<Self> {
        if !(0..=0xff_ffff).contains(&size) {
            return Err(Error::invalid("reftable block size cannot exceed 16MB"));
        }
        if !(0..=65535).contains(&restart) {
            return Err(Error::invalid("reftable block size cannot exceed 65535"));
        }
        self.settings.shared = shared;
        self.settings.block_size = if size == 0 { 4096 } else { size as usize };
        self.settings.restart_interval = if restart == 0 { 16 } else { restart as usize };
        self.settings.index_objects = index;
        Ok(self)
    }

    fn snapshot(&self) -> Result<Arc<Snapshot<H>>> {
        self.load_snapshot(false)
    }

    fn load_snapshot(&self, verify: bool) -> Result<Arc<Snapshot<H>>> {
        fori_core::trace::count("reftable", "stack_reads");
        let path = self.dir.join("tables.list");
        let mut cache = self.cache.lock().map_err(|_| Error::invalid("reftable cache unavailable"))?;
        reload(|| {
            let Some((list, _)) = list_generation(&path)? else { return Ok(None) };
            if !verify && cache.list == list && !cache.validation_only {
                return Ok(Some(Arc::clone(&cache)));
            }
            let mut next = Snapshot::default();
            for name in list_names(&list, verify)? {
                let file = self.dir.join(name);
                if verify && file.symlink_metadata().is_ok_and(|meta| !meta.is_file()) {
                    return Err(Error::corrupt("invalid table file type"));
                }
                match read_regular(&file) {
                    Ok((data, stamp)) => {
                        next.apply(&data)?;
                        next.members.push((file, stamp));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if list_generation(&path)?.is_none_or(|(new, _)| new != list) {
                            return Ok(None);
                        }
                        return Err(Error::io("read reftable", file, e));
                    }
                    Err(e) => return Err(Error::io("read reftable", file, e)),
                }
            }
            next.list = list;
            // A diagnostic read tolerates noncanonical names. Never cache it for a writer.
            if verify {
                return Ok(Some(Arc::new(next)));
            }
            if cache.list == next.list {
                cache.check_members(&next)?;
            }
            *cache = Arc::new(next);
            Ok(Some(Arc::clone(&cache)))
        })
    }

    /// Decode the full stack, including log blocks normally skipped by reference pages.
    pub fn verify(&self, relative: &std::path::Path, mut member: impl FnMut(&[u8])) -> Result<()> {
        let snapshot = self.load_snapshot(true)?;
        for table in snapshot.list.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
            member(table);
        }
        for (name, (_, target)) in &snapshot.refs {
            RefName::new(name)?;
            match target {
                Target::Direct(id, _) if id.is_null() => return Err(Error::corrupt("null reference id")),
                Target::Symbolic(dest) => {
                    if !RefName::new(dest).is_ok_and(RefName::is_root) && RefName::qualified(dest).is_err() {
                        return Err(Error::invalid(format!(
                            "{}: badReferentName: points to invalid refname '{}'",
                            String::from_utf8_lossy(name),
                            String::from_utf8_lossy(dest)
                        )));
                    }
                    if name == b"HEAD" && !dest.starts_with(b"refs/heads/") {
                        return Err(Error::invalid(format!(
                            "{}: badHeadTarget: HEAD points to non-branch '{}'",
                            relative.join("HEAD").display(),
                            String::from_utf8_lossy(dest)
                        )));
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }

    /// Visit one local stack without resolving symbolic targets or consulting the common stack.
    /// Logs include names without live refs, in oldest-first order with zero-based positions per name.
    pub fn visit_local(
        &self,
        mut reference: impl FnMut(&[u8], &Target<H>) -> Result<()>,
        mut log: impl FnMut(&[u8], usize, crate::LogEntry<'_, H>) -> Result<()>,
    ) -> Result<()> {
        let snapshot = self.snapshot()?;
        for (name, (_, target)) in &snapshot.refs {
            reference(name, target)?;
        }
        for (name, entries) in &snapshot.logs {
            for (position, (_, line)) in entries.iter().enumerate() {
                let entry = line
                    .strip_suffix(b"\n")
                    .and_then(crate::log::parse)
                    .ok_or_else(|| Error::corrupt("invalid reftable log entry"))?;
                log(name, position, entry)?;
            }
        }
        Ok(())
    }

    pub fn reflog(&self, name: RefName<'_>) -> Result<Reflog<H>> {
        let (scope, name) = name.split_scope();
        let main = self.common.as_deref().unwrap_or(self);
        let snapshot = match scope {
            Scope::Current => self.snapshot(),
            Scope::Main | Scope::Shared => main.snapshot(),
            Scope::Linked(id) => {
                let root = main.dir.parent().ok_or_else(|| Error::invalid("missing common directory"))?;
                Self::new(root.join("worktrees").join(crate::files::os(id)?)).snapshot()
            }
        }?;
        Ok(Self::log(snapshot.logs.get(name.as_bytes())))
    }

    fn log(entries: Option<&LogEntries>) -> Reflog<H> {
        let mut data = Vec::new();
        if let Some(entries) = entries {
            for (_, line) in entries.iter() {
                if crate::log::parse::<H>(line).is_some_and(|e| e.old.is_null() && e.new.is_null()) {
                    continue;
                }
                data.extend_from_slice(line);
            }
        }
        Reflog::from_bytes(data)
    }
}

impl<H: HashKind> RefStore<H> for Reftable<H> {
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
        let mut collect = |snapshot: &Snapshot<H>, private: Option<bool>| -> Result<()> {
            for (name, entries) in &snapshot.logs {
                if !entries.is_empty() && private.is_none_or(|scope| crate::name::local(name) == scope) {
                    names.push(RefName::new(name)?.as_bytes().to_vec());
                }
            }
            Ok(())
        };
        collect(&*self.snapshot()?, self.common.as_ref().map(|_| true))?;
        if let Some(common) = &self.common {
            collect(&*common.snapshot()?, Some(false))?;
            names.sort_unstable();
        }
        Ok(names)
    }

    fn display_reflogs(&self, visit: &mut crate::LogVisitor<'_, H>) -> Result<()> {
        let current = self.snapshot()?;
        let common = self.common.as_ref().map(|table| table.snapshot()).transpose()?;
        let mut local = current
            .logs
            .iter()
            .filter(|(name, entries)| !entries.is_empty() && (common.is_none() || crate::name::local(name)))
            .peekable();
        let mut shared = common
            .iter()
            .flat_map(|snapshot| &snapshot.logs)
            .filter(|(name, entries)| !entries.is_empty() && !crate::name::local(name))
            .peekable();
        while let Some((name, entries)) = match (local.peek(), shared.peek()) {
            (Some((name, _)), Some((other, _))) if name > other => shared.next(),
            (Some(_), _) => local.next(),
            _ => shared.next(),
        } {
            fori_core::check_interrupt();
            visit(RefName::new(name)?.as_bytes(), &Self::log(Some(entries)))?;
        }
        Ok(())
    }

    fn reflog_exists(&self, name: RefName<'_>) -> Result<bool> {
        let (scope, bare) = name.split_scope();
        Ok(!self.points(scope)?.logs(bare.as_bytes(), true)?.is_empty())
    }
    fn read_batch(&self, query: crate::Query<'_>, page: &mut crate::RefPage<H>) -> Result<crate::Next> {
        self.batch(query, page)
    }
    fn display_pages(
        &self,
        prefix: &[u8],
        consume: &mut dyn FnMut(&mut crate::RefPage<H>) -> Result<()>,
    ) -> Result<()> {
        self.listing(prefix, consume)
    }
    fn prepare<'a>(&self, tx: crate::Transaction<'a, H>) -> Result<crate::PreparedUpdate<'a>> {
        self.prepare(tx).map(crate::PreparedUpdate::Table).inspect(crate::store::prepared)
    }
    fn prepare_partial<'a>(
        &self,
        tx: crate::Transaction<'a, H>,
    ) -> Result<(crate::PreparedUpdate<'a>, Vec<crate::Rejection>)> {
        let mut rejected = Vec::new();
        let prepared = self.prepare_inner(tx, Some(&mut rejected))?;
        let update = crate::PreparedUpdate::Table(prepared);
        crate::store::prepared(&update);
        Ok((update, rejected))
    }
    fn reflog(&self, name: RefName<'_>) -> Result<Reflog<H>> {
        self.reflog(name)
    }
    fn reflog_tail_mismatch(&self, name: RefName<'_>, expected: &[Id<H>]) -> Result<Option<Id<H>>> {
        let (scope, bare) = name.split_scope();
        self.points(scope)?.reflog_tail_mismatch(bare.as_bytes(), expected)
    }
    fn resolve_for_display(&self, name: RefName<'_>) -> Result<crate::Resolved<H>> {
        self.display(name)
    }
    fn first_descendant(
        &self,
        names: &[RefName<'_>],
        removed: &std::collections::BTreeSet<&[u8]>,
    ) -> Result<Option<Vec<u8>>> {
        let mut shared = None;
        let mut current = None;
        for prefix in crate::store::descendant_prefixes(names)? {
            let (slot, scope) = if self.common.is_some() && crate::name::local(&prefix) {
                (&mut current, Scope::Current)
            } else {
                (&mut shared, Scope::Shared)
            };
            let snapshot = match slot {
                Some(snapshot) => snapshot,
                None => slot.insert(self.points(scope)?),
            };
            if let Some(child) = snapshot.first_child(&prefix, |key| removed.contains(key))? {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }
    fn present(&self, names: &[RefName<'_>]) -> Result<Vec<bool>> {
        let mut shared = None;
        let mut result = Vec::with_capacity(names.len());
        for &name in names {
            if name.is_pseudo() || name.split_scope().0 != Scope::Shared {
                result.push(self.read(name)?.is_some());
                continue;
            }
            let snapshot = match &shared {
                Some(snapshot) => snapshot,
                None => shared.insert(self.points(Scope::Shared)?),
            };
            let value = snapshot.read(name.as_bytes())?;
            result.push(crate::store::observed(name, value, false).is_some());
        }
        Ok(result)
    }
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        if name.is_pseudo() {
            let root = self.dir.parent().ok_or_else(|| Error::invalid("missing git directory"))?;
            let value = crate::files::loose(&root.join(crate::files::os(name.as_bytes())?))?;
            return Ok(crate::store::observed(name, value, false));
        }
        let (scope, bare) = name.split_scope();
        let value = self.points(scope)?.read(bare.as_bytes())?;
        Ok(crate::store::observed(name, value, false))
    }
}
