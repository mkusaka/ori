mod compact;
mod decode;
mod encode;
#[cfg(test)]
mod mutations;
mod write;
use crate::{RefName, RefStore, References, Reflog, Scope, Target, name::local};
use fori_core::{Error, HashKind, Result};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
pub use write::TablePrepared;

#[derive(Default)]
struct Snapshot<H: HashKind> {
    list: Vec<u8>,
    min: Option<u64>,
    max: u64,
    tombstones: Option<encode::Delta<H>>,
    refs: BTreeMap<Vec<u8>, (u64, Target<H>)>,
    logs: BTreeMap<Vec<u8>, BTreeMap<u64, Vec<u8>>>,
}

#[derive(Clone, Copy)]
struct Settings {
    sync: bool,
    timeout: crate::LockTimeout,
    factor: u8,
}
impl Default for Settings {
    fn default() -> Self {
        Self { sync: false, timeout: crate::LockTimeout::REFERENCE, factor: 2 }
    }
}

pub struct Reftable<H: HashKind> {
    dir: PathBuf,
    common: Option<Box<Self>>,
    settings: Settings,
    cache: Mutex<Arc<Snapshot<H>>>,
}

impl<H: HashKind> Reftable<H> {
    pub fn new(git_dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: git_dir.into().join("reftable"),
            common: None,
            settings: Settings::default(),
            cache: Mutex::default(),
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

    fn scoped(&self, scope: Scope<'_>) -> Result<Arc<Snapshot<H>>> {
        let main = self.common.as_deref().unwrap_or(self);
        match scope {
            Scope::Current => self.snapshot(),
            Scope::Main | Scope::Shared => main.snapshot(),
            Scope::Linked(id) => {
                let root = main.dir.parent().ok_or_else(|| Error::invalid("missing common directory"))?;
                Self::new(root.join("worktrees").join(crate::files::os(id)?)).snapshot()
            }
        }
    }

    #[must_use]
    pub fn with_fsync(mut self, reference: bool) -> Self {
        self.settings.sync = reference;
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

    fn snapshot(&self) -> Result<Arc<Snapshot<H>>> {
        let path = self.dir.join("tables.list");
        let mut cache = self.cache.lock().map_err(|_| Error::invalid("reftable cache unavailable"))?;
        'reload: for _ in 0..4 {
            let list = fs::read(&path).map_err(|e| Error::io("read tables.list", &path, e))?;
            if cache.list == list {
                return Ok(Arc::clone(&cache));
            }
            let mut next = Snapshot::default();
            for line in list.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
                let name = std::str::from_utf8(line).map_err(|_| Error::corrupt("invalid table name"))?;
                if !name.ends_with(".ref") || name.contains(['/', '\\', ':', '\0']) {
                    return Err(Error::corrupt("invalid table name"));
                }
                let file = self.dir.join(name);
                match fs::read(&file) {
                    Ok(data) => next.apply(&data)?,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::NotFound && fs::read(&path).is_ok_and(|new| new != list) =>
                    {
                        continue 'reload;
                    }
                    Err(e) => return Err(Error::io("read reftable", file, e)),
                }
            }
            next.list = list;
            *cache = Arc::new(next);
            return Ok(Arc::clone(&cache));
        }
        Err(Error::invalid("reftable stack changed repeatedly"))
    }

    pub fn reflog(&self, name: RefName<'_>) -> Result<Reflog<H>> {
        let (scope, name) = name.split_scope();
        let snapshot = self.scoped(scope)?;
        let mut data = Vec::new();
        if let Some(entries) = snapshot.logs.get(name.as_bytes()) {
            for line in entries.values() {
                data.extend_from_slice(line);
            }
        }
        Ok(Reflog::from_bytes(data))
    }
}

impl<H: HashKind> RefStore<H> for Reftable<H> {
    fn read_batch(&self, query: crate::Query<'_>, page: &mut crate::RefPage<H>) -> Result<crate::Next> {
        use crate::{Next, Query};
        use std::ops::Bound::{Included, Unbounded};
        page.clear();
        let here = self.snapshot()?;
        let shared = match &self.common {
            Some(store) => store.snapshot()?,
            None => Arc::clone(&here),
        };
        let mut lookup = |name: RefName<'_>| {
            if name.is_pseudo() {
                return self.read(name);
            }
            let (scope, bare) = name.split_scope();
            let stack = match scope {
                Scope::Current => &here,
                Scope::Main | Scope::Shared => &shared,
                Scope::Linked(_) => return self.read(name),
            };
            Ok(stack.refs.get(bare.as_bytes()).map(|(_, target)| target.clone()))
        };
        let (prefix, after) = match query {
            Query::Candidates(names) => return page.candidates(names, lookup),
            Query::Prefix { prefix, after } => (prefix, after),
        };
        let start = after.map_or(prefix, |a| a.max(prefix));
        let range = (Included(start), Unbounded);
        let mut common = shared
            .refs
            .range::<[u8], _>(range)
            .take_while(|(key, _)| key.starts_with(prefix))
            .filter(|(key, _)| self.common.is_none() || !local(key))
            .peekable();
        let mut current = self
            .common
            .iter()
            .flat_map(|_| here.refs.range::<[u8], _>(range))
            .take_while(|(key, _)| key.starts_with(prefix))
            .filter(|(key, _)| local(key))
            .peekable();
        loop {
            let row = match (common.peek(), current.peek()) {
                (Some(a), Some(b)) if a.0 > b.0 => current.next(),
                (Some(_), _) => common.next(),
                _ => current.next(),
            };
            let Some((key, (_, target))) = row else { break };
            if key.starts_with(b"refs/")
                && after != Some(key.as_slice())
                && page.push(key, target, &mut lookup)? == Next::More
            {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
    fn prepare<'a>(&self, tx: crate::Transaction<'a, H>) -> Result<crate::PreparedUpdate<'a>> {
        self.prepare(tx).map(crate::PreparedUpdate::Table)
    }
    fn reflog(&self, name: RefName<'_>) -> Result<Reflog<H>> {
        self.reflog(name)
    }
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        if name.is_pseudo() {
            let root = self.dir.parent().ok_or_else(|| Error::invalid("missing git directory"))?;
            return crate::files::loose(&root.join(crate::files::os(name.as_bytes())?));
        }
        let (scope, name) = name.split_scope();
        Ok(self.scoped(scope)?.refs.get(name.as_bytes()).map(|(_, value)| value.clone()))
    }
    fn scan(&self, prefix: &[u8]) -> Result<References<H>> {
        let snapshot = self.snapshot()?;
        let mut refs: References<H> = snapshot
            .refs
            .range::<[u8], _>((std::ops::Bound::Included(prefix), std::ops::Bound::Unbounded))
            .take_while(|(name, _)| name.starts_with(prefix))
            .filter(|(name, _)| name.starts_with(b"refs/") && (self.common.is_none() || local(name)))
            .map(|(name, (_, target))| (name.clone(), target.clone()))
            .collect();
        if let Some(common) = &self.common {
            refs.extend(common.scan(prefix)?.into_iter().filter(|(name, _)| !local(name)));
        }
        crate::store::live_refs(self, refs)
    }
}
