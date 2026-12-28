//! The cached tree objects of the index. Ported from cache-tree.c.

mod level;
mod update;

use self::level::split_at_slash;
use self::update::{WriteTree, invalid_tree, subtree_name_cmp, update_one};
use crate::alloc::TreeRef;
use crate::hash::{HashAlgo, ObjectId};
use crate::lockfile::LockFile;
use crate::object::{ObjectType, S_IFDIR, s_isdir, s_isgitlink};
use crate::object_file::hash_object_file;
use crate::odb::transaction::odb_transaction_commit_and_finalize_or_die;
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED, ODB_WRITE_OBJECT_SILENT};
use crate::promisor_remote::repo_has_promisor_remote;
use crate::read_cache::*;
use crate::replace_object::lookup_replace_object;
use crate::repository::Repository;
use crate::trace::performance_enter;
use crate::trace2;
use crate::tree::{append_tree_entry, lookup_tree};
use crate::tree_walk::{NameEntry, TraverseInfo, TreeDesc};
use crate::usage::b;

// Flags of `write_as_tree()`
pub const WRITE_TREE_MISSING_OK: u32 = 1;
pub const WRITE_TREE_IGNORE_CACHE_TREE: u32 = 2;
pub const WRITE_TREE_DRY_RUN: u32 = 4;
pub const WRITE_TREE_SILENT: u32 = 8;
pub const WRITE_TREE_REPAIR: u32 = 16;

/// Why no tree was written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WriteTreeError {
    UnmergedIndex,
    PrefixError,
}

const HAS_OBJECT_FLAGS: u32 = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;

/// `struct cache_tree_sub`
pub type CacheTreeSub = update::CacheTreeSub<ObjectId>;
/// `struct cache_tree`
pub type CacheTree = update::CacheTree<ObjectId>;

impl CacheTree {
    /// `cache_tree()`
    pub fn new(algo: HashAlgo) -> CacheTree {
        invalid_tree(algo.null_oid())
    }

    fn find_subtree(&self, path: &[u8]) -> Option<&CacheTreeSub> {
        self.subtree_pos(path).ok().map(|pos| &self.down[pos])
    }

    /// `cache_tree_sub()`: finds the subtree or creates an invalid one.
    pub fn sub(&mut self, path: &[u8]) -> &mut CacheTreeSub {
        let pos = self.sub_pos(path, self.oid.algo().null_oid());
        &mut self.down[pos]
    }

    fn fully_valid(&self, r: &'static Repository) -> bool {
        self.entry_count >= 0
            && r.objects().has_object(&self.oid, HAS_OBJECT_FLAGS)
            && self.down.iter().all(|sub| sub.cache_tree.fully_valid(r))
    }

    /// `cache_tree_find()`
    pub fn find(&self, mut path: &[u8]) -> Option<&CacheTree> {
        let mut it = self;
        while !path.is_empty() {
            // Between path and slash is the name of the subtree to look for.
            let (name, rest) = split_at_slash(path);
            it = &it.find_subtree(name)?.cache_tree;
            path = rest.unwrap_or_default();
            while let Some(rest) = path.strip_prefix(b"/") {
                path = rest;
            }
        }
        Some(it)
    }

    /// Find the cache_tree that corresponds to the current level without
    /// exploding the full path into textual form.
    fn find_from_traversal(&self, info: &TraverseInfo<'_>) -> Option<&CacheTree> {
        match info.prev {
            Some(prev) => self.find_from_traversal(prev)?.find(info.name),
            // The traversal may start at a named tree.
            None => self.find(info.name),
        }
    }

    /// `cache_tree_matches_traversal()`: the number of index entries below the
    /// entry if it is in the index as it is, or 0.
    pub fn matches_traversal(&self, ent: &NameEntry<'_>, info: &TraverseInfo<'_>) -> usize {
        self.find_from_traversal(info)
            .and_then(|it| it.find(ent.path))
            .filter(|it| it.entry_count > 0 && ent.oid == it.oid)
            .map_or(0, |it| it.entry_count as usize)
    }
}

/// Where `cache_tree_update()` writes trees.
struct Trees {
    r: &'static Repository,
    /// `WRITE_TREE_*`
    flags: u32,
}

impl WriteTree for Trees {
    type Oid = ObjectId;
    type Entry = CeRef;

    fn null_oid(&self) -> ObjectId {
        self.r.hash_algo().null_oid()
    }
    fn oid(&self, ce: &CeRef) -> ObjectId {
        ce.oid()
    }
    fn intent_to_add(&self, ce: &CeRef) -> bool {
        ce.intent_to_add()
    }
    fn has_tree(&self, oid: &ObjectId) -> bool {
        self.r.objects().has_object(oid, HAS_OBJECT_FLAGS)
    }
    fn is_there(&self, ce: &CeRef, tree: Option<&CacheTree>, end: usize) -> bool {
        let (oid, mode) = tree.map_or_else(|| (ce.oid(), ce.mode()), |tree| (tree.oid, S_IFDIR));
        let missing_ok = self.flags & WRITE_TREE_MISSING_OK != 0;
        let ce_missing_ok = s_isgitlink(mode) || missing_ok || !must_check_existence(ce, self.r);
        if oid.is_null() || (!ce_missing_ok && !self.r.objects().has_object(&oid, HAS_OBJECT_FLAGS)) {
            // It is expected that trees with intent-to-add entries are missing.
            if tree.is_none_or(|tree| tree.entry_count >= 0) {
                error!("invalid object {:06o} {} for '{}'", mode, oid, b(&ce.name()[..end]));
            }
            return false;
        }
        true
    }
    fn is_empty_tree(&self, oid: &ObjectId) -> bool {
        oid.is_empty_tree()
    }
    fn append(&self, buffer: &mut Vec<u8>, ce: &CeRef, tree: Option<&CacheTree>, name: &[u8]) {
        match tree {
            Some(tree) => append_tree_entry(buffer, S_IFDIR, name, &tree.oid),
            None => append_tree_entry(buffer, ce.mode(), name, &ce.oid()),
        }
    }
    fn write(&self, buffer: Vec<u8>, oid: &mut ObjectId) -> Option<bool> {
        let algo = self.r.hash_algo();
        if self.flags & WRITE_TREE_REPAIR != 0 {
            let new = hash_object_file(algo, &buffer, ObjectType::Tree);
            if !self.r.objects().has_object(&new, ODB_HAS_OBJECT_RECHECK_PACKED) {
                return Some(false);
            }
            *oid = new;
        } else if self.flags & WRITE_TREE_DRY_RUN != 0 {
            *oid = hash_object_file(algo, &buffer, ObjectType::Tree);
        } else {
            let silent = if self.flags & WRITE_TREE_SILENT != 0 { ODB_WRITE_OBJECT_SILENT } else { 0 };
            *oid = self.r.objects().write_object_ext(&buffer, ObjectType::Tree, None, silent)?;
        }
        Some(true)
    }
    fn empty_subtree(&self) {
        die!("index cache-tree records empty sub-tree");
    }
    fn missing_subtree(&self, name: &[u8], path: &[u8]) {
        die!("cache-tree.c: '{}' in '{}' not found", b(name), b(path));
    }
}

fn must_check_existence(ce: &CacheEntry, r: &'static Repository) -> bool {
    !(repo_has_promisor_remote(r) && ce.skip_worktree())
}

fn write_one(buffer: &mut Vec<u8>, it: &CacheTree, path: &[u8]) {
    // One "cache-tree" entry consists of the following:
    // path (NUL terminated)
    // entry_count, subtree_nr ("%d %d\n")
    // tree-sha1 (missing if invalid)
    // subtree_nr "cache-tree" entries for subtrees.
    buffer.extend_from_slice(path);
    addf!(*buffer, "\0{} {}\n", it.entry_count, it.down.len());
    if it.entry_count >= 0 {
        buffer.extend_from_slice(it.oid.raw());
    }
    for (i, down) in it.down.iter().enumerate() {
        if i > 0 && subtree_name_cmp(&down.name, &it.down[i - 1].name).is_le() {
            die!("fatal - unsorted cache subtree");
        }
        write_one(buffer, &down.cache_tree, &down.name);
    }
}

/// `cache_tree_write()`
pub fn cache_tree_write(r: &Repository, sb: &mut Vec<u8>, root: &CacheTree) {
    trace2::region_enter("cache_tree", "write", Some(r));
    write_one(sb, root, b"");
    trace2::region_leave("cache_tree", "write", Some(r));
}

/// Reads a number that is followed by `end`.
fn parse_int(buf: &mut &[u8], end: u8) -> Option<i32> {
    let start = buf.len();
    let mut negative = false;
    while let Some(rest) = buf.strip_prefix(b"-") {
        negative = !negative;
        *buf = rest;
    }
    let mut ret = 0i32;
    while let [c @ b'0'..=b'9', rest @ ..] = *buf {
        ret = ret.wrapping_mul(10).wrapping_add(i32::from(c - b'0'));
        *buf = rest;
    }
    if start == buf.len() {
        return None;
    }
    *buf = buf.strip_prefix(&[end])?;
    Some(if negative { ret.wrapping_neg() } else { ret })
}

/// Reads a tree and its name.
fn read_one<'a>(buf: &mut &'a [u8], algo: HashAlgo) -> Option<(&'a [u8], CacheTree)> {
    let len = buf.iter().position(|&c| c == 0)?;
    let name = &buf[..len];
    *buf = &buf[len + 1..];
    let mut it = CacheTree::new(algo);
    it.entry_count = parse_int(buf, b' ')?;
    let subtree_nr = parse_int(buf, b'\n')?;
    if it.entry_count >= 0 {
        let (raw, rest) = buf.split_at_checked(algo.rawsz())?;
        it.oid = ObjectId::from_raw(raw, algo);
        *buf = rest;
    }
    for _ in 0..subtree_nr {
        let (name, sub) = read_one(buf, algo)?;
        it.sub(name).cache_tree = sub;
    }
    if usize::try_from(subtree_nr) != Ok(it.down.len()) {
        die!("cache-tree: internal error");
    }
    Some((name, it))
}

/// `cache_tree_read()`; may be called by any thread. `repo` is the
/// `Repository::trace2_repo_id`.
pub fn cache_tree_read(repo: Option<i32>, mut buffer: &[u8], algo: HashAlgo) -> Option<Box<CacheTree>> {
    if buffer.first() != Some(&0) {
        return None; // not the whole tree
    }
    trace2::region_enter_id("cache_tree", "read", repo);
    let result = read_one(&mut buffer, algo);
    trace2::region_leave_id("cache_tree", "read", repo);
    result.map(|(_, it)| Box::new(it))
}

fn prime_cache_tree_rec(r: &'static Repository, it: &mut CacheTree, tree: TreeRef, tree_path: &mut Vec<u8>) {
    let base_path_len = tree_path.len();
    it.oid = tree.object.oid;
    let buffer = tree.buffer().unwrap_or_default();
    let mut desc = TreeDesc::new(it.oid.algo(), &buffer);
    let mut cnt = 0;
    while let Some(entry) = desc.next_entry() {
        if !s_isdir(entry.mode) {
            cnt += 1;
            continue;
        }
        let Some(subtree) = lookup_tree(r, &entry.oid).filter(|t| t.parse(r) == 0) else {
            crate::stdio::exit(128);
        };
        let sub = &mut it.sub(entry.path).cache_tree;
        *sub = CacheTree::new(r.hash_algo());

        // Recursively-constructed subtree path is only needed when working in a
        // sparse index (where it's used to determine whether the subtree is a
        // sparse directory in the index).
        //
        // If a sparse index is in use, the directory being processed may be
        // sparse. To confirm that, we can check whether an entry with that exact
        // name exists in the index. If it does, the created subtree should be
        // sparse. Otherwise, cache tree expansion should continue as normal.
        let index = r.index();
        if index.is_sparse() {
            tree_path.truncate(base_path_len);
            tree_path.extend_from_slice(entry.path);
            tree_path.push(b'/');
        }
        if index.is_sparse() && index.entry_exists(tree_path) {
            sub.oid = subtree.object.oid;
            sub.entry_count = 1;
        } else {
            prime_cache_tree_rec(r, sub, subtree, tree_path);
        }
        cnt += sub.entry_count;
    }
    it.entry_count = cnt;
}

/// `find_df_conflict()`: checks whether an entry and the next one in the index
/// form a D/F conflict ("path" vs "path/file").  Returns the conflicting
/// "path/..." name when one is found.
///
/// The cache is sorted, so "path/file" sorts after "path" and the conflict is
/// usually visible as adjacent entries.  But other entries can sort between them
/// -- e.g. "path-internal" sits between "path" and "path/file" because '-'
/// (0x2D) precedes '/' (0x2F) -- so when the immediately following entry shares
/// our prefix but starts with a character that sorts before '/', binary search
/// for "path/" instead.
fn find_df_conflict(entries: &[CeRef], i: usize) -> Option<&[u8]> {
    let name = entries[i].name();
    let below = |other: &CeRef| other.name().strip_prefix(name).and_then(|rest| rest.first().copied());
    let next = &entries[i + 1];
    match below(next)? {
        b'/' => return Some(next.name()),
        c if c > b'/' => return None,
        _ => {}
    }
    // All entries are merged, so that comparing the names is enough.
    let probe = [name, b"/"].concat();
    let pos = entries.partition_point(|ce| ce.name() < probe.as_slice());
    entries.get(pos).filter(|other| below(other) == Some(b'/')).map(|other| other.name())
}

/// `verify_cache()`
fn verify_cache(entries: &[CeRef], silent: bool) -> bool {
    // Verify that the tree is merged
    let mut funny = 0;
    for ce in entries.iter().filter(|ce| ce.stage() != 0) {
        if silent {
            return false;
        }
        funny += 1;
        if funny > 10 {
            eprintf!("...\n");
            break;
        }
        eprintf!("{}: unmerged ({})\n", b(ce.name()), ce.oid());
    }
    if funny != 0 {
        return false;
    }

    // Also verify that the cache does not have path and path/file at the same
    // time.  At this point we know the cache has only stage 0 entries.
    for i in 1..entries.len() {
        if let Some(conflict_name) = find_df_conflict(entries, i - 1) {
            funny += 1;
            if funny > 10 {
                eprintf!("...\n");
                break;
            }
            eprintf!("You have both {} and {}\n", b(entries[i - 1].name()), b(conflict_name));
        }
    }
    funny == 0
}

enum Verified {
    Ok,
    Failed,
    /// A call to `ensure_full_index()` replaced the cache tree that is being
    /// verified and verification needs to be restarted from the new toplevel
    /// cache tree.
    Restart,
}

impl IndexState {
    /// `cache_tree_invalidate_path()`
    pub fn cache_tree_invalidate_path(&self, path: &[u8]) {
        if let Some(it) = &mut *self.cache_tree.borrow_mut() {
            it.invalidate(path, 0);
            self.mark_changed(CACHE_TREE_CHANGED);
        }
    }

    /// `cache_tree_fully_valid()`
    pub fn cache_tree_fully_valid(&self) -> bool {
        let Some(it) = self.cache_tree.take() else { return false };
        let valid = it.fully_valid(self.repo);
        *self.cache_tree.borrow_mut() = Some(it);
        valid
    }

    /// `cache_tree_update()`: writes the missing tree objects; returns whether
    /// there is a tree for the whole index now.
    pub fn cache_tree_update(&self, flags: u32) -> bool {
        let r = self.repo;
        if !verify_cache(&self.entries(), flags & WRITE_TREE_SILENT != 0) {
            return false;
        }
        let start_transaction = r.objects().pending_transaction().is_none() && flags & WRITE_TREE_REPAIR == 0;
        if flags & WRITE_TREE_MISSING_OK == 0 && repo_has_promisor_remote(r) {
            self.prefetch_entries(&mut |ce| must_check_existence(ce, r));
        }

        performance_enter();
        trace2::region_enter("cache_tree", "update", Some(r));
        let transaction = start_transaction.then(|| r.objects().transaction_begin_or_die(0));
        let mut it = self.cache_tree.take().unwrap_or_else(|| Box::new(CacheTree::new(r.hash_algo())));
        let entries = self.entries().to_vec();
        assert!(flags & WRITE_TREE_DRY_RUN == 0 || flags & WRITE_TREE_REPAIR == 0);
        let written = update_one(&Trees { r, flags }, &mut it, &entries, b"", &mut 0).is_some();
        *self.cache_tree.borrow_mut() = Some(it);
        if transaction.is_some() {
            odb_transaction_commit_and_finalize_or_die(transaction);
        }
        trace2::region_leave("cache_tree", "update", Some(r));
        trace_performance_leave!("cache_tree_update");
        if written {
            self.mark_changed(CACHE_TREE_CHANGED);
        }
        written
    }

    fn write_as_tree_internal(
        &self,
        mut cache_tree_valid: bool,
        flags: u32,
        prefix: Option<&[u8]>,
    ) -> Result<ObjectId, WriteTreeError> {
        if flags & WRITE_TREE_IGNORE_CACHE_TREE != 0 {
            *self.cache_tree.borrow_mut() = None;
            cache_tree_valid = false;
        }
        if !cache_tree_valid && !self.cache_tree_update(flags) {
            return Err(WriteTreeError::UnmergedIndex);
        }
        let it = self.cache_tree.borrow();
        let it = it.as_ref().and_then(|it| it.find(prefix.unwrap_or_default()));
        it.map(|it| it.oid).ok_or(WriteTreeError::PrefixError)
    }

    /// `write_in_core_index_as_tree()`
    pub fn write_in_core_as_tree(&self) -> Option<TreeRef> {
        match self.write_as_tree_internal(self.cache_tree_fully_valid(), 0, None) {
            Ok(oid) => lookup_tree(self.repo, &oid),
            Err(_) => {
                bug!("there are unmerged index entries:");
                for ce in self.entries().iter().filter(|ce| ce.stage() != 0) {
                    bug!("{} {}", ce.stage(), b(ce.name()));
                }
                BUG!("unmerged index entries when writing in-core index");
            }
        }
    }

    /// `write_index_as_tree()`: reads the index at `index_path` and writes it as
    /// a tree.
    pub fn write_as_tree(
        &self,
        index_path: &[u8],
        flags: u32,
        prefix: Option<&[u8]>,
    ) -> Result<ObjectId, WriteTreeError> {
        // The lock only protects the cache-tree write-back below; if somebody
        // else holds it, compute the tree without updating the index.
        let mut lock = LockFile::new();
        let fd = lock.hold(self.repo, index_path, 0);

        self.read_from(index_path, self.repo.git_dir());
        let was_valid = flags & WRITE_TREE_IGNORE_CACHE_TREE == 0 && self.cache_tree_fully_valid();
        let ret = self.write_as_tree_internal(was_valid, flags, prefix);
        if ret.is_ok() && !was_valid && fd >= 0 {
            // Not being able to write is fine -- we are only interested in
            // updating the cache-tree part, and if the next caller ends up using
            // the old index with unupdated cache-tree part it misses the work we
            // did here, but that is just a performance penalty and not a big deal.
            let _ = self.write_locked(&mut lock, COMMIT_LOCK);
        }
        lock.rollback();
        ret
    }

    /// `prime_cache_tree()`: takes the cache tree from a tree object that has the
    /// same contents.
    pub fn prime_cache_tree(&self, r: &'static Repository, tree: TreeRef) {
        trace2::region_enter("cache-tree", "prime_cache_tree", Some(r));
        let mut it = CacheTree::new(r.hash_algo());
        prime_cache_tree_rec(r, &mut it, tree, &mut Vec::new());
        *self.cache_tree.borrow_mut() = Some(Box::new(it));
        self.mark_changed(CACHE_TREE_CHANGED);
        trace2::region_leave("cache-tree", "prime_cache_tree", Some(r));
    }

    fn verify_one(&self, it: &CacheTree, path: &mut Vec<u8>) -> Verified {
        let len = path.len();
        for sub in &it.down {
            path.extend_from_slice(&sub.name);
            path.push(b'/');
            let ret = self.verify_one(&sub.cache_tree, path);
            path.truncate(len);
            if !matches!(ret, Verified::Ok) {
                return ret;
            }
        }

        // no verification on tests (t7003) that replace trees
        if it.entry_count < 0 || lookup_replace_object(self.repo, &it.oid) != it.oid {
            return Verified::Ok;
        }

        let mut pos = 0;
        if !path.is_empty() {
            // If the index is sparse and the cache tree is not, name_pos() may
            // expand the index, which drops the tree that is being verified.
            let is_sparse = self.is_sparse();
            let found = self.name_pos(path);
            if is_sparse && !self.is_sparse() {
                return Verified::Restart;
            }
            match found {
                Ok(pos) if self.ce(pos).is_sparse_dir() => return Verified::Ok,
                Ok(_) => {
                    error!("directory '{}' is present in index, but not sparse", b(path));
                    return Verified::Failed;
                }
                Err(insert) => pos = insert,
            }
        }

        let entries = self.entries();
        let count = it.entry_count as usize;
        if count + pos > entries.len() {
            error!("corrupted cache-tree has entries not present in index");
            return Verified::Failed;
        }
        let mut tree_buf = Vec::new();
        let mut i = 0;
        while i < count {
            // Upstream does not check that subtrees stay within the index.
            let Some(ce) = entries.get(pos + i).filter(|ce| ce.namelen() >= len) else {
                error!("corrupted cache-tree has entries not present in index");
                return Verified::Failed;
            };
            if ce.has(CE_STAGEMASK | CE_INTENT_TO_ADD | CE_REMOVE) {
                error!("{} with flags 0x{:x} should not be in cache-tree", b(ce.name()), ce.flags());
                return Verified::Failed;
            }
            let (name, slash) = split_at_slash(&ce.name()[len..]);
            if slash.is_some() {
                let Some(sub) = it.find_subtree(name).filter(|sub| sub.cache_tree.entry_count >= 0) else {
                    error!("bad subtree '{}'", b(name));
                    return Verified::Failed;
                };
                append_tree_entry(&mut tree_buf, S_IFDIR, name, &sub.cache_tree.oid);
                i += sub.cache_tree.entry_count as usize;
            } else {
                append_tree_entry(&mut tree_buf, ce.mode(), name, &ce.oid());
                i += 1;
            }
        }
        let new_oid = hash_object_file(self.repo.hash_algo(), &tree_buf, ObjectType::Tree);
        if new_oid != it.oid {
            error!("cache-tree for path {} does not match. Expected {} got {}", b(path), new_oid, it.oid);
            return Verified::Failed;
        }
        Verified::Ok
    }

    /// `cache_tree_verify()`: reports an error if the cache tree does not match
    /// the entries.
    pub fn cache_tree_verify(&self) -> bool {
        for _ in 0..2 {
            // Expanding the index puts a new tree in the place of the old one.
            let Some(it) = self.cache_tree.take() else { return true };
            let ret = self.verify_one(&it, &mut Vec::new());
            if !matches!(ret, Verified::Restart) {
                *self.cache_tree.borrow_mut() = Some(it);
                return matches!(ret, Verified::Ok);
            }
        }
        BUG!("ensure_full_index() called twice while verifying cache tree");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(it: &CacheTree) -> Vec<&[u8]> {
        it.down.iter().map(|sub| &*sub.name).collect()
    }

    #[test]
    fn subtrees() {
        let mut it = CacheTree::new(HashAlgo::Sha1);
        for name in ["bb", "a", "ccc", "b", "aa"] {
            it.sub(name.as_bytes()).cache_tree.entry_count = 1;
        }
        assert_eq!(names(&it), [&b"a"[..], b"b", b"aa", b"bb", b"ccc"]);
        it.sub(b"bb").cache_tree.sub(b"x").cache_tree.entry_count = 7;
        it.entry_count = 5;
        assert_eq!(it.find(b"bb/x").map(|it| it.entry_count), Some(7));
        assert_eq!(it.find(b"bb//x/").map(|it| it.entry_count), Some(7));
        assert!(it.find(b"bb/y").is_none());
        it.invalidate(b"bb/x/file", 0);
        assert_eq!((it.entry_count, it.find(b"bb/x").map(|it| it.entry_count)), (-1, Some(-1)));
        it.invalidate(b"bb", 0);
        assert_eq!(names(&it), [&b"a"[..], b"b", b"aa", b"ccc"]);
    }

    #[test]
    fn round_trip_and_corruption() {
        let mut it = CacheTree::new(HashAlgo::Sha1);
        it.sub(b"dir").cache_tree.entry_count = 3;
        it.sub(b"dir").cache_tree.sub(b"deep");
        let mut sb = Vec::new();
        write_one(&mut sb, &it, b"");
        assert_eq!(sb, [b"\0-1 1\ndir\x003 1\n".as_slice(), &[0; 20], b"deep\0-1 0\n"].concat());
        let read = cache_tree_read(None, &sb, HashAlgo::Sha1).expect("valid");
        let mut again = Vec::new();
        write_one(&mut again, &read, b"");
        assert_eq!(sb, again);
        for len in 0..sb.len() {
            assert!(cache_tree_read(None, &sb[..len], HashAlgo::Sha1).is_none(), "{len}");
        }
        assert!(cache_tree_read(None, b"x\0-1 0\n", HashAlgo::Sha1).is_none());
    }
}
