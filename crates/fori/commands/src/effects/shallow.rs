//! Keep shallow.lock across pack installation. A boundary can only be
//! published after checking the newly visible edges in the installed store.
use crate::transfer::shallow::{self, Boundary};
use fori_core::{Error, FileMode, HashKind, Lock, ObjectKind, Result};
use fori_history::History;
use fori_odb::{Connectivity, ObjectStore};
use std::{fs, io::Write};

#[must_use]
pub(crate) struct Prepared<'a, H: HashKind> {
    lock: Lock,
    boundary: &'a Boundary<H>,
}

fn check_original<H: HashKind>(boundary: &Boundary<H>) -> Result<()> {
    if shallow::read::<H>(boundary.path())? != boundary.original {
        return Err(Error::invalid("shallow file changed during fetch"));
    }
    Ok(())
}

pub(crate) fn guard<H: HashKind>(boundary: &Boundary<H>) -> Result<fori_core::ClosedLock> {
    let (lock, _) = Lock::take(boundary.path(), FileMode::Normal)?.close_empty_sealed()?;
    check_original(boundary)?;
    Ok(lock)
}

pub(crate) fn prepare<H: HashKind>(boundary: &Boundary<H>) -> Result<Prepared<'_, H>> {
    let mut lock = Lock::take(boundary.path(), FileMode::Normal)?;
    check_original(boundary)?;
    for id in boundary.publication_order() {
        writeln!(lock, "{id}").map_err(|e| Error::io("write shallow file", lock.path(), e))?;
    }
    Ok(Prepared { lock, boundary })
}

impl<H: HashKind> Prepared<'_, H> {
    pub(crate) fn commit(self, store: &ObjectStore<H>) -> Result<()> {
        let Self { lock, boundary } = self;
        let mut history = History::new(store, Default::default());
        for id in boundary.current() {
            history.check(id, ObjectKind::Commit)?;
        }
        // A server cannot remove an old boundary without supplying its parents.
        let mut parents = Vec::new();
        for &id in &boundary.original {
            if !boundary.current().contains(&id) {
                let pos = history.position(id)?;
                parents.extend_from_slice(history.get(pos)?.parents);
                for parent in parents.drain(..) {
                    history.check(&history.id(parent)?, ObjectKind::Commit)?;
                }
            }
        }
        if boundary.current().is_empty() {
            if !boundary.original.is_empty() {
                let path = boundary.path();
                fs::remove_file(path).map_err(|e| Error::io("remove shallow file", path, e))?;
            }
            return Ok(());
        }
        lock.commit()
    }
}

#[test]
fn stale_boundary_releases_lock_without_overwriting_peer() -> Result<()> {
    let dir = super::claim::Claimed::scratch(None)?;
    let path = dir.path().join("shallow");
    let boundary = Boundary::<fori_core::Sha1>::from_file(path.clone(), None)?;
    let peer = b"1111111111111111111111111111111111111111\n";
    fs::write(&path, peer).map_err(|e| Error::io("write", &path, e))?;
    assert!(matches!(prepare(&boundary), Err(e) if e.to_string().contains("shallow file changed")));
    assert!(matches!(guard(&boundary), Err(e) if e.to_string().contains("shallow file changed")));
    assert_eq!(fs::read(&path).map_err(|e| Error::io("read", &path, e))?, peer);
    let lock = dir.path().join("shallow.lock");
    assert!(!lock.exists());
    let current = Boundary::<fori_core::Sha1>::from_file(path, None)?;
    let held = guard(&current)?;
    fs::write(&lock, peer).map_err(|e| Error::io("write", &lock, e))?;
    assert!(held.unlock().is_err());
    assert_eq!(fs::read(&lock).map_err(|e| Error::io("read", &lock, e))?, peer);
    Ok(())
}
