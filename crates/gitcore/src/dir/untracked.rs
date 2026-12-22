//! The untracked cache: what [`read_directory`](super::read_directory) found,
//! kept as an extension of the index. Ported from dir.c.
//!
//! The following inputs are sufficient to determine what files in a directory
//! are excluded:
//!
//!  - The list of files and directories of the directory in question
//!  - The $GIT_DIR/index
//!  - dir_struct flags
//!  - The content of $GIT_COMMON_DIR/info/exclude
//!  - The content of core.excludesfile
//!  - The content (or the lack) of .gitignore of all parent directories from
//!    $GIT_WORK_TREE
//!  - The check_only flag in read_directory_recursive (for
//!    DIR_HIDE_EMPTY_DIRECTORIES)
//!
//! The first input can be checked using directory mtime. In many filesystems,
//! directory mtime (stat_data field) is updated when its files or direct
//! subdirs are added or removed.
//!
//! The second one can be hooked from cache_tree_invalidate_path(). Whenever a
//! file (or a submodule) is added or removed from a directory, we invalidate
//! that directory.
//!
//! The remaining inputs are easy, their object IDs are used to verify their
//! contents.

use super::*;
use crate::ewah::EwahBitmap;
use crate::hash::HashAlgo;
use crate::parse::git_env_bool;
use crate::pending::{UNTRACKED_CHANGED, verify_path};
use crate::repository::UntrackedCacheSetting;
use crate::varint::{decode_varint, encode_varint};
use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

/// `struct oid_stat`
#[derive(Clone, Copy, Debug)]
pub struct OidStat {
    pub stat: StatData,
    pub oid: ObjectId,
    pub valid: bool,
}

impl Default for OidStat {
    fn default() -> OidStat {
        OidStat { stat: StatData::default(), oid: HashAlgo::Sha1.null_oid(), valid: false }
    }
}

/// Null object IDs are equal whatever the algorithm.
fn oideq(a: &ObjectId, b: &ObjectId) -> bool {
    a == b || (a.is_null() && b.is_null())
}

/// Position of an [`UntrackedCacheDir`] in its cache.
pub type NodeId = usize;

/// `struct untracked_cache_dir`
#[derive(Debug)]
pub struct UntrackedCacheDir {
    /// Sorted by name.
    pub dirs: Vec<NodeId>,
    pub untracked: Vec<Vec<u8>>,
    pub stat_data: StatData,
    pub check_only: bool,
    /// All data except `dirs` in this struct are good.
    pub valid: bool,
    pub recurse: bool,
    /// Null object ID means this directory does not have .gitignore.
    pub exclude_oid: ObjectId,
    pub name: Vec<u8>,
}

impl UntrackedCacheDir {
    fn new(name: &[u8]) -> UntrackedCacheDir {
        UntrackedCacheDir {
            dirs: Vec::new(),
            untracked: Vec::new(),
            stat_data: StatData::default(),
            check_only: false,
            valid: false,
            recurse: false,
            exclude_oid: HashAlgo::Sha1.null_oid(),
            name: name.to_vec(),
        }
    }
}

/// `struct untracked_cache`. No reference into it is handed out, so that it can
/// be shared between the index and a [`DirStruct`].
#[derive(Debug)]
pub struct UntrackedCache {
    pub ss_info_exclude: Cell<OidStat>,
    pub ss_excludes_file: Cell<OidStat>,
    pub exclude_per_dir: Vec<u8>,
    /// Contains NUL separated strings, of which only the first one is used.
    pub ident: Vec<u8>,
    /// `DirStruct::flags` must match or the untracked cache is ignored.
    pub dir_flags: u32,
    /// The nodes that can be reached from the root, which comes first.
    nodes: RefCell<Vec<UntrackedCacheDir>>,

    // Statistics.
    pub dir_created: Cell<u32>,
    pub gitignore_invalidated: Cell<u32>,
    pub dir_invalidated: Cell<u32>,
    pub dir_opened: Cell<u32>,

    /// fsmonitor invalidation data
    pub use_fsmonitor: Cell<bool>,
}

fn increment(counter: &Cell<u32>) {
    counter.set(counter.get() + 1);
}

impl UntrackedCache {
    fn empty(exclude_per_dir: &[u8], ident: Vec<u8>, dir_flags: u32) -> UntrackedCache {
        UntrackedCache {
            ss_info_exclude: Cell::default(),
            ss_excludes_file: Cell::default(),
            exclude_per_dir: exclude_per_dir.to_vec(),
            ident,
            dir_flags,
            nodes: RefCell::default(),
            dir_created: Cell::default(),
            gitignore_invalidated: Cell::default(),
            dir_invalidated: Cell::default(),
            dir_opened: Cell::default(),
            use_fsmonitor: Cell::default(),
        }
    }

    pub fn root(&self) -> Option<NodeId> {
        (!self.nodes.borrow().is_empty()).then_some(0)
    }

    /// Looks at a node; `f` must not use the cache.
    pub fn with<T>(&self, node: NodeId, f: impl FnOnce(&UntrackedCacheDir) -> T) -> T {
        f(&self.nodes.borrow()[node])
    }

    /// Changes a node; `f` must not use the cache.
    pub fn with_mut<T>(&self, node: NodeId, f: impl FnOnce(&mut UntrackedCacheDir) -> T) -> T {
        f(&mut self.nodes.borrow_mut()[node])
    }

    /// `lookup_untracked()`: the subdirectory `name` (a trailing slash does not
    /// count) of `dir`, which is created if it does not exist.
    pub(super) fn lookup(&self, dir: Option<NodeId>, name: &[u8]) -> Option<NodeId> {
        let dir = dir?;
        let name = name.strip_suffix(b"/").unwrap_or(name);
        let mut nodes = self.nodes.borrow_mut();
        match nodes[dir].dirs.binary_search_by(|&d| nodes[d].name.as_slice().cmp(name)) {
            Ok(i) => Some(nodes[dir].dirs[i]),
            Err(i) => {
                increment(&self.dir_created);
                let node = nodes.len();
                nodes.push(UntrackedCacheDir::new(name));
                nodes[dir].dirs.insert(i, node);
                Some(node)
            }
        }
    }

    /// The next one of the subdirectories to recurse into, starting at `*i`.
    pub(super) fn next_recurse_dir(&self, dir: NodeId, i: &mut usize) -> Option<NodeId> {
        let nodes = self.nodes.borrow();
        let skipped = nodes[dir].dirs[*i..].iter().position(|&d| nodes[d].recurse);
        let next = skipped.map(|n| nodes[dir].dirs[*i + n]);
        *i = skipped.map_or(nodes[dir].dirs.len(), |n| *i + n + 1);
        next
    }

    pub(super) fn count_opened(&self) {
        increment(&self.dir_opened);
    }

    /// Invalidates the directory if the object ID of its exclude file changed.
    pub(super) fn update_exclude_oid(&self, dir: NodeId, oid: &ObjectId) {
        if !oideq(oid, &self.with(dir, |d| d.exclude_oid)) {
            self.invalidate_gitignore(dir);
            self.with_mut(dir, |d| d.exclude_oid = *oid);
        }
    }

    fn invalidate_gitignore(&self, dir: NodeId) {
        fn invalidate(nodes: &mut [UntrackedCacheDir], dir: NodeId) {
            nodes[dir].valid = false;
            nodes[dir].untracked.clear();
            for i in 0..nodes[dir].dirs.len() {
                invalidate(nodes, nodes[dir].dirs[i]);
            }
        }
        increment(&self.gitignore_invalidated);
        invalidate(&mut self.nodes.borrow_mut(), dir);
    }

    pub(super) fn invalidate_directory(&self, dir: NodeId) {
        let mut nodes = self.nodes.borrow_mut();
        // Invalidation increment here is just roughly correct. If there are
        // untracked files or any of the subdirectories has `recurse` set, we
        // should increment it too. But that's more expensive to do.
        if nodes[dir].valid {
            increment(&self.dir_invalidated);
        }
        nodes[dir].valid = false;
        nodes[dir].untracked.clear();
        for i in 0..nodes[dir].dirs.len() {
            let sub = nodes[dir].dirs[i];
            nodes[sub].recurse = false;
        }
    }

    fn invalidate_one_directory(&self, dir: NodeId) {
        increment(&self.dir_invalidated);
        self.with_mut(dir, |d| {
            d.valid = false;
            d.untracked.clear();
        });
    }

    /// Normally when an entry is added or removed from a directory,
    /// invalidating that directory is enough. No need to touch its ancestors.
    /// When a directory is shown as "foo/bar/" in git-status however, deleting
    /// or adding an entry may have cascading effect.
    ///
    /// Say the "foo/bar/file" has become untracked, we need to tell the node of
    /// "foo" that "bar/" is not an untracked directory any more (because "bar"
    /// is managed by foo as an untracked "file").
    ///
    /// Similarly, if "foo/bar/file" moves from untracked to tracked and it was
    /// the last untracked entry in the entire "foo", we should show "foo/"
    /// instead. Which means we have to invalidate past "bar" up to "foo".
    ///
    /// This function traverses all directories from root to leaf. If there is a
    /// chance of one of the above cases happening, we invalidate back to root.
    /// Otherwise we just invalidate the leaf. There may be a more sophisticated
    /// way than checking for SHOW_OTHER_DIRECTORIES to detect these cases and
    /// avoid unnecessary invalidation, for example, checking for the untracked
    /// entry named "bar/" in "foo", but for now stick to something safe and
    /// simple.
    fn invalidate_one_component(&self, dir: NodeId, path: &[u8]) -> bool {
        if let Some(slash) = path.iter().position(|&c| c == b'/') {
            let d = self.lookup(Some(dir), &path[..slash]).expect("the parent is given");
            let ret = self.invalidate_one_component(d, &path[slash + 1..]);
            if ret {
                self.invalidate_one_directory(dir);
            }
            return ret;
        }
        self.invalidate_one_directory(dir);
        self.dir_flags & DIR_SHOW_OTHER_DIRECTORIES != 0
    }

    fn ident_matches(&self) -> bool {
        c_str(&self.ident) == get_ident_string()
    }
}

fn get_ident_string() -> &'static [u8] {
    static IDENT: OnceLock<Vec<u8>> = OnceLock::new();
    IDENT.get_or_init(|| {
        // SAFETY: an all-zero utsname is valid and filled by uname(), which
        // terminates its strings.
        let uts = unsafe {
            let mut uts: libc::utsname = std::mem::zeroed();
            if libc::uname(&raw mut uts) < 0 {
                die_errno!("failed to get kernel name and information");
            }
            uts
        };
        let sysname: Vec<u8> = uts.sysname.iter().map(|&c| c as u8).collect();
        let work_tree = the_repository().work_tree().unwrap_or(b"(null)");
        xstrfmt!("Location {}, system {}", b(work_tree), b(c_str(&sysname)))
    })
}

fn new_untracked_cache_flags(istate: &IndexState) -> u32 {
    // This logic is coordinated with the setting of these flags in
    // wt_status_collect_untracked(), and the evaluation of the config setting
    // in git_status_config().
    if istate.repo.config_get_string_tmp("status.showuntrackedfiles").is_some_and(|val| val == b"all") {
        return 0;
    }
    // The default, if "all" is not set, is "normal" - leading us here. If the
    // value is "none" then it really doesn't matter.
    DIR_SHOW_OTHER_DIRECTORIES | DIR_HIDE_EMPTY_DIRECTORIES
}

fn mark_changed(istate: &IndexState) {
    istate.cache_changed.set(istate.cache_changed.get() | UNTRACKED_CHANGED);
}

fn new_untracked_cache(istate: &IndexState, flags: u32) -> Rc<UntrackedCache> {
    // The identity used to contain a list of NUL separated strings, so save NUL
    // too for backward compatibility.
    let ident = [get_ident_string(), b"\0"].concat();
    let uc = Rc::new(UntrackedCache::empty(b".gitignore", ident, flags));
    *istate.untracked.borrow_mut() = Some(uc.clone());
    mark_changed(istate);
    uc
}

pub fn add_untracked_cache(istate: &IndexState) {
    let usable = istate.untracked.borrow().as_ref().is_some_and(|uc| uc.ident_matches());
    if !usable {
        new_untracked_cache(istate, new_untracked_cache_flags(istate));
    }
}

pub fn remove_untracked_cache(istate: &IndexState) {
    if istate.untracked.take().is_some() {
        mark_changed(istate);
    }
}

/// Returns the root if the cache can be used for this traversal.
pub(super) fn validate_untracked_cache(
    dir: &mut DirStruct,
    base_len: usize,
    pathspec: Option<&Pathspec>,
    istate: &IndexState,
) -> Option<NodeId> {
    static UNTRACKED_CACHE_DISABLED: OnceLock<bool> = OnceLock::new();
    let mut uc = dir.untracked.clone()?;
    if *UNTRACKED_CACHE_DISABLED.get_or_init(|| git_env_bool("GIT_DISABLE_UNTRACKED_CACHE", false)) {
        return None;
    }

    // We only support $GIT_COMMON_DIR/info/exclude and core.excludesfile as the
    // global ignore rule files. Any other additions (e.g. from command line)
    // invalidate the cache. This condition also catches running
    // setup_standard_excludes() before setting dir->untracked!
    if dir.unmanaged_exclude_files != 0 {
        return None;
    }

    // Optimize for the main use case only: whole-tree git status. More work
    // involved in treat_leading_path() if we use cache on just a subset of the
    // worktree. pathspec support could make the matter even worse.
    if base_len != 0 || pathspec.is_some_and(|ps| !ps.items.is_empty()) {
        return None;
    }

    // We don't support collecting ignore files.
    if dir.flags & (DIR_SHOW_IGNORED | DIR_SHOW_IGNORED_TOO | DIR_COLLECT_IGNORED) != 0 {
        return None;
    }

    // If we use .gitignore in the cache and now you change it to .gitexclude,
    // everything will go wrong.
    if dir.exclude_per_dir.as_ref() != Some(&uc.exclude_per_dir) {
        return None;
    }

    // EXC_CMDL is not considered in the cache. If people set it, skip the
    // cache.
    if !dir.exclude_list_group[EXC_CMDL].is_empty() {
        return None;
    }

    if !uc.ident_matches() {
        warning!("untracked cache is disabled on this system or location");
        return None;
    }

    if dir.flags != uc.dir_flags {
        // If the untracked structure we received does not have the same flags as
        // configured, then we need to create a new "untracked" structure to
        // match the new config.
        //
        // Keeping the saved and used untracked cache consistent with the
        // configuration provides an opportunity for frequent users of "git
        // status -uall" to leverage the untracked cache by aligning their
        // configuration - setting "status.showuntrackedfiles" to "all" or
        // "normal" as appropriate.
        //
        // Otherwise, the data is consistent with config, but not usable in this
        // run; just bypass the cache.
        if uc.dir_flags == new_untracked_cache_flags(istate) {
            return None;
        }
        uc = new_untracked_cache(istate, dir.flags);
        dir.untracked = Some(uc.clone());
    }

    if uc.root().is_none() {
        // Untracked cache existed but is not initialized; fix that.
        uc.nodes.borrow_mut().push(UntrackedCacheDir::new(b""));
        mark_changed(istate);
    }

    // Validate $GIT_COMMON_DIR/info/exclude and core.excludesfile.
    let root = 0;
    for (current, cached) in
        [(&dir.ss_info_exclude, &uc.ss_info_exclude), (&dir.ss_excludes_file, &uc.ss_excludes_file)]
    {
        if !oideq(&current.oid, &cached.get().oid) {
            uc.invalidate_gitignore(root);
            cached.set(*current);
        }
    }

    // Make sure this directory is not dropped out at saving phase.
    uc.with_mut(root, |d| d.recurse = true);
    Some(root)
}

/// Marks the index as changed after a traversal if its cache is to be written.
pub(super) fn finish_untracked_cache(dir: &mut DirStruct, istate: &IndexState) {
    static FORCE_UNTRACKED_CACHE: OnceLock<bool> = OnceLock::new();
    let Some(uc) = &dir.untracked else { return };
    let force = *FORCE_UNTRACKED_CACHE.get_or_init(|| {
        let default = istate.repo.settings().core_untracked_cache == UntrackedCacheSetting::Write;
        git_env_bool("GIT_FORCE_UNTRACKED_CACHE", default)
    });
    if !istate.untracked.borrow().as_ref().is_some_and(|i| Rc::ptr_eq(i, uc)) {
        dir.untracked = None;
    } else if force
        && (uc.dir_opened.get() != 0 || uc.gitignore_invalidated.get() != 0 || uc.dir_invalidated.get() != 0)
    {
        mark_changed(istate);
    }
}

const STAT_DATA_LEN: usize = 36;
/// `sizeof(struct ondisk_untracked_cache)`
const HEADER_LEN: usize = 2 * STAT_DATA_LEN + 4;

fn stat_data_to_disk(out: &mut Vec<u8>, sd: &StatData) {
    for v in [sd.ctime_sec, sd.ctime_nsec, sd.mtime_sec, sd.mtime_nsec, sd.dev, sd.ino, sd.uid, sd.gid, sd.size] {
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn get_be32(data: &[u8]) -> u32 {
    u32::from_be_bytes(data[..4].try_into().expect("four bytes"))
}

fn stat_data_from_disk(data: &[u8]) -> StatData {
    let v = |i: usize| get_be32(&data[4 * i..]);
    StatData {
        ctime_sec: v(0),
        ctime_nsec: v(1),
        mtime_sec: v(2),
        mtime_nsec: v(3),
        dev: v(4),
        ino: v(5),
        uid: v(6),
        gid: v(7),
        size: v(8),
    }
}

#[derive(Default)]
struct WriteData {
    /// Number of written directories.
    index: usize,
    check_only: EwahBitmap,
    valid: EwahBitmap,
    /// Set if `exclude_oid` is not null.
    oid_valid: EwahBitmap,
    out: Vec<u8>,
    sb_stat: Vec<u8>,
    sb_oid: Vec<u8>,
}

fn write_one_dir(nodes: &mut [UntrackedCacheDir], dir: NodeId, wd: &mut WriteData) {
    let i = wd.index;
    wd.index += 1;

    let d = &mut nodes[dir];
    // They should be reset whenever valid is clear, but for safety..
    if !d.valid {
        d.untracked.clear();
        d.check_only = false;
    }
    if d.check_only {
        wd.check_only.set(i);
    }
    if d.valid {
        wd.valid.set(i);
        stat_data_to_disk(&mut wd.sb_stat, &d.stat_data);
    }
    if !d.exclude_oid.is_null() {
        wd.oid_valid.set(i);
        wd.sb_oid.extend_from_slice(d.exclude_oid.raw());
    }

    // Skip non-recurse directories.
    let d = &nodes[dir];
    let dirs: Vec<NodeId> = d.dirs.iter().copied().filter(|&sub| nodes[sub].recurse).collect();
    encode_varint(d.untracked.len() as u64, Some(&mut wd.out));
    encode_varint(dirs.len() as u64, Some(&mut wd.out));
    for name in std::iter::once(&d.name).chain(&d.untracked) {
        wd.out.extend_from_slice(name);
        wd.out.push(0);
    }
    for sub in dirs {
        write_one_dir(nodes, sub, wd);
    }
}

pub fn write_untracked_extension(out: &mut Vec<u8>, untracked: &UntrackedCache, algo: HashAlgo) {
    encode_varint(untracked.ident.len() as u64, Some(out));
    out.extend_from_slice(&untracked.ident);

    let files = [untracked.ss_info_exclude.get(), untracked.ss_excludes_file.get()];
    files.iter().for_each(|f| stat_data_to_disk(out, &f.stat));
    out.extend_from_slice(&untracked.dir_flags.to_be_bytes());
    for f in &files {
        let null = algo.null_oid();
        out.extend_from_slice(if f.oid.is_null() { null.raw() } else { f.oid.raw() });
    }
    out.extend_from_slice(&untracked.exclude_per_dir);
    out.push(0);

    let mut nodes = untracked.nodes.borrow_mut();
    if nodes.is_empty() {
        encode_varint(0, Some(out));
        return;
    }
    let mut wd = WriteData::default();
    write_one_dir(&mut nodes, 0, &mut wd);

    encode_varint(wd.index as u64, Some(out));
    out.extend_from_slice(&wd.out);
    for bitmap in [&wd.valid, &wd.check_only, &wd.oid_valid] {
        bitmap.serialize_strbuf(out);
    }
    out.extend_from_slice(&wd.sb_stat);
    out.extend_from_slice(&wd.sb_oid);
    out.push(0); // safe guard for string lists
}

/// The input of the functions below ends with a NUL that is not part of the
/// data, so that a string or number that is too long can be told by its use.
fn at_end(data: &[u8]) -> bool {
    data.is_empty()
}

/// Reads a string that ends before the final NUL.
fn read_name(data: &mut &[u8]) -> Option<Vec<u8>> {
    let end = data.iter().position(|&c| c == 0).filter(|&end| end + 1 < data.len())?;
    let name = data[..end].to_vec();
    *data = &data[end + 1..];
    Some(name)
}

fn read_one_dir(nodes: &mut Vec<UntrackedCacheDir>, data: &mut &[u8]) -> Option<NodeId> {
    let untracked_nr = decode_varint(data);
    if at_end(data) {
        return None;
    }
    let dirs_nr = decode_varint(data);
    if at_end(data) {
        return None;
    }
    let node = nodes.len();
    let name = read_name(data)?;
    nodes.push(UntrackedCacheDir { recurse: true, ..UntrackedCacheDir::new(&name) });
    for _ in 0..untracked_nr {
        let name = read_name(data)?;
        nodes[node].untracked.push(name);
    }
    for _ in 0..dirs_nr {
        let sub = read_one_dir(nodes, data)?;
        nodes[node].dirs.push(sub);
    }
    Some(node)
}

/// Reads what follows the header. On failure, `data` stays before the part
/// that is damaged.
fn read_dirs(nodes: &mut Vec<UntrackedCacheDir>, data: &mut &[u8], nr: u64, algo: HashAlgo) -> Option<()> {
    let mut rest = *data;
    read_one_dir(nodes, &mut rest)?;
    if nodes.len() as u64 != nr {
        return None;
    }
    *data = rest;

    let mut bitmaps = [EwahBitmap::new(), EwahBitmap::new(), EwahBitmap::new()];
    for bitmap in &mut bitmaps {
        let len = bitmap.read_mmap(&data[..data.len() - 1])?;
        *data = &data[len..];
    }
    let [valid, check_only, oid_valid] = bitmaps;

    // C trusts that there are no bits for directories that do not exist.
    let max_len = nodes.len().next_multiple_of(64);
    let is_sound = |bitmap: &EwahBitmap| bitmap.checked_len().is_some_and(|len| len <= max_len);
    if ![&valid, &check_only, &oid_valid].into_iter().all(is_sound) {
        *data = &[];
        return None;
    }
    let mut bad = false;
    let mut each = |bitmap: &EwahBitmap, f: &mut dyn FnMut(&mut UntrackedCacheDir)| {
        bitmap.each_bit(|pos| match nodes.get_mut(pos) {
            Some(d) => f(d),
            None => bad = true,
        });
    };
    let mut take = |len: usize| {
        // An empty rest marks the failure for good.
        let ok = len < data.len();
        let (head, tail) = data.split_at(if ok { len } else { data.len() });
        *data = tail;
        ok.then_some(head)
    };
    each(&check_only, &mut |d| d.check_only = true);
    each(&valid, &mut |d| {
        if let Some(sd) = take(STAT_DATA_LEN) {
            d.stat_data = stat_data_from_disk(sd);
            d.valid = true;
        }
    });
    each(&oid_valid, &mut |d| {
        if let Some(oid) = take(algo.rawsz()) {
            d.exclude_oid = ObjectId::from_raw(oid, algo);
        }
    });
    if bad {
        *data = &[];
    }
    Some(())
}

/// `None` if the data is damaged.
pub fn read_untracked_extension(data: &[u8], algo: HashAlgo) -> Option<UntrackedCache> {
    if data.len() <= 1 || data.last() != Some(&0) {
        return None;
    }
    // One byte remains when everything was read, as the final NUL is not part
    // of the data.
    let mut next = data;
    let hashsz = algo.rawsz();
    let exclude_per_dir_offset = HEADER_LEN + 2 * hashsz;

    let ident_len = usize::try_from(decode_varint(&mut next)).ok()?;
    if ident_len >= next.len() {
        return None;
    }
    let (ident, rest) = next.split_at(ident_len);
    next = rest;
    if exclude_per_dir_offset + 1 >= next.len() {
        return None;
    }

    let exclude_per_dir = c_str(&next[exclude_per_dir_offset..]);
    let dir_flags = get_be32(&next[2 * STAT_DATA_LEN..]);
    let mut uc = UntrackedCache::empty(exclude_per_dir, ident.to_vec(), dir_flags);
    let load_oid_stat = |i: usize| OidStat {
        stat: stat_data_from_disk(&next[i * STAT_DATA_LEN..]),
        oid: ObjectId::from_raw(&next[HEADER_LEN + i * hashsz..][..hashsz], algo),
        valid: true,
    };
    uc.ss_info_exclude.set(load_oid_stat(0));
    uc.ss_excludes_file.set(load_oid_stat(1));

    next = &next[exclude_per_dir_offset + exclude_per_dir.len() + 1..];
    if next.len() > 1 {
        let nr = decode_varint(&mut next);
        if !at_end(next) && nr != 0 {
            let mut nodes = Vec::new();
            read_dirs(&mut nodes, &mut next, nr, algo);
            uc.nodes = RefCell::new(nodes);
        }
    }
    (next.len() == 1).then_some(uc)
}

pub fn untracked_cache_invalidate_path(istate: &IndexState, path: &[u8], safe_path: bool) {
    let uc = istate.untracked.borrow().clone();
    let Some((uc, root)) = uc.and_then(|uc| uc.root().map(|root| (uc, root))) else { return };
    if safe_path || verify_path(path, 0) {
        uc.invalidate_one_component(root, path);
    }
}

pub fn untracked_cache_invalidate_trimmed_path(istate: &IndexState, path: &[u8], safe_path: bool) {
    if path.is_empty() {
        BUG!("untracked_cache_invalidate_trimmed_path given zero length path");
    }
    untracked_cache_invalidate_path(istate, path.strip_suffix(b"/").unwrap_or(path), safe_path);
}

fn invalidate_stale_dirs(uc: &UntrackedCache, dir: NodeId, istate: &IndexState, path: &mut Vec<u8>) -> usize {
    let len = path.len();
    let mut nr_invalidated = 0;
    let (valid, stat_data) = uc.with(dir, |d| (d.valid, d.stat_data));
    if valid && lstat(path).is_none_or(|st| istate.match_stat_data_racy(&stat_data, &st) != 0) {
        uc.invalidate_one_directory(dir);
        nr_invalidated += 1;
    }
    // Those without `recurse` are not written to the index, see write_one_dir().
    let mut i = 0;
    while let Some(sub) = uc.next_recurse_dir(dir, &mut i) {
        path.push(b'/');
        uc.with(sub, |d| path.extend_from_slice(&d.name));
        nr_invalidated += invalidate_stale_dirs(uc, sub, istate, path);
        path.truncate(len);
    }
    nr_invalidated
}

/// Invalidates the directories that have changed since they were read; returns
/// their number.
pub fn untracked_cache_invalidate_stale_dirs(istate: &IndexState) -> usize {
    let uc = istate.untracked.borrow().clone();
    let Some((uc, root)) = uc.and_then(|uc| uc.root().map(|root| (uc, root))) else { return 0 };
    // The index is also read and written by commands that do not run in the
    // top-level directory of the worktree.
    let Some(worktree) = istate.repo.work_tree() else {
        uc.invalidate_directory(root);
        return 1;
    };
    invalidate_stale_dirs(&uc, root, istate, &mut worktree.to_vec())
}

pub fn untracked_cache_remove_from_index(istate: &IndexState, path: &[u8]) {
    untracked_cache_invalidate_path(istate, path, true);
}

pub fn untracked_cache_add_to_index(istate: &IndexState, path: &[u8]) {
    untracked_cache_invalidate_path(istate, path, true);
}

/// t/helper/test-dump-untracked-cache.c: prints the contents.
pub fn dump_untracked_cache(uc: &UntrackedCache) {
    fn dump(nodes: &[UntrackedCacheDir], dir: NodeId, base: &mut Vec<u8>) {
        let d = &nodes[dir];
        let len = base.len();
        addf!(*base, "{}/", b(&d.name));
        printf!("{} {}", b(base), d.exclude_oid);
        for (flag, name) in [(d.recurse, " recurse"), (d.check_only, " check_only"), (d.valid, " valid")] {
            if flag {
                printf!("{}", name);
            }
        }
        printf!("\n");
        let mut untracked: Vec<_> = d.untracked.iter().collect();
        untracked.sort();
        untracked.iter().for_each(|name| printf!("{}\n", b(name)));
        let mut dirs = d.dirs.clone();
        dirs.sort_by(|&x, &y| nodes[x].name.cmp(&nodes[y].name));
        dirs.into_iter().for_each(|sub| dump(nodes, sub, base));
        base.truncate(len);
    }
    printf!("info/exclude {}\n", uc.ss_info_exclude.get().oid);
    printf!("core.excludesfile {}\n", uc.ss_excludes_file.get().oid);
    printf!("exclude_per_dir {}\n", b(&uc.exclude_per_dir));
    printf!("flags {:08x}\n", uc.dir_flags);
    let nodes = uc.nodes.borrow();
    if !nodes.is_empty() {
        dump(&nodes, 0, &mut Vec::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(algo: HashAlgo) -> UntrackedCache {
        let uc = UntrackedCache::empty(b".gitignore", b"Location x, system y\0".to_vec(), 6);
        uc.ss_info_exclude.set(OidStat { oid: *algo.empty_blob(), ..OidStat::default() });
        uc.nodes.borrow_mut().push(UntrackedCacheDir::new(b""));
        let a = uc.lookup(Some(0), b"a/").unwrap();
        let c = uc.lookup(Some(a), b"c").unwrap();
        let skipped = uc.lookup(Some(0), b"skipped").unwrap();
        assert_eq!(uc.lookup(Some(0), b"a"), Some(a));
        assert_eq!(uc.dir_created.get(), 3);
        for (i, node) in [0, a, c, skipped].into_iter().enumerate() {
            uc.with_mut(node, |d| {
                d.recurse = node != skipped;
                d.valid = node != a;
                d.check_only = node == c;
                d.stat_data.ino = 7 + i as u32;
                d.untracked.push(b"file".to_vec());
            });
        }
        uc.with_mut(c, |d| d.exclude_oid = *algo.empty_blob());
        uc
    }

    #[test]
    fn extension() {
        for algo in [HashAlgo::Sha1, HashAlgo::Sha256] {
            let mut out = Vec::new();
            write_untracked_extension(&mut out, &sample(algo), algo);
            let uc = read_untracked_extension(&out, algo).unwrap();
            assert_eq!(uc.nodes.borrow().len(), 3);
            let c = uc.lookup(uc.lookup(Some(0), b"a"), b"c").unwrap();
            uc.with(c, |d| {
                assert!(d.valid && d.check_only && d.recurse);
                assert_eq!((d.stat_data.ino, &d.exclude_oid), (9, algo.empty_blob()));
                assert_eq!(d.untracked, [b"file"]);
            });
            let mut again = Vec::new();
            write_untracked_extension(&mut again, &uc, algo);
            assert_eq!(out, again);

            // Damaged data is refused, and never read out of bounds.
            for len in 0..out.len() {
                read_untracked_extension(&out[..len], algo);
                let mut damaged = out.clone();
                damaged[len] ^= 0x81;
                read_untracked_extension(&damaged, algo);
            }
        }
    }
}
