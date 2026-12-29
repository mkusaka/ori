//! Stage boundary changes under shallow.lock. Only the recorded commit's
//! parent edges may be missing; a tag, tree or wanted tip never gets a waiver.
use fori_core::{Error, FileMode, HashKind, Id, Lock, ObjectKind, Result};
use fori_history::History;
use fori_net::protocol::Depth;
use fori_odb::{Connectivity, ObjectStore};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    num::NonZeroU32,
    path::{Path, PathBuf},
};

pub(crate) fn number(raw: &[u8]) -> Result<NonZeroU32> {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|n| n.parse::<NonZeroU32>().ok())
        .filter(|n| n.get() <= i32::MAX as u32)
        .ok_or_else(|| Error::invalid("depth must be a positive number"))
}

fn read<H: HashKind>(path: &Path) -> Result<Vec<Id<H>>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("read shallow file", path, e)),
    };
    data.split_inclusive(|&b| b == b'\n')
        .map(|line| {
            Id::from_hex(line.strip_suffix(b"\n").unwrap_or(line))
                .ok_or_else(|| Error::corrupt("invalid shallow boundary"))
        })
        .collect()
}

pub(super) struct Boundary<H: HashKind> {
    path: PathBuf,
    pub original: Vec<Id<H>>,
    current: BTreeSet<Id<H>>,
    lock: Option<Lock>,
}
impl<H: HashKind> Boundary<H> {
    pub(super) fn open(dir: &Path, depth: Option<Depth>) -> Result<Self> {
        let path = dir.join("shallow");
        if path.is_symlink() {
            return Err(Error::invalid("symbolic shallow file"));
        }
        let original = read(&path)?;
        if original.is_empty() && matches!(depth, Some(Depth::Unshallow)) {
            return Err(Error::invalid("--unshallow on a complete repository"));
        }
        let current = original.iter().copied().collect();
        Ok(Self { path, original, current, lock: None })
    }
    pub(super) fn change(&mut self, id: Id<H>, add: bool) -> io::Result<()> {
        if add {
            self.current.insert(id);
        } else if !self.current.remove(&id) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown unshallow commit"));
        }
        Ok(())
    }
    pub(super) fn exclude_complete(&mut self, store: &ObjectStore<H>) -> Result<()> {
        // A peer may be shallower than us. Never cut off history we
        // already have merely because the peer advertises that boundary.
        let before: BTreeSet<_> = self.original.iter().copied().collect();
        let added: Vec<_> = self.current.difference(&before).copied().collect();
        let mut present = Vec::new();
        store.probe(&added, &mut present)?;
        for (id, found) in added.into_iter().zip(present) {
            if found {
                self.current.remove(&id);
            }
        }
        Ok(())
    }
    pub(super) fn prepare_clone(&mut self, store: &ObjectStore<H>) -> Result<()> {
        // A shallow server advertises roots of unrelated branches as
        // well. Only record roots present in the verified clone pack.
        if self.current.is_empty() {
            return Ok(());
        }
        let ids: Vec<_> = self.current.iter().copied().collect();
        let mut present = Vec::new();
        store.probe(&ids, &mut present)?;
        for (id, found) in ids.into_iter().zip(present) {
            if !found {
                self.current.remove(&id);
            }
        }
        if self.current.is_empty() { Ok(()) } else { self.prepare() }
    }
    pub(super) fn prepare(&mut self) -> Result<()> {
        let mut lock = Lock::take(&self.path, FileMode::Normal)?;
        if read::<H>(&self.path)? != self.original {
            return Err(Error::invalid("shallow file changed during fetch"));
        }
        for id in &self.current {
            writeln!(lock, "{id}").map_err(|e| Error::io("write shallow file", lock.path(), e))?;
        }
        self.lock = Some(lock);
        Ok(())
    }
    pub(super) fn links<'a>(&'a self, store: &'a ObjectStore<H>) -> impl Connectivity<H> + 'a {
        Links { history: History::new(store, Default::default()), boundary: &self.current }
    }
    pub(super) fn commit(mut self, store: &ObjectStore<H>) -> Result<()> {
        let Some(lock) = self.lock.take() else { return Ok(()) };
        let mut history = History::new(store, Default::default());
        for id in &self.current {
            history.check(id, ObjectKind::Commit)?;
        }
        // A server cannot remove an old boundary without supplying its parents.
        let mut parents = Vec::new();
        for &id in &self.original {
            if !self.current.contains(&id) {
                let pos = history.position(id)?;
                parents.extend_from_slice(history.get(pos)?.parents);
                for parent in parents.drain(..) {
                    history.check(&history.id(parent)?, ObjectKind::Commit)?;
                }
            }
        }
        if self.current.is_empty() {
            if !self.original.is_empty() {
                fs::remove_file(&self.path).map_err(|e| Error::io("remove shallow file", &self.path, e))?;
            }
            return Ok(());
        }
        lock.commit()
    }
}
struct Links<'a, H: HashKind> {
    history: History<'a, H>,
    boundary: &'a BTreeSet<Id<H>>,
}
impl<H: HashKind> Connectivity<H> for Links<'_, H> {
    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        self.history.check(id, expected)
    }
    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        if self.boundary.contains(commit) {
            return Ok(());
        }
        self.check(parent, ObjectKind::Commit)
    }
}
