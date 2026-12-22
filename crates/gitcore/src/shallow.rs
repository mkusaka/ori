//! Shallow repositories. Ported from shallow.c.

use crate::commit::{CommitGraft, list_free, lookup_commit, register_commit_graft};
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::lockfile::LockFile;
use crate::repository::{Repository, git_path_shallow, leak};
use crate::statinfo::StatValidity;
use crate::usage::b;
use std::cell::{Cell, RefCell};

/// The shallow state, which upstream keeps in `struct parsed_object_pool`.
#[derive(Default)]
pub struct ShallowState {
    is_shallow: Cell<Option<bool>>,
    stat: RefCell<StatValidity>,
}

pub fn set_alternate_shallow_file(r: &'static Repository, path: Option<&[u8]>) {
    if r.parsed_objects.shallow.is_shallow.get().is_some() {
        BUG!("is_repository_shallow must not be called before set_alternate_shallow_file");
    }
    r.alternate_shallow_file.set(path.map(leak));
}

/// `register_shallow()`: returns whether there was a graft for the commit.
pub fn register_shallow(r: &'static Repository, oid: &ObjectId) -> bool {
    if let Some(commit) = lookup_commit(r, oid).filter(|c| c.object.parsed()) {
        list_free(commit.parents_cell().take());
    }
    register_commit_graft(r, CommitGraft { oid: *oid, parents: None }, false)
}

/// `unregister_shallow()`: false if there is no graft for the commit.
pub fn unregister_shallow(r: &'static Repository, oid: &ObjectId) -> bool {
    r.parsed_objects.grafts.remove(oid)
}

pub fn is_repository_shallow(r: &'static Repository) -> bool {
    let state = &r.parsed_objects.shallow;
    if let Some(shallow) = state.is_shallow.get() {
        return shallow;
    }
    let path = r.alternate_shallow_file.get().unwrap_or_else(|| git_path_shallow(r));
    // fetch-pack sets '--shallow-file ""' as an indicator that no
    // shallow file should be used. We could just open it and it
    // will likely fail. But let's do an explicit check instead.
    let fp = if path.is_empty() { None } else { crate::wrapper::fopen_read(path) };
    let Some(mut fp) = fp else {
        state.stat.borrow_mut().clear();
        state.is_shallow.set(Some(false));
        return false;
    };
    state.stat.borrow_mut().update(fp.fd());
    state.is_shallow.set(Some(true));

    let mut line = Vec::new();
    while crate::strbuf::getwholeline(&mut line, &mut fp, b'\n') {
        // Upstream reads up to 1023 bytes at a time.
        for part in line.chunks(1023) {
            let Some(oid) = get_oid_hex(part, r.hash_algo()) else { die!("bad shallow line: {}", b(part)) };
            register_shallow(r, &oid);
        }
    }
    fp.close();
    true
}

fn reset_repository_shallow(r: &'static Repository) {
    r.parsed_objects.shallow.is_shallow.set(None);
    r.parsed_objects.shallow.stat.borrow_mut().clear();
    r.parsed_objects.grafts.reset();
}

/// `commit_shallow_file()`: replaces the file that `lock` protects and forgets
/// what was known about shallow commits.
pub fn commit_shallow_file(r: &'static Repository, lock: &mut LockFile) -> bool {
    let res = lock.commit();
    reset_repository_shallow(r);
    // Update in-memory data structures with the new shallow information,
    // including unparsing all commits that now have grafts.
    is_repository_shallow(r);
    res
}

pub fn rollback_shallow_file(r: &'static Repository, lock: &mut LockFile) {
    lock.rollback();
    reset_repository_shallow(r);
}
