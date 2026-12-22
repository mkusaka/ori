//! The map between the names of loose objects in two hash algorithms. Ported
//! from loose.c.

use crate::hash::{HashAlgo, ObjectId};
use crate::hex::parse_oid_hex;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::odb::source_loose::OdbSourceLoose;
use crate::path::adjust_shared_perm;
use crate::repository::Repository;
use crate::strbuf;
use crate::usage::{b, errno};
use crate::wrapper::{close, fopen_read, fstat, open, write_in_full};
use std::collections::HashMap;
use std::collections::hash_map::Entry;

const LOOSE_OBJECT_HEADER: &[u8] = b"# loose-object-idx\n";
const LOOSE_OBJECT_IDX_LOCK_TIMEOUT_MS: i64 = 1000;

/// `struct loose_object_map`
#[derive(Default)]
pub struct LooseObjectMap {
    to_compat: HashMap<ObjectId, ObjectId>,
    to_storage: HashMap<ObjectId, ObjectId>,
}

fn should_use_loose_object_map(repo: &Repository) -> bool {
    repo.compat_hash_algo().is_some() && repo.has_git_dir()
}

impl LooseObjectMap {
    /// `insert_loose_map()`: false if both directions were known.
    fn insert(&mut self, oid: &ObjectId, compat_oid: &ObjectId) -> bool {
        let mut inserted = false;
        for (map, key, value) in [(&mut self.to_compat, oid, compat_oid), (&mut self.to_storage, compat_oid, oid)] {
            if let Entry::Vacant(e) = map.entry(*key) {
                e.insert(*value);
                inserted = true;
            }
        }
        inserted
    }

    /// `loose_object_map_read()`: calls `f` for each pair of names; false on
    /// error.
    fn read(repo: &Repository, path: &[u8], f: &mut dyn FnMut(&ObjectId, &ObjectId)) -> bool {
        let Some(compat) = repo.compat_hash_algo() else { BUG!("no compatibility hash algorithm") };
        let Some(mut fp) = fopen_read(path) else { return errno() == libc::ENOENT };
        let mut buf = Vec::new();
        if !strbuf::getwholeline(&mut buf, &mut fp, b'\n') || buf != LOOSE_OBJECT_HEADER {
            return false;
        }
        while strbuf::getdelim(&mut buf, &mut fp, b'\n') {
            let parsed = parse_oid_hex(&buf, repo.hash_algo()).and_then(|(oid, rest)| {
                let (compat_oid, rest) = parse_oid_hex(rest.strip_prefix(b" ")?, compat)?;
                rest.is_empty().then_some((oid, compat_oid))
            });
            let Some((oid, compat_oid)) = parsed else { return false };
            f(&oid, &compat_oid);
        }
        !fp.error()
    }

    /// `loose_object_map_write()`: sorted, unlike upstream, whose order depends
    /// on its hash table.
    fn write(&self, repo: &Repository, fd: i32) -> bool {
        let algo = repo.hash_algo();
        let mut entries: Vec<_> = self.to_compat.iter().collect();
        entries.retain(|(oid, _)| *oid != algo.empty_tree() && *oid != algo.empty_blob());
        entries.sort_unstable();
        write_in_full(fd, LOOSE_OBJECT_HEADER)
            && entries.iter().all(|(oid, compat_oid)| write_in_full(fd, &xstrfmt!("{} {}\n", oid, compat_oid)))
    }
}

/// Adds the names to the map and the compatibility name to the cache of the
/// source.
fn insert_loose_map(loose: &OdbSourceLoose, oid: &ObjectId, compat_oid: &ObjectId) -> bool {
    let inserted = loose.map.borrow_mut().get_or_insert_default().insert(oid, compat_oid);
    if inserted {
        loose.cache.borrow_mut().insert(*compat_oid, ());
    }
    inserted
}

fn index_path(loose: &OdbSourceLoose) -> Vec<u8> {
    xstrfmt!("{}/loose-object-idx", b(loose.path()))
}

/// `loose_object_map_load()`: false if the index is damaged or not readable.
pub fn loose_object_map_load(loose: &OdbSourceLoose) -> bool {
    let repo = loose.repo();
    let Some(compat) = repo.compat_hash_algo().filter(|_| should_use_loose_object_map(repo)) else { return true };
    let algo = repo.hash_algo();
    insert_loose_map(loose, algo.empty_tree(), compat.empty_tree());
    insert_loose_map(loose, algo.empty_blob(), compat.empty_blob());
    insert_loose_map(loose, &algo.null_oid(), &compat.null_oid());
    LooseObjectMap::read(repo, &index_path(loose), &mut |oid, compat_oid| {
        insert_loose_map(loose, oid, compat_oid);
    })
}

/// `repo_read_loose_object_map()`
pub fn repo_read_loose_object_map(repo: &'static Repository) -> bool {
    repo.objects().source().files().dirs().iter().all(|dir| loose_object_map_load(dir.loose))
}

fn write_one_object(loose: &OdbSourceLoose, oid: &ObjectId, compat_oid: &ObjectId) -> i32 {
    let path = index_path(loose);
    let mut lock = LockFile::new();
    lock.hold_timeout(loose.repo(), &path, LOCK_DIE_ON_ERROR, LOOSE_OBJECT_IDX_LOCK_TIMEOUT_MS);

    let mut fd = open(&path, libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND, 0o666);
    let written = fd >= 0
        && fstat(fd).is_some_and(|st| st.st_size != 0 || write_in_full(fd, LOOSE_OBJECT_HEADER))
        && write_in_full(fd, &xstrfmt!("{} {}\n", oid, compat_oid))
        && close(std::mem::replace(&mut fd, -1)) == 0;
    if !written {
        error_errno!("failed to write loose object index {}", b(&path));
        if fd >= 0 {
            close(fd);
        }
        lock.rollback();
        return -1;
    }
    adjust_shared_perm(loose.repo(), &path);
    lock.rollback();
    0
}

/// `repo_add_loose_object_map()`
pub fn add_loose_object_map(loose: &OdbSourceLoose, oid: &ObjectId, compat_oid: &ObjectId) -> i32 {
    if should_use_loose_object_map(loose.repo()) && insert_loose_map(loose, oid, compat_oid) {
        return write_one_object(loose, oid, compat_oid);
    }
    0
}

/// `repo_loose_object_map_oid()`
pub fn repo_loose_object_map_oid(repo: &'static Repository, src: &ObjectId, to: HashAlgo) -> Option<ObjectId> {
    let to_compat = repo.compat_hash_algo() == Some(to);
    repo.objects().source().files().dirs().iter().find_map(|dir| {
        let map = dir.loose.map.borrow();
        let map = map.as_ref()?;
        if to_compat { &map.to_compat } else { &map.to_storage }.get(src).copied()
    })
}

/// `loose_object_idx_merge()`: merges the entries of the index at `src` into the
/// one at `dst`, which is replaced atomically.
pub fn loose_object_idx_merge(repo: &'static Repository, src: &[u8], dst: &[u8]) -> i32 {
    let mut map = LooseObjectMap::default();
    let mut insert = |oid: &ObjectId, compat_oid: &ObjectId| {
        map.insert(oid, compat_oid);
    };
    if !LooseObjectMap::read(repo, src, &mut insert) {
        return error!("unable to read loose object index {}", b(src));
    }
    let mut lock = LockFile::new();
    let fd = lock.hold_timeout(repo, dst, 0, LOOSE_OBJECT_IDX_LOCK_TIMEOUT_MS);
    if fd < 0 {
        return error_errno!("unable to lock {}", b(dst));
    }
    if !LooseObjectMap::read(repo, dst, &mut insert) {
        lock.rollback();
        return error!("unable to read loose object index {}", b(dst));
    }
    if !map.write(repo, fd) {
        let ret = error_errno!("unable to write {}", b(lock.path()));
        lock.rollback();
        return ret;
    }
    if !lock.commit() {
        return error_errno!("unable to write {}", b(dst));
    }
    0
}
