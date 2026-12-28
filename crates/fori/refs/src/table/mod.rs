mod compact;
mod decode;
mod encode;
#[cfg(test)]
mod mutations;
mod write;
use crate::{RefName, RefStore, References, Reflog, Target};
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

pub struct Reftable<H: HashKind> {
    dir: PathBuf,
    cache: Mutex<Arc<Snapshot<H>>>,
}

impl<H: HashKind> Reftable<H> {
    pub fn new(git_dir: impl Into<PathBuf>) -> Self {
        Self { dir: git_dir.into().join("reftable"), cache: Mutex::default() }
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
        let snapshot = self.snapshot()?;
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
    fn prepare<'a>(&self, tx: crate::Transaction<'a, H>) -> Result<crate::PreparedUpdate<'a>> {
        self.prepare(tx).map(crate::PreparedUpdate::Table)
    }
    fn reflog(&self, name: RefName<'_>) -> Result<Reflog<H>> {
        self.reflog(name)
    }
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        Ok(self.snapshot()?.refs.get(name.as_bytes()).map(|(_, value)| value.clone()))
    }
    fn scan(&self, prefix: &[u8]) -> Result<References<H>> {
        let snapshot = self.snapshot()?;
        Ok(snapshot
            .refs
            .range::<[u8], _>((std::ops::Bound::Included(prefix), std::ops::Bound::Unbounded))
            .take_while(|(name, _)| name.starts_with(prefix))
            .filter(|(name, _)| name.starts_with(b"refs/"))
            .map(|(name, (_, target))| (name.clone(), target.clone()))
            .collect())
    }
}
