//! The index. Ported from read-cache.c, read-cache-ll.h and read-cache.h.
//!
//! Copyright (C) Linus Torvalds, 2005
//!
//! [`IndexState`] is passed around as a shared reference and changed through
//! its fields, since the index refers to a base index, and most functions that
//! are given an entry also need the index that holds it. Entries are counted
//! handles (see [`crate::cache_entry`]). A borrow of the entries must be short:
//! many lookups may expand a sparse index, which replaces them. Loops that do
//! more than look at entries take one handle at a time with [`IndexState::ce`].

mod disk;
pub(crate) mod entries;
pub(crate) mod order;

pub use crate::cache_entry::*;
pub use disk::{
    COMMIT_LOCK, INDEX_FORMAT_LB, INDEX_FORMAT_UB, SKIP_IF_UNCHANGED, VERIFY_CE_ORDER, VERIFY_INDEX_CHECKSUM,
    set_alternate_index_output,
};
pub use entries::{
    ADD_CACHE_JUST_APPEND, ADD_CACHE_KEEP_CACHE_TREE, ADD_CACHE_NEW_ONLY, ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE,
    ADD_CACHE_SKIP_DFCHECK,
};

use self::order::cache_name_stage_compare;
use crate::advice::Advice;
use crate::alloc::TreeRef;
use crate::cache_tree::CacheTree;
use crate::convert::would_convert_to_git;
use crate::diff::*;
use crate::diff_lib::{DIFF_RACY_IS_MODIFIED, do_diff_cache, run_diff_files};
use crate::diffcore::DiffFilepair;
use crate::dir::{
    PatternList, UntrackedCache, path_in_sparse_checkout, strip_dir_trailing_slashes, untracked_cache_add_to_index,
    untracked_cache_remove_from_index,
};
use crate::environment::ASSUME_UNCHANGED;
use crate::ewah::EwahBitmap;
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_REPORT_ON_ERROR, LockFile};
use crate::name_hash::NameHash;
use crate::object::{
    ObjectType, S_IFDIR, S_IFGITLINK, S_IFLNK, S_IFMT, S_IFREG, create_ce_mode, s_isdir, s_isgitlink, s_issparsedir,
};
use crate::object_file::{INDEX_RENORMALIZE, INDEX_WRITE_OBJECT, index_fd, index_path};
use crate::object_name::{repo_get_oid, repo_get_oid_tree};
use crate::odb::OBJECT_INFO_FOR_PREFETCH;
use crate::odb::transaction::odb_transaction_commit_and_finalize_or_die;
use crate::path::{is_ntfs_dotgit, is_ntfs_dotgitmodules};
use crate::pathspec::{PATHSPEC_ALL_MAGIC, PATHSPEC_PREFER_CWD, Pathspec, ce_path_match, parse_pathspec};
use crate::progress::start_delayed_progress;
use crate::promisor_remote::promisor_remote_get_direct;
use crate::qsort::qsort_by;
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::{Repository, the_repository};
use crate::resolve_undo::ResolveUndo;
use crate::revision::{RevInfo, setup_revisions};
use crate::split_index::SplitIndex;
use crate::statinfo::*;
use crate::strbuf::istarts_with;
use crate::submodule_config::submodule_from_path;
use crate::symlinks::has_symlink_leading_path;
use crate::trace2;
use crate::tree::{ReadTree, parse_tree_indirect, read_tree};
use crate::usage::{b, errno, io_strerror};
use crate::utf8::{is_hfs_dotgit, is_hfs_dotgitmodules};
use crate::wrapper::{Stat, lstat};
use std::cell::{Cell, Ref, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

// Changes of an index
/// Unclassified changes go here.
pub const SOMETHING_CHANGED: u32 = 1 << 0;
pub const CE_ENTRY_CHANGED: u32 = 1 << 1;
pub const CE_ENTRY_REMOVED: u32 = 1 << 2;
pub const CE_ENTRY_ADDED: u32 = 1 << 3;
pub const RESOLVE_UNDO_CHANGED: u32 = 1 << 4;
pub const CACHE_TREE_CHANGED: u32 = 1 << 5;
pub const SPLIT_INDEX_ORDERED: u32 = 1 << 6;
pub const UNTRACKED_CHANGED: u32 = 1 << 7;
pub const FSMONITOR_CHANGED: u32 = 1 << 8;

// One more option of `add_entry()`, for `add_to_index()`
/// Pass along `HASH_RENORMALIZE`.
pub const ADD_CACHE_RENORMALIZE: u32 = 64;

// Flags of `add_to_index()`
pub const ADD_CACHE_VERBOSE: u32 = 1;
pub const ADD_CACHE_PRETEND: u32 = 2;
pub const ADD_CACHE_IGNORE_ERRORS: u32 = 4;
pub const ADD_CACHE_IGNORE_REMOVAL: u32 = 8;
pub const ADD_CACHE_INTENT: u32 = 16;

/// Do stat comparison even if `CE_VALID` is true.
pub const CE_MATCH_IGNORE_VALID: u32 = 1;
/// Do not check the contents but report dirty on racily-clean entries.
pub const CE_MATCH_RACY_IS_DIRTY: u32 = 2;
/// Do stat comparison even if `CE_SKIP_WORKTREE` is true.
pub const CE_MATCH_IGNORE_SKIP_WORKTREE: u32 = 4;
/// Ignore non-existent files during stat update.
pub const CE_MATCH_IGNORE_MISSING: u32 = 8;
/// Enable stat refresh.
pub const CE_MATCH_REFRESH: u32 = 0x10;
/// Don't refresh the fsmonitor state or do stat comparison even if
/// `CE_FSMONITOR_VALID` is true.
pub const CE_MATCH_IGNORE_FSMONITOR: u32 = 0x20;

/// Ignore valid.
pub const REFRESH_REALLY: u32 = 1 << 0;
/// Allow unmerged.
pub const REFRESH_UNMERGED: u32 = 1 << 1;
/// Be quiet about it.
pub const REFRESH_QUIET: u32 = 1 << 2;
/// Ignore non-existent.
pub const REFRESH_IGNORE_MISSING: u32 = 1 << 3;
/// Ignore submodules.
pub const REFRESH_IGNORE_SUBMODULES: u32 = 1 << 4;
/// User friendly output, not "needs update".
pub const REFRESH_IN_PORCELAIN: u32 = 1 << 5;
/// Show progress bar if stderr is tty.
pub const REFRESH_PROGRESS: u32 = 1 << 6;
/// Ignore skip_worktree entries.
pub const REFRESH_IGNORE_SKIP_WORKTREE: u32 = 1 << 7;

/// `struct cache_time`
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct CacheTime {
    pub sec: u32,
    pub nsec: u32,
}

/// `enum sparse_index_mode`
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum SparseIndexMode {
    /// There are no sparse directories in the index at all.
    ///
    /// Repositories that don't use cone-mode sparse-checkout will always have
    /// their indexes in this mode.
    #[default]
    Expanded,
    /// The index has already been collapsed to sparse directories wherever
    /// possible.
    Collapsed,
    /// The sparse directories that exist are outside the sparse-checkout
    /// boundary, but it is possible that some file entries could collapse to
    /// sparse directory entries.
    PartiallySparse,
}

/// `struct index_state`
pub struct IndexState {
    pub repo: &'static Repository,
    pub(crate) cache: RefCell<Vec<CeRef>>,
    pub(crate) pool: CePool,
    /// The version of the file format, or zero if not chosen yet.
    pub version: Cell<u32>,
    pub cache_changed: Cell<u32>,
    pub resolve_undo: RefCell<Option<ResolveUndo>>,
    pub cache_tree: RefCell<Option<Box<CacheTree>>>,
    pub split_index: RefCell<Option<Rc<SplitIndex>>>,
    pub timestamp: Cell<CacheTime>,
    pub(crate) name_hash: RefCell<Option<NameHash>>,
    pub initialized: Cell<bool>,
    pub drop_cache_tree: Cell<bool>,
    pub updated_workdir: Cell<bool>,
    pub updated_skipworktree: Cell<bool>,
    pub fsmonitor_has_run_once: Cell<bool>,
    pub sparse_index: Cell<SparseIndexMode>,
    /// The checksum of the file, or null.
    pub oid: Cell<ObjectId>,
    pub file_stat: Cell<StatData>,
    pub untracked: RefCell<Option<Rc<UntrackedCache>>>,
    pub fsmonitor_last_update: RefCell<Option<Vec<u8>>>,
    pub fsmonitor_dirty: RefCell<Option<EwahBitmap>>,
    pub sparse_checkout_patterns: RefCell<Option<Rc<PatternList>>>,
}

/// What `refresh_cache_ent()` found out.
#[derive(Default)]
struct Refreshed {
    changed: u32,
    did_lstat: bool,
    did_scan: bool,
}

/// The configuration that decides whether an entry matches a file. It is bound
/// to the main thread; pass a copy to other threads.
#[derive(Clone, Copy)]
pub(crate) struct MatchConfig {
    stat: StatConfig,
    trust_executable_bit: bool,
    has_symlinks: bool,
}

impl MatchConfig {
    #[cfg(kani)]
    pub(crate) fn for_proof() -> Self {
        Self {
            stat: StatConfig { trust_ctime: false, check_stat: false, use_nanosec: false },
            trust_executable_bit: false,
            has_symlinks: false,
        }
    }

    pub(crate) fn current() -> MatchConfig {
        let r = the_repository();
        MatchConfig {
            stat: StatConfig::current(),
            trust_executable_bit: r.trust_executable_bit(),
            has_symlinks: r.has_symlinks(),
        }
    }

    /// `ce_match_stat_basic()` for anything but gitlinks.
    pub(crate) fn match_stat(self, ce: &CacheEntry, st: &Stat) -> u32 {
        let st_mode = u32::from(st.st_mode);
        let mut changed = 0;
        if ce.has(CE_REMOVE) {
            return MODE_CHANGED | DATA_CHANGED | TYPE_CHANGED;
        }
        match ce.mode() & S_IFMT {
            S_IFREG => {
                if st_mode & S_IFMT != S_IFREG {
                    changed |= TYPE_CHANGED;
                }
                // We consider only the owner x bit to be relevant for "mode changes".
                if self.trust_executable_bit && 0o100 & (ce.mode() ^ st_mode) != 0 {
                    changed |= MODE_CHANGED;
                }
            }
            S_IFLNK => {
                if st_mode & S_IFMT != S_IFLNK && (self.has_symlinks || st_mode & S_IFMT != S_IFREG) {
                    changed |= TYPE_CHANGED;
                }
            }
            _ => BUG!("unsupported ce_mode: {:o}", ce.mode()),
        }
        let sd = ce.stat_data.get();
        changed |= sd.compare_with(st, self.stat);
        // Racily smudged entry?
        if sd.size == 0 && !ce.oid().is_empty_blob() {
            changed |= DATA_CHANGED;
        }
        changed
    }

    /// `is_racy_stat()`
    pub(crate) fn is_racy_stat(self, index: CacheTime, sd: &StatData) -> bool {
        index.sec != 0
            // nanosecond timestamped files can also be racy!
            && if self.stat.use_nanosec {
                index.sec < sd.mtime_sec || (index.sec == sd.mtime_sec && index.nsec <= sd.mtime_nsec)
            } else {
                index.sec <= sd.mtime_sec
            }
    }
}

fn ce_compare_link(ce: &CacheEntry) -> bool {
    let Some(link) = crate::strbuf::readlink(ce.name()) else { return true };
    // Only the contents are compared, not the type of the object.
    the_repository().objects().read_object(&ce.oid()).is_none_or(|(_, buffer)| buffer != link)
}

fn ce_compare_gitlink(ce: &CacheEntry) -> bool {
    // We don't actually require that the .git directory under GITLINK
    // directory be a valid git directory. It might even be missing (in case
    // nobody populated that sub-project).
    //
    // If so, we consider it always to match.
    repo_resolve_gitlink_ref(the_repository(), ce.name(), b"HEAD").is_some_and(|oid| oid != ce.oid())
}

pub(crate) fn ce_match_stat_basic(ce: &CacheEntry, st: &Stat) -> u32 {
    if !ce.has(CE_REMOVE) && ce.is_gitlink() {
        // We ignore most of the st_xxx fields for gitlinks
        return if u32::from(st.st_mode) & S_IFMT != S_IFDIR {
            TYPE_CHANGED
        } else if ce_compare_gitlink(ce) {
            DATA_CHANGED
        } else {
            0
        };
    }
    MatchConfig::current().match_stat(ce, st)
}

/// `fake_lstat()`: fills enough to convince `ie_match_stat()` that the entry
/// matches. It should be usable as a replacement for `lstat()` for a tracked
/// path that is known to be up-to-date via some out-of-line means (like
/// fsmonitor).
pub fn fake_lstat(ce: &CacheEntry) -> Stat {
    // SAFETY: the structure consists of integers.
    let mut st: Stat = unsafe { std::mem::zeroed() };
    ce.stat_data.get().fake_lstat(&mut st);
    let r = the_repository();
    let mode = match ce.mode() & S_IFMT {
        S_IFLNK if r.has_symlinks() => S_IFLNK,
        S_IFLNK => S_IFREG | 0o644,
        S_IFREG => (ce.mode() & if r.trust_executable_bit() { 0o755 } else { 0o644 }) | S_IFREG,
        S_IFGITLINK => S_IFDIR | 0o755,
        S_IFDIR => ce.mode(),
        _ => BUG!("unsupported ce_mode: {:o}", ce.mode()),
    };
    st.st_mode = mode as libc::mode_t;
    st
}

/// `ce_mode_from_stat()`: the index mode for a file based on its stat
/// information and the existing entry (if any).
///
/// This function handles degradation for filesystems that lack symlink support
/// or reliable executable bits.
pub fn ce_mode_from_stat(repo: &Repository, ce: Option<&CacheEntry>, mode: u32) -> u32 {
    if mode & S_IFMT == S_IFREG {
        if let Some(ce) = ce.filter(|ce| ce.mode() & S_IFMT == S_IFLNK)
            && !repo.has_symlinks()
        {
            return ce.mode();
        }
        if !repo.trust_executable_bit() {
            return ce.filter(|ce| ce.is_reg()).map_or(create_ce_mode(0o666), |ce| ce.mode());
        }
    }
    create_ce_mode(mode)
}

/// `cmp_cache_name_compare()`
pub fn cmp_cache_name_compare(a: &CacheEntry, b: &CacheEntry) -> Ordering {
    cache_name_stage_compare(a.name(), a.stage(), b.name(), b.stage())
}

/// `set_object_name_for_intent_to_add_entry()`
pub fn set_object_name_for_intent_to_add_entry(ce: &CacheEntry) {
    match the_repository().objects().write_object(b"", ObjectType::Blob) {
        Some(oid) => ce.set_oid(&oid),
        None => die!("cannot create an empty blob in the object database"),
    }
}

/// `enum verify_path_result`
#[derive(PartialEq, Eq)]
enum VerifyPath {
    Ok,
    Invalid,
    DirWithSep,
}

/// We fundamentally don't like some paths: we don't want dot or dot-dot
/// anywhere, and for obvious reasons don't want to recurse into ".git" either.
///
/// Also, we don't want double slashes or slashes at the end that can make
/// pathnames ambiguous.
///
/// The first character was '.', but that has already been discarded, we now test
/// the rest.
fn verify_dotfile(rest: &[u8], mode: u32) -> bool {
    let ends = |i: usize| rest.get(i).is_none_or(|&c| c == b'/');
    // "." is not allowed
    if ends(0) {
        return false;
    }
    // ".git" followed by the end or a slash is bad. Note that we match
    // case-insensitively here, even if ignore_case is not set. This outlaws
    // ".GIT" everywhere out of an abundance of caution, since there's really no
    // good reason to allow it.
    //
    // Once we've seen ".git", we can also find ".gitmodules", etc (also
    // case-insensitively).
    if istarts_with(rest, b"git") {
        return !(ends(3) || (mode & S_IFMT == S_IFLNK && istarts_with(&rest[3..], b"modules") && ends(10)));
    }
    !(rest[0] == b'.' && ends(1))
}

fn verify_path_internal(path: &[u8], mode: u32) -> VerifyPath {
    let r = the_repository();
    let (protect_hfs, protect_ntfs) = (r.protect_hfs(), r.protect_ntfs());
    if path.len() > r.cfg().max_ce_namelen.get() as usize {
        return VerifyPath::Invalid;
    }
    verify_components(path, mode, protect_hfs, protect_ntfs)
}

fn verify_components(path: &[u8], mode: u32, protect_hfs: bool, protect_ntfs: bool) -> VerifyPath {
    let is_link = mode & S_IFMT == S_IFLNK;
    let bad_ntfs = |rest: &[u8]| protect_ntfs && (is_ntfs_dotgit(rest) || (is_link && is_ntfs_dotgitmodules(rest)));
    let mut i = 0;
    let mut c = b'/';
    loop {
        if c == b'/' {
            let rest = &path[i..];
            if protect_hfs && (is_hfs_dotgit(rest) || (is_link && is_hfs_dotgitmodules(rest))) || bad_ntfs(rest) {
                return VerifyPath::Invalid;
            }
            match rest.first() {
                // allow terminating directory separators for sparse directory entries.
                None => {
                    return if mode & S_IFMT == S_IFDIR { VerifyPath::DirWithSep } else { VerifyPath::Invalid };
                }
                Some(b'/') => return VerifyPath::Invalid,
                Some(b'.') if !verify_dotfile(&rest[1..], mode) => return VerifyPath::Invalid,
                Some(_) => i += 1,
            }
        } else if c == b'\\' && bad_ntfs(&path[i..]) {
            return VerifyPath::Invalid;
        }
        let Some(&next) = path.get(i) else { return VerifyPath::Ok };
        c = next;
        i += 1;
    }
}

/// `verify_path()`
pub fn verify_path(path: &[u8], mode: u32) -> bool {
    verify_path_internal(path, mode) == VerifyPath::Ok
}

thread_local! {
    static LOOSE_ENTRIES: CePool = const { CePool::new() };
}

/// `make_empty_transient_cache_entry()`: an entry that is not intended to be
/// added to an index.
pub fn make_empty_transient_cache_entry(name: &[u8], pool: Option<&CePool>) -> CeRef {
    let null = the_repository().hash_algo().null_oid();
    match pool {
        Some(pool) => pool.alloc(null, b"", name),
        None => LOOSE_ENTRIES.with(|pool| pool.alloc(null, b"", name)),
    }
}

/// `make_transient_cache_entry()`
pub fn make_transient_cache_entry(
    mode: u32,
    oid: &ObjectId,
    path: &[u8],
    stage: u32,
    pool: Option<&CePool>,
) -> Option<CeRef> {
    if !verify_path(path, mode) {
        error!("invalid path '{}'", b(path));
        return None;
    }
    let ce = make_empty_transient_cache_entry(path, pool);
    init_entry(&ce, mode, oid, stage);
    Some(ce)
}

/// `show_file()` for `refresh_index()`
struct ShowFile<'a> {
    in_porcelain: bool,
    header_msg: Option<&'a [u8]>,
}

impl ShowFile<'_> {
    fn show(&mut self, letter: char, needs: &str, name: &[u8]) {
        if !self.in_porcelain {
            printf!("{}: needs {}\n", b(name), needs);
            return;
        }
        if let Some(msg) = self.header_msg.take() {
            printf!("{}\n", b(msg));
        }
        printf!("{}\t{}\n", letter, b(name));
    }
}

impl entries::IndexEntry for CeRef {
    fn name(&self) -> &[u8] {
        CacheEntry::name(self)
    }
    fn stage(&self) -> u32 {
        CacheEntry::stage(self)
    }
    fn is_removed(&self) -> bool {
        self.has(CE_REMOVE)
    }
    fn is_sparse_dir(&self) -> bool {
        CacheEntry::is_sparse_dir(self)
    }
}

impl entries::Entries for &IndexState {
    type Entry = CeRef;

    fn nr(&self) -> usize {
        IndexState::nr(self)
    }
    fn get(&self, i: usize) -> Option<CeRef> {
        IndexState::get(self, i)
    }
    fn find(&self, name: &[u8], stage: u32, expand_sparse: bool) -> Option<Result<usize, usize>> {
        entries::find(&self.cache.borrow(), name, stage, expand_sparse && self.is_sparse())
    }
    fn ensure_full(&mut self) {
        self.ensure_full_index();
    }
    fn remove_entry_at(&mut self, pos: usize) -> bool {
        IndexState::remove_entry_at(self, pos)
    }
    fn replace_entry_at(&mut self, pos: usize, ce: &CeRef) {
        IndexState::replace_entry_at(self, pos, ce.clone());
    }
    fn insert_entry_at(&mut self, pos: usize, ce: &CeRef) {
        self.cache.borrow_mut().insert(pos, ce.clone());
        self.entry_was_set(ce);
        self.mark_changed(CE_ENTRY_ADDED);
    }
    fn invalidate_cache_tree(&mut self, ce: &CeRef) {
        self.cache_tree_invalidate_path(ce.name());
    }
    fn finish_removal(&mut self, ce: &CeRef) {
        self.remove_name_hash(ce);
        self.save_or_free_index_entry(ce);
    }
    fn invalidate_untracked(&mut self, ce: &CeRef) {
        untracked_cache_remove_from_index(self, ce.name());
    }
    fn untracked_add(&mut self, ce: &CeRef) {
        untracked_cache_add_to_index(self, ce.name());
    }
    fn is_valid_path(ce: &CeRef) -> bool {
        verify_path_internal(ce.name(), ce.mode()) != VerifyPath::Invalid
    }
    fn invalid_path(ce: &CeRef) {
        error!("invalid path '{}'", b(ce.name()));
    }
    fn both_file_and_directory(ce: &CeRef) {
        error!("'{}' appears as both a file and as a directory", b(ce.name()));
    }
    fn renamed(&self, old: &CeRef, new_name: &[u8]) -> CeRef {
        let new = self.make_empty_entry(new_name);
        new.copy_from(old);
        new.index.set(0);
        new
    }
    fn refreshed(&mut self, ce: CeRef) -> CeRef {
        self.refresh_cache_entry(ce.clone(), CE_MATCH_REFRESH).unwrap_or(ce)
    }
}

impl IndexState {
    /// `index_state_init()`
    pub fn new(repo: &'static Repository) -> IndexState {
        IndexState {
            repo,
            cache: RefCell::default(),
            pool: CePool::new(),
            version: Cell::new(0),
            cache_changed: Cell::new(0),
            resolve_undo: RefCell::default(),
            cache_tree: RefCell::default(),
            split_index: RefCell::default(),
            timestamp: Cell::default(),
            name_hash: RefCell::default(),
            initialized: Cell::new(false),
            drop_cache_tree: Cell::new(false),
            updated_workdir: Cell::new(false),
            updated_skipworktree: Cell::new(false),
            fsmonitor_has_run_once: Cell::new(false),
            sparse_index: Cell::default(),
            oid: Cell::new(repo.null_oid()),
            file_stat: Cell::default(),
            untracked: RefCell::default(),
            fsmonitor_last_update: RefCell::default(),
            fsmonitor_dirty: RefCell::default(),
            sparse_checkout_patterns: RefCell::default(),
        }
    }

    /// Structure assignment: takes over everything from `src`.
    pub fn assign(&self, src: IndexState) {
        macro_rules! copy {
            ($($f:ident)*) => { $(self.$f.swap(&src.$f);)* };
        }
        self.pool.swap(&src.pool);
        copy!(cache version cache_changed resolve_undo cache_tree split_index timestamp name_hash initialized
            drop_cache_tree updated_workdir updated_skipworktree fsmonitor_has_run_once sparse_index oid
            file_stat untracked fsmonitor_last_update fsmonitor_dirty sparse_checkout_patterns);
    }

    /// `discard_index()`
    pub fn discard(&self) {
        self.assign(IndexState::new(self.repo));
    }

    /// `istate->cache`; see the module documentation.
    pub fn entries(&self) -> Ref<'_, [CeRef]> {
        Ref::map(self.cache.borrow(), Vec::as_slice)
    }

    /// `istate->cache_nr`
    pub fn nr(&self) -> usize {
        self.cache.borrow().len()
    }

    /// `istate->cache[i]`
    pub fn ce(&self, i: usize) -> CeRef {
        self.cache.borrow()[i].clone()
    }

    /// `istate->cache[i]`, or `None` past the end.
    pub fn get(&self, i: usize) -> Option<CeRef> {
        self.cache.borrow().get(i).cloned()
    }

    /// `istate->cache_changed |= what`
    pub fn mark_changed(&self, what: u32) {
        self.cache_changed.set(self.cache_changed.get() | what);
    }

    /// Whether `istate->sparse_index` is not `INDEX_EXPANDED`.
    pub fn is_sparse(&self) -> bool {
        self.sparse_index.get() != SparseIndexMode::Expanded
    }

    /// `is_index_unborn()`
    pub fn is_unborn(&self) -> bool {
        self.nr() == 0 && self.timestamp.get().sec == 0
    }

    /// `unmerged_index()`
    pub fn is_unmerged(&self) -> bool {
        self.cache.borrow().iter().any(|ce| ce.stage() != 0)
    }

    /// `move_index_extensions()`
    pub fn move_extensions(&self, src: &IndexState) {
        *self.untracked.borrow_mut() = src.untracked.take();
        *self.cache_tree.borrow_mut() = src.cache_tree.take();
    }

    // Making entries

    /// `make_empty_cache_entry()`; the name cannot be set later.
    pub fn make_empty_entry(&self, name: &[u8]) -> CeRef {
        self.pool.alloc(self.repo.hash_algo().null_oid(), b"", name)
    }

    /// `make_cache_entry()`; reports an error for invalid paths, but not if the
    /// entry cannot be refreshed.
    pub fn make_entry(&self, mode: u32, oid: &ObjectId, path: &[u8], stage: u32, refresh: u32) -> Option<CeRef> {
        if verify_path_internal(path, mode) == VerifyPath::Invalid {
            error!("invalid path '{}'", b(path));
            return None;
        }
        let ce = self.make_empty_entry(path);
        init_entry(&ce, mode, oid, stage);
        self.refresh_cache_entry(ce, refresh)
    }

    /// `dup_cache_entry()`
    pub fn dup_entry(&self, ce: &CacheEntry) -> CeRef {
        let new = self.make_empty_entry(ce.name());
        new.set_flags(ce.flags() & CE_HASHED);
        new.copy_from(ce);
        new
    }

    // Comparing entries with the work tree

    /// "refresh" does not calculate a new sha1 file or bring the cache
    /// up-to-date for mode/content changes. But what it _does_ do is to
    /// "re-match" the stat information of a file with the cache, so that you can
    /// refresh the cache for a file that hasn't been changed but where the stat
    /// entry is out of date.
    ///
    /// For example, you'd want to do this after doing a "git-read-tree", to link
    /// up the stat cache details with the proper files.
    ///
    /// Returns `ce` itself, an updated copy or an error number.
    fn refresh_cache_ent(&self, ce: CeRef, options: u32, found: &mut Refreshed) -> Result<CeRef, i32> {
        let ignore_valid = options & CE_MATCH_IGNORE_VALID != 0;
        let ignore_missing = options & CE_MATCH_IGNORE_MISSING != 0;
        let ignore_fsmonitor = options & CE_MATCH_IGNORE_FSMONITOR != 0;

        if options & CE_MATCH_REFRESH == 0 || ce.uptodate() {
            return Ok(ce);
        }
        if !ignore_fsmonitor {
            self.refresh_fsmonitor();
        }
        // CE_VALID or CE_SKIP_WORKTREE means the user promised us that the
        // change to the work tree does not matter and told us not to worry.
        if (options & CE_MATCH_IGNORE_SKIP_WORKTREE == 0 && ce.skip_worktree())
            || (!ignore_valid && ce.has(CE_VALID))
            || (!ignore_fsmonitor && ce.has(CE_FSMONITOR_VALID))
        {
            ce.mark_uptodate();
            return Ok(ce);
        }
        if has_symlink_leading_path(ce.name()) {
            return if ignore_missing { Ok(ce) } else { Err(libc::ENOENT) };
        }

        found.did_lstat = true;
        let Some(st) = lstat(ce.name()) else {
            let err = errno();
            return if ignore_missing && err == libc::ENOENT { Ok(ce) } else { Err(err) };
        };
        found.changed = self.ie_match_stat(&ce, &st, options);
        // If we were told to ignore the valid bit, then we did the actual stat
        // check and found that the entry is unmodified.  If the entry is not
        // marked VALID, this is the place to mark it valid again, under "assume
        // unchanged" mode.
        if found.changed == 0 && !(ignore_valid && ASSUME_UNCHANGED.get() && !ce.has(CE_VALID)) {
            // We do not mark the index itself "modified" because CE_UPTODATE
            // flag is in-core only; we are not going to write this change out.
            if !ce.is_gitlink() {
                ce.mark_uptodate();
                self.mark_fsmonitor_valid(&ce);
            }
            return Ok(ce);
        }

        found.did_scan = true;
        if self.ie_modified(&ce, &st, options) != 0 {
            return Err(libc::EINVAL);
        }

        let updated = self.make_empty_entry(ce.name());
        updated.copy_from(&ce);
        self.fill_stat_cache_info(&updated, &st);
        // If ignore_valid is not set, we should leave CE_VALID bit alone.
        // Otherwise, paths marked with --no-assume-unchanged (i.e. things to be
        // edited) will reacquire CE_VALID bit automatically, which is not
        // really what we want.
        if !ignore_valid && ASSUME_UNCHANGED.get() && !ce.has(CE_VALID) {
            updated.clear_flags(CE_VALID);
        }
        // cache_changed is updated in the caller
        Ok(updated)
    }

    fn refresh_cache_entry(&self, ce: CeRef, options: u32) -> Option<CeRef> {
        self.refresh_cache_ent(ce, options, &mut Refreshed::default()).ok()
    }

    /// This only updates the "non-critical" parts of the directory cache, ie the
    /// parts that aren't tracked by GIT, and only used to validate the cache.
    pub fn fill_stat_cache_info(&self, ce: &CacheEntry, st: &Stat) {
        ce.stat_data.set(StatData::new(st));
        if ASSUME_UNCHANGED.get() {
            ce.set_flags(CE_VALID);
        }
        if u32::from(st.st_mode) & S_IFMT == S_IFREG {
            ce.mark_uptodate();
            self.mark_fsmonitor_valid(ce);
        }
    }

    fn ce_compare_data(&self, ce: &CacheEntry, st: &Stat) -> bool {
        let fd = crate::object_file::git_open(ce.name());
        fd < 0 || index_fd(self, fd, st, ObjectType::Blob, Some(ce.name()), 0).is_none_or(|oid| oid != ce.oid())
    }

    fn ce_modified_check_fs(&self, ce: &CacheEntry, st: &Stat) -> u32 {
        let differs = match u32::from(st.st_mode) & S_IFMT {
            S_IFREG => self.ce_compare_data(ce, st),
            S_IFLNK => ce_compare_link(ce),
            S_IFDIR if ce.is_gitlink() => ce_compare_gitlink(ce),
            _ => return TYPE_CHANGED,
        };
        if differs { DATA_CHANGED } else { 0 }
    }

    /// `is_racy_timestamp()`
    pub fn is_racy_timestamp(&self, ce: &CacheEntry) -> bool {
        !ce.is_gitlink() && MatchConfig::current().is_racy_stat(self.timestamp.get(), &ce.stat_data.get())
    }

    /// `has_racy_timestamp()`
    pub fn has_racy_timestamp(&self) -> bool {
        let (cfg, timestamp) = (MatchConfig::current(), self.timestamp.get());
        let racy = |ce: &CeRef| !ce.is_gitlink() && cfg.is_racy_stat(timestamp, &ce.stat_data.get());
        self.cache.borrow().iter().any(racy)
    }

    /// `match_stat_data_racy()`
    pub fn match_stat_data_racy(&self, sd: &StatData, st: &Stat) -> u32 {
        if MatchConfig::current().is_racy_stat(self.timestamp.get(), sd) { MTIME_CHANGED } else { sd.compare(st) }
    }

    /// `ie_match_stat()`
    pub fn ie_match_stat(&self, ce: &CacheEntry, st: &Stat, options: u32) -> u32 {
        let ignore_fsmonitor = options & CE_MATCH_IGNORE_FSMONITOR != 0;
        if !ignore_fsmonitor {
            self.refresh_fsmonitor();
        }
        // If it's marked as always valid in the index, it's valid whatever the
        // checked-out copy says.
        //
        // skip-worktree has the same effect with higher precedence
        if (options & CE_MATCH_IGNORE_SKIP_WORKTREE == 0 && ce.skip_worktree())
            || (options & CE_MATCH_IGNORE_VALID == 0 && ce.has(CE_VALID))
            || (!ignore_fsmonitor && ce.has(CE_FSMONITOR_VALID))
        {
            return 0;
        }

        // Intent-to-add entries have not been added, so the index entry by
        // definition never matches what is in the work tree until it actually
        // gets added.
        if ce.intent_to_add() {
            return DATA_CHANGED | TYPE_CHANGED | MODE_CHANGED;
        }

        let changed = ce_match_stat_basic(ce, st);

        // Within 1 second of this sequence:
        // 	echo xyzzy >file && git-update-index --add file
        // running this command:
        // 	echo frotz >file
        // would give a falsely clean cache entry.  The mtime and length match
        // the cache, and other stat fields do not change.
        //
        // We could detect this at update-index time (the cache entry being
        // registered/updated records the same time as "now") and delay the
        // return from git-update-index, but that would effectively mean we can
        // make at most one commit per second, which is not acceptable.
        // Instead, we check cache entries whose mtime are the same as the index
        // file timestamp more carefully than others.
        if changed == 0 && self.is_racy_timestamp(ce) {
            if options & CE_MATCH_RACY_IS_DIRTY != 0 {
                return DATA_CHANGED;
            }
            return self.ce_modified_check_fs(ce, st);
        }
        changed
    }

    /// `ie_modified()`
    pub fn ie_modified(&self, ce: &CacheEntry, st: &Stat, options: u32) -> u32 {
        let changed = self.ie_match_stat(ce, st, options);
        // If the mode or type has changed, there's no point in trying to refresh
        // the entry - it's not going to match
        if changed == 0 || changed & (MODE_CHANGED | TYPE_CHANGED) != 0 {
            return changed;
        }

        // Immediately after read-tree or update-index --cacheinfo, the length
        // field is zero, as we have never even read the lstat(2) information
        // once, and we cannot trust DATA_CHANGED returned by ie_match_stat()
        // which in turn was returned by ce_match_stat_basic() to signal that the
        // filesize of the blob changed.  We have to actually go to the
        // filesystem to see if the contents match, and if so, should answer
        // "unchanged".
        //
        // The logic does not apply to gitlinks, as ce_match_stat_basic() already
        // has checked the actual HEAD from the filesystem in the subproject.  If
        // ie_match_stat() already said it is different, then we know it is.
        if changed & DATA_CHANGED != 0
            && (ce.is_gitlink() || ce.stat_data.get().size != 0)
            && !(u32::from(st.st_mode) & S_IFMT == S_IFREG && would_convert_to_git(Some(self), ce.name()))
        {
            return changed;
        }

        match self.ce_modified_check_fs(ce, st) {
            0 => 0,
            changed_fs => changed | changed_fs,
        }
    }

    // Finding entries

    /// `index_name_stage_pos()`: `Ok` holds the position of an exact match, and
    /// `Err` the position where the entry would be inserted.
    pub(crate) fn name_stage_pos(&self, name: &[u8], stage: u32, expand_sparse: bool) -> Result<usize, usize> {
        entries::name_stage_pos(&mut &*self, name, stage, expand_sparse)
    }

    /// `index_name_pos()`: finds the entry with stage 0. `Ok` holds its position
    /// and `Err` the position where it would be inserted, which is also that of
    /// the first unmerged entry with the name.
    pub fn name_pos(&self, name: &[u8]) -> Result<usize, usize> {
        self.name_stage_pos(name, 0, true)
    }

    /// `index_name_pos_sparse()`: like [`IndexState::name_pos`], but does not
    /// expand a sparse index to find an entry inside a sparse directory.
    pub fn name_pos_sparse(&self, name: &[u8]) -> Result<usize, usize> {
        self.name_stage_pos(name, 0, false)
    }

    /// `index_entry_exists()`: also does not look into sparse directories.
    pub fn entry_exists(&self, name: &[u8]) -> bool {
        self.name_pos_sparse(name).is_ok()
    }

    fn name_pos_also_unmerged(&self, path: &[u8]) -> Option<usize> {
        let pos = match self.name_pos(path) {
            Ok(pos) => return Some(pos),
            Err(pos) => pos,
        };
        // maybe unmerged?
        let cache = self.cache.borrow();
        let ce = cache.get(pos).filter(|ce| ce.name() == path)?;
        // order of preference: stage 2, 1, 3
        let next_is_ours = cache.get(pos + 1).is_some_and(|ce| ce.stage() == 2 && ce.name() == path);
        Some(if ce.stage() == 1 && next_is_ours { pos + 1 } else { pos })
    }

    /// `index_name_is_other()`: whether the path is not mentioned in the index at
    /// all, either as a file, a directory with some files in the index, or as an
    /// unmerged entry.
    ///
    /// We helpfully remove a trailing "/" from directories so that the output of
    /// read_directory can be used as-is.
    pub fn name_is_other(&self, name: &[u8]) -> bool {
        let name = name.strip_suffix(b"/").unwrap_or(name);
        match self.name_pos(name) {
            Ok(_) => false,
            Err(pos) => self.cache.borrow().get(pos).is_none_or(|ce| ce.name() != name),
        }
    }

    /// `read_blob_data_from_index()`
    pub fn read_blob_data(&self, path: &[u8]) -> Option<Vec<u8>> {
        let pos = self.name_pos(path);
        let oid = {
            let cache = self.cache.borrow();
            match pos {
                Ok(pos) => cache[pos].oid(),
                // We might be in the middle of a merge, in which case we would
                // read stage #2 (ours).
                Err(pos) => cache[pos..].iter().take_while(|ce| ce.name() == path).find(|ce| ce.stage() == 2)?.oid(),
            }
        };
        match the_repository().objects().read_object(&oid)? {
            (ObjectType::Blob, data) => Some(data),
            _ => None,
        }
    }

    // Changing entries

    /// `set_index_entry()` once the entry is in place.
    fn entry_was_set(&self, ce: &CeRef) {
        if s_issparsedir(ce.mode()) {
            self.sparse_index.set(SparseIndexMode::Collapsed);
        }
        self.add_name_hash(ce);
    }

    fn replace_entry_at(&self, nr: usize, ce: CeRef) {
        let old = self.ce(nr);
        self.replace_index_entry_in_base(&old, &ce);
        self.remove_name_hash(&old);
        ce.clear_flags(CE_HASHED);
        self.cache.borrow_mut()[nr] = ce.clone();
        self.entry_was_set(&ce);
        ce.set_flags(CE_UPDATE_IN_BASE);
        self.mark_fsmonitor_invalid(&ce);
        self.mark_changed(CE_ENTRY_CHANGED);
    }

    /// `rename_index_entry_at()`
    pub fn rename_entry_at(&self, nr: usize, new_name: &[u8]) {
        assert!(nr < self.nr());
        entries::rename_entry_at(&mut &*self, nr, new_name);
    }

    /// `remove_index_entry_at()`: returns whether there are more entries to go.
    pub fn remove_entry_at(&self, pos: usize) -> bool {
        let ce = self.ce(pos);
        self.record_resolve_undo(&ce);
        self.remove_name_hash(&ce);
        self.save_or_free_index_entry(&ce);
        self.mark_changed(CE_ENTRY_REMOVED);
        entries::remove_entry(&mut self.cache.borrow_mut(), pos)
    }

    /// `remove_marked_cache_entries()`: removes all cache entries where
    /// `CE_REMOVE` is set.  This is much more effective than calling
    /// `remove_entry_at()` for each entry to be removed.
    pub fn remove_marked_entries(&self, invalidate: bool) {
        if !self.cache.borrow().iter().any(|ce| ce.has(CE_REMOVE)) {
            return;
        }
        let removed = entries::take_marked(&mut self.cache.borrow_mut());
        entries::finish_marked(&mut &*self, &removed, invalidate);
        self.mark_changed(CE_ENTRY_REMOVED);
    }

    /// `remove_file_from_index()`
    pub fn remove_file(&self, path: &[u8]) {
        let (Ok(pos) | Err(pos)) = self.name_pos(path);
        self.cache_tree_invalidate_path(path);
        untracked_cache_remove_from_index(self, path);
        while self.get(pos).is_some_and(|ce| ce.name() == path) {
            self.remove_entry_at(pos);
        }
    }

    /// `remove_file_from_index_with_flags()`
    pub fn remove_file_with_flags(&self, path: &[u8], flags: u32) {
        if flags & (ADD_CACHE_VERBOSE | ADD_CACHE_PRETEND) != 0 {
            printf!(_("remove '{}'\n"), b(path));
        }
        if flags & ADD_CACHE_PRETEND == 0 {
            self.remove_file(path);
        }
    }

    /// If we add a filename that aliases in the cache, we will use the name that
    /// we already have - but we don't want to update the same alias twice,
    /// because that implies that there were actually two different files with
    /// aliasing names!
    ///
    /// So we use the `CE_ADDED` flag to verify that the alias was an old one
    /// before we accept it.
    fn create_alias_ce(&self, ce: &CeRef, alias: &CacheEntry) -> CeRef {
        if alias.has(CE_ADDED) {
            die!("will not add file alias '{}' ('{}' already exists in index)", b(ce.name()), b(alias.name()));
        }
        // Ok, create the new entry using the name of the existing alias
        let new = self.make_empty_entry(alias.name());
        new.copy_from(ce);
        self.save_or_free_index_entry(ce);
        new
    }

    /// `add_to_index()`: adds the contents of the file at `path`, marking the
    /// working tree up-to-date by storing the cached stat info in the resulting
    /// cache entry. Returns whether it succeeded.
    pub fn add_to_index(&self, path: &[u8], st: &Stat, flags: u32) -> bool {
        let st_mode = u32::from(st.st_mode);
        let pretend = flags & ADD_CACHE_PRETEND != 0;
        let intent_only = flags & ADD_CACHE_INTENT != 0;
        let ignore_case = the_repository().ignore_case();
        let mut hash_flags = if pretend { 0 } else { INDEX_WRITE_OBJECT };
        if flags & ADD_CACHE_RENORMALIZE != 0 {
            hash_flags |= INDEX_RENORMALIZE;
        }

        let mut name = path.to_vec();
        match st_mode & S_IFMT {
            S_IFREG | S_IFLNK => {}
            S_IFDIR => {
                while name.last() == Some(&b'/') {
                    name.pop();
                }
            }
            _ => {
                error!("{}: can only add regular files, symbolic links or git-directories", b(path));
                return false;
            }
        }

        let mode = if self.repo.trust_executable_bit() && self.repo.has_symlinks() {
            create_ce_mode(st_mode)
        } else {
            // If there is an existing entry, pick the mode bits and type from
            // it, otherwise assume unexecutable regular file.
            let ent = self.name_pos_also_unmerged(&name).map(|pos| self.ce(pos));
            ce_mode_from_stat(self.repo, ent.as_deref(), st_mode)
        };

        // When core.ignorecase=true, determine if a directory of the same name
        // but differing case already exists within the Git repository.  If it
        // does, ensure the directory case of the file being added to the
        // repository matches (is folded into) the existing entry's directory
        // case.
        if ignore_case {
            self.adjust_dirname_case(&mut name);
        }
        let mut ce = self.make_empty_entry(&name);
        if intent_only {
            ce.set_flags(CE_INTENT_TO_ADD);
        } else {
            self.fill_stat_cache_info(&ce, st);
        }
        ce.set_mode(mode);

        let mut alias = None;
        if flags & ADD_CACHE_RENORMALIZE == 0 {
            alias = self.file_exists(ce.name(), ignore_case);
            let ce_option = CE_MATCH_IGNORE_VALID | CE_MATCH_IGNORE_SKIP_WORKTREE | CE_MATCH_RACY_IS_DIRTY;
            if let Some(alias) = &alias
                && alias.stage() == 0
                && self.ie_match_stat(alias, st, ce_option) == 0
            {
                // Nothing changed, really
                if !s_isgitlink(alias.mode()) {
                    alias.mark_uptodate();
                }
                alias.set_flags(CE_ADDED);
                return true;
            }
        }
        if intent_only {
            set_object_name_for_intent_to_add_entry(&ce);
        } else {
            match index_path(self, path, st, hash_flags) {
                Some(oid) => ce.set_oid(&oid),
                None => {
                    error!("unable to index file '{}'", b(path));
                    return false;
                }
            }
        }

        if ignore_case
            && let Some(alias) = &alias
            && !ce.same_name(alias)
        {
            ce = self.create_alias_ce(&ce, alias);
        }
        ce.set_flags(CE_ADDED);

        // It was suspected to be racily clean, but it turns out to be Ok
        let was_same =
            alias.is_some_and(|alias| alias.stage() == 0 && alias.oid() == ce.oid() && ce.mode() == alias.mode());

        let new_only = if intent_only { ADD_CACHE_NEW_ONLY } else { 0 };
        if !pretend && !self.add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE | new_only) {
            error!("unable to add '{}' to index", b(path));
            return false;
        }
        if flags & (ADD_CACHE_VERBOSE | ADD_CACHE_PRETEND) != 0 && !was_same {
            printf!("add '{}'\n", b(path));
        }
        true
    }

    /// `add_file_to_index()`
    pub fn add_file_to_index(&self, path: &[u8], flags: u32) -> bool {
        let Some(st) = lstat(path) else { die_errno!("unable to stat '{}'", b(path)) };
        self.add_to_index(path, &st, flags)
    }

    /// `chmod_index_entry()`: chmod an index entry with either +x or -x.
    ///
    /// Returns -1 if the chmod for the particular cache entry failed (if it's not
    /// a regular file), -2 if an invalid flip argument is passed in, 0
    /// otherwise.
    pub fn chmod_entry(&self, ce: &CacheEntry, flip: u8) -> i32 {
        if !ce.is_reg() {
            return -1;
        }
        match flip {
            b'+' => ce.set_mode(ce.mode() | 0o111),
            b'-' => ce.set_mode(ce.mode() & !0o111),
            _ => return -2,
        }
        self.cache_tree_invalidate_path(ce.name());
        ce.set_flags(CE_UPDATE_IN_BASE);
        self.mark_fsmonitor_invalid(ce);
        self.mark_changed(CE_ENTRY_CHANGED);
        0
    }

    /// `add_index_entry()`: returns whether it succeeded.
    pub fn add_entry(&self, ce: CeRef, option: u32) -> bool {
        entries::add_entry(&mut &*self, &ce, option)
    }

    /// `overlay_tree_on_index()`: reads the tree specified with --with-tree option
    /// (typically, HEAD) into stage #1 and then squashes them down to stage #0.
    /// This is used for --error-unmatch to list and check the path patterns that
    /// were given from the command line.  We are not going to write this index out.
    pub fn overlay_tree(&self, tree_name: &[u8], prefix: Option<&[u8]>) {
        let r = the_repository();
        let Some(oid) = repo_get_oid(r, tree_name) else { die!("tree-ish {} not found.", b(tree_name)) };
        let Some(tree) = parse_tree_indirect(r, &oid) else { die!("bad tree-ish {}", b(tree_name)) };

        // Hoist the unmerged entries up to stage #3 to make room
        self.ensure_full_index();
        for ce in self.entries().iter().filter(|ce| ce.stage() != 0) {
            ce.set_flags(CE_STAGEMASK);
        }
        let pathspec = match prefix {
            Some(_) => parse_pathspec::<&[u8]>(PATHSPEC_ALL_MAGIC, PATHSPEC_PREFER_CWD, prefix, &[]),
            None => Pathspec::default(),
        };

        // See if we have cache entry at the stage.  If so, do it the original slow
        // way, otherwise, append and then sort at the end. As C hoisted all of them
        // before, there is none.
        let mut read_one_entry = |oid: &ObjectId, base: &mut Vec<u8>, name: &[u8], mode: u32| {
            if mode & S_IFMT == S_IFDIR {
                return ReadTree::Recurse;
            }
            let ce = self.make_empty_entry(&[base, name].concat());
            ce.set_mode(create_ce_mode(mode));
            ce.set_flags(create_ce_flags(1));
            ce.set_oid(oid);
            if self.add_entry(ce, ADD_CACHE_JUST_APPEND) { ReadTree::Continue } else { ReadTree::Stop }
        };
        if read_tree(r, tree, &pathspec, &mut read_one_entry) != 0 {
            die!("unable to read tree entries {}", b(tree_name));
        }

        // Sort the cache entry -- we need to nuke the cache tree, though.
        *self.cache_tree.borrow_mut() = None;
        qsort_by(&mut self.cache.borrow_mut(), |a, b| cmp_cache_name_compare(a, b));

        // If there is stage #0 entry for this, we do not need to show it.  We use
        // CE_UPDATE bit to mark such an entry.
        let mut last_stage0: Option<&CeRef> = None;
        for ce in self.entries().iter() {
            match ce.stage() {
                0 => last_stage0 = Some(ce),
                1 if last_stage0.is_some_and(|last| last.same_name(ce)) => ce.set_flags(CE_UPDATE),
                _ => {}
            }
        }
    }

    /// Brings entries that were added with `ADD_CACHE_JUST_APPEND` into order.
    pub fn sort_entries(&self) {
        entries::sort_entries(&mut self.cache.borrow_mut());
    }

    /// `index_state_unmerged_to_stage0()`: returns -1 on failure and otherwise
    /// whether there were unmerged entries.
    pub fn unmerged_to_stage0(&self) -> i32 {
        let mut unmerged = 0;
        let mut i = 0;
        while let Some(ce) = self.get(i) {
            i += 1;
            if ce.stage() == 0 {
                continue;
            }
            unmerged = 1;
            let new = self.make_empty_entry(ce.name());
            new.replace_flags(create_ce_flags(0) | CE_CONFLICTED);
            new.set_mode(ce.mode());
            if !self.add_entry(new, ADD_CACHE_SKIP_DFCHECK) {
                return error!("{}: cannot drop to stage #0", b(ce.name()));
            }
        }
        unmerged
    }

    /// `refresh_index()`: returns whether some entries are not up to date.
    pub fn refresh(
        &self,
        flags: u32,
        pathspec: Option<&Pathspec>,
        mut seen: Option<&mut [u8]>,
        header_msg: Option<&[u8]>,
    ) -> bool {
        let mut has_errors = false;
        let really = flags & REFRESH_REALLY != 0;
        let mut options = CE_MATCH_REFRESH;
        if really {
            options |= CE_MATCH_IGNORE_VALID;
        }
        if flags & REFRESH_IGNORE_MISSING != 0 {
            options |= CE_MATCH_IGNORE_MISSING;
        }
        let mut show = ShowFile { in_porcelain: flags & REFRESH_IN_PORCELAIN != 0, header_msg };
        let (mut sum_lstat, mut sum_scan) = (0, 0);

        // SAFETY: isatty only inspects the descriptor.
        let mut progress = (flags & REFRESH_PROGRESS != 0 && unsafe { libc::isatty(2) } != 0)
            .then(|| start_delayed_progress(the_repository(), tr!("Refresh index"), self.nr() as u64));

        crate::trace::performance_enter();
        // Use the multi-threaded preload_index() to refresh most of the cache
        // entries quickly then in the single threaded loop below, we only have to
        // do the special cases that are left.
        self.preload(pathspec, 0);
        trace2::region_enter("index", "refresh", None);

        let mut i = 0;
        while let Some(ce) = self.get(i) {
            i += 1;
            // If this entry is a sparse directory, then there isn't any stat()
            // information to update. Ignore the entry.
            if (flags & REFRESH_IGNORE_SUBMODULES != 0 && ce.is_gitlink())
                || (flags & REFRESH_IGNORE_SKIP_WORKTREE != 0 && ce.skip_worktree())
                || ce.is_sparse_dir()
            {
                continue;
            }

            let filtered = pathspec.is_some_and(|ps| ce_path_match(self, &ce, ps, seen.as_deref_mut()) == 0);

            if ce.stage() != 0 {
                while self.get(i).is_some_and(|other| other.same_name(&ce)) {
                    i += 1;
                }
                if flags & REFRESH_UNMERGED != 0 {
                    continue;
                }
                if !filtered {
                    show.show('U', "merge", ce.name());
                }
                has_errors = true;
                continue;
            }

            if filtered {
                continue;
            }

            let mut found = Refreshed::default();
            let new = self.refresh_cache_ent(ce.clone(), options, &mut found);
            sum_lstat += i64::from(found.did_lstat);
            sum_scan += i64::from(found.did_scan);
            if new.as_ref().is_ok_and(|new| new.is(&ce)) {
                continue;
            }
            if let Some(p) = &mut progress {
                p.display(i as u64 - 1);
            }
            match new {
                Ok(new) => self.replace_entry_at(i - 1, new),
                Err(err) => {
                    if really && err == libc::EINVAL {
                        // If we are doing --really-refresh that means the index is
                        // not valid anymore.
                        ce.clear_flags(CE_VALID);
                        ce.set_flags(CE_UPDATE_IN_BASE);
                        self.mark_fsmonitor_invalid(&ce);
                        self.mark_changed(CE_ENTRY_CHANGED);
                    }
                    if flags & REFRESH_QUIET != 0 {
                        continue;
                    }
                    let letter = if err == libc::ENOENT {
                        'D'
                    } else if ce.intent_to_add() {
                        'A' // must be before other checks
                    } else if found.changed & TYPE_CHANGED != 0 {
                        'T'
                    } else {
                        'M'
                    };
                    show.show(letter, "update", ce.name());
                    has_errors = true;
                }
            }
        }
        trace2::data_intmax("index", None, "refresh/sum_lstat", sum_lstat);
        trace2::data_intmax("index", None, "refresh/sum_scan", sum_scan);
        trace2::region_leave("index", "refresh", None);
        if let Some(mut p) = progress {
            p.display(self.nr() as u64);
            p.stop();
        }
        trace_performance_leave!("refresh index");
        has_errors
    }

    /// `prefetch_cache_entries()`: bulk prefetch all missing cache entries that
    /// are not GITLINKs and that match the given predicate. This function should
    /// only be called if `repo_has_promisor_remote()` returns true.
    pub fn prefetch_entries(&self, must_prefetch: &mut dyn FnMut(&CacheEntry) -> bool) {
        let r = the_repository();
        let mut to_fetch = Vec::new();
        let mut i = 0;
        while let Some(ce) = self.get(i) {
            i += 1;
            if !ce.is_gitlink()
                && must_prefetch(&ce)
                && r.objects().read_object_info(&ce.oid(), None, OBJECT_INFO_FOR_PREFETCH).is_err()
            {
                to_fetch.push(ce.oid());
            }
        }
        promisor_remote_get_direct(r, &to_fetch);
    }
}

struct UpdateCallbackData {
    index: Rc<IndexState>,
    pathspec: Option<Pathspec>,
    include_sparse: bool,
    flags: u32,
    add_errors: Cell<bool>,
    ignored_too: bool,
}

impl UpdateCallbackData {
    fn fix_unmerged_status(&self, p: &DiffFilepair) -> u8 {
        if p.status.get() != DIFF_STATUS_UNMERGED {
            p.status.get()
        } else if self.flags & ADD_CACHE_IGNORE_REMOVAL == 0 && p.two.mode.get() == 0 {
            // This is not an explicit add request, and the
            // path is missing from the working tree (deleted)
            DIFF_STATUS_DELETED
        } else {
            // Either an explicit add request, or path exists
            // in the working tree.  An attempt to explicitly
            // add a path that does not exist in the working tree
            // will be caught as an error by the caller immediately.
            DIFF_STATUS_MODIFIED
        }
    }

    fn skip_submodule(&self, path: &[u8]) -> bool {
        // Only consider if path is a directory
        if !lstat(path).is_some_and(|st| s_isdir(st.st_mode.into())) {
            return false;
        }

        // Check if it's a submodule with ignore=all
        let sub = submodule_from_path(self.index.repo, None, path);
        if !sub.is_some_and(|sub| sub.ignore.as_deref() == Some(b"all")) {
            return false;
        }

        let items = self.pathspec.as_ref().map_or(&[][..], |pathspec| &pathspec.items);
        trace_printf!("ignore=all: {}\n", b(path));
        trace_printf!("pathspec {}\n", if items.is_empty() { "no pathspec" } else { "has pathspec" });

        // Check if submodule path is explicitly mentioned in pathspec
        let pathspec_matches = items.iter().any(|item| {
            let mut norm_pathspec = item.match_.clone();
            strip_dir_trailing_slashes(&mut norm_pathspec);
            path == norm_pathspec
        });
        if !pathspec_matches {
            // No explicit pathspec match -> skip silently
            trace_printf!("Pathspec to submodule does not match explicitly: {}\n", b(path));
            return true;
        }

        // If explicitly matched and forced, allow adding
        if self.ignored_too {
            trace_printf!("Add submodule due to --force: {}\n", b(path));
            return false;
        }
        advise_if_enabled!(
            Advice::AddIgnoredFile,
            "Skipping submodule due to ignore=all: {}\nUse --force if you really want to add the submodule.",
            b(path)
        );
        true
    }

    fn update_callback(&self, p: &DiffFilepair) {
        let path = &p.one.path.borrow().clone()[..];
        if !self.include_sparse && !path_in_sparse_checkout(path, &self.index) {
            return;
        }
        match self.fix_unmerged_status(p) {
            DIFF_STATUS_MODIFIED | DIFF_STATUS_TYPE_CHANGED => {
                if self.skip_submodule(path) {
                    return;
                }
                if !self.index.add_file_to_index(path, self.flags) {
                    if self.flags & ADD_CACHE_IGNORE_ERRORS == 0 {
                        die!("updating files failed");
                    }
                    self.add_errors.set(true);
                }
            }
            DIFF_STATUS_DELETED => {
                if self.flags & ADD_CACHE_IGNORE_REMOVAL == 0 {
                    self.index.remove_file_with_flags(path, self.flags);
                }
            }
            _ => die!("unexpected diff status {}", char::from(p.status.get())),
        }
    }
}

/// Adds the changes of tracked files in the work tree to the index; returns
/// whether there were errors.
pub fn add_files_to_cache(
    repo: &'static Repository,
    prefix: Option<&[u8]>,
    pathspec: Option<&Pathspec>,
    ps_matched: Option<&mut Vec<u8>>,
    include_sparse: bool,
    flags: u32,
    ignored_too: bool,
) -> bool {
    let data = Rc::new(UpdateCallbackData {
        index: repo.index(),
        pathspec: pathspec.cloned(),
        include_sparse,
        flags,
        add_errors: Cell::new(false),
        ignored_too,
    });

    let mut rev = RevInfo::new(repo, prefix);
    setup_revisions(Vec::new(), &mut rev, None);
    if let Some(pathspec) = pathspec {
        rev.prune_data = pathspec.clone();
        rev.ps_matched = ps_matched.as_deref().cloned();
    }
    rev.diffopt.output_format = DIFF_FORMAT_CALLBACK;
    let callback_data = data.clone();
    rev.diffopt.format_callback =
        Some(Rc::new(move |queue, _| queue.iter().for_each(|p| callback_data.update_callback(p))));
    rev.diffopt.flags.override_submodule_config = true;
    rev.diffopt.detect_rename = 0; // staging worktree changes does not need renames
    rev.max_count = 0; // do not compare unmerged paths with stage #2

    // Use an ODB transaction to optimize adding multiple objects.
    // This function is invoked from commands other than 'add', which
    // may not have their own transaction active.
    let odb = repo.objects();
    let transaction = odb.pending_transaction().is_none().then(|| odb.transaction_begin_or_die(0));
    run_diff_files(&mut rev, DIFF_RACY_IS_MODIFIED);
    if transaction.is_some() {
        odb_transaction_commit_and_finalize_or_die(transaction);
    }

    if let (Some(to), Some(from)) = (ps_matched, rev.ps_matched.take()) {
        *to = from;
    }
    data.add_errors.get()
}

impl Repository {
    /// `repo_index_has_changes()`: whether the index differs from the tree, or
    /// from HEAD without one, or has any entry if there is no HEAD. The names of
    /// the changed files are added to `sb`, separated by spaces.
    pub fn index_has_changes(&'static self, tree: Option<TreeRef>, sb: Option<&mut Vec<u8>>) -> bool {
        let Some(cmp) = tree.map(|tree| tree.object.oid).or_else(|| repo_get_oid_tree(self, b"HEAD")) else {
            // TODO: audit for interaction with sparse-index.
            let istate = self.index();
            istate.ensure_full_index();
            if let Some(sb) = sb {
                sb.extend(istate.entries().iter().map(|ce| ce.name()).collect::<Vec<_>>().join(&b' '));
            }
            return istate.nr() != 0;
        };
        let mut opt = DiffOptions::new(self);
        opt.flags.exit_with_status = true;
        opt.flags.quick = sb.is_none();
        diff_setup_done(&mut opt);
        do_diff_cache(&cmp, &mut opt);
        diffcore_std(&mut opt);
        if let Some(sb) = sb {
            let paths: Vec<_> = opt.queue.iter().map(|p| p.two.path.borrow().clone()).collect();
            sb.extend(paths.join(&b' '));
        }
        diff_flush(&mut opt);
        opt.flags.has_changes
    }

    /// `repo->index`; created when first asked for.
    pub fn index(&'static self) -> Rc<IndexState> {
        self.index.borrow_mut().get_or_insert_with(|| Rc::new(IndexState::new(self))).clone()
    }

    /// Makes another index the one of the repository, and returns the old one.
    pub fn set_index(&self, index: Rc<IndexState>) -> Option<Rc<IndexState>> {
        self.index.replace(Some(index))
    }

    /// `repo_read_index()`: returns the number of entries.
    pub fn read_index(&'static self) -> usize {
        let index = self.index();
        // Complete the double-reference
        if !std::ptr::eq(index.repo, self) {
            BUG!("repo's index should point back at itself");
        }
        let res = index.read_from(self.index_file(), self.git_dir());
        if self.settings().command_requires_full_index {
            index.ensure_full_index();
        }
        // If sparse checkouts are in use, check whether paths with the
        // SKIP_WORKTREE attribute are missing from the worktree; if not, clear
        // that attribute for that path.
        index.clear_skip_worktree_from_present_files();
        res
    }

    /// `repo_read_index_unmerged()`: reads the index file that is potentially
    /// unmerged, dropping any unmerged entries to stage #0 (potentially resulting
    /// in a path appearing as both a file and a directory in the index; the
    /// caller is responsible to clear out the extra entries before writing the
    /// index to a tree).  Returns true if the index is unmerged.  Callers who want
    /// to refuse to work from an unmerged state can call this and check its return
    /// value, instead of calling `read_index()`.
    pub fn read_index_unmerged(&'static self) -> i32 {
        self.read_index();
        self.index().unmerged_to_stage0()
    }

    /// `repo_refresh_and_write_index()`: refreshes the index and writes it to
    /// disk.
    ///
    /// The lockfile is always either committed or rolled back. If `gentle`,
    /// errors locking the index are ignored.
    ///
    /// Returns 1 if refreshing the index returns an error, -1 if writing the
    /// index to disk fails, 0 on success.
    ///
    /// Note that if refreshing the index returns an error, we still write out
    /// the index (unless locking fails).
    pub fn refresh_and_write_index(
        &'static self,
        refresh_flags: u32,
        write_flags: u32,
        gentle: bool,
        pathspec: Option<&Pathspec>,
        seen: Option<&mut [u8]>,
        header_msg: Option<&[u8]>,
    ) -> i32 {
        let mut lock = LockFile::new();
        let fd = self.hold_locked_index(&mut lock, if gentle { 0 } else { LOCK_REPORT_ON_ERROR });
        if !gentle && fd < 0 {
            return -1;
        }
        let index = self.index();
        let mut ret = i32::from(index.refresh(refresh_flags, pathspec, seen, header_msg));
        if fd >= 0 && !index.write_locked(&mut lock, COMMIT_LOCK | write_flags) {
            ret = -1;
        }
        ret
    }
}

/// What `entries.rs` expects of the index (O03, O04): the functions change its list as they say, and nothing else does.
#[cfg(kani)]
pub mod proofs {
    use super::entries::Entries;
    use super::*;
    use crate::fsmonitor_settings::FsmonitorMode;
    use crate::hash::HashAlgo;
    use crate::proofs::reporting;

    pub(crate) fn empty_stat() -> Stat {
        // SAFETY: as in fake_lstat, the structure consists of integers.
        unsafe { std::mem::zeroed() }
    }

    fn index_of(names: &[&[u8]]) -> IndexState {
        let repo = Repository::alloc();
        repo.set_hash_algo(HashAlgo::Sha1);
        let index = IndexState::new(repo);
        let mut cache = Vec::with_capacity(4);
        for name in names {
            cache.push(index.make_empty_entry(name));
        }
        *index.cache.borrow_mut() = cache;
        index
    }

    /// Stands for the random seed of the hash tables, which Kani cannot compile.
    #[allow(dead_code, reason = "only named by attributes")]
    fn no_random_state() -> std::hash::RandomState {
        // SAFETY: it has two numbers, and any will do.
        unsafe { std::mem::transmute([0u64; 2]) }
    }

    /// The entries are those of `expected`, in this order.
    fn has(index: &IndexState, expected: &[&CeRef]) -> bool {
        index.nr() == expected.len() && (0..expected.len()).all(|i| index.get(i).is_some_and(|ce| ce.is(expected[i])))
    }

    /// It would read the configuration.
    #[allow(dead_code, reason = "only named by attributes")]
    fn no_fsmonitor(_: &'static Repository) -> FsmonitorMode {
        FsmonitorMode::Disabled
    }

    #[allow(dead_code, reason = "only named by attributes")]
    fn any_check(_: &[u8]) -> bool {
        kani::any()
    }

    reporting! {
        #[kani::unwind(6)]
        #[kani::stub(std::hash::RandomState::new, no_random_state)]
        fn o03_an_entry_is_put_in_its_place() {
            let index = index_of(&[b"b"]);
            let b = index.ce(0);
            let [a, c, d] = [b"a", b"c", b"d"].map(|name| index.make_empty_entry(name));
            Entries::insert_entry_at(&mut &index, 0, &a);
            assert!(has(&index, &[&a, &b]), "in its place, and nothing else has changed");
            Entries::insert_entry_at(&mut &index, 2, &d);
            assert!(has(&index, &[&a, &b, &d]), "at the end, and nothing else has changed");
            Entries::insert_entry_at(&mut &index, 2, &c);
            assert!(has(&index, &[&a, &b, &c, &d]), "in the middle, and nothing else has changed");
            std::mem::forget((index, a, b, c, d));
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(6)]
        #[kani::stub(std::hash::RandomState::new, no_random_state)]
        #[kani::stub(Repository::fsmonitor_mode, no_fsmonitor)]
        fn o03_an_entry_is_replaced() {
            let index = index_of(&[b"a", b"b"]);
            let (a, b) = (index.ce(0), index.ce(1));
            let [new_a, new_b] = [b"a", b"b"].map(|name| index.make_empty_entry(name));
            Entries::replace_entry_at(&mut &index, 1, &new_b);
            assert!(has(&index, &[&a, &new_b]), "in the place of the old one, and nothing else has changed");
            Entries::replace_entry_at(&mut &index, 0, &new_a);
            assert!(has(&index, &[&new_a, &new_b]), "the first one, and nothing else has changed");
            std::mem::forget((index, a, b, new_a, new_b));
            kani::cover!(true, "the end is reached");
        }
    }

    #[allow(dead_code, reason = "only named by attributes")]
    mod rename_env {
        use super::*;

        pub fn stat(_: &[u8]) -> Option<Stat> {
            Some(empty_stat())
        }
        pub fn changed(_: &IndexState, _: &CacheEntry, _: &Stat, _: u32) -> u32 {
            1
        }
        pub fn same(_: &IndexState, _: &CacheEntry, _: &Stat, _: u32) -> u32 {
            0
        }
        pub fn disabled(_: &IndexState) {}

        // Keep the size passed to the allocator constant even when the name comes from a CeRef.
        pub fn three(index: &IndexState, name: &[u8]) -> CeRef {
            assert!(name.len() == 3, "three-byte allocation");
            index.pool.alloc(index.repo.hash_algo().null_oid(), b"", &name[..3])
        }
    }

    reporting! {
        #[kani::unwind(6)]
        #[kani::stub(std::hash::RandomState::new, no_random_state)]
        #[kani::stub(Repository::fsmonitor_mode, no_fsmonitor)]
        #[kani::stub(IndexState::refresh_fsmonitor, rename_env::disabled)]
        #[kani::stub(IndexState::make_empty_entry, rename_env::three)]
        #[kani::stub(has_symlink_leading_path, any_check)]
        #[kani::stub(lstat, rename_env::stat)]
        #[kani::stub(IndexState::ie_match_stat, rename_env::changed)]
        #[kani::stub(IndexState::ie_modified, rename_env::same)]
        #[kani::stub(crate::usage::report_msg, crate::proofs::reports::report_msg)]
        fn o04_dense_rename() {
            // The refresh adapter sees the remaining list, before the addition proved in entries.rs.
            let index = index_of(&[b"bbb"]);
            let b = index.ce(0);
            let a = index.make_empty_entry(b"aaa");
            a.set_mode(0o100755);
            let pending = Entries::renamed(&&index, &a, b"d/e");
            assert!(pending.name() == b"d/e" && pending.stage() == 0 && !pending.has(CE_REMOVE));
            let new = Entries::refreshed(&mut &index, pending.clone());
            assert!(new.name() == b"d/e", "rename key");
            assert!(new.stage() == 0 && !new.has(CE_REMOVE) && new.mode() == 0o100755 && !new.is_sparse_dir());
            assert!(has(&index, &[&b]) && b.name() == b"bbb", "survivor unchanged");
            kani::cover!(new.is(&pending), "refresh failed");
            kani::cover!(!new.is(&pending), "replacement");
            std::mem::forget((index, a, b, pending, new));
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(6)]
        #[kani::stub(std::hash::RandomState::new, no_random_state)]
        fn o04_an_entry_is_removed() {
            let index = index_of(&[b"a", b"b", b"c"]);
            let [a, b, c] = [0, 1, 2].map(|i| index.ce(i));
            assert!(Entries::remove_entry_at(&mut &index, 0), "there are more");
            assert!(has(&index, &[&b, &c]), "only this one is gone");
            std::mem::forget((index, a, b, c));
            kani::cover!(true, "the end is reached");
        }

        #[kani::unwind(6)]
        #[kani::stub(std::hash::RandomState::new, no_random_state)]
        fn o04_an_unmerged_entry_is_removed() {
            let index = index_of(&[b"a", b"b", b"c"]);
            let [a, b, c] = [0, 1, 2].map(|i| index.ce(i));
            b.set_flags(create_ce_flags(2));
            assert!(Entries::remove_entry_at(&mut &index, 1), "there are more");
            assert!(has(&index, &[&a, &c]), "only this one is gone");
            std::mem::forget((index, a, b, c));
            kani::cover!(true, "the end is reached");
        }
    }

    reporting! {
        /// The functions for the cache tree and the untracked files leave the entries alone.
        #[kani::unwind(6)]
        #[kani::stub(std::hash::RandomState::new, no_random_state)]
        fn o03_entries_are_left_alone() {
            let index = index_of(&[b"a", b"d/b"]);
            let (first, last) = (index.ce(0), index.ce(1));
            let mut tree = CacheTree::new(HashAlgo::Sha1);
            tree.entry_count = 2;
            std::mem::forget(index.cache_tree.replace(Some(Box::new(tree))));
            Entries::invalidate_cache_tree(&mut &index, &last);
            Entries::invalidate_untracked(&mut &index, &last);
            Entries::untracked_add(&mut &index, &last);
            assert!(has(&index, &[&first, &last]), "nothing has changed");
            assert!(index.cache_tree.borrow().as_ref().is_some_and(|tree| tree.entry_count == -1), "the cache tree is invalid");
            std::mem::forget((index, first, last));
            kani::cover!(true, "the end is reached");
        }
    }

    /// No component of a valid path is empty, whatever the other checks say.
    #[kani::proof]
    #[kani::unwind(8)]
    #[kani::stub(crate::path::is_ntfs_dotgit, any_check)]
    #[kani::stub(crate::utf8::is_hfs_dotgit, any_check)]
    fn o03_valid_path_has_no_empty_component() {
        let path: [u8; 5] = kani::any();
        let valid = verify_components(&path, S_IFREG, kani::any(), kani::any()) != VerifyPath::Invalid;
        let i: usize = kani::any_where(|&i| 0 < i && i < path.len());
        assert!(!valid || path[i] != b'/' || path[i - 1] != b'/', "no empty component");
        kani::cover!(valid && path[2] == b'/', "a valid path");
        kani::cover!(true, "the end is reached");
    }
}
