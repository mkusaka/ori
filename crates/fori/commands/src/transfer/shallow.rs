//! Stage boundary changes under shallow.lock. Only the recorded commit's
//! parent edges may be missing; a tag, tree or wanted tip never gets a waiver.
use fori_core::{Error, FileMode, HashKind, Id, Lock, ObjectKind, Result};
use fori_history::History;
use fori_net::protocol::Depth;
use fori_odb::{Connectivity, ObjectStore};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::{self, Write},
    num::NonZeroU32,
    path::{Path, PathBuf},
};

pub(crate) fn revision(key: &[u8], raw: &[u8]) -> Result<Depth> {
    if raw.is_empty() || raw.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid shallow revision"));
    }
    if key == b"--shallow-exclude" {
        return Ok(Depth::Exclude(raw.to_vec()));
    }
    // A bare eight-digit number is below Git's timestamp threshold and
    // too large for a date component. Approxidate leaves the clock at now.
    let text = std::str::from_utf8(raw).map_err(|_| Error::invalid("invalid shallow date"))?;
    let compact = raw.len() == 8 && !raw.starts_with(b"0") && raw.iter().all(u8::is_ascii_digit);
    if compact && let Some(now) = std::env::var("GIT_TEST_DATE_NOW").ok().and_then(|v| v.parse().ok()) {
        return Ok(Depth::Since(now));
    }
    let date =
        fori_repo::parse_date(if compact { "" } else { text }).map_err(|_| Error::unsupported("shallow date"))?;
    date.split_once(' ')
        .and_then(|(seconds, _)| seconds.parse().ok())
        .map(Depth::Since)
        .ok_or_else(|| Error::invalid("invalid shallow date"))
}

pub(crate) fn number(raw: &[u8]) -> Result<NonZeroU32> {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|n| n.parse::<NonZeroU32>().ok())
        .filter(|n| n.get() <= i32::MAX as u32)
        .ok_or_else(|| Error::invalid("depth must be a positive number"))
}

pub(crate) fn read<H: HashKind>(path: &Path) -> Result<Vec<Id<H>>> {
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

pub(crate) struct Boundary<H: HashKind> {
    path: PathBuf,
    pub original: Vec<Id<H>>,
    current: BTreeSet<Id<H>>,
}

#[must_use]
pub(super) enum Publication<'a, H: HashKind> {
    Unchanged,
    PreparedBoundary { lock: Lock, boundary: &'a Boundary<H> },
}
impl<H: HashKind> Boundary<H> {
    pub(super) fn open(dir: &Path, depth: Option<Depth>) -> Result<Self> {
        Self::from_file(dir.join("shallow"), depth)
    }
    pub(crate) fn from_file(path: PathBuf, depth: Option<Depth>) -> Result<Self> {
        if path.is_symlink() {
            return Err(Error::invalid("symbolic shallow file"));
        }
        let original = read(&path)?;
        if original.is_empty() && matches!(depth, Some(Depth::Unshallow)) {
            return Err(Error::invalid("--unshallow on a complete repository"));
        }
        let current = original.iter().copied().collect();
        Ok(Self { path, original, current })
    }
    pub(super) fn change(&mut self, id: Id<H>, add: bool) -> io::Result<()> {
        if add {
            self.current.insert(id);
        } else if !self.current.remove(&id) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown unshallow commit"));
        }
        Ok(())
    }
    pub(super) fn changed(&self) -> bool {
        self.current.len() != self.original.len() || self.original.iter().any(|id| !self.current.contains(id))
    }

    pub(super) fn source_change(&mut self, id: Id<H>, add: bool) -> io::Result<()> {
        if !add {
            return Err(io::Error::other("unexpected unshallow without a depth request"));
        }
        self.change(id, true)
    }

    pub(super) fn exclude_complete(&mut self, store: &ObjectStore<H>) -> Result<()> {
        // A peer may be shallower than us. Never cut off history we
        // already have merely because the peer advertises that boundary.
        let before: BTreeSet<_> = self.original.iter().copied().collect();
        let added: Vec<_> = self.current.difference(&before).copied().collect();
        let mut present = Vec::new();
        store.probe(&added, &mut present)?;
        for (id, found) in added.into_iter().zip(present) {
            if found && reachable(store, id, &self.original, &[], None)? {
                self.current.remove(&id);
            }
        }
        Ok(())
    }
    pub(super) fn connected(&self, store: &ObjectStore<H>, tip: Id<H>, haves: &[Id<H>]) -> Result<bool> {
        reachable(store, tip, &self.original, haves, Some(&self.current))
    }
    // A dangling commit or subtree is not evidence that its descendants arrived.
    // Only existing tips stop the walk; shallow commits still require their trees.
    pub(super) fn verify_objects(&self, store: &ObjectStore<H>, tips: &[Id<H>], haves: &[Id<H>]) -> Result<()> {
        self.walk_objects(store, tips.iter().map(|&id| (id, None)).collect(), haves)
    }
    fn walk_objects(
        &self,
        store: &ObjectStore<H>,
        mut pending: Vec<(Id<H>, Option<ObjectKind>)>,
        haves: &[Id<H>],
    ) -> Result<()> {
        let mut seen = HashSet::new();
        let mut reader = store.reader();
        let mut data = Vec::new();
        while let Some((id, expected)) = pending.pop() {
            if haves.binary_search(&id).is_ok() || !seen.insert((id, expected)) {
                continue;
            }
            let (kind, _) = reader.stored_header(&id)?;
            if expected.is_some_and(|want| want != kind) {
                return Err(Error::corrupt(format!("unexpected object type for {id}")));
            }
            if kind != ObjectKind::Blob {
                reader.read(&id, &mut data)?;
                crate::fsck::links(kind, &data, self.current.contains(&id), |child, kind| {
                    pending.push((child, Some(kind)));
                })?;
            }
        }
        Ok(())
    }
    pub(super) fn prepare_clone(&mut self, store: &ObjectStore<H>) -> Result<Publication<'_, H>> {
        // A shallow server advertises roots of unrelated branches as
        // well. Only record roots present in the verified clone pack.
        if self.current.is_empty() {
            return Ok(Publication::Unchanged);
        }
        let ids: Vec<_> = self.current.iter().copied().collect();
        let mut present = Vec::new();
        store.probe(&ids, &mut present)?;
        for (id, found) in ids.into_iter().zip(present) {
            if !found {
                self.current.remove(&id);
            }
        }
        if self.changed() { self.prepare() } else { Ok(Publication::Unchanged) }
    }
    pub(super) fn prepare(&self) -> Result<Publication<'_, H>> {
        let mut lock = Lock::take(&self.path, FileMode::Normal)?;
        if read::<H>(&self.path)? != self.original {
            return Err(Error::invalid("shallow file changed during fetch"));
        }
        for id in &self.current {
            writeln!(lock, "{id}").map_err(|e| Error::io("write shallow file", lock.path(), e))?;
        }
        Ok(Publication::PreparedBoundary { lock, boundary: self })
    }
    pub(crate) fn links<'a>(&'a self, store: &'a ObjectStore<H>) -> Links<'a, H> {
        Links { history: History::new(store, Default::default()), boundary: &self.current, frontier: None }
    }
    pub(super) fn verify_frontier(
        &self,
        store: &ObjectStore<H>,
        links: Links<'_, H>,
        tips: &[Id<H>],
        haves: &[Id<H>],
    ) -> Result<()> {
        // An unrelated pack member may lead to an incomplete local subtree.
        // On failure walk only the requested tips, as before.
        if let Some(roots) = links.frontier
            && self.walk_objects(store, roots.into_iter().collect(), haves).is_ok()
        {
            return Ok(());
        }
        self.verify_objects(store, tips, haves)
    }
    fn publish(&self, lock: Lock, store: &ObjectStore<H>) -> Result<()> {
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
impl<H: HashKind> Publication<'_, H> {
    pub(super) fn commit(self, store: &ObjectStore<H>) -> Result<()> {
        match self {
            Self::Unchanged => Ok(()),
            Self::PreparedBoundary { lock, boundary } => boundary.publish(lock, store),
        }
    }
}

// A previous shallow refusal can leave the entire pack dangling. Object
// presence alone must not turn the next fetch into a successful ref update.
fn reachable<H: HashKind>(
    store: &ObjectStore<H>,
    tip: Id<H>,
    original: &[Id<H>],
    haves: &[Id<H>],
    incoming: Option<&BTreeSet<Id<H>>>,
) -> Result<bool> {
    use fori_history::{Peel, peel};
    let (commit, kind) = peel(store, tip, Peel::Tags, &mut Vec::new())?;
    if kind != ObjectKind::Commit {
        return Ok(true);
    }
    let mut history = History::new(store, Default::default());
    let mut pending = vec![history.position(commit)?];
    let mut seen = std::collections::HashSet::new();
    while let Some(pos) = pending.pop() {
        if !seen.insert(pos) {
            continue;
        }
        let id = history.id(pos)?;
        if haves.binary_search(&id).is_ok() || original.contains(&id) {
            continue;
        }
        // Even a parentless commit can be advertised as a new boundary.
        // A complete pack does not authorize an implicit shallow update.
        if incoming.is_some_and(|roots| roots.contains(&id)) || !store.stored(&id)? {
            return Ok(false);
        }
        pending.extend_from_slice(history.get(pos)?.parents);
    }
    Ok(true)
}

pub(crate) struct Links<'a, H: HashKind> {
    history: History<'a, H>,
    boundary: &'a BTreeSet<Id<H>>,
    frontier: Option<HashSet<(Id<H>, Option<ObjectKind>)>>,
}
impl<H: HashKind> Links<'_, H> {
    pub(super) fn track(&mut self, tips: &[Id<H>]) {
        self.frontier = Some(tips.iter().map(|&id| (id, None)).collect());
    }
}
impl<H: HashKind> Connectivity<H> for Links<'_, H> {
    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        self.history.check(id, expected)?;
        if let Some(roots) = &mut self.frontier {
            roots.insert((*id, Some(expected)));
        }
        Ok(())
    }
    fn received(&mut self, id: Id<H>, kind: ObjectKind, body: Option<&[u8]>) {
        let Some(roots) = &mut self.frontier else { return };
        roots.remove(&(id, None));
        // The receiver can suppress fsck diagnostics (e.g. unsorted trees).
        // Keep the closure walk's structural parser, using the bytes already in hand.
        if let Some(data) = body
            && crate::fsck::links::<H>(kind, data, self.boundary.contains(&id), |_, _| {}).is_err()
        {
            self.frontier = None;
        }
    }
    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        if self.boundary.contains(commit) {
            return Ok(());
        }
        self.check(parent, ObjectKind::Commit)
    }
}
