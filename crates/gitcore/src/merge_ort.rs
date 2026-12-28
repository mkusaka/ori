//! "Ostensibly Recursive's Twin" merge strategy, or "ort" for short.  Meant as
//! a drop-in replacement for the "recursive" merge strategy, allowing one to
//! replace `git merge [-s recursive]` with `git merge -s ort`.
//!
//! Note: git's parser allows the space between '-s' and its argument to be
//! missing.  (Should I have backronymed "ham", "alsa", "kip", "nap, "alvo",
//! "cale", "peedy", or "ins" instead of "ort"?)
//!
//! Ported from merge-ort.c. There, pointers to the entries for paths are kept in
//! several maps and lists; here, the entries live in a vector and those pointers
//! are positions in it. Upstream interns paths so that comparing pointers
//! compares strings; here, strings are compared.
//!
//! We have many arrays of size 3.  Whenever we have such an array, the
//! indices refer to one of the sides of the three-way merge: [`MERGE_BASE`],
//! [`MERGE_SIDE1`] or [`MERGE_SIDE2`]. The same goes for the bits of masks.

use crate::advice::Advice;
use crate::alloc::{CommitRef, TreeRef};
use crate::attr::{GITATTRIBUTES_FILE, GitAttrDirection, git_attr_set_direction};
use crate::cache_entry::CE_REMOVE;
use crate::commit::{list_from, lookup_commit_reference, merge_remote_util, set_merge_remote_desc};
use crate::commit_reach::{repo_get_merge_bases, repo_in_merge_bases};
use crate::config::repo_config;
use crate::convert::{get_stream_filter, renormalize_buffer};
use crate::cstdlib::StrCase;
use crate::diff::{
    DIFF_DETECT_COPY, DIFF_DETECT_RENAME, DIFF_FORMAT_NO_OUTPUT, DIFF_STATUS_ADDED, DIFF_STATUS_DELETED,
    DIFF_STATUS_RENAMED, DiffOptions, diff_flush, diff_setup_done, diff_warn_rename_limit, git_config_rename,
    parse_algorithm_value, parse_rename_score,
};
use crate::diffcore::{DiffFilepair, DiffFilespec, DiffQueue, MAX_SCORE, diff_queue};
use crate::diffcore_rename::{
    CachedPairs, DirRenameCount, DirRenameRelevance, DirsRemoved, FileRenameRelevance, RelevantSources, RenameHints,
    diffcore_rename_extended,
};
use crate::dir::path_in_sparse_checkout;
use crate::entry::{Checkout, checkout_entry};
use crate::environment::DEFAULT_ABBREV;
use crate::hash::ObjectId;
use crate::match_trees::{shift_tree, shift_tree_by};
use crate::merge::write_merge_labels;
use crate::merge_ll::{LlMergeFile, LlMergeOptions, LlMergeResult, ll_merge};
use crate::object::{ObjectType, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, s_isgitlink};
use crate::object_name::repo_find_unique_abbrev;
use crate::odb::OBJECT_INFO_FOR_PREFETCH;
use crate::parse::git_parse_maybe_bool;
use crate::pretty::{PrettyPrintContext, repo_format_commit_message};
use crate::promisor_remote::{promisor_remote_get_direct, repo_has_promisor_remote};
use crate::read_cache::{ADD_CACHE_JUST_APPEND, ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE, IndexState};
use crate::refs::{ActionOnErr, REF_NO_DEREF, get_main_ref_store};
use crate::repository::Repository;
use crate::revision::{RevInfo, reset_revision_walk, setup_revisions};
use crate::string_list::StringList;
use crate::strmap::{StrMap, StrSet};
use crate::trace2;
use crate::tree::{append_tree_entry, base_name_compare, lookup_tree, parse_tree_indirect};
use crate::tree_walk::{TraverseInfo, TreeDesc, fill_tree_descriptor, make_traverse_path, traverse_trees};
use crate::unpack_trees::{
    UnpackTreesOptions, clear_unpack_trees_porcelain, setup_unpack_trees_porcelain, twoway_merge, unpack_trees,
};
use crate::usage::b;
use crate::wrapper::getenv;
use crate::xdiff::{
    XDF_DIFF_ALGORITHM_MASK, XDF_HISTOGRAM_DIFF, XDF_IGNORE_CR_AT_EOL, XDF_IGNORE_WHITESPACE,
    XDF_IGNORE_WHITESPACE_AT_EOL, XDF_IGNORE_WHITESPACE_CHANGE, XDF_PATIENCE_DIFF, XDL_MERGE_FAVOR_OURS,
    XDL_MERGE_FAVOR_THEIRS,
};
use crate::xdiff_interface::{git_xmerge_config, read_mmblob};
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

const MERGE_BASE: usize = 0;
const MERGE_SIDE1: usize = 1;
const MERGE_SIDE2: usize = 2;

/// `struct merge_result`
#[derive(Default)]
pub struct MergeResult {
    /// Whether the merge is clean; possible values:
    ///    1: clean
    ///    0: not clean (merge conflicts)
    ///   <0: operation aborted prematurely.  (object database
    ///       unreadable, disk full, etc.)  Worktree may be left in an
    ///       inconsistent state if operation failed near the end.
    pub clean: i32,

    /// Result of merge.  If !clean, represents what would go in worktree
    /// (thus possibly including files containing conflict markers).
    pub tree: Option<TreeRef>,

    /// Special messages and conflict notices for various paths
    ///
    /// This is a map of pathnames to a string_list. It contains various
    /// warning/conflict/notice messages (possibly multiple per path)
    /// that callers may want to use.
    pub path_messages: Option<Rc<StrMap<StringList>>>,

    /// Additional metadata used by [`merge_switch_to_result`] or future calls
    /// to `merge_incore_*`.  Includes data needed to update the index (if
    /// !clean) and to print "CONFLICT" messages.
    internal: Option<Box<Internal>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MergeDirectoryRenames {
    None,
    Conflict,
    True,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MergeVariant {
    Normal,
    Ours,
    Theirs,
}

/// `struct merge_options`, without the fields for the output that only the
/// former "recursive" strategy used.
#[derive(Clone)]
pub struct MergeOptions {
    pub repo: &'static Repository,

    /// ref names used in console messages and conflict markers
    pub ancestor: Option<Vec<u8>>,
    pub branch1: Vec<u8>,
    pub branch2: Vec<u8>,

    // rename related options
    pub detect_renames: i32,
    pub detect_directory_renames: MergeDirectoryRenames,
    pub rename_limit: i32,
    pub rename_score: i32,
    pub show_rename_progress: bool,

    /// xdiff-related options (patience, ignore whitespace, ours/theirs)
    pub xdl_opts: u64,
    pub conflict_style: i32,
    pub recursive_variant: MergeVariant,

    /// console output related options
    pub verbosity: i32,

    // miscellaneous control options
    pub subtree_shift: Option<Vec<u8>>,
    pub renormalize: bool,
    /// exit early, write fewer objects
    pub mergeability_only: bool,
    pub record_conflict_msgs_as_headers: bool,
    pub msg_header_prefix: Option<Vec<u8>>,
}

/// `struct stage_info`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StageInfo {
    pub oid: ObjectId,
    pub mode: u32,
    pub stage: u32,
}

/// `struct deferred_traversal_data`
struct DeferredTraversal {
    /// directories to be explored only when needed
    ///
    /// possible_trivial_merges is a map of directory names to
    /// dir_rename_mask.  When we detect that a directory is unchanged on
    /// one side, we can sometimes resolve the directory without recursing
    /// into it.  Renames are the only things that can prevent such an
    /// optimization.  However, for rename sources:
    ///   - If no parent directory needed directory rename detection, then
    ///     no path under such a directory can be a relevant_source.
    ///
    /// and for rename destinations:
    ///   - If no cached rename has a target path under the directory AND
    ///   - If there are no unpaired relevant_sources elsewhere in the
    ///     repository
    ///
    /// then we don't need any path under this directory for a rename
    /// destination.  The only way to know the last item above is to defer
    /// handling such directories until the end of collect_merge_info(),
    /// in handle_deferred_entries().
    ///
    /// For each we store dir_rename_mask, since that's the only bit of
    /// information we need, other than the path, to resume the recursive
    /// traversal.
    possible_trivial_merges: StrMap<u32>,

    /// if trivial directory merges are okay
    ///
    /// See possible_trivial_merges above.  The "no unpaired
    /// relevant_sources elsewhere in the repository" is a single boolean
    /// per merge side, which we store here.  Note that while false means no,
    /// true only means "maybe" rather than "yes"; we optimistically set it
    /// initially and only clear when we determine it is unsafe to
    /// do trivial directory merges.
    trivial_merges_okay: bool,

    /// all directory names that are an ancestor of any rename destination
    target_dirs: HashSet<Vec<u8>>,
}

impl Default for DeferredTraversal {
    fn default() -> DeferredTraversal {
        DeferredTraversal {
            possible_trivial_merges: StrMap::new(),
            trivial_merges_okay: true,
            target_dirs: HashSet::new(),
        }
    }
}

/// `struct rename_info`
///
/// All variables that are arrays of size 3 correspond to data tracked
/// for the sides.  Index 0 is almost always unused
/// because we often only need to track information for MERGE_SIDE1 and
/// MERGE_SIDE2 (MERGE_BASE can't have rename information since renames
/// are determined relative to what changed since the MERGE_BASE).
#[derive(Default)]
struct RenameInfo {
    /// pairing of filenames from diffcore_rename()
    pairs: [DiffQueue; 3],

    /// directories removed on a given side of history, and their relevance
    dirs_removed: [DirsRemoved; 3],

    /// tracking where parts of a directory were renamed to
    ///
    /// When files in a directory are renamed, they may not all go to the
    /// same location.  Each map here tracks:
    ///      old_dir => {new_dir => int}
    dir_rename_count: [DirRenameCount; 3],

    /// computed directory renames
    ///
    /// This is a map of old_dir => new_dir and is derived in part from
    /// dir_rename_count.
    dir_renames: [StrMap<Vec<u8>>; 3],

    /// deleted paths wanted in rename detection, and why
    ///
    /// relevant_sources is a set of deleted paths on each side of
    /// history for which we need rename detection.  If a path is deleted
    /// on one side of history, we need to detect if it is part of a
    /// rename if either
    ///    * the file is modified/deleted on the other side of history
    ///    * we need to detect renames for an ancestor directory
    ///
    /// If neither of those are true, we can skip rename detection for
    /// that path.  The reason can inform the algorithm in
    /// diffcore_rename_extended().
    relevant_sources: [RelevantSources; 3],

    deferred: [DeferredTraversal; 3],

    /// 0: optimization removing unmodified potential rename source okay
    /// 2 or 4: optimization okay, but must check for files added to dir
    /// 7: optimization forbidden; need rename source in case of dir rename
    dir_rename_mask: u32,

    /// trees passed to the merge algorithm for the merge
    ///
    /// If a sequence of merges are being done (such as when cherry-picking
    /// or rebasing), the next merge can look at this and re-use information from
    /// previous merges under certain circumstances.
    ///
    /// See also all the cached_* variables.
    merge_trees: Option<[TreeRef; 3]>,

    /// which side's cached info can be reused
    ///
    /// See the description for merge_trees.  For repeated merges, at most
    /// only one side's cached information can be used.
    cached_pairs_valid_side: ValidSide,

    /// Caching of renames and deletions.
    ///
    /// These are mappings recording renames and deletions of individual
    /// files (not directories).  They are thus a map from an old
    /// filename to either `None` (for deletions) or a new filename (for
    /// renames).
    cached_pairs: [CachedPairs; 3],

    /// just the destinations from cached_pairs
    cached_target_names: [HashSet<Vec<u8>>; 3],

    /// Caching of rename_sources that aren't relevant.
    ///
    /// If we try to detect a rename for a source path and succeed, it's
    /// part of a rename.  If we try to detect a rename for a source path
    /// and fail, then it's a delete.  If we do not try to detect a rename
    /// for a path, then we don't know if it's a rename or a delete.  If
    /// merge-ort doesn't think the path is relevant, then we just won't
    /// cache anything for that path.  But there's a slight problem in
    /// that merge-ort can think a path is RELEVANT_LOCATION, but due to
    /// commit 9bd342137e ("diffcore-rename: determine which
    /// relevant_sources are no longer relevant", 2021-03-13),
    /// diffcore-rename can downgrade the path to RELEVANT_NO_MORE.  To
    /// avoid excessive calls to diffcore_rename_extended() we still need
    /// to cache such paths, though we cannot record them as either
    /// renames or deletes.  So we cache them here as a "turned out to be
    /// irrelevant *for this commit*" as they are often also irrelevant
    /// for subsequent commits, though we will have to do some extra
    /// checking to see whether such paths become relevant for rename
    /// detection when cherry-picking/rebasing subsequent commits.
    cached_irrelevant: [StrSet; 3],

    /// optimization flag for "restarting" the merge
    ///
    /// Sometimes it pays to detect renames, cache them, and then
    /// restart the merge operation from the beginning.  The reason for
    /// this is that when we know where all the renames are, we know
    /// whether a certain directory has any paths under it affected --
    /// and if a directory is not affected then it permits us to do
    /// trivial tree merging in more cases.  Doing trivial tree merging
    /// prevents the need to run process_entry() on every path
    /// underneath trees that can be trivially merged, and
    /// process_entry() is more expensive than collect_merge_info() --
    /// plus, the second collect_merge_info() will be much faster since
    /// it doesn't have to recurse into the relevant trees.
    redo_after_renames: Redo,

    /// value needed for inexact rename detection to run
    ///
    /// If the current rename limit wasn't high enough for inexact
    /// rename detection to run, this records the limit needed.  Otherwise,
    /// this value remains 0.
    needed_limit: i32,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum ValidSide {
    /// no cached data can be reused
    #[default]
    Neither,
    /// cached data from this side can be reused
    One(usize),
    /// See redo_after_renames; both sides can be reused.
    Both,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Redo {
    /// don't bother, not worth it (or conditions not yet checked)
    #[default]
    No,
    /// conditions for optimization met, optimization worthwhile
    Worthwhile,
    /// we already did it (don't restart merge yet again)
    Done,
}

/// `struct merge_options_internal`
#[derive(Default)]
struct Internal {
    /// primary data structure in all of merge ort.
    ///
    /// The keys of paths:
    ///   * are full relative paths from the toplevel of the repository
    ///     (e.g. "drivers/firmware/raspberrypi.c").
    ///   * store all relevant paths in the repo, both directories and
    ///     files (e.g. drivers, drivers/firmware would also be included)
    ///
    /// The values are positions in `infos`.
    paths: StrMap<usize>,

    infos: Vec<MergedInfo>,

    /// a subset of keys->values from "paths"
    ///
    /// conflicted is basically an optimization between process_entries()
    /// and record_conflicted_index_entries(); the latter could loop over
    /// ALL the entries in paths AGAIN and look for the ones that are
    /// still conflicted, but since process_entries() has to loop over
    /// all of them, it saves the ones it couldn't resolve in this map
    /// so that record_conflicted_index_entries() can iterate just the
    /// relevant entries.
    conflicted: StrMap<usize>,

    /// conflict messages stored by _primary_ path
    ///
    /// Note that for each path,
    /// it only stores the logical conflicts for which that path is the
    /// primary path; the path might be part of additional conflicts.
    conflicts: Rc<StrMap<StringList>>,
    /// What each of the messages in `conflicts` is about.
    logical_conflicts: HashMap<Vec<u8>, Vec<LogicalConflictInfo>>,

    /// various data relating to rename detection
    renames: RenameInfo,

    /// hacky minimal index used for renormalization
    ///
    /// renormalization code _requires_ an index, though it only needs to
    /// find a .gitattributes file within the index.  So, when
    /// renormalization is important, we create a special index with just
    /// that one file.
    attr_index: Option<Rc<IndexState>>,

    /// recursion level counter for merging merge bases
    call_depth: usize,

    /// field that holds submodule conflict information
    conflicted_submodules: Vec<ConflictedSubmodule>,

    /// Copies of the labels used for conflict markers
    labels: [Vec<u8>; 3],
}

/// `struct conflicted_submodule_item`
struct ConflictedSubmodule {
    path: Vec<u8>,
    abbrev: Option<String>,
    flag: ConflictType,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct VersionInfo {
    oid: ObjectId,
    mode: u32,
}

impl VersionInfo {
    fn none(r: &Repository) -> VersionInfo {
        VersionInfo { oid: r.hash_algo().null_oid(), mode: 0 }
    }

    /// `S_IFMT & mode`
    fn kind(&self) -> u32 {
        self.mode & S_IFMT
    }
}

#[derive(Clone)]
struct MergedInfo {
    /// if is_null, ignore result.  otherwise result has oid & mode
    result: VersionInfo,
    is_null: bool,

    /// whether the path in question is cleanly merged.
    clean: bool,

    /// offset of basename of path (0 if no '/' in pathname).
    basename_offset: usize,

    /// containing directory name.
    directory_name: Rc<[u8]>,

    /// Exists unless the path was clean from the start. After `clean` was set,
    /// the algorithm does not look at it anymore.
    ci: Option<Box<ConflictInfo>>,
}

#[derive(Clone)]
struct ConflictInfo {
    /// oids & modes from each of the three trees for this path
    stages: [VersionInfo; 3],

    /// pathnames for each stage; may differ due to rename detection
    pathnames: [Rc<[u8]>; 3],

    /// Whether this path is/was involved in a directory/file conflict
    df_conflict: bool,

    /// Whether this path is/was involved in a non-content conflict other
    /// than a directory/file conflict (e.g. rename/rename, rename/delete,
    /// file location based on possible directory rename).
    path_conflict: bool,

    /// For filemask and dirmask, the ith bit corresponds to whether the
    /// ith entry is a file (filemask) or a directory (dirmask).  Thus,
    /// filemask & dirmask is always zero, and filemask | dirmask is at
    /// most 7 but can be less when a path does not appear as either a
    /// file or a directory on at least one side of history.
    ///
    /// These values come from a traverse_trees() call.
    filemask: u32,
    dirmask: u32,

    /// Optimization to track which stages match, to avoid the need to
    /// recompute it in multiple steps. Either 0 or at least 2 bits are
    /// set; if at least 2 bits are set, their corresponding stages match.
    match_mask: u32,
}

impl MergedInfo {
    fn ci(&self) -> &ConflictInfo {
        self.ci.as_deref().unwrap_or_else(|| BUG!("no conflict info for a clean path"))
    }

    fn ci_mut(&mut self) -> &mut ConflictInfo {
        self.ci.as_deref_mut().unwrap_or_else(|| BUG!("no conflict info for a clean path"))
    }

    /// `VERIFY_CI()`
    fn verify_ci(&self) {
        assert!(!self.clean && self.ci.is_some());
    }
}

macro_rules! conflict_types {
    ($($name:ident => $text:literal,)*) => {
        /// `enum conflict_and_info_types`
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum ConflictType { $($name,)* }

        impl ConflictType {
            /// Short description of conflict type, relied upon by external tools.
            ///
            /// We can add more entries, but DO NOT change any of these strings.
            fn description(self) -> &'static str {
                match self { $(ConflictType::$name => $text,)* }
            }
        }
    };
}

conflict_types! {
    // "Simple" conflicts and informational messages
    InfoAutoMerging => "Auto-merging",
    // text file that failed to merge
    ConflictContents => "CONFLICT (contents)",
    ConflictBinary => "CONFLICT (binary)",
    ConflictFileDirectory => "CONFLICT (file/directory)",
    ConflictDistinctModes => "CONFLICT (distinct modes)",
    ConflictModifyDelete => "CONFLICT (modify/delete)",

    // Regular rename
    // same file renamed differently
    ConflictRenameRename => "CONFLICT (rename/rename)",
    // rename/add or two files renamed to 1
    ConflictRenameCollides => "CONFLICT (rename involved in collision)",
    ConflictRenameDelete => "CONFLICT (rename/delete)",

    // Basic directory rename
    ConflictDirRenameSuggested => "CONFLICT (directory rename suggested)",
    InfoDirRenameApplied => "Path updated due to directory rename",

    // Special directory rename cases
    InfoDirRenameSkippedDueToRerename => "Directory rename skipped since directory was renamed on both sides",
    ConflictDirRenameFileInWay => "CONFLICT (file in way of directory rename)",
    ConflictDirRenameCollision => "CONFLICT(directory rename collision)",
    ConflictDirRenameSplit => "CONFLICT(directory rename unclear split)",

    // Basic submodule
    InfoSubmoduleFastForwarding => "Fast forwarding submodule",
    ConflictSubmoduleFailedToMerge => "CONFLICT (submodule)",

    // Special submodule cases broken out from FAILED_TO_MERGE
    ConflictSubmoduleFailedToMergeButPossibleResolution => "CONFLICT (submodule with possible resolution)",
    ConflictSubmoduleNotInitialized => "CONFLICT (submodule not initialized)",
    ConflictSubmoduleHistoryNotAvailable => "CONFLICT (submodule history not available)",
    ConflictSubmoduleMayHaveRewinds => "CONFLICT (submodule may have rewinds)",
    ConflictSubmoduleNullMergeBase => "CONFLICT (submodule lacks merge base)",

    // Something is seriously wrong; cannot even perform merge
    ErrorSubmoduleCorrupt => "ERROR (submodule corrupt)",
    ErrorThreewayContentMergeFailed => "ERROR (three-way content merge failed)",
    ErrorObjectWriteFailed => "ERROR (object write failed)",
    ErrorObjectReadFailed => "ERROR (object read failed)",
    ErrorObjectNotABlob => "ERROR (object is not a blob)",
}
use ConflictType::*;

impl ConflictType {
    /// Failures causing immediate abort of the merge
    fn is_error(self) -> bool {
        self.description().starts_with("ERROR")
    }

    /// skippable under --remerge-diff
    fn is_omittable(self) -> bool {
        !self.description().starts_with("CONFLICT") && !self.is_error() || self == ConflictDirRenameSuggested
    }
}

/// `struct logical_conflict_info`
struct LogicalConflictInfo {
    type_: ConflictType,
    paths: Vec<Vec<u8>>,
}

/// What `opt->priv` and the functions that use it are in C.
struct Merge<'a> {
    opt: &'a mut MergeOptions,
    repo: &'static Repository,
    p: Box<Internal>,
}

/*** Function Grouping: various utility functions ***/

/// `clear_or_reinit_internal_opts()` to use the structure again.
fn reinit_internal_opts(opti: &mut Internal) {
    // The size of these tables, which influences the order of the entries,
    // stays the same.
    opti.paths.partial_clear();
    opti.infos.clear();
    opti.conflicted.partial_clear();
    opti.attr_index = None;

    // Free memory used by various renames maps
    let renames = &mut opti.renames;
    for i in MERGE_SIDE1..=MERGE_SIDE2 {
        renames.dirs_removed[i].partial_clear();
        renames.dir_renames[i].partial_clear();
        renames.relevant_sources[i].partial_clear();
        if !matches!(renames.cached_pairs_valid_side, ValidSide::Both)
            && renames.cached_pairs_valid_side != ValidSide::One(i)
        {
            renames.cached_target_names[i].clear();
            renames.cached_pairs[i].partial_clear();
            renames.cached_irrelevant[i].partial_clear();
            renames.dir_rename_count[i].partial_clear();
        }
        let deferred = &mut renames.deferred[i];
        deferred.possible_trivial_merges.partial_clear();
        deferred.target_dirs.clear();
        deferred.trivial_merges_okay = true;
        renames.pairs[i].clear();
    }
    renames.cached_pairs_valid_side = ValidSide::Neither;
    renames.dir_rename_mask = 0;
    opti.conflicted_submodules.clear();
}

fn format_commit(sb: &mut Vec<u8>, indent: usize, repo: &'static Repository, commit: CommitRef) {
    sb.resize(sb.len() + indent, b' ');
    if let Some(desc) = merge_remote_util(commit) {
        addf!(*sb, "virtual {}\n", b(&desc.name));
        return;
    }
    let ctx = PrettyPrintContext { abbrev: DEFAULT_ABBREV.get(), ..PrettyPrintContext::default() };
    repo_format_commit_message(repo, commit, b"%h %s", sb, &ctx);
    sb.push(b'\n');
}

/// `strrchr(path, '/')`: the parts before and after the last slash
fn split_dir(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let slash = path.iter().rposition(|&c| c == b'/')?;
    Some((&path[..slash], &path[slash + 1..]))
}

fn join_separated<'s>(paths: impl IntoIterator<Item = &'s Vec<u8>>, separator: &[u8]) -> Vec<u8> {
    paths.into_iter().map(|p| &p[..]).collect::<Vec<_>>().join(separator)
}

impl Merge<'_> {
    /// Adds a message; `paths` starts with the primary path.
    fn path_msg(&mut self, type_: ConflictType, paths: &[&[u8]], msg: Vec<u8>) {
        if self.opt.record_conflict_msgs_as_headers && type_.is_omittable() {
            return; // Do not record mere hints in headers
        }
        if self.p.call_depth != 0 && self.opt.verbosity < 5 {
            return; // Ignore messages from inner merges
        }
        let mut buf = Vec::new();
        if self.p.call_depth != 0 {
            buf.extend(b"  From inner merge:");
            buf.resize(buf.len() + self.p.call_depth * 2, b' ');
        }
        buf.extend(msg);

        // Handle specialized formatting of message under --remerge-diff
        if self.opt.record_conflict_msgs_as_headers {
            // Start with the specified prefix
            let mut header = match &self.opt.msg_header_prefix {
                Some(prefix) => [&prefix[..], b" "].concat(),
                None => Vec::new(),
            };
            // Copy, adding spaces after newlines
            for c in buf {
                header.push(c);
                if c == b'\n' {
                    header.push(b' ');
                }
            }
            buf = header;
        }
        let info = LogicalConflictInfo { type_, paths: paths.iter().map(|p| p.to_vec()).collect() };
        Rc::make_mut(&mut self.p.conflicts).get_or_insert_with(paths[0], StringList::default).append(buf);
        self.p.logical_conflicts.entry(paths[0].to_vec()).or_default().push(info);
    }

    fn unique_path(&self, path: &[u8], branch: &[u8]) -> Vec<u8> {
        let mut newpath = [path, b"~"].concat();
        // converting "/" to "_"
        newpath.extend(branch.iter().map(|&c| if c == b'/' { b'_' } else { c }));
        let base_len = newpath.len();
        let mut suffix = 0;
        while self.p.paths.contains(&newpath) {
            newpath.truncate(base_len);
            addf!(newpath, "_{}", suffix);
            suffix += 1;
        }
        newpath
    }

    /// The name of the branch that is merged from this side.
    fn branch(&self, side: usize) -> Vec<u8> {
        if side == MERGE_SIDE1 { self.opt.branch1.clone() } else { self.opt.branch2.clone() }
    }

    fn info(&mut self, at: usize) -> &mut MergedInfo {
        &mut self.p.infos[at]
    }

    fn ci(&mut self, at: usize) -> &mut ConflictInfo {
        self.p.infos[at].ci_mut()
    }

    fn add_info(&mut self, info: MergedInfo) -> usize {
        self.p.infos.push(info);
        self.p.infos.len() - 1
    }

    /*** Function Grouping: functions related to collect_merge_info() ***/

    /// Much like traverse_trees(), BUT:
    ///   - read all the tree entries FIRST, saving them
    ///   - note that the above step provides an opportunity to compute necessary
    ///     additional details before the "real" traversal
    ///   - loop through the saved entries and call the original callback on them
    fn traverse_trees_wrapper(&mut self, t: &[TreeDesc<'_>; 3], info: &mut TraverseInfo<'_>) -> i32 {
        let none = VersionInfo::none(self.repo);
        let renames = &mut self.p.renames;
        assert!(matches!(renames.dir_rename_mask, 2 | 4));

        let mut saved = Vec::new();
        let ret = traverse_trees(self.repo, t, info, &mut |mask, dirmask, names, _| {
            let (mask, dirmask) = (mask as u32, dirmask as u32);
            let filemask = mask & !dirmask;
            if filemask != 0 && filemask == renames.dir_rename_mask {
                renames.dir_rename_mask = 0x07;
            }
            let path = names.iter().flatten().next().map_or(&b""[..], |n| n.path).to_vec();
            saved.push((mask, dirmask, path, versions(names, none)));
            mask as i32
        });
        if ret < 0 {
            return ret;
        }
        for (mask, dirmask, path, names) in saved {
            let ret = self.collect_merge_info_callback(mask, dirmask, &path, &names, info);
            if ret < 0 {
                return ret;
            }
        }
        0
    }

    /// Reads the subtrees of `names` that `dirmask` selects, sharing those that
    /// are the same, and calls the callback for each of their entries.
    fn traverse_subtrees(
        &mut self,
        names: &[VersionInfo; 3],
        dirmask: u32,
        match_mask: u32,
        info: &mut TraverseInfo<'_>,
    ) -> i32 {
        let repo = self.repo;
        let read = |i: usize| fill_tree_descriptor(repo, (dirmask & 1 << i != 0).then_some(&names[i].oid));
        let same_as = [
            0,
            if match_mask == 3 { 0 } else { 1 },
            match match_mask {
                5 => 0,
                6 => 1,
                _ => 2,
            },
        ];
        let bufs = [0, 1, 2].map(|i| if same_as[i] == i { read(i) } else { Vec::new() });
        let descs = [0, 1, 2].map(|i| TreeDesc::new(repo.hash_algo(), &bufs[i]));
        self.traverse(&same_as.map(|i| descs[i]), info)
    }

    fn traverse(&mut self, t: &[TreeDesc<'_>; 3], info: &mut TraverseInfo<'_>) -> i32 {
        if !matches!(self.p.renames.dir_rename_mask, 0 | 0x07) {
            return self.traverse_trees_wrapper(t, info);
        }
        let none = VersionInfo::none(self.repo);
        traverse_trees(self.repo, t, info, &mut |mask, dirmask, names, info| {
            let path = names.iter().flatten().next().map_or(&b""[..], |n| n.path);
            self.collect_merge_info_callback(mask as u32, dirmask as u32, path, &versions(names, none), info)
        })
    }

    /// Returns the position of the new entry, or `None` after an error.
    fn setup_path_info(
        &mut self,
        info: &TraverseInfo<'_>,
        fullpath: &[u8],
        names: &[VersionInfo; 3],
        resolved: Option<usize>,
        filemask: u32,
        dirmask: u32,
    ) -> Option<usize> {
        let directory_name = match info.pathlen {
            0 => Rc::from(&b""[..]),
            n => self.current_dir_name(&fullpath[..n - 1]),
        };
        let mut mi = MergedInfo {
            result: VersionInfo::none(self.repo),
            is_null: false,
            clean: resolved.is_some(),
            basename_offset: info.pathlen,
            directory_name,
            ci: None,
        };
        if let Some(side) = resolved {
            mi.result = names[side];
            mi.is_null = names[side].mode == 0;
        } else {
            let path: Rc<[u8]> = fullpath.into();
            mi.ci = Some(Box::new(ConflictInfo {
                stages: *names,
                pathnames: [path.clone(), path.clone(), path],
                df_conflict: filemask != 0 && dirmask != 0,
                path_conflict: false,
                filemask,
                dirmask,
                match_mask: 0,
            }));
            // Assume is_null for now, but if we have entries
            // under the directory then when it is complete in
            // write_completed_directory() it'll update this.
            // Also, for D/F conflicts, we have to handle the
            // directory first, then clear this bit and process
            // the file to see how it is handled -- that occurs
            // near the top of process_entry().
            mi.is_null = dirmask != 0;
        }
        let at = self.add_info(mi);
        if self.p.paths.put(fullpath, at).is_some() {
            error!("tree has duplicate entries for '{}'", b(fullpath));
            return None;
        }
        Some(at)
    }

    /// The name of the directory that is being traversed, which is shared with
    /// the entries that were added before.
    fn current_dir_name(&self, dir: &[u8]) -> Rc<[u8]> {
        match self.p.infos.last() {
            Some(mi) if mi.directory_name[..] == *dir => mi.directory_name.clone(),
            _ => dir.into(),
        }
    }

    fn add_pair(&mut self, names: &[VersionInfo; 3], pathname: &[u8], side: usize, is_add: bool, match_mask: u32) {
        let renames = &mut self.p.renames;
        if is_add {
            assert!(matches!(match_mask, 0 | 6));
            if renames.cached_target_names[side].contains(pathname) {
                return;
            }
        } else {
            let content_relevant = match_mask == 0;
            let location_relevant = renames.dir_rename_mask == 0x07;
            assert!(matches!(match_mask, 0 | 3 | 5));

            // If pathname is found in cached_irrelevant[side] due to
            // previous pick but for this commit content is relevant,
            // then we need to remove it from cached_irrelevant.
            if content_relevant {
                renames.cached_irrelevant[side].remove(pathname);
            }

            // We do not need to re-detect renames for paths that we already
            // know the pairing, i.e. for cached_pairs (or
            // cached_irrelevant).  However, handle_deferred_entries() needs
            // to loop over the union of keys from relevant_sources[side] and
            // cached_pairs[side], so for simplicity we set relevant_sources
            // for all the cached_pairs too and then strip them back out in
            // prune_cached_from_relevant() at the beginning of
            // detect_regular_renames().
            if content_relevant || location_relevant {
                // content_relevant trumps location_relevant
                let relevance =
                    if content_relevant { FileRenameRelevance::Content } else { FileRenameRelevance::Location };
                renames.relevant_sources[side].put(pathname, relevance);
            }

            // Avoid creating pair if we've already cached rename results.
            // Note that we do this after setting relevant_sources[side]
            // as noted in the comment above.
            if renames.cached_pairs[side].contains(pathname) || renames.cached_irrelevant[side].contains(pathname) {
                return;
            }
        }

        let (one, two) = (DiffFilespec::new(pathname), DiffFilespec::new(pathname));
        let (spec, version) = if is_add { (&two, &names[side]) } else { (&one, &names[MERGE_BASE]) };
        spec.fill(&version.oid, true, version.mode);
        diff_queue(&mut renames.pairs[side], one, two);
    }

    fn collect_rename_info(
        &mut self,
        names: &[VersionInfo; 3],
        fullname: &[u8],
        filemask: u32,
        dirmask: u32,
        match_mask: u32,
    ) {
        let renames = &mut self.p.renames;
        // Update dir_rename_mask (determines ignore-rename-source validity)
        //
        // dir_rename_mask helps us keep track of when directory rename
        // detection may be relevant.  Basically, whenever a directory is
        // removed on one side of history, and a file is added to that
        // directory on the other side of history, directory rename
        // detection is relevant (meaning we have to detect renames for all
        // files within that directory to deduce where the directory
        // moved).  Also, whenever a directory needs directory rename
        // detection, due to the "majority rules" choice for where to move
        // it (see t6423 testcase 1f), we also need to detect renames for
        // all files within subdirectories of that directory as well.
        //
        // Here we haven't looked at files within the directory yet, we are
        // just looking at the directory itself.  So, if we aren't yet in
        // a case where a parent directory needed directory rename detection
        // (i.e. dir_rename_mask != 0x07), and if the directory was removed
        // on one side of history, record the mask of the other side of
        // history in dir_rename_mask.
        if renames.dir_rename_mask != 0x07 && matches!(dirmask, 3 | 5) {
            // simple sanity check
            assert!(renames.dir_rename_mask == 0 || renames.dir_rename_mask == dirmask & !1);
            // update dir_rename_mask; have it record mask of new side
            renames.dir_rename_mask = dirmask & !1;
        }

        // Update dirs_removed, as needed
        if matches!(dirmask, 1 | 3 | 5) {
            // absent_mask = 0x07 - dirmask; sides = absent_mask/2
            let sides = (0x07 - dirmask) / 2;
            // Record relevance of this directory.  However, note that
            // when collect_merge_info_callback() recurses into this
            // directory and calls collect_rename_info() on paths
            // within that directory, if we find a path that was added
            // to this directory on the other side of history, we will
            // upgrade this value to RELEVANT_FOR_SELF; see below.
            let relevance = if renames.dir_rename_mask == 0x07 {
                DirRenameRelevance::RelevantForAncestor
            } else {
                DirRenameRelevance::NotRelevant
            };
            for (side, dirs_removed) in renames.dirs_removed.iter_mut().enumerate().skip(MERGE_SIDE1) {
                if sides & side as u32 != 0 {
                    dirs_removed.put(fullname, relevance);
                }
            }
        }

        // Here's the block that potentially upgrades to RELEVANT_FOR_SELF.
        // When we run across a file added to a directory.  In such a case,
        // find the directory of the file and upgrade its relevance.
        if renames.dir_rename_mask == 0x07 && matches!(filemask, 2 | 4) {
            // Need directory rename for parent directory on other side
            // of history from added file.  Thus
            //    side = (~filemask & 0x06) >> 1
            // or
            //    side = 3 - (filemask/2).
            let side = 3 - (filemask as usize >> 1);
            let dirname = split_dir(fullname).map_or(&b""[..], |(dir, _)| dir);
            renames.dirs_removed[side].put(dirname, DirRenameRelevance::RelevantForSelf);
        }

        if matches!(filemask, 0 | 7) {
            return;
        }
        for side in MERGE_SIDE1..=MERGE_SIDE2 {
            match (filemask & 1 != 0, filemask & 1 << side != 0) {
                // Check for deletion on side
                (true, false) => self.add_pair(names, fullname, side, false, match_mask & filemask),
                // Check for addition on side
                (false, true) => self.add_pair(names, fullname, side, true, match_mask & filemask),
                _ => {}
            }
        }
    }

    /// Returns -1 to quit traversing, and `mask` otherwise.
    fn collect_merge_info_callback(
        &mut self,
        mask: u32,
        dirmask: u32,
        name: &[u8],
        names: &[VersionInfo; 3],
        info: &TraverseInfo<'_>,
    ) -> i32 {
        // common ancestor (mbase) has mask 1, and stored in index 0 of names
        // head of side 1  (side1) has mask 2, and stored in index 1 of names
        // head of side 2  (side2) has mask 4, and stored in index 2 of names
        let prev_dir_rename_mask = self.p.renames.dir_rename_mask;
        let filemask = mask & !dirmask;
        let same = |i: usize, j: usize| mask & 1 << i != 0 && mask & 1 << j != 0 && names[i] == names[j];
        let side1_matches_mbase = same(MERGE_BASE, MERGE_SIDE1);
        let side2_matches_mbase = same(MERGE_BASE, MERGE_SIDE2);
        let sides_match = same(MERGE_SIDE1, MERGE_SIDE2);

        // Note: When a path is a file on one side of history and a directory
        // in another, we have a directory/file conflict.  In such cases, if
        // the conflict doesn't resolve from renames and deletions, then we
        // always leave directories where they are and move files out of the
        // way.  Thus, while struct conflict_info has a df_conflict field to
        // track such conflicts, we ignore that field for any directories at
        // a path and only pay attention to it for files at the given path.
        // The fact that we leave directories were they are also means that
        // we do not need to worry about getting additional df_conflict
        // information propagated from parent directories down to children
        // (unlike, say traverse_trees_recursive() in unpack-trees.c, which
        // sets a newinfo.df_conflicts field specifically to propagate it).

        assert!(mask > 0 && mask < 8);

        let mut match_mask = match (side1_matches_mbase, side2_matches_mbase) {
            (true, true) => 7,
            (true, false) => 3,
            (false, true) => 5,
            _ if sides_match => 6,
            _ => 0,
        };

        let fullpath = make_traverse_path(Some(info), name);

        let resolved = if match_mask == 7 {
            // If mbase, side1, and side2 all match, we can resolve early.  Even
            // if these are trees, there will be no renames or anything
            // underneath.
            Some(MERGE_BASE)
        } else if filemask != 0x07 {
            // We cannot necessarily do the following for trees, because there
            // may be rename sources from the merge_base or rename
            // destinations in the sides.
            None
        } else if sides_match {
            // If the sides match, and all three paths are present and are
            // files, then we can take either as the resolution.
            Some(MERGE_SIDE1)
        } else if side1_matches_mbase {
            // If side1 matches mbase and all three paths are present and are
            // files, then we can use side2 as the resolution.
            Some(MERGE_SIDE2)
        } else if side2_matches_mbase {
            // Similar to above but swapping sides 1 and 2
            Some(MERGE_SIDE1)
        } else {
            None
        };
        if resolved.is_some() {
            return match self.setup_path_info(info, &fullpath, names, resolved, filemask, dirmask) {
                Some(_) => mask as i32,
                None => -1,
            };
        }

        // Sometimes we can tell that a source path need not be included in
        // rename detection -- namely, whenever either
        //    side1_matches_mbase && side2_null
        // or
        //    side2_matches_mbase && side1_null
        // However, we call collect_rename_info() even in those cases,
        // because exact renames are cheap and would let us remove both a
        // source and destination path.  We'll cull the unneeded sources
        // later.
        self.collect_rename_info(names, &fullpath, filemask, dirmask, match_mask);

        // None of the special cases above matched, so we have a
        // provisional conflict.  (Rename detection might allow us to
        // unconflict some more cases, but that comes later so all we can
        // do now is record the different non-null file hashes.)
        let Some(at) = self.setup_path_info(info, &fullpath, names, None, filemask, dirmask) else {
            return -1;
        };
        self.ci(at).match_mask = match_mask;

        // If dirmask, recurse into subdirectories
        if dirmask != 0 {
            // Check for whether we can avoid recursing due to one side
            // matching the merge base.  The side that does NOT match is
            // the one that might have a rename destination we need.
            let mut side = match match_mask {
                3 => MERGE_SIDE2,
                5 => MERGE_SIDE1,
                _ => MERGE_BASE,
            };
            let subtree_match_mask = match_mask;
            if filemask == 0 && matches!(dirmask, 2 | 4) {
                // Also defer recursing into new directories; set up a
                // few variables to let us do so.
                match_mask = 7 - dirmask;
                side = dirmask as usize / 2;
            }
            let renames = &mut self.p.renames;
            if renames.dir_rename_mask != 0x07
                && side != MERGE_BASE
                && renames.deferred[side].trivial_merges_okay
                && !renames.deferred[side].target_dirs.contains(&fullpath)
            {
                renames.deferred[side].possible_trivial_merges.put(&fullpath, renames.dir_rename_mask);
                renames.dir_rename_mask = prev_dir_rename_mask;
                self.ci(at).match_mask = match_mask;
                return mask as i32;
            }

            // We need to recurse
            self.ci(at).match_mask = match_mask & filemask;
            // If this directory we are about to recurse into cared about
            // its parent directory (the current directory) having a D/F
            // conflict, then we'd propagate the masks in this way:
            //    newinfo.df_conflicts |= (mask & ~dirmask);
            // But we don't worry about propagating D/F conflicts.  (See
            // the comment near the beginning of this function).
            let mut newinfo = TraverseInfo {
                prev: Some(info),
                name,
                pathlen: info.pathlen + name.len() + 1,
                pathspec: info.pathspec,
                ..Default::default()
            };
            let ret = self.traverse_subtrees(names, dirmask, subtree_match_mask, &mut newinfo);
            self.p.renames.dir_rename_mask = prev_dir_rename_mask;
            if ret < 0 {
                return -1;
            }
        }
        mask as i32
    }

    fn resolve_trivial_directory_merge(&mut self, at: usize, side: usize) {
        let mi = self.info(at);
        mi.verify_ci();
        let Some(ci) = &mut mi.ci else { return };
        assert!(side == MERGE_SIDE1 && ci.match_mask == 5 || side == MERGE_SIDE2 && ci.match_mask == 3);

        // Since ci->stages[0] matches ci->stages[3-side], resolve merge in
        // favor of ci->stages[side].
        mi.result = ci.stages[side];
        mi.is_null = ci.stages[side].oid.is_null();

        // Because we resolved in favor of "side", we are no longer
        // considering the paths which matched (i.e. had the same hash) any
        // more.  Strip the matching paths from both dirmask & filemask.
        // Another consequence of merging in favor of side is that we can no
        // longer have a directory/file conflict either..but there's a slight
        // nuance we consider before clearing it.
        //
        // In most cases, resolving in favor of the other side means there's
        // no conflict at all, but if we had a directory/file conflict to
        // start, and the directory is resolved away, the remaining file could
        // still be part of a rename.  If the remaining file is part of a
        // rename, then it may also be part of a rename conflict (e.g.
        // rename/delete or rename/rename(1to2)), so we can't
        // mark it as a clean merge if we started with a directory/file
        // conflict and still have a file left.
        //
        // In contrast, if we started with a directory/file conflict and
        // still have a directory left, no file under that directory can be
        // part of a rename, otherwise we would have had to recurse into the
        // directory and would have never ended up within
        // resolve_trivial_directory_merge() for that directory.
        ci.dirmask &= !ci.match_mask;
        ci.filemask &= !ci.match_mask;
        assert!(ci.filemask == 0 || ci.dirmask == 0);
        ci.match_mask = 0;
        mi.clean = !ci.df_conflict || ci.dirmask != 0;
        ci.df_conflict = false;
    }

    /// Finds out in which directories we need to look for rename targets.
    /// Returns whether we know enough about all renames.
    fn find_target_dirs(&mut self, side: usize) -> bool {
        let renames = &mut self.p.renames;
        // Loop over the set of paths we need to know rename info for
        for source in renames.relevant_sources[side].keys() {
            // If we don't know delete/rename info for this path,
            // then we need to recurse into all trees to get all
            // adds to make sure we have it.
            if renames.cached_irrelevant[side].contains(source) {
                continue;
            }
            let Some(rename_target) = renames.cached_pairs[side].get(source) else { return false };

            // If this is a delete, we have enough info already
            let Some(rename_target) = rename_target else { continue };

            // If we already walked the rename target, we're good
            if self.p.paths.contains(rename_target) {
                continue;
            }

            // Otherwise, we need to get a list of directories that
            // will need to be recursed into to get this
            // rename_target.
            let mut path = &rename_target[..];
            while let Some((dir, _)) = split_dir(path) {
                if !renames.deferred[side].target_dirs.insert(dir.to_vec()) {
                    break;
                }
                path = dir;
            }
        }
        true
    }

    fn handle_deferred_entries(&mut self) -> i32 {
        let path_count_before = self.p.paths.len();
        let mut path_count_after = 0;
        for side in MERGE_SIDE1..=MERGE_SIDE2 {
            let optimization_okay = self.find_target_dirs(side);
            self.p.renames.deferred[side].trivial_merges_okay = optimization_okay;

            // We need to recurse into any directories in
            // possible_trivial_merges[side] found in target_dirs[side].
            // But when we recurse, we may need to queue up some of the
            // subdirectories for possible_trivial_merges[side].  Since
            // we can't safely iterate through a hashmap while also adding
            // entries, move the entries into 'copy', iterate over 'copy',
            // and then we'll also iterate anything added into
            // possible_trivial_merges[side] once this loop is done.
            let copy = std::mem::take(&mut self.p.renames.deferred[side].possible_trivial_merges);
            for (path, &dir_rename_mask) in copy.iter() {
                let Some(&at) = self.p.paths.get(path) else { BUG!("unknown directory '{}'", b(path)) };
                self.info(at).verify_ci();
                if optimization_okay && !self.p.renames.deferred[side].target_dirs.contains(path) {
                    self.resolve_trivial_directory_merge(at, side);
                    continue;
                }
                let ci = self.ci(at);
                let (stages, dirmask, match_mask) = (ci.stages, ci.dirmask, ci.match_mask);
                ci.match_mask &= ci.filemask;
                self.p.renames.dir_rename_mask = dir_rename_mask;
                let ret = self.traverse_subtrees(&stages, dirmask, match_mask, &mut TraverseInfo::new(path));
                if ret < 0 {
                    return ret;
                }
            }
            let added: Vec<_> = self.p.renames.deferred[side].possible_trivial_merges.collect_keys();
            for path in added {
                let Some(&at) = self.p.paths.get(&path) else { BUG!("unknown directory '{}'", b(&path)) };
                let deferred = &self.p.renames.deferred[side];
                assert!(deferred.trivial_merges_okay && !deferred.target_dirs.contains(&path));
                self.resolve_trivial_directory_merge(at, side);
            }
            if !optimization_okay || path_count_after != 0 {
                path_count_after = self.p.paths.len();
            }
        }
        let renames = &mut self.p.renames;
        if path_count_after != 0 {
            // The choice of wanted_factor here does not affect
            // correctness, only performance.  When the
            //    path_count_after / path_count_before
            // ratio is high, redoing after renames is a big
            // performance boost.  I suspect that redoing is a wash
            // somewhere near a value of 2, and below that redoing will
            // slow things down.  I applied a fudge factor and picked
            // 3; see the commit message when this was introduced for
            // back of the envelope calculations for this ratio.
            let wanted_factor = 3;

            // We should only redo collect_merge_info one time
            assert!(renames.redo_after_renames == Redo::No);
            if path_count_after / path_count_before >= wanted_factor {
                renames.redo_after_renames = Redo::Worthwhile;
                renames.cached_pairs_valid_side = ValidSide::Both;
            }
        } else if renames.redo_after_renames == Redo::Done {
            renames.redo_after_renames = Redo::No;
        }
        0
    }

    fn collect_merge_info(&mut self, trees: [TreeRef; 3]) -> i32 {
        if trees.iter().any(|t| t.parse(self.repo) < 0) {
            return -1;
        }
        let bufs = trees.map(|t| t.buffer().unwrap_or_default());
        let t = [0, 1, 2].map(|i| TreeDesc::new(self.repo.hash_algo(), &bufs[i]));

        trace2::region_enter("merge", "traverse_trees", Some(self.repo));
        let mut ret = self.traverse(&t, &mut TraverseInfo::new(b""));
        if ret == 0 {
            ret = self.handle_deferred_entries();
        }
        trace2::region_leave("merge", "traverse_trees", Some(self.repo));
        ret
    }
}

/// The names of the C callback; missing ones have the mode 0.
fn versions(names: &[Option<crate::tree_walk::NameEntry<'_>>], none: VersionInfo) -> [VersionInfo; 3] {
    [0, 1, 2].map(|i| names[i].as_ref().map_or(none, |n| VersionInfo { oid: n.oid, mode: n.mode }))
}

/*** Function Grouping: functions related to threeway content merges ***/

/// `None` if the repository is corrupt.
fn find_first_merges(repo: &'static Repository, a: CommitRef, b: CommitRef) -> Option<Vec<CommitRef>> {
    // get all revisions that merge commit a
    let merged_revision = format!("^{}", a.object.oid);
    let rev_args = ["rev-list", "--merges", "--ancestry-path", "--all", &merged_revision];
    let mut revs = RevInfo::new(repo, None);
    // FIXME: can't handle linked worktrees in submodules yet
    revs.single_worktree = true;
    setup_revisions(rev_args.map(Vec::from).into(), &mut revs, None);

    // save all revisions from the above list that contain b
    if !revs.prepare_walk() {
        die!(raw "revision walk setup failed");
    }
    let mut merges = Vec::new();
    while let Some(commit) = revs.get_revision() {
        if repo_in_merge_bases(repo, b, commit)? {
            merges.push(commit);
        }
    }
    reset_revision_walk();

    // Now we've got all merges that contain a and b. Prune all
    // merges that contain another found merge.
    let mut result = Vec::new();
    'merges: for (i, &m1) in merges.iter().enumerate() {
        for (j, &m2) in merges.iter().enumerate() {
            if i != j && repo_in_merge_bases(repo, m2, m1)? {
                continue 'merges;
            }
        }
        result.push(m1);
    }
    Some(result)
}

impl Merge<'_> {
    /// Returns -1 for errors and otherwise whether the merge is clean, and the
    /// result.
    fn merge_submodule(&mut self, path: &[u8], o: &ObjectId, a: &ObjectId, z: &ObjectId) -> (i32, ObjectId) {
        // store fallback answer in result in case we fail
        let fallback = if self.p.call_depth != 0 { *o } else { *a };

        // we can not handle deletion conflicts
        if a.is_null() || z.is_null() {
            BUG!("submodule deleted on one side; this should be handled outside of merge_submodule()");
        }

        let subrepo = Repository::submodule_init(self.repo, path, Some(&self.repo.hash_algo().null_oid()));
        let flag = match subrepo {
            None => {
                let msg = xstrfmt!(_("Failed to merge submodule {} (not checked out)"), b(path));
                self.path_msg(ConflictSubmoduleNotInitialized, &[path], msg);
                ConflictSubmoduleNotInitialized
            }
            Some(_) if o.is_null() => {
                let msg = xstrfmt!(_("Failed to merge submodule {} (no merge base)"), b(path));
                self.path_msg(ConflictSubmoduleNullMergeBase, &[path], msg);
                ConflictSubmoduleFailedToMerge
            }
            Some(subrepo) => {
                let commits = [o, a, z].map(|oid| lookup_commit_reference(subrepo, oid));
                if let [Some(commit_o), Some(commit_a), Some(commit_b)] = commits {
                    match self.merge_submodule_commits(subrepo, path, commit_o, commit_a, commit_b) {
                        Some(Some(merged)) => return (1, merged.object.oid),
                        Some(None) => {}
                        None => {
                            let msg = xstrfmt!(_("error: failed to merge submodule {} (repository corrupt)"), b(path));
                            self.path_msg(ErrorSubmoduleCorrupt, &[path], msg);
                            return (-1, fallback);
                        }
                    }
                    ConflictSubmoduleFailedToMerge
                } else {
                    let msg = xstrfmt!(_("Failed to merge submodule {} (commits not present)"), b(path));
                    self.path_msg(ConflictSubmoduleHistoryNotAvailable, &[path], msg);
                    ConflictSubmoduleHistoryNotAvailable
                }
            }
        };
        if self.p.call_depth == 0 {
            let abbrev = subrepo.map(|r| repo_find_unique_abbrev(r, z, DEFAULT_ABBREV.get()));
            self.p.conflicted_submodules.push(ConflictedSubmodule { path: path.to_vec(), abbrev, flag });
        }
        (0, fallback)
    }

    /// The commit that contains both sides, if any; `None` if the repository is
    /// corrupt.
    fn merge_submodule_commits(
        &mut self,
        subrepo: &'static Repository,
        path: &[u8],
        commit_o: CommitRef,
        commit_a: CommitRef,
        commit_b: CommitRef,
    ) -> Option<Option<CommitRef>> {
        // check whether both changes are forward
        if !repo_in_merge_bases(subrepo, commit_o, commit_a)? || !repo_in_merge_bases(subrepo, commit_o, commit_b)? {
            let msg = xstrfmt!(_("Failed to merge submodule {} (commits don't follow merge-base)"), b(path));
            self.path_msg(ConflictSubmoduleMayHaveRewinds, &[path], msg);
            return Some(None);
        }

        // Case #1: a is contained in b or vice versa
        for (old, new) in [(commit_a, commit_b), (commit_b, commit_a)] {
            if repo_in_merge_bases(subrepo, old, new)? {
                let msg = xstrfmt!(_("Note: Fast-forwarding submodule {} to {}"), b(path), new.object.oid);
                self.path_msg(InfoSubmoduleFastForwarding, &[path], msg);
                return Some(Some(new));
            }
        }

        // Case #2: There are one or more merges that contain a and b in
        // the submodule. If there is only one, then present it as a
        // suggestion to the user, but leave it marked unmerged so the
        // user needs to confirm the resolution.

        // Skip the search if makes no sense to the calling context.
        if self.p.call_depth != 0 {
            return Some(None);
        }

        // find commit which merges them
        let merges = find_first_merges(subrepo, commit_a, commit_b)?;
        let mut sb = Vec::new();
        for &commit in &merges {
            format_commit(&mut sb, 4, subrepo, commit);
        }
        let (type_, msg) = match merges.len() {
            0 => (ConflictSubmoduleFailedToMerge, xstrfmt!(_("Failed to merge submodule {}"), b(path))),
            1 => (
                ConflictSubmoduleFailedToMergeButPossibleResolution,
                xstrfmt!(
                    _("Failed to merge submodule {}, but a possible merge resolution exists: {}"),
                    b(path),
                    b(&sb)
                ),
            ),
            _ => (
                ConflictSubmoduleFailedToMergeButPossibleResolution,
                xstrfmt!(_("Failed to merge submodule {}, but multiple possible merges exist:\n{}"), b(path), b(&sb)),
            ),
        };
        self.path_msg(type_, &[path], msg);
        Some(None)
    }

    /// The index that only knows the attributes; `initialize_attr_index()`.
    fn attr_index(&mut self) -> Rc<IndexState> {
        if let Some(attr_index) = &self.p.attr_index {
            return attr_index.clone();
        }
        // The renormalize_buffer() functions require attributes, and
        // annoyingly those can only be read from the working tree or from
        // an index_state.  merge-ort doesn't have an index_state, so we
        // generate a fake one containing only attribute information.
        let attr_index = Rc::new(IndexState::new(self.repo));
        attr_index.initialized.set(true);
        self.p.attr_index = Some(attr_index.clone());
        if !self.opt.renormalize {
            return attr_index;
        }
        let Some(&at) = self.p.paths.get(GITATTRIBUTES_FILE) else { return attr_index };
        let mi = &self.p.infos[at];
        let versions: Vec<(u32, VersionInfo)> = if mi.clean {
            vec![(0, mi.result)]
        } else {
            let ci = mi.ci();
            (0..3).filter(|i| ci.filemask & 1 << i != 0).map(|i| (i, ci.stages[i as usize])).collect()
        };
        for (stage, version) in versions {
            if let Some(ce) = attr_index.make_entry(version.mode, &version.oid, GITATTRIBUTES_FILE, stage, 0) {
                attr_index.add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE);
            }
            // Reads the attributes.
            get_stream_filter(Some(&attr_index), GITATTRIBUTES_FILE, &version.oid);
        }
        attr_index
    }

    fn merge_3way(
        &mut self,
        path: &[u8],
        oids: [&ObjectId; 3],
        pathnames: &[Rc<[u8]>; 3],
        extra_marker_size: i32,
    ) -> (LlMergeResult, Vec<u8>) {
        let attr_index = self.attr_index();
        let ll_opts = LlMergeOptions {
            renormalize: self.opt.renormalize,
            extra_marker_size,
            xdl_opts: self.opt.xdl_opts,
            conflict_style: self.opt.conflict_style,
            virtual_ancestor: self.p.call_depth != 0,
            variant: match self.opt.recursive_variant {
                _ if self.p.call_depth != 0 => 0,
                MergeVariant::Ours => XDL_MERGE_FAVOR_OURS,
                MergeVariant::Theirs => XDL_MERGE_FAVOR_THEIRS,
                MergeVariant::Normal => 0,
            },
        };

        let Some(ancestor) = &self.opt.ancestor else { BUG!("no name for the merge base") };
        let same_names = pathnames[0] == pathnames[1] && pathnames[1] == pathnames[2];
        let labels = [(ancestor, 0), (&self.opt.branch1, 1), (&self.opt.branch2, 2)]
            .map(|(name, i)| if same_names { name.clone() } else { [name, &b":"[..], &pathnames[i]].concat() });
        let file =
            |i: usize| LlMergeFile { content: read_mmblob(self.repo.objects(), oids[i]), label: Some(&labels[i]) };
        let (merge_status, result) = ll_merge(path, file(0), file(1), file(2), Some(&attr_index), &ll_opts);
        if merge_status == LlMergeResult::BinaryConflict {
            let msg =
                xstrfmt!("warning: Cannot merge binary files: {} ({} vs. {})", b(path), b(&labels[1]), b(&labels[2]));
            self.path_msg(ConflictBinary, &[path], msg);
        }
        (merge_status, result)
    }

    /// Whether the merge is clean, and its result; `None` after an error.
    ///
    /// `path` is the target location where we want to put the file, and
    /// is used to determine any normalization rules in ll_merge.
    ///
    /// The normal case is that path and all entries in pathnames are
    /// identical, though renames can affect which path we got one of
    /// the three blobs to merge on various sides of history.
    ///
    /// `extra_marker_size` is the amount to extend conflict markers in
    /// ll_merge; this is needed if we have content merges of content
    /// merges, which happens for example with rename/rename(2to1) and
    /// rename/add conflicts.
    fn handle_content_merge(
        &mut self,
        path: &[u8],
        stages: [VersionInfo; 3],
        pathnames: &[Rc<[u8]>; 3],
        extra_marker_size: usize,
        record_object: bool,
    ) -> Option<(bool, VersionInfo)> {
        let [o, a, z] = &stages;
        let mut clean = true;
        let mut result = VersionInfo::none(self.repo);

        // handle_content_merge() needs both files to be of the same type, i.e.
        // both files OR both submodules OR both symlinks.  Conflicting types
        // needs to be handled elsewhere.
        assert!(a.kind() == z.kind());

        // Merge modes
        if a.mode == z.mode || a.mode == o.mode {
            result.mode = z.mode;
        } else {
            // must be the 100644/100755 case
            assert!(a.kind() == S_IFREG);
            result.mode = a.mode;
            clean = z.mode == o.mode;
            // FIXME: If opt->priv->call_depth && !clean, then we really
            // should not make result->mode match either a->mode or
            // b->mode; that causes t6416 "check conflicting mode for
            // regular file" to fail.  It would be best to use some other
            // mode, but we'll confuse all kinds of stuff if we use one
            // where S_ISREG(result->mode) isn't true, and if we use
            // something like 0100666, then tree-walk.c's calls to
            // canon_mode() will just normalize that to 100644 for us and
            // thus not solve anything.
            //
            // Figure out if there's some kind of way we can work around
            // this...
        }

        // If 'o' is different type, treat it as null so we do a
        // two-way merge.
        let two_way = o.kind() != a.kind();
        let base_oid = if two_way { self.repo.hash_algo().null_oid() } else { o.oid };

        // Trivial oid merge.
        //
        // Note: While one might assume that the next four lines would
        // be unnecessary due to the fact that match_mask is often
        // setup and already handled, renames don't always take care
        // of that.
        if a.oid == z.oid || a.oid == o.oid {
            result.oid = z.oid;
        } else if z.oid == o.oid {
            result.oid = a.oid;
        }
        // Remaining rules depend on file vs. submodule vs. symlink.
        else if a.kind() == S_IFREG {
            let oids = [&base_oid, &a.oid, &z.oid];
            let (merge_status, buf) = self.merge_3way(path, oids, pathnames, extra_marker_size as i32);
            let failure = if merge_status == LlMergeResult::Error {
                Some((
                    ErrorThreewayContentMergeFailed,
                    xstrfmt!(_("error: failed to execute internal merge for {}"), b(path)),
                ))
            } else if !record_object {
                None
            } else if let Some(oid) = self.repo.objects().write_object(&buf, ObjectType::Blob) {
                result.oid = oid;
                None
            } else {
                Some((ErrorObjectWriteFailed, xstrfmt!(_("error: unable to add {} to database"), b(path))))
            };
            if let Some((type_, msg)) = failure {
                self.path_msg(type_, &[&pathnames[0], &pathnames[1], &pathnames[2]], msg);
                return None;
            }
            clean &= merge_status == LlMergeResult::Ok;
            self.path_msg(InfoAutoMerging, &[path], xstrfmt!(_("Auto-merging {}"), b(path)));
        } else if s_isgitlink(a.mode) {
            let (status, oid) = self.merge_submodule(&pathnames[0], &base_oid, &a.oid, &z.oid);
            if status < 0 {
                return None;
            }
            clean = status != 0;
            result.oid = oid;
            if self.p.call_depth != 0 && two_way && !clean {
                result = *o;
            }
        } else if a.kind() == S_IFLNK {
            if self.p.call_depth != 0 {
                clean = false;
                result = *o;
            } else {
                clean &= self.opt.recursive_variant != MergeVariant::Normal;
                result.oid = if self.opt.recursive_variant == MergeVariant::Theirs { z.oid } else { a.oid };
            }
        } else {
            BUG!("unsupported object type in the tree: {:06o} for {}", a.mode, b(path));
        }
        Some((clean, result))
    }
}

/*** Function Grouping: functions related to detect_and_process_renames(), ***
 *** which are split into directory and regular rename detection sections. ***/

/*** Function Grouping: functions related to directory rename detection ***/

/// `struct collision_info`
#[derive(Default)]
struct CollisionInfo {
    source_files: BTreeSet<Vec<u8>>,
    reported_already: bool,
}

type Collisions = HashMap<Vec<u8>, CollisionInfo>;

/// Return a new string that replaces the beginning portion (which matches
/// `old_dir`), with `new_dir`.
/// NOTE:
///   Caller must ensure that old_path starts with old_dir + '/'.
fn apply_dir_rename(old_dir: &[u8], new_dir: &[u8], old_path: &[u8]) -> Vec<u8> {
    // If someone renamed/merged a subdirectory into the root
    // directory (e.g. 'some/subdir' -> ''), then we want to
    // avoid returning
    //     '' + '/filename'
    // as the rename; we need to advance past the '/' character.
    let oldlen = old_dir.len() + usize::from(new_dir.is_empty());
    [new_dir, &old_path[oldlen..]].concat()
}

/// The old and the new name of the innermost directory of `path` that was
/// renamed.
fn check_dir_renamed<'p>(path: &'p [u8], dir_renames: &StrMap<Vec<u8>>) -> Option<(&'p [u8], Vec<u8>)> {
    std::iter::successors(split_dir(path), |(dir, _)| split_dir(dir))
        .find_map(|(dir, _)| Some((dir, dir_renames.get(dir)?.clone())))
}

fn compute_collisions(dir_renames: &StrMap<Vec<u8>>, pairs: &DiffQueue) -> Collisions {
    let mut collisions = Collisions::new();
    if dir_renames.is_empty() {
        return collisions;
    }
    // Multiple files can be mapped to the same path due to directory
    // renames done by the other side of history.  Since that other
    // side of history could have merged multiple directories into one,
    // if our side of history added the same file basename to each of
    // those directories, then all N of them would get implicitly
    // renamed by the directory rename detection into the same path,
    // and we'd get an add/add/.../add conflict, and all those adds
    // from *this* side of history.  This is not representable in the
    // index, and users aren't going to easily be able to make sense of
    // it.  So we need to provide a good warning about what's
    // happening, and fall back to no-directory-rename detection
    // behavior for those paths.
    //
    // See testcases 9e and all of section 5 from t6423 for examples.
    for pair in pairs {
        if !matches!(pair.status.get(), DIFF_STATUS_ADDED | DIFF_STATUS_RENAMED) {
            continue;
        }
        let path = pair.two.path();
        let Some((old_dir, new_dir)) = check_dir_renamed(&path, dir_renames) else { continue };
        let new_path = apply_dir_rename(old_dir, &new_dir, &path);
        collisions.entry(new_path).or_default().source_files.insert(path.to_vec());
    }
    collisions
}

impl Merge<'_> {
    fn path_in_way(&self, path: &[u8], side_mask: u32, p: &DiffFilepair) -> bool {
        let Some(&at) = self.p.paths.get(path) else { return false };
        let mi = &self.p.infos[at];
        if mi.clean {
            return true;
        }
        let ci = mi.ci();
        side_mask & (ci.filemask | ci.dirmask) != 0
            // See testcases 12[npq] of t6423 for this next condition
            || ci.filemask & 0x01 != 0 && p.one.path()[..] != *path
    }

    /// See if there is a directory rename for path, and if there are any file
    /// level conflicts on the given side for the renamed location.  If there is
    /// a rename and there are no conflicts, return the new name.
    fn handle_path_level_conflicts(
        &mut self,
        path: &[u8],
        side: usize,
        p: &DiffFilepair,
        rename: (&[u8], &[u8]),
        collisions: &mut Collisions,
    ) -> Option<Vec<u8>> {
        let new_path = apply_dir_rename(rename.0, rename.1, path);

        // The caller needs to have ensured that it has pre-populated
        // collisions with all paths that map to new_path.  Do a quick check
        // to ensure that's the case.
        let Some(c_info) = collisions.get_mut(&new_path) else { BUG!("c_info is NULL") };

        // Check for one-sided add/add/.../add conflicts, i.e.
        // where implicit renames from the other side doing
        // directory rename(s) can affect this side of history
        // to put multiple paths into the same location.  Warn
        // and bail on directory renames for such paths.
        if c_info.reported_already {
            return None;
        }
        let collision_paths = join_separated(&c_info.source_files, b", ");
        let (type_, msg) = if self.path_in_way(&new_path, 1 << side, p) {
            (
                ConflictDirRenameFileInWay,
                xstrfmt!(
                    _("CONFLICT (implicit dir rename): Existing file/dir at {} in the way of implicit directory \
                     rename(s) putting the following path(s) there: {}."),
                    b(&new_path),
                    b(&collision_paths)
                ),
            )
        } else if c_info.source_files.len() > 1 {
            (
                ConflictDirRenameCollision,
                xstrfmt!(
                    _("CONFLICT (implicit dir rename): Cannot map more than one path to {}; implicit directory \
                     renames tried to put these paths there: {}"),
                    b(&new_path),
                    b(&collision_paths)
                ),
            )
        } else {
            return Some(new_path);
        };
        c_info.reported_already = true;
        let paths: Vec<&[u8]> =
            std::iter::once(&new_path[..]).chain(c_info.source_files.iter().map(|p| &p[..])).collect();
        self.path_msg(type_, &paths, msg);
        None
    }

    fn get_provisional_directory_renames(&mut self, side: usize, clean: &mut bool) {
        // Collapse
        //    dir_rename_count: old_directory -> {new_directory -> count}
        // down to
        //    dir_renames: old_directory -> best_new_directory
        // where best_new_directory is the one with the unique highest count.
        let mut split = Vec::new();
        let RenameInfo { dir_rename_count, dir_renames, .. } = &mut self.p.renames;
        for (source_dir, counts) in dir_rename_count[side].iter() {
            let (mut max, mut bad_max) = (0, 0);
            let mut best: &[u8] = b"";
            for (target_dir, &count) in counts.iter() {
                if count == max {
                    bad_max = max;
                } else if count > max {
                    max = count;
                    best = target_dir;
                }
            }
            if max == 0 {
                continue;
            }
            if bad_max == max {
                split.push(source_dir.to_vec());
            } else {
                dir_renames[side].put(source_dir, best.to_vec());
            }
        }
        for source_dir in split {
            let msg = xstrfmt!(
                _("CONFLICT (directory rename split): Unclear where to rename {} to; it was renamed to multiple \
                 other directories, with no destination getting a majority of the files."),
                b(&source_dir)
            );
            self.path_msg(ConflictDirRenameSplit, &[&source_dir], msg);
            *clean = false;
        }
    }

    fn handle_directory_level_conflicts(&mut self) {
        let [_, side1_dir_renames, side2_dir_renames] = &mut self.p.renames.dir_renames;
        for dir in side1_dir_renames.collect_keys() {
            if side2_dir_renames.remove(&dir).is_some() {
                side1_dir_renames.remove(&dir);
            }
        }
    }

    fn check_for_directory_rename(
        &mut self,
        path: &[u8],
        side: usize,
        p: &DiffFilepair,
        dir_renames: &[StrMap<Vec<u8>>; 3],
        collisions: &mut [Collisions; 3],
        clean_merge: &mut bool,
    ) -> Option<Vec<u8>> {
        let other_side = 3 - side;

        // Cases where we don't have or don't want a directory rename for
        // this path.
        if collisions[other_side].contains_key(path) {
            return None;
        }
        let (old_dir, new_dir) = check_dir_renamed(path, &dir_renames[other_side])?;

        // This next part is a little weird.  We do not want to do an
        // implicit rename into a directory we renamed on our side, because
        // that will result in a spurious rename/rename(1to2) conflict.  An
        // example:
        //   Base commit: dumbdir/afile, otherdir/bfile
        //   Side 1:      smrtdir/afile, otherdir/bfile
        //   Side 2:      dumbdir/afile, dumbdir/bfile
        // Here, while working on Side 1, we could notice that otherdir was
        // renamed/merged to dumbdir, and change the diff_filepair for
        // otherdir/bfile into a rename into dumbdir/bfile.  However, Side
        // 2 will notice the rename from dumbdir to smrtdir, and do the
        // transitive rename to move it from dumbdir/bfile to
        // smrtdir/bfile.  That gives us bfile in dumbdir vs being in
        // smrtdir, a rename/rename(1to2) conflict.  We really just want
        // the file to end up in smrtdir.  And the way to achieve that is
        // to not let Side1 do the rename to dumbdir, since we know that is
        // the source of one of our directory renames.
        //
        // That's why the renames of our side are excluded here.
        //
        // As it turns out, this also prevents N-way transient rename
        // confusion; See testcases 9c and 9d of t6423.
        if dir_renames[side].contains(&new_dir) {
            let msg = xstrfmt!(
                _("WARNING: Avoiding applying {} -> {} rename to {}, because {} itself was renamed."),
                b(old_dir),
                b(&new_dir),
                b(path),
                b(&new_dir)
            );
            self.path_msg(InfoDirRenameSkippedDueToRerename, &[old_dir, path, &new_dir], msg);
            return None;
        }

        let new_path = self.handle_path_level_conflicts(path, side, p, (old_dir, &new_dir), &mut collisions[side]);
        *clean_merge &= new_path.is_some();
        new_path
    }

    fn apply_directory_rename_modifications(&mut self, pair: &DiffFilepair, new_path: &[u8]) {
        // The basic idea is to get the conflict_info from opt->priv->paths
        // at old path, and insert it into new_path; basically just this:
        //     ci = strmap_get(&opt->priv->paths, old_path);
        //     strmap_remove(&opt->priv->paths, old_path, 0);
        //     strmap_put(&opt->priv->paths, new_path, ci);
        // However, there are some factors complicating this:
        //     - opt->priv->paths may already have an entry at new_path
        //     - Each ci tracks its containing directory, so we need to
        //       update that
        //     - opt->priv->paths must hold the parent directories of any
        //       entries that are added.  So, if this directory rename
        //       causes entirely new directories, we must recursively add
        //       parent directories.
        //     - For each parent directory added to opt->priv->paths, we
        //       also need to get its parent directory stored in its
        //       conflict_info->merged.directory_name.
        let none = VersionInfo::none(self.repo);
        let old_path = pair.two.path();
        let Some(&(mut at)) = self.p.paths.get(&old_path) else { BUG!("unknown path '{}'", b(&old_path)) };
        self.info(at).verify_ci();
        let filemask = self.ci(at).filemask;
        let basename_offset = |parent: &[u8]| if parent.is_empty() { 0 } else { parent.len() + 1 };

        // Find parent directories missing from opt->priv->paths
        let mut dirs_to_insert = Vec::new();
        let mut parent = split_dir(new_path);
        while let Some((dir, _)) = parent.filter(|(dir, _)| !self.p.paths.contains(dir)) {
            // Record this is one of the directories we need to insert
            dirs_to_insert.push(dir);
            parent = split_dir(dir);
        }
        let mut parent_name: Rc<[u8]> = parent.map_or(&b""[..], |(dir, _)| dir).into();

        // Traverse dirs_to_insert and insert them into opt->priv->paths
        for &cur_dir in dirs_to_insert.iter().rev() {
            let empty: Rc<[u8]> = Rc::from(&b""[..]);
            let dir_at = self.add_info(MergedInfo {
                result: none,
                is_null: false,
                clean: false,
                basename_offset: basename_offset(&parent_name),
                directory_name: parent_name,
                ci: Some(Box::new(ConflictInfo {
                    stages: [none; 3],
                    pathnames: [empty.clone(), empty.clone(), empty],
                    df_conflict: false,
                    path_conflict: false,
                    filemask: 0,
                    dirmask: filemask,
                    match_mask: 0,
                })),
            });
            self.p.paths.put(cur_dir, dir_at);
            parent_name = cur_dir.into();
        }

        let dirmask = self.ci(at).dirmask;
        assert!(matches!(filemask, 2 | 4));
        assert!(matches!(dirmask, 0 | 1));
        if dirmask == 0 {
            self.p.paths.remove(&old_path);
        } else {
            // This file exists on one side, but we still had a directory
            // at the old location that we can't remove until after
            // processing all paths below it.  So, make a copy of ci in
            // new_ci and only put the file information into it.
            let mut new_info = self.info(at).clone();
            let new_ci = new_info.ci_mut();
            assert!(new_ci.match_mask == 0);
            new_ci.dirmask = 0;
            new_ci.stages[1] = none;

            // Now that we have the file information in new_ci, make sure
            // ci only has the directory information.
            let ci = self.ci(at);
            ci.filemask = 0;
            for i in 0..3 {
                if ci.dirmask & 1 << i == 0 {
                    // zero out any entries related to files
                    ci.stages[i] = none;
                }
            }
            self.info(at).clean = true;

            // Now we want to focus on new_ci, so reassign ci to it.
            at = self.add_info(new_info);
        }

        let side = filemask as usize >> 1;
        let (branch_with_new_path, branch_with_dir_rename) = (self.branch(side), self.branch(3 - side));

        // Now, finally update ci and stick it into opt->priv->paths
        let mi = self.info(at);
        mi.basename_offset = basename_offset(&parent_name);
        mi.directory_name = parent_name;
        if let Some(&new_at) = self.p.paths.get(new_path) {
            let ci = self.ci(at);
            let (pathname, stage) = (ci.pathnames[side].clone(), ci.stages[side]);

            // A few sanity checks
            self.info(new_at).verify_ci();
            let new_ci = self.ci(new_at);
            assert!(new_ci.filemask & filemask == 0);

            // Copy stuff from ci into new_ci
            new_ci.filemask |= filemask;
            if new_ci.dirmask != 0 {
                new_ci.df_conflict = true;
            }
            new_ci.pathnames[side] = pathname;
            new_ci.stages[side] = stage;
            at = new_at;
        } else {
            // Place ci back into opt->priv->paths, but at new_path
            self.p.paths.put(new_path, at);
        }

        let added = pair.status.get() == DIFF_STATUS_ADDED;
        let source = pair.one.path().to_vec();
        let (source, old, new) = (b(&source), b(&old_path), b(new_path));
        let (with_new_path, with_dir_rename) = (b(&branch_with_new_path), b(&branch_with_dir_rename));
        let (type_, msg) = if self.opt.detect_directory_renames == MergeDirectoryRenames::True {
            // Notify user of updated path
            let msg = if added {
                tr!(
                    "Path updated: {} added in {} inside a directory that was renamed in {}; moving it to {}.",
                    old,
                    with_new_path,
                    with_dir_rename,
                    new
                )
            } else {
                tr!(
                    "Path updated: {} renamed to {} in {}, inside a directory that was renamed in {}; moving it to {}.",
                    source,
                    old,
                    with_new_path,
                    with_dir_rename,
                    new
                )
            };
            (InfoDirRenameApplied, msg.0)
        } else {
            // opt->detect_directory_renames has the value
            // MERGE_DIRECTORY_RENAMES_CONFLICT, so mark these as conflicts.
            self.ci(at).path_conflict = true;
            let msg = if added {
                tr!(
                    "CONFLICT (file location): {} added in {} inside a directory that was renamed in {}, \
                     suggesting it should perhaps be moved to {}.",
                    old,
                    with_new_path,
                    with_dir_rename,
                    new
                )
            } else {
                tr!(
                    "CONFLICT (file location): {} renamed to {} in {}, inside a directory that was renamed in {}, \
                     suggesting it should perhaps be moved to {}.",
                    source,
                    old,
                    with_new_path,
                    with_dir_rename,
                    new
                )
            };
            (ConflictDirRenameSuggested, msg.0)
        };
        self.path_msg(type_, &[new_path, &old_path], msg);

        // Finally, record the new location.
        *pair.two.path.borrow_mut() = new_path.into();
    }

    /*** Function Grouping: functions related to regular rename detection ***/

    /// Returns -1 for errors and otherwise whether everything was clean.
    fn process_renames(&mut self, renames: &DiffQueue) -> i32 {
        let mut clean_merge = 1;
        let mut queue = renames.iter().peekable();
        while let Some(pair) = queue.next() {
            let (oldpath, newpath) = (pair.one.path(), pair.two.path());
            let old_at = self.p.paths.get(&oldpath).copied();
            let new_at = self.p.paths.get(&newpath).copied();

            // Directory renames can result in rename-to-self; the code
            // below assumes we have A->B with different A & B, and tries
            // to move all entries to path B.  If A & B are the same path,
            // the logic can get confused, so skip further processing when
            // A & B are already the same path.
            if oldpath == newpath && old_at.is_some() {
                continue;
            }

            // If pair->one->path isn't in opt->priv->paths, that means
            // that either directory rename detection removed that
            // path, or a parent directory of oldpath was resolved and
            // we don't even need the rename; in either case, we can
            // skip it.  If oldinfo->merged.clean, then the other side
            // of history had no changes to oldpath and we don't need
            // the rename and can skip it.
            let Some(old_at) = old_at.filter(|&at| !self.p.infos[at].clean) else { continue };

            if let Some(other) = queue.next_if(|other| other.one.path() == oldpath) {
                // Handle rename/rename(1to2) or rename/rename(1to1)
                let pathnames = [oldpath.clone(), newpath, other.two.path()];
                let [base, side1, side2] = self.verified(&pathnames);
                if pathnames[1] == pathnames[2] {
                    // Both sides renamed the same way
                    let stage = self.ci(base).stages[0];
                    let ci = self.ci(side1);
                    ci.stages[0] = stage;
                    ci.filemask |= 1 << MERGE_BASE;
                    // Mark base as resolved by removal
                    self.resolve_by_removal(base);

                    // Disable remembering renames optimization;
                    // rename/rename(1to1) is incredibly rare, and
                    // just disabling the optimization is easier
                    // than purging cached_pairs,
                    // cached_target_names, and dir_rename_counts.
                    self.p.renames.merge_trees = None;

                    // We handled both renames
                    continue;
                }

                // This is a rename/rename(1to2)
                let stages = [self.ci(base).stages[0], self.ci(side1).stages[1], self.ci(side2).stages[2]];
                let extra_marker_size = 1 + 2 * self.p.call_depth;
                let Some((clean, merged)) =
                    self.handle_content_merge(&oldpath, stages, &pathnames, extra_marker_size, true)
                else {
                    return -1;
                };
                clean_merge = i32::from(clean);
                // If the merge failed with the version of the first side,
                // we were attempting to merge a binary blob.
                //
                // Since we can't merge binaries,
                // handle_content_merge() just takes one
                // side.  But we don't want to copy the
                // contents of one side to both paths.  We
                // use the contents of side1 for
                // side1->stages, let's use the contents of
                // side2 for side2->stages below.
                let was_binary_blob = !clean && merged == stages[1];
                let (ci1, ci2) = (merged, if was_binary_blob { stages[2] } else { merged });
                self.ci(side1).stages[1] = ci1;
                self.ci(side2).stages[2] = ci2;

                // TODO: For renames we normally remove the path at the
                // old name.  It would thus seem consistent to do the
                // same for rename/rename(1to2) cases, but we haven't
                // done so traditionally and a number of the regression
                // tests now encode an expectation that the file is
                // left there at stage 1.  If we ever decide to change
                // this, mark base as resolved by removal here
                // and remove the setting of base->path_conflict.
                for at in [base, side1, side2] {
                    self.ci(at).path_conflict = true;
                }
                let msg = xstrfmt!(
                    _("CONFLICT (rename/rename): {} renamed to {} in {} and to {} in {}."),
                    b(&pathnames[0]),
                    b(&pathnames[1]),
                    b(&self.opt.branch1),
                    b(&pathnames[2]),
                    b(&self.opt.branch2)
                );
                self.path_msg(ConflictRenameRename, &[&pathnames[0], &pathnames[1], &pathnames[2]], msg);
                continue; // We handled both renames
            }

            let Some(new_at) = new_at else { BUG!("unknown path '{}'", b(&newpath)) };
            self.info(old_at).verify_ci();
            self.info(new_at).verify_ci();
            let target_index = usize::from(pair.score.get()); // from collect_renames()
            assert!(matches!(target_index, MERGE_SIDE1 | MERGE_SIDE2));
            let other_source_index = 3 - target_index;
            let old_sidemask = 1 << other_source_index; // 2 or 4
            let (old_stages, old_filemask) = (self.ci(old_at).stages, self.ci(old_at).filemask);
            let source_deleted = old_filemask == 1;
            let mut collision = self.ci(new_at).filemask & old_sidemask != 0;
            let type_changed = !source_deleted
                && (old_stages[other_source_index].kind() == S_IFREG)
                    != (self.ci(new_at).stages[target_index].kind() == S_IFREG);
            if type_changed && collision {
                // special handling so later blocks can handle this...
                //
                // if type_changed && collision are both true, then this
                // was really a double rename, but one side wasn't
                // detected due to lack of break detection.  I.e.
                // something like
                //    orig: has normal file 'foo'
                //    side1: renames 'foo' to 'bar', adds 'foo' symlink
                //    side2: renames 'foo' to 'bar'
                // In this case, the foo->bar rename on side1 won't be
                // detected because the new symlink named 'foo' is
                // there and we don't do break detection.  But we detect
                // this here because we don't want to merge the content
                // of the foo symlink with the foo->bar file, so we
                // have some logic to handle this special case.  The
                // easiest way to do that is make 'bar' on side1 not
                // be considered a colliding file but the other part
                // of a normal rename.  If the file is very different,
                // well we're going to get content merge conflicts
                // anyway so it doesn't hurt.  And if the colliding
                // file also has a different type, that'll be handled
                // by the content merge logic in process_entry() too.
                //
                // See also t6430, 'rename vs. rename/symlink'
                collision = false;
            }
            assert!(source_deleted || old_filemask & old_sidemask != 0 || oldpath == newpath);

            // Need to check for special types of rename conflicts...
            let rename_delete = |merge: &mut Self| {
                merge.ci(new_at).path_conflict = true;
                let msg = xstrfmt!(
                    _("CONFLICT (rename/delete): {} renamed to {} in {}, but deleted in {}."),
                    b(&oldpath),
                    b(&newpath),
                    b(&merge.branch(target_index)),
                    b(&merge.branch(other_source_index))
                );
                merge.path_msg(ConflictRenameDelete, &[&newpath, &oldpath], msg);
            };
            if collision && !source_deleted {
                // collision: rename/add or rename/rename(2to1)
                let mut pathnames = [oldpath.clone(), oldpath.clone(), oldpath.clone()];
                pathnames[target_index] = newpath.clone();
                let [base, side1, side2] = self.verified(&pathnames);
                let stages = [self.ci(base).stages[0], self.ci(side1).stages[1], self.ci(side2).stages[2]];
                let extra_marker_size = 1 + 2 * self.p.call_depth;
                let Some((clean, merged)) =
                    self.handle_content_merge(&oldpath, stages, &pathnames, extra_marker_size, true)
                else {
                    return -1;
                };
                self.ci(new_at).stages[target_index] = merged;
                if !clean {
                    let msg = xstrfmt!(
                        _("CONFLICT (rename involved in collision): rename of {} -> {} has content conflicts AND \
                         collides with another path; this may result in nested conflict markers."),
                        b(&oldpath),
                        b(&newpath)
                    );
                    self.path_msg(ConflictRenameCollides, &[&newpath, &oldpath], msg);
                }
            } else if collision {
                // rename/add/delete or rename/rename(2to1)/delete:
                // since oldpath was deleted on the side that didn't
                // do the rename, there's not much of a content merge
                // we can do for the rename.  oldinfo->merged.is_null
                // was already set, so we just leave things as-is so
                // they look like an add/add conflict.
                rename_delete(self);
            } else {
                // a few different cases...start by copying the
                // existing stage(s) from oldinfo over the newinfo
                // and update the pathname(s).
                let newinfo = self.ci(new_at);
                newinfo.stages[0] = old_stages[0];
                newinfo.filemask |= 1 << MERGE_BASE;
                newinfo.pathnames[0] = oldpath.clone();
                if type_changed {
                    // rename vs. typechange
                    // Mark the original as resolved by removal
                    let none = VersionInfo::none(self.repo);
                    let oldinfo = self.ci(old_at);
                    oldinfo.stages[0] = none;
                    oldinfo.filemask &= 0x06;
                } else if source_deleted {
                    // rename/delete
                    rename_delete(self);
                } else {
                    // normal rename
                    newinfo.stages[other_source_index] = old_stages[other_source_index];
                    newinfo.filemask |= old_sidemask;
                    newinfo.pathnames[other_source_index] = oldpath.clone();
                }
            }

            if !type_changed {
                // Mark the original as resolved by removal
                self.resolve_by_removal(old_at);
            }
        }
        clean_merge
    }

    /// The entries of the paths, which are not clean.
    fn verified(&self, paths: &[Rc<[u8]>; 3]) -> [usize; 3] {
        [0, 1, 2].map(|i| {
            let Some(&at) = self.p.paths.get(&paths[i]) else { BUG!("unknown path '{}'", b(&paths[i])) };
            self.p.infos[at].verify_ci();
            at
        })
    }

    fn resolve_by_removal(&mut self, at: usize) {
        let mi = self.info(at);
        mi.is_null = true;
        mi.clean = true;
    }

    /// Call diffcore_rename() to update deleted/added pairs into rename pairs
    fn detect_regular_renames(&mut self, side: usize) -> bool {
        let renames = &mut self.p.renames;
        renames.prune_cached_from_relevant(side);
        if !renames.possible_side_renames(side) {
            // No rename detection needed for this side, but we still need
            // to make sure 'adds' are marked correctly in case the other
            // side had directory renames.
            resolve_diffpair_statuses(&renames.pairs[side]);
            return false;
        }

        renames.dir_rename_count[side].partial_clear();
        let mut diff_opts = DiffOptions::new(self.repo);
        diff_opts.flags.recursive = true;
        diff_opts.flags.rename_empty = false;
        diff_opts.detect_rename = DIFF_DETECT_RENAME;
        diff_opts.rename_limit = if self.opt.rename_limit <= 0 { 7000 } else { self.opt.rename_limit };
        diff_opts.rename_score = self.opt.rename_score;
        diff_opts.show_rename_progress = self.opt.show_rename_progress;
        diff_opts.output_format = DIFF_FORMAT_NO_OUTPUT;
        diff_setup_done(&mut diff_opts);

        diff_opts.queue = std::mem::take(&mut renames.pairs[side]);
        trace2::region_enter("diff", "diffcore_rename", Some(self.repo));
        diffcore_rename_extended(
            &mut diff_opts,
            RenameHints {
                relevant_sources: Some(&mut renames.relevant_sources[side]),
                dirs_removed: Some(&mut renames.dirs_removed[side]),
                dir_rename_count: Some(&mut renames.dir_rename_count[side]),
                cached_pairs: Some(&renames.cached_pairs[side]),
            },
        );
        trace2::region_leave("diff", "diffcore_rename", Some(self.repo));
        renames.pairs[side] = std::mem::take(&mut diff_opts.queue);
        resolve_diffpair_statuses(&renames.pairs[side]);

        if diff_opts.needed_rename_limit > 0 {
            renames.redo_after_renames = Redo::No;
        }
        renames.needed_limit = renames.needed_limit.max(diff_opts.needed_rename_limit);

        diff_opts.output_format = DIFF_FORMAT_NO_OUTPUT;
        diff_flush(&mut diff_opts);
        true
    }

    fn use_cached_pairs(&mut self, side: usize) {
        // Add to side_pairs all entries from renames->cached_pairs[side_index].
        // (Info in cached_irrelevant[side_index] is not relevant here.)
        let RenameInfo { cached_pairs, pairs, .. } = &mut self.p.renames;
        for (old_name, new_name) in cached_pairs[side].iter() {
            // If this is a rename and the target path is either
            // absent from opt->priv->paths (because a parent
            // directory was trivially resolved) or already cleanly
            // resolved (e.g. all three sides agree on its content),
            // the cached rename is irrelevant for this commit.
            // Skip it here rather than in process_renames() to
            // preserve the ability to catch bugs
            // for non-cached renames (see 979ee83e8a90 (merge-ort:
            // fix corner case recursive submodule/directory conflict
            // handling, 2025-12-29) for an example of a bug that
            // assertion caught).  The rename remains in cached_pairs
            // for use in subsequent commits.
            if let Some(new_name) = new_name
                && self.p.paths.get(new_name).is_none_or(|&at| self.p.infos[at].clean)
            {
                continue;
            }

            // We don't care about oid/mode, only filenames and status
            let one = DiffFilespec::new(old_name);
            let two = DiffFilespec::new(new_name.as_deref().unwrap_or(old_name));
            let pair = diff_queue(&mut pairs[side], one, two);
            pair.status.set(if new_name.is_some() { DIFF_STATUS_RENAMED } else { DIFF_STATUS_DELETED });
        }
    }

    /// Get information of all renames which occurred in 'side_pairs', making use
    /// of any implicit directory renames of the other side (also making use of
    /// implicit directory renames of this side as needed by
    /// check_for_directory_rename()).  Add all (updated) renames into result.
    fn collect_renames(
        &mut self,
        result: &mut DiffQueue,
        side: usize,
        collisions: &mut [Collisions; 3],
        dir_renames: &[StrMap<Vec<u8>>; 3],
    ) -> bool {
        let mut clean = true;
        for p in std::mem::take(&mut self.p.renames.pairs[side]) {
            let status = p.status.get();
            if !matches!(status, DIFF_STATUS_ADDED | DIFF_STATUS_RENAMED) {
                self.p.renames.possibly_cache_new_pair(&p, side, None);
                continue;
            }
            if self.opt.detect_directory_renames == MergeDirectoryRenames::None && status == DIFF_STATUS_RENAMED {
                self.p.renames.possibly_cache_new_pair(&p, side, None);
            } else {
                // Some only with directory renames
                let new_path =
                    self.check_for_directory_rename(&p.two.path(), side, &p, dir_renames, collisions, &mut clean);
                self.p.renames.possibly_cache_new_pair(&p, side, new_path.as_deref());
                if status != DIFF_STATUS_RENAMED && new_path.is_none() {
                    continue;
                }
                if let Some(new_path) = new_path {
                    self.apply_directory_rename_modifications(&p, &new_path);
                }
            }

            // p->score comes back from diffcore_rename_extended() with
            // the similarity of the renamed file.  The similarity was
            // used to determine that the two files were related and
            // are a rename, which we have already used, but beyond
            // that we have no use for the similarity.  So p->score is
            // now irrelevant.  However, process_renames() will need to
            // know which side of the merge this rename was associated
            // with, so overwrite p->score with that value.
            p.score.set(side as u16);
            result.push(p);
        }
        clean
    }

    /// Returns whether everything was clean.
    fn detect_and_process_renames(&mut self) -> bool {
        let mut clean = true;
        let repo = self.repo;
        let renames = &mut self.p.renames;
        if !renames.possible_renames() {
            renames.pairs = Default::default();
            return clean;
        }
        if self.opt.detect_renames == 0 {
            renames.redo_after_renames = Redo::No;
            renames.cached_pairs_valid_side = ValidSide::Neither;
            renames.pairs = Default::default();
            return clean;
        }

        trace2::region_enter("merge", "regular renames", Some(repo));
        let mut detection_run = self.detect_regular_renames(MERGE_SIDE1);
        detection_run |= self.detect_regular_renames(MERGE_SIDE2);
        let renames = &mut self.p.renames;
        if renames.needed_limit != 0 {
            renames.cached_pairs_valid_side = ValidSide::Neither;
            renames.redo_after_renames = Redo::No;
        }
        if renames.redo_after_renames != Redo::No && detection_run {
            // Cache the renames, we found
            for side in MERGE_SIDE1..=MERGE_SIDE2 {
                for p in std::mem::take(&mut renames.pairs[side]) {
                    renames.possibly_cache_new_pair(&p, side, None);
                }
            }

            // Restart the merge with the cached renames
            renames.redo_after_renames = Redo::Done;
            trace2::region_leave("merge", "regular renames", Some(repo));
            return clean;
        }
        self.use_cached_pairs(MERGE_SIDE1);
        self.use_cached_pairs(MERGE_SIDE2);
        trace2::region_leave("merge", "regular renames", Some(repo));

        trace2::region_enter("merge", "directory renames", Some(repo));
        if self.p.call_depth == 0 && self.opt.detect_directory_renames != MergeDirectoryRenames::None {
            self.get_provisional_directory_renames(MERGE_SIDE1, &mut clean);
            self.get_provisional_directory_renames(MERGE_SIDE2, &mut clean);
            self.handle_directory_level_conflicts();
        }

        // Not needed anymore afterwards
        let dir_renames = std::mem::take(&mut self.p.renames.dir_renames);
        let mut combined = DiffQueue::new();
        let mut collisions = [0, 1, 2].map(|side| match side {
            MERGE_BASE => Collisions::new(),
            _ => compute_collisions(&dir_renames[3 - side], &self.p.renames.pairs[side]),
        });
        for side in MERGE_SIDE1..=MERGE_SIDE2 {
            clean &= self.collect_renames(&mut combined, side, &mut collisions, &dir_renames);
        }
        combined.sort_by_key(|p| p.one.path());
        trace2::region_leave("merge", "directory renames", Some(repo));

        trace2::region_enter("merge", "process renames", Some(repo));
        // As upstream, errors do not count here.
        clean &= self.process_renames(&combined) != 0;
        trace2::region_leave("merge", "process renames", Some(repo));
        clean
    }
}

impl RenameInfo {
    fn possible_side_renames(&self, side: usize) -> bool {
        !self.pairs[side].is_empty() && !self.relevant_sources[side].is_empty()
    }

    fn possible_renames(&self) -> bool {
        self.possible_side_renames(1)
            || self.possible_side_renames(2)
            || !self.cached_pairs[1].is_empty()
            || !self.cached_pairs[2].is_empty()
    }

    fn prune_cached_from_relevant(&mut self, side: usize) {
        // Reason for this function described in add_pair()

        // Remove from relevant_sources all entries in cached_pairs[side]
        for path in self.cached_pairs[side].keys() {
            self.relevant_sources[side].remove(path);
        }
        // Remove from relevant_sources all entries in cached_irrelevant[side]
        for path in self.cached_irrelevant[side].keys() {
            self.relevant_sources[side].remove(path);
        }
    }

    fn cache_new_pair(&mut self, side: usize, old_path: &[u8], new_path: &[u8], had_old_value: bool) {
        let old_value = self.cached_pairs[side].put(old_path, Some(new_path.to_vec()));
        self.cached_target_names[side].insert(new_path.to_vec());
        assert!(had_old_value || old_value.flatten().is_none());
    }

    fn possibly_cache_new_pair(&mut self, p: &DiffFilepair, side: usize, new_path: Option<&[u8]>) {
        let old_path = p.one.path();
        if new_path.is_none() {
            match self.relevant_sources[side].get(&old_path) {
                Some(FileRenameRelevance::NoMore) => {
                    assert!(p.status.get() == DIFF_STATUS_DELETED);
                    self.cached_irrelevant[side].add(&old_path);
                    return;
                }
                None => return,
                Some(_) => {}
            }
        }
        // Directory renames happen on the other side of history from
        // the side that adds new files to the old directory.
        let dir_renamed_side = 3 - side;
        let target = p.two.path();
        match (p.status.get(), new_path) {
            // If we already had this delete, we'll just set it's value
            // again, so no harm.
            (DIFF_STATUS_DELETED, _) => _ = self.cached_pairs[side].put(&old_path, None),
            (DIFF_STATUS_RENAMED, None) => self.cache_new_pair(side, &old_path, &target, true),
            (DIFF_STATUS_RENAMED, Some(new_path)) => {
                self.cache_new_pair(dir_renamed_side, &target, new_path, false);
                self.cache_new_pair(side, &old_path, new_path, true);
            }
            (DIFF_STATUS_ADDED, Some(new_path)) => self.cache_new_pair(dir_renamed_side, &target, new_path, false),
            _ => {}
        }
    }
}

/// A simplified version of diff_resolve_rename_copy()
fn resolve_diffpair_statuses(queue: &DiffQueue) {
    for p in queue {
        p.status.set(if !p.one.valid() {
            DIFF_STATUS_ADDED
        } else if !p.two.valid() {
            DIFF_STATUS_DELETED
        } else if p.renamed_pair.get() {
            DIFF_STATUS_RENAMED
        } else {
            0 // undecided
        });
    }
}

/*** Function Grouping: functions related to process_entries() ***/

/// Here we only care that entries for directories appear adjacent
/// to and before files underneath the directory.  We can achieve
/// that by pretending to add a trailing slash to every file and
/// then sorting.  In other words, we do not want the natural
/// sorting of
///     foo
///     foo.txt
///     foo/bar
/// Instead, we want "foo" to sort as though it were "foo/", so that
/// we instead get
///     foo.txt
///     foo
///     foo/bar
///
/// If this unusual "sort as though '/' were appended" perplexes
/// you, perhaps it will help to note that this is not the final
/// sort.  write_tree() will sort again without the trailing slash
/// magic, but just on paths immediately under a given tree.
fn sort_dirs_next_to_their_children(one: &[u8], two: &[u8]) -> Ordering {
    let len = one.iter().zip(two).take_while(|(a, b)| a == b).count();
    let next = |path: &[u8]| path.get(len).copied().unwrap_or(b'/');
    // If the bytes are the same, one is a leading directory of the other
    next(one).cmp(&next(two)).then_with(|| one.len().cmp(&two.len()))
}

/// `struct directory_versions`
#[derive(Default)]
struct DirectoryVersions {
    /// list of (basename -> position of its info)
    ///
    /// The basenames are in reverse lexicographic order of full pathnames,
    /// as processed in process_entries().  This puts all entries within
    /// a directory together, and covers the directory itself after
    /// everything within it, allowing us to write subtrees before needing
    /// to record information for the tree itself.
    versions: Vec<(Vec<u8>, usize)>,

    /// list of (full relative path directories -> integer offsets)
    ///
    /// Since versions contains basenames from files in multiple different
    /// directories, we need to know which entries in versions correspond
    /// to which directories.  Values of e.g.
    ///     ""             0
    ///     src            2
    ///     src/moduleA    5
    /// Would mean that entries 0-1 of versions are files in the toplevel
    /// directory, entries 2-4 are files under src/, and the remaining
    /// entries starting at index 5 are files under src/moduleA/.
    ///
    /// The last one is the directory that the previously processed file was
    /// found in, `last_directory` in C.
    offsets: Vec<(Rc<[u8]>, usize)>,
}

/// The bytes of a tree with these entries, which it sorts.
fn sorted_tree(infos: &[MergedInfo], versions: &mut [(Vec<u8>, usize)]) -> Vec<u8> {
    // No need for a stable sort -- filenames must be unique
    versions.sort_unstable_by(|(a, a_at), (b, b_at)| {
        base_name_compare(a, infos[*a_at].result.mode, b, infos[*b_at].result.mode)
    });
    let mut buf = Vec::new();
    for (name, at) in versions {
        let version = &infos[*at].result;
        append_tree_entry(&mut buf, version.mode, name, &version.oid);
    }
    buf
}

impl Merge<'_> {
    fn read_oid(&mut self, oid: &ObjectId, path: &[u8]) -> Option<Vec<u8>> {
        let (type_, msg) = match self.repo.objects().read_object(oid) {
            Some((ObjectType::Blob, buf)) => return Some(buf),
            None => (ErrorObjectReadFailed, xstrfmt!(_("error: cannot read object {}"), oid)),
            Some(_) => (ErrorObjectNotABlob, xstrfmt!(_("error: object {} is not a blob"), oid)),
        };
        self.path_msg(type_, &[path], msg);
        None
    }

    fn blob_unchanged(&mut self, base: &VersionInfo, side: &VersionInfo, path: &[u8]) -> bool {
        let idx = self.attr_index();
        if base.mode != side.mode {
            return false;
        }
        if base.oid == side.oid {
            return true;
        }
        let Some(basebuf) = self.read_oid(&base.oid, path) else { return false };
        let Some(sidebuf) = self.read_oid(&side.oid, path) else { return false };
        // Comparison can be skipped if both files are
        // unchanged since their sha1s have already been compared.
        let new_base = renormalize_buffer(Some(&idx), path, &basebuf);
        let new_side = renormalize_buffer(Some(&idx), path, &sidebuf);
        (new_base.is_some() || new_side.is_some()) && new_base.unwrap_or(basebuf) == new_side.unwrap_or(sidebuf)
    }

    /// `None` after an error.
    fn write_tree(&mut self, versions: &mut [(Vec<u8>, usize)]) -> Option<ObjectId> {
        let buf = sorted_tree(&self.p.infos, versions);
        self.repo.objects().write_object(&buf, ObjectType::Tree)
    }

    fn record_entry_for_tree(&self, dir_metadata: &mut DirectoryVersions, path: &[u8], at: usize) {
        let mi = &self.p.infos[at];
        if mi.is_null {
            return; // nothing to record
        }
        let basename = &path[mi.basename_offset..];
        assert!(!basename.contains(&b'/'));
        dir_metadata.versions.push((basename.to_vec(), at));
    }

    /// Whether objects of the outermost merge are needed.
    fn record_objects(&self) -> bool {
        !self.opt.mergeability_only || self.p.call_depth != 0
    }

    /// Some explanation of info->versions and info->offsets...
    ///
    /// process_entries() iterates over all relevant files AND
    /// directories in reverse lexicographic order, and calls this
    /// function.  Thus, an example of the paths that process_entries()
    /// could operate on (along with the directories for those paths
    /// being shown) is:
    ///
    ///     xtract.c             ""
    ///     tokens.txt           ""
    ///     src/moduleB/umm.c    src/moduleB
    ///     src/moduleB/stuff.h  src/moduleB
    ///     src/moduleB/baz.c    src/moduleB
    ///     src/moduleB          src
    ///     src/moduleA/foo.c    src/moduleA
    ///     src/moduleA/bar.c    src/moduleA
    ///     src/moduleA          src
    ///     src                  ""
    ///     Makefile             ""
    ///
    /// info->versions:
    ///
    ///     always contains the unprocessed entries and their
    ///     version_info information.  For example, after the first five
    ///     entries above, info->versions would be:
    ///
    ///         xtract.c     <xtract.c's version_info>
    ///         token.txt    <token.txt's version_info>
    ///         umm.c        <src/moduleB/umm.c's version_info>
    ///         stuff.h      <src/moduleB/stuff.h's version_info>
    ///         baz.c        <src/moduleB/baz.c's version_info>
    ///
    ///     Once a subdirectory is completed we remove the entries in
    ///     that subdirectory from info->versions, writing it as a tree
    ///     (write_tree()).  Thus, as soon as we get to src/moduleB,
    ///     info->versions would be updated to
    ///
    ///         xtract.c     <xtract.c's version_info>
    ///         token.txt    <token.txt's version_info>
    ///         moduleB      <src/moduleB's version_info>
    ///
    /// info->offsets:
    ///
    ///     helps us track which entries in info->versions correspond to
    ///     which directories.  When we are N directories deep (e.g. 4
    ///     for src/modA/submod/subdir/), we have up to N+1 unprocessed
    ///     directories (+1 because of toplevel dir).  Corresponding to
    ///     the info->versions example above, after processing five entries
    ///     info->offsets will be:
    ///
    ///         ""           0
    ///         src/moduleB  2
    ///
    ///     which is used to know that xtract.c & token.txt are from the
    ///     toplevel directory, while umm.c & stuff.h & baz.c are from the
    ///     src/moduleB directory.  Again, following the example above,
    ///     once we need to process src/moduleB, then info->offsets is
    ///     updated to
    ///
    ///         ""           0
    ///         src          2
    ///
    ///     which says that moduleB (and only moduleB so far) is in the
    ///     src directory.
    ///
    ///     One unique thing to note about info->offsets here is that
    ///     "src" was not added to info->offsets until there was a path
    ///     (a file OR directory) immediately below src/ that got
    ///     processed.
    ///
    /// Since process_entry() just appends new entries to info->versions,
    /// write_completed_directory() only needs to do work if the next path
    /// is in a directory that is different than the last directory found
    /// in info->offsets.
    ///
    /// Returns false after an error.
    fn write_completed_directory(&mut self, new_directory: &Rc<[u8]>, info: &mut DirectoryVersions) -> bool {
        // If we are working with the same directory as the last entry, there
        // is no work to do.
        let last = info.offsets.last().cloned();
        let Some((last_directory, offset)) = last.filter(|(last, _)| !new_directory.starts_with(last)) else {
            // If we are just starting (there is no last directory), or it
            // is a prefix of the current directory, then we can just update
            // info->offsets to record the offset where we started this directory.
            if info.offsets.last().is_none_or(|(last, _)| last != new_directory) {
                // Record the offset into info->versions where we will
                // start recording basenames of paths found within
                // new_directory.
                info.offsets.push((new_directory.clone(), info.versions.len()));
            }
            return true;
        };

        // The next entry that will be processed will be within
        // new_directory_name.  Since at this point we know that
        // new_directory_name is within a different directory than
        // info->last_directory, we have all entries for info->last_directory
        // in info->versions and we need to create a tree object for them.
        let Some(&dir_at) = self.p.paths.get(&last_directory) else {
            BUG!("unknown directory '{}'", b(&last_directory));
        };
        let mut ok = true;
        if offset == info.versions.len() {
            // Actually, we don't need to create a tree object in this
            // case.  Whenever all files within a directory disappear
            // during the merge (e.g. unmodified on one side and
            // deleted on the other, or files were renamed elsewhere),
            // then we get here and the directory itself needs to be
            // omitted from its parent tree as well.
            self.info(dir_at).is_null = true;
        } else {
            // Write out the tree to the git object directory, and also
            // record the mode and oid in dir_info->result.
            let dir_info = self.info(dir_at);
            dir_info.is_null = false;
            dir_info.result.mode = S_IFDIR;
            if self.record_objects() {
                match self.write_tree(&mut info.versions[offset..]) {
                    Some(oid) => self.info(dir_at).result.oid = oid,
                    None => ok = false,
                }
            }
        }

        // We've now used several entries from info->versions and one entry
        // from info->offsets, so we get rid of those values.
        info.offsets.pop();
        info.versions.truncate(offset);

        // Now we've taken care of the completed directory, but we need to
        // prepare things since future entries will be in
        // new_directory_name.  (In particular, process_entry() will be
        // appending new entries to info->versions.)  So, we need to make
        // sure new_directory_name is the last entry in info->offsets.
        if info.offsets.last().is_none_or(|(prev_dir, _)| prev_dir != new_directory) {
            info.offsets.push((new_directory.clone(), info.versions.len()));
        }
        ok
    }

    /// Per entry merge function; returns false after an error.
    fn process_entry(&mut self, path: &[u8], mut at: usize, dir_metadata: &mut DirectoryVersions) -> bool {
        let none = VersionInfo::none(self.repo);
        let mut path = path.to_vec();
        let mut df_file_index = 0;

        self.info(at).verify_ci();
        let ci = self.ci(at);
        // match_mask == 7 was handled in collect_merge_info_callback()
        assert!(ci.filemask <= 7 && matches!(ci.match_mask, 0 | 3 | 5 | 6));

        if ci.dirmask != 0 {
            let (filemask, df_conflict) = (ci.filemask, ci.df_conflict);
            self.record_entry_for_tree(dir_metadata, &path, at);
            if filemask == 0 {
                return true; // nothing else to handle
            }
            assert!(df_conflict);
        }

        let mi = self.info(at);
        let result_mode = mi.result.mode;
        if mi.ci().df_conflict && result_mode == 0 {
            // directory no longer in the way, but we do have a file we
            // need to place here so we need to clean away the "directory
            // merges to nothing" result.
            mi.clean = false;
            mi.is_null = false;
            let ci = mi.ci_mut();
            ci.df_conflict = false;
            assert!(ci.filemask != 0);
            // and we want to zero out any directory-related entries
            ci.forget_directories(none);
        } else if mi.ci().df_conflict {
            // This started out as a D/F conflict, and the entries in
            // the competing directory were not removed by the merge as
            // evidenced by write_completed_directory() writing a value
            // to ci->merged.result.mode.
            assert!(result_mode == S_IFDIR);

            // If filemask is 1, we can just ignore the file as having
            // been deleted on both sides.  We do not want to overwrite
            // ci->merged.result, since it stores the tree for all the
            // files under it.
            let ci = mi.ci_mut();
            if ci.filemask == 1 {
                ci.filemask = 0;
                return true;
            }

            // This file still exists on at least one side, and we want
            // the directory to remain here, so we need to move this
            // path to some new location.

            // Find out which side this file came from; note that we
            // cannot just use ci->filemask, because renames could cause
            // the filemask to go back to 7.  So we use dirmask, then
            // pick the opposite side's index.
            df_file_index = if ci.dirmask & 1 << 1 != 0 { 2 } else { 1 };

            // We don't really want new_ci->merged.result copied, but it'll
            // be overwritten below so it doesn't matter.
            let mut new_info = mi.clone();
            // zero out any entries related to directories
            new_info.ci_mut().forget_directories(none);

            // Zero out the filemask for the old ci.  At this point, ci
            // was just an entry for a directory, so we don't need to
            // do anything more with it.
            mi.ci_mut().filemask = 0;

            let branch = self.branch(df_file_index);
            let old_path = std::mem::take(&mut path);
            path = self.unique_path(&old_path, &branch);
            // Now note that we're working on the new entry.
            at = self.add_info(new_info);
            self.p.paths.put(&path, at);
            let msg = xstrfmt!(
                _("CONFLICT (file/directory): directory in the way of {} from {}; moving it to {} instead."),
                b(&old_path),
                b(&branch),
                b(&path)
            );
            self.path_msg(ConflictFileDirectory, &[&path, &old_path], msg);
        }

        // NOTE: Below there is a long switch-like if-elseif-elseif... block
        //       which the code goes through even for the df_conflict cases
        //       above.
        let call_depth = self.p.call_depth;
        let mi = self.info(at);
        let Some(ci) = &mut mi.ci else { BUG!("no conflict info for '{}'", b(&path)) };
        let stages = ci.stages;
        if ci.match_mask != 0 {
            mi.clean = !ci.df_conflict && !ci.path_conflict;
            if ci.match_mask == 6 {
                // stages[1] == stages[2]
                mi.result = stages[1];
            } else {
                // determine the mask of the side that didn't match
                let othermask = 7 & !ci.match_mask;
                assert!(matches!(othermask, 2 | 4));
                mi.result = stages[othermask as usize / 2];
                mi.is_null = mi.result.mode == 0;
                mi.clean |= mi.is_null;
                assert!(mi.is_null == (ci.filemask == ci.match_mask));
            }
        } else if ci.filemask >= 6 && stages[1].kind() != stages[2].kind() {
            // Two different items from (file/submodule/symlink)
            if call_depth != 0 {
                // Just use the version from the merge base
                mi.clean = false;
                mi.result = stages[0];
                mi.is_null = mi.result.mode == 0;
            } else {
                // Handle by renaming one or both to separate paths.
                let rename_a = stages[1].kind() == S_IFREG || stages[2].kind() != S_IFREG;
                let rename_b = stages[1].kind() != S_IFREG;

                let a_path = rename_a.then(|| self.unique_path(&path, &self.opt.branch1));
                let b_path = rename_b.then(|| self.unique_path(&path, &self.opt.branch2));

                let msg = if rename_a && rename_b {
                    tr!(
                        "CONFLICT (distinct types): {} had different types on each side; renamed both of them so \
                         each can be recorded somewhere.",
                        b(&path)
                    )
                } else {
                    tr!(
                        "CONFLICT (distinct types): {} had different types on each side; renamed one of them so \
                         each can be recorded somewhere.",
                        b(&path)
                    )
                };
                let paths: Vec<&[u8]> =
                    [Some(&path), a_path.as_ref(), b_path.as_ref()].into_iter().flatten().map(|p| &p[..]).collect();
                self.path_msg(ConflictDistinctModes, &paths, msg.0);

                let mi = self.info(at);
                mi.clean = false;
                let mut new_info = mi.clone();

                // Put b into new_ci, removing a from stages
                new_info.result = stages[2];
                let new_ci = new_info.ci_mut();
                new_ci.stages[1] = none;
                new_ci.filemask = 5;
                if stages[2].kind() != stages[0].kind() {
                    new_ci.stages[0] = none;
                    new_ci.filemask = 4;
                }

                // Leave only a in ci, fixing stages.
                mi.result = stages[1];
                let ci = mi.ci_mut();
                ci.stages[2] = none;
                ci.filemask = 3;
                if stages[1].kind() != stages[0].kind() {
                    ci.stages[0] = none;
                    ci.filemask = 2;
                }

                // Insert entries into opt->priv_paths
                assert!(rename_a || rename_b);
                if let Some(a_path) = &a_path {
                    self.p.paths.put(a_path, at);
                }
                let new_at = self.add_info(new_info);
                self.p.paths.put(b_path.as_ref().unwrap_or(&path), new_at);
                if rename_a && rename_b {
                    self.p.paths.remove(&path);
                }

                // Do special handling for b_path since process_entry()
                // won't be called on it specially.
                let b_path = b_path.as_ref().unwrap_or(&path);
                self.p.conflicted.put(b_path, new_at);
                self.record_entry_for_tree(dir_metadata, b_path, new_at);

                // Remaining code for processing this entry should
                // think in terms of processing a_path.
                if let Some(a_path) = a_path {
                    path = a_path;
                }
            }
        } else if ci.filemask >= 6 {
            // Need a two-way or three-way content merge
            let (filemask, pathnames) = (ci.filemask, ci.pathnames.clone());
            let record_object = self.record_objects();
            let Some((clean_merge, merged)) =
                self.handle_content_merge(&path, stages, &pathnames, call_depth * 2, record_object)
            else {
                return false;
            };
            let mi = self.info(at);
            let Some(ci) = &mut mi.ci else { BUG!("no conflict info for '{}'", b(&path)) };
            mi.clean = clean_merge && !ci.df_conflict && !ci.path_conflict;
            mi.result = merged;
            mi.is_null = merged.mode == 0;
            if clean_merge && ci.df_conflict {
                assert!(matches!(df_file_index, 1 | 2));
                ci.filemask = 1 << df_file_index;
                ci.stages[df_file_index] = merged;
            }
            if !clean_merge {
                let reason = if s_isgitlink(merged.mode) {
                    tr!("submodule")
                } else if filemask == 6 {
                    tr!("add/add")
                } else {
                    tr!("content")
                };
                let msg = xstrfmt!(_("CONFLICT ({}): Merge conflict in {}"), reason, b(&path));
                self.path_msg(ConflictContents, &[&path], msg);
            }
        } else if matches!(ci.filemask, 3 | 5) {
            // Modify/delete
            let side = if ci.filemask == 5 { 2 } else { 1 };
            let path_conflict = ci.path_conflict;
            mi.result = stages[if call_depth != 0 { 0 } else { side }];
            mi.clean = false;

            if self.opt.renormalize && self.blob_unchanged(&stages[0], &stages[side], &path) {
                if !path_conflict {
                    // Blob unchanged after renormalization, so
                    // there's no modify/delete conflict after all;
                    // we can just remove the file.
                    self.resolve_by_removal(at);
                    // file goes away => even if there was a
                    // directory/file conflict there isn't one now.
                    self.ci(at).df_conflict = false;
                }
                // Otherwise rename/delete, so conflict remains
            } else if path_conflict && stages[0].oid == stages[side].oid {
                // This came from a rename/delete; no action to take,
                // but avoid printing "modify/delete" conflict notice
                // since the contents were not modified.
            } else {
                let (modify_branch, delete_branch) = (self.branch(side), self.branch(3 - side));
                let msg = xstrfmt!(
                    _("CONFLICT (modify/delete): {} deleted in {} and modified in {}.  Version {} of {} left in tree."),
                    b(&path),
                    b(&delete_branch),
                    b(&modify_branch),
                    b(&modify_branch),
                    b(&path)
                );
                self.path_msg(ConflictModifyDelete, &[&path], msg);
            }
        } else if matches!(ci.filemask, 2 | 4) {
            // Added on one side
            mi.result = stages[ci.filemask as usize / 2];
            mi.clean = !ci.df_conflict && !ci.path_conflict;
        } else if ci.filemask == 1 {
            // Deleted on both sides
            mi.is_null = true;
            mi.result = none;
            assert!(!ci.df_conflict);
            mi.clean = !ci.path_conflict;
        }

        // If still conflicted, record it separately.  This allows us to later
        // iterate over just conflicted entries when updating the index instead
        // of iterating over all entries.
        if !self.info(at).clean {
            self.p.conflicted.put(&path, at);
        }

        // Record metadata for ci->merged in dir_metadata
        self.record_entry_for_tree(dir_metadata, &path, at);
        true
    }

    fn prefetch_for_content_merges(&self, plist: &[(Vec<u8>, usize)]) {
        if !repo_has_promisor_remote(self.repo) {
            return;
        }
        let is_file = |v: &VersionInfo| v.kind() == S_IFREG;
        let mut to_fetch = Vec::new();
        for (_, at) in plist.iter().rev() {
            // Ignore clean entries
            let mi = &self.p.infos[*at];
            if mi.clean {
                continue;
            }

            // Ignore entries that don't need a content merge
            let ci = mi.ci();
            let [o, a, z] = &ci.stages;
            if ci.match_mask != 0 || ci.filemask < 6 || !is_file(a) || !is_file(z) || a.oid == z.oid {
                continue;
            }

            // Also don't need content merge if base matches either side
            if ci.filemask == 7 && is_file(o) && (o.oid == a.oid || o.oid == z.oid) {
                continue;
            }

            to_fetch.extend((0..3).filter(|i| ci.filemask & 1 << i != 0).map(|i| &ci.stages[i]).filter_map(|v| {
                let missing =
                    is_file(v) && self.repo.objects().read_object_info(&v.oid, None, OBJECT_INFO_FOR_PREFETCH).is_err();
                missing.then_some(v.oid)
            }));
        }
        promisor_remote_get_direct(self.repo, &to_fetch);
    }

    /// The name of the merged tree, which is null if it was not needed; `None`
    /// after an error.
    fn process_entries(&mut self) -> Option<ObjectId> {
        let repo = self.repo;
        trace2::region_enter("merge", "process_entries setup", Some(repo));
        if self.p.paths.is_empty() {
            return Some(*repo.hash_algo().empty_tree());
        }

        // Preallocate plist to the desired size
        trace2::region_enter("merge", "plist grow", Some(repo));
        let mut plist: Vec<(Vec<u8>, usize)> = Vec::with_capacity(self.p.paths.len());
        trace2::region_leave("merge", "plist grow", Some(repo));

        // Put every entry from paths into plist, then sort
        trace2::region_enter("merge", "plist copy", Some(repo));
        plist.extend(self.p.paths.iter().map(|(path, &at)| (path.to_vec(), at)));
        trace2::region_leave("merge", "plist copy", Some(repo));

        trace2::region_enter("merge", "plist special sort", Some(repo));
        plist.sort_by(|(a, _), (b, _)| sort_dirs_next_to_their_children(a, b));
        trace2::region_leave("merge", "plist special sort", Some(repo));

        trace2::region_leave("merge", "process_entries setup", Some(repo));

        // Iterate over the items in reverse order, so we can handle paths
        // below a directory before needing to handle the directory itself.
        //
        // This allows us to write subtrees before we need to write trees,
        // and it also enables sane handling of directory/file conflicts
        // (because it allows us to know whether the directory is still in
        // the way when it is time to process the file at the same path).
        trace2::region_enter("merge", "processing", Some(repo));
        self.prefetch_for_content_merges(&plist);
        let result = self.process_plist(&plist);
        trace2::region_leave("merge", "process_entries cleanup", Some(repo));
        result
    }

    fn process_plist(&mut self, plist: &[(Vec<u8>, usize)]) -> Option<ObjectId> {
        let null = self.repo.hash_algo().null_oid();
        let mut dir_metadata = DirectoryVersions::default();
        for (path, at) in plist.iter().rev() {
            let at = *at;
            let directory_name = self.info(at).directory_name.clone();
            if !self.write_completed_directory(&directory_name, &mut dir_metadata) {
                return None;
            }
            if self.info(at).clean {
                self.record_entry_for_tree(&mut dir_metadata, path, at);
                continue;
            }
            if !self.process_entry(path, at, &mut dir_metadata) {
                return None;
            }
            if !self.info(at).clean && self.opt.mergeability_only && self.p.call_depth == 0 {
                return Some(null);
            }
        }
        trace2::region_leave("merge", "processing", Some(self.repo));

        trace2::region_enter("merge", "process_entries cleanup", Some(self.repo));
        if dir_metadata.offsets.len() != 1 || dir_metadata.offsets[0].1 != 0 {
            BUG!("dir_metadata accounting completely off; shouldn't happen");
        }
        if self.record_objects() { self.write_tree(&mut dir_metadata.versions) } else { Some(null) }
    }
}

impl ConflictInfo {
    /// Only keeps what is known about files.
    fn forget_directories(&mut self, none: VersionInfo) {
        self.match_mask &= !self.dirmask;
        self.dirmask = 0;
        for i in 0..3 {
            if self.filemask & 1 << i == 0 {
                self.stages[i] = none;
            }
        }
    }
}

/*** Function Grouping: functions related to merge_switch_to_result() ***/

/// Switch the index/working copy from old to new; returns whether it worked.
fn checkout(opt: &MergeOptions, prev: TreeRef, next: TreeRef) -> bool {
    let repo = opt.repo;
    let mut unpack_opts = UnpackTreesOptions::new(repo.index());
    unpack_opts.dst_index = Some(repo.index());
    setup_unpack_trees_porcelain(&mut unpack_opts, "merge");

    // NOTE: if this were just "git checkout" code, we would probably
    // read or refresh the cache and check for a conflicted index, but
    // builtin/merge.c or sequencer.c really needs to read the index
    // and check for conflicted entries before starting merging for a
    // good user experience (no sense waiting for merges/rebases before
    // erroring out), so there's no reason to duplicate that work here.

    // 2-way merge to the new branch
    unpack_opts.update = true;
    unpack_opts.merge = true;
    unpack_opts.quiet = false; // FIXME: sequencer might want quiet?
    unpack_opts.verbose_update = opt.verbosity > 2;
    unpack_opts.func = Some(Box::new(twoway_merge));
    unpack_opts.preserve_ignored = false; // FIXME: !opts->overwrite_ignore
    if prev.parse(repo) < 0 || next.parse(repo) < 0 {
        return false;
    }
    let bufs = [prev, next].map(|t| t.buffer().unwrap_or_default());
    let trees = [0, 1].map(|i| TreeDesc::new(repo.hash_algo(), &bufs[i]));
    let ret = unpack_trees(&trees, &unpack_opts);
    clear_unpack_trees_porcelain(&mut unpack_opts);
    ret == 0
}

/// Returns whether it worked.
fn record_conflicted_index_entries(opt: &MergeOptions, opti: &Internal) -> bool {
    if opti.conflicted.is_empty() {
        return true;
    }
    let index = opt.repo.index();

    // We are in a conflicted state. These conflicts might be inside
    // sparse-directory entries, so check if any entries are outside
    // of the sparse-checkout cone preemptively.
    if opti.conflicted.keys().any(|path| !path_in_sparse_checkout(path, &index)) {
        index.ensure_full_index();
    }

    // If any entries have skip_worktree set, we'll have to check 'em out
    let state =
        Checkout { force: true, quiet: true, refresh_cache: true, istate: Some(index.clone()), ..Default::default() };
    let mut errs = 0;

    // If there are many conflicted entries, we
    // want to avoid memmove'ing O(NM) entries by
    // inserting the new entries one at a time.  So,
    // instead, we just add the new cache entries to the
    // end (ignoring normal index requirements on sort
    // order) and sort the index once we're all done.
    // They are only added after the loop, which needs a sorted index.
    let mut new_entries = Vec::new();
    for (path, &at) in opti.conflicted.iter() {
        let mi = &opti.infos[at];
        mi.verify_ci();
        let ci = mi.ci();

        // The index will already have a stage=0 entry for this path,
        // because we created an as-merged-as-possible version of the
        // file and checkout() moved the working copy and index over
        // to that version.
        match index.name_pos(path) {
            Err(_) => {
                if ci.filemask != 1 {
                    BUG!("Conflicted {} but nothing in basic working tree or index; this shouldn't happen", b(path));
                }
                index.cache_tree_invalidate_path(path);
            }
            Ok(pos) => {
                let ce = index.ce(pos);

                // Clean paths with CE_SKIP_WORKTREE set will not be
                // written to the working tree by the unpack_trees()
                // call in checkout().  Our conflicted entries would
                // have appeared clean to that code since we ignored
                // the higher order stages.  Thus, we need override
                // the CE_SKIP_WORKTREE bit and manually write those
                // files to the working disk here.
                if ce.skip_worktree() {
                    errs |= checkout_entry(&ce, &state, None, None);
                }

                // Mark this cache entry for removal and instead add
                // new stage>0 entries corresponding to the conflicts.
                ce.set_flags(CE_REMOVE);
            }
        }
        for i in (0..3).filter(|i| ci.filemask & 1 << i != 0) {
            let vi = &ci.stages[i as usize];
            let Some(ce) = index.make_entry(vi.mode, &vi.oid, path, i + 1, 0) else {
                BUG!("cannot record '{}'", b(path));
            };
            new_entries.push(ce);
        }
    }
    for ce in new_entries {
        index.add_entry(ce, ADD_CACHE_JUST_APPEND);
    }

    // Remove the unused cache entries (and invalidate the relevant
    // cache-trees), then sort the index entries to get the conflicted
    // entries we added to the end into their right locations.
    index.remove_marked_entries(true);
    index.sort_entries();
    errs == 0
}

fn print_submodule_conflict_suggestion(csub: &[ConflictedSubmodule]) {
    if csub.is_empty() {
        return;
    }
    let mut steps = Vec::new();
    for item in csub {
        // NEEDSWORK: The steps to resolve these errors deserve a more
        // detailed explanation than what is currently printed below.
        if matches!(item.flag, ConflictSubmoduleNotInitialized | ConflictSubmoduleHistoryNotAvailable) {
            continue;
        }
        addf!(
            steps,
            _(" - go to submodule ({}), and either merge commit {}\n   or update to an existing commit which has \
             merged those changes\n"),
            b(&item.path),
            item.abbrev.as_deref().unwrap_or_default()
        );
    }
    crate::advise_if_enabled!(
        Advice::SubmoduleMergeConflict,
        "Recursive merging with submodules currently only supports trivial cases.\n\
         Please manually handle the merging of each conflicted submodule.\n\
         This can be accomplished with the following steps:\n\
         {} - come back to superproject and run:\n\n      git add {}\n\n   to record the above merge or update\n \
         - resolve any other conflicts in the superproject\n - commit the resulting index in the superproject\n",
        b(&steps),
        b(&join_separated(csub.iter().map(|item| &item.path), b" "))
    );
}

/// Display messages about conflicts and which files were 3-way merged.
/// Automatically called by [`merge_switch_to_result`],
/// so only call this when bypassing that.
pub fn merge_display_update_messages(opt: &MergeOptions, detailed: bool, result: &MergeResult) {
    if opt.record_conflict_msgs_as_headers {
        BUG!("Either display conflict messages or record them as headers, not both");
    }
    if opt.mergeability_only {
        BUG!("Displaying conflict messages incompatible with mergeability-only checks");
    }
    let Some(opti) = &result.internal else { BUG!("no result of a merge") };

    trace2::region_enter("merge", "display messages", Some(opt.repo));
    let mut paths: Vec<_> = opti.conflicts.keys().collect();
    paths.sort_unstable();

    // Iterate over the items, printing them
    let mut out = Vec::new();
    for path in paths {
        let messages = opti.conflicts.get(path).into_iter().flat_map(StringList::iter);
        for (msg, info) in messages.zip(&opti.logical_conflicts[path]) {
            // On failure, ignore regular conflict types
            if result.clean < 0 && !info.type_.is_error() {
                continue;
            }
            if detailed {
                addf!(out, "{}\0", info.paths.len());
                for path in &info.paths {
                    addf!(out, "{}\0", b(path));
                }
                addf!(out, "{}\0", info.type_.description());
            }
            addf!(out, "{}\n", b(&msg.string));
            if detailed {
                out.push(0);
            }
        }
    }
    // Print to stderr if we hit errors rather than just conflicts
    if result.clean < 0 {
        eprintf!("{}", b(&out));
    } else {
        printf!("{}", b(&out));
        print_submodule_conflict_suggestion(&opti.conflicted_submodules);
    }

    // Also include needed rename limit adjustment now
    diff_warn_rename_limit("merge.renamelimit", opti.renames.needed_limit, false);
    trace2::region_leave("merge", "display messages", Some(opt.repo));
}

/// Provide a list of path -> [`StageInfo`] mappings for
/// all conflicted files.  Note that each path could appear up to three
/// times in the list, corresponding to 3 different stage entries.  In short,
/// this basically provides the info that would be printed by `ls-files -u`.
pub fn merge_get_conflicted_files(result: &MergeResult) -> StringList<StageInfo> {
    let mut conflicted_files = StringList::new();
    let Some(opti) = &result.internal else { BUG!("no result of a merge") };
    for (path, &at) in opti.conflicted.iter() {
        let mi = &opti.infos[at];
        mi.verify_ci();
        let ci = mi.ci();
        for i in (0..3).filter(|i| ci.filemask & 1 << i != 0) {
            let VersionInfo { oid, mode } = ci.stages[i as usize];
            conflicted_files.append(path).util = Some(StageInfo { oid, mode, stage: i + 1 });
        }
    }
    // This is a stable sort, so we're good
    conflicted_files.sort();
    conflicted_files
}

/// Update the working tree and index from head to result after incore merge
pub fn merge_switch_to_result(
    opt: &MergeOptions,
    head: TreeRef,
    result: &mut MergeResult,
    update_worktree_and_index: bool,
    display_update_msgs: bool,
) {
    if result.clean >= 0 && update_worktree_and_index && !switch_worktree_and_index(opt, head, result) {
        // failure to function
        result.clean = -1;
        merge_finalize(opt, result);
        return;
    }
    if display_update_msgs {
        merge_display_update_messages(opt, false, result);
    }
    merge_finalize(opt, result);
}

/// The first part of [`merge_switch_to_result`]; returns whether it worked.
fn switch_worktree_and_index(opt: &MergeOptions, head: TreeRef, result: &MergeResult) -> bool {
    let repo = opt.repo;
    let (Some(tree), Some(opti)) = (result.tree, &result.internal) else { BUG!("no result of a merge") };
    let region = |label: &str, f: &dyn Fn() -> bool| {
        trace2::region_enter("merge", label, Some(repo));
        let ok = f();
        trace2::region_leave("merge", label, Some(repo));
        ok
    };
    if !region("checkout", &|| checkout(opt, head, tree))
        || !region("record_conflicted", &|| record_conflicted_index_entries(opt, opti))
        || !region("write_auto_merge", &|| {
            get_main_ref_store(repo).update_ref(
                Some(b""),
                b"AUTO_MERGE",
                &tree.object.oid,
                None,
                REF_NO_DEREF,
                ActionOnErr::Msg,
            ) == 0
        })
    {
        return false;
    }
    if result.clean == 0 {
        // Failures are only reported.
        region("write_merge_labels", &|| write_merge_labels(repo, &opti.labels) == 0);
    }
    true
}

/// Do needed cleanup when not calling [`merge_switch_to_result`]
pub fn merge_finalize(opt: &MergeOptions, result: &mut MergeResult) {
    if opt.renormalize {
        git_attr_set_direction(GitAttrDirection::Checkin);
    }
    result.internal = None;
}

/*** Function Grouping: helper functions for merge_incore_*() ***/

fn shift_tree_object(repo: &'static Repository, one: TreeRef, two: TreeRef, subtree_shift: &[u8]) -> TreeRef {
    let (oid1, oid2) = (&one.object.oid, &two.object.oid);
    let shifted = if subtree_shift.is_empty() {
        shift_tree(repo, oid1, oid2, 0)
    } else {
        shift_tree_by(repo, oid1, oid2, subtree_shift)
    };
    if *oid2 == shifted {
        return two;
    }
    lookup_tree(repo, &shifted).unwrap_or_else(|| die!("unable to read tree ({})", shifted))
}

/// Mostly internal function also used by merge-ort-wrappers.c
pub fn make_virtual_commit(repo: &'static Repository, tree: Option<TreeRef>, comment: &[u8]) -> CommitRef {
    let commit = repo.parsed_objects.alloc_commit_node(&repo.hash_algo().null_oid());
    set_merge_remote_desc(commit, comment, Some(commit.obj()));
    commit.set_maybe_tree(tree);
    commit.object.set_parsed(true);
    commit
}

/// Sanity checks and initialization; `result` may come from a previous merge.
fn merge_start<'a>(opt: &'a mut MergeOptions, result: &mut MergeResult) -> Merge<'a> {
    let repo = opt.repo;
    trace2::region_enter("merge", "sanity checks", Some(repo));
    assert!(opt.rename_limit >= -1);
    assert!(opt.rename_score >= 0 && f64::from(opt.rename_score) <= MAX_SCORE);
    assert!(opt.msg_header_prefix.is_none() || opt.record_conflict_msgs_as_headers);
    assert!(opt.detect_renames >= -1 && opt.detect_renames <= DIFF_DETECT_COPY);
    assert!(opt.verbosity >= 0 && opt.verbosity <= 5);
    let previous = result.internal.take();
    result.path_messages = None;
    assert!(previous.as_ref().is_none_or(|opti| opti.call_depth == 0));
    trace2::region_leave("merge", "sanity checks", Some(repo));

    // Handle attr direction stuff for renormalization
    if opt.renormalize {
        git_attr_set_direction(GitAttrDirection::Checkout);
    }

    // Initialization of our internal merge data
    trace2::region_enter("merge", "allocate/init", Some(repo));
    let mut p = previous.unwrap_or_default();
    reinit_internal_opts(&mut p);
    trace2::region_leave("merge", "allocate/init", Some(repo));
    Merge { opt, repo, p }
}

fn merge_check_renames_reusable(opt: &MergeOptions, result: &mut MergeResult, trees: &[TreeRef; 3]) {
    let Some(opti) = &mut result.internal else { return };
    let renames = &mut opti.renames;
    let same = |a: TreeRef, b: Option<TreeRef>| b.is_some_and(|b| a.object.oid == b.object.oid);
    renames.cached_pairs_valid_side = match &renames.merge_trees {
        // Handle case where previous merge operation did not want cache to
        // take effect, e.g. because rename/rename(1to1) makes it invalid.
        None => ValidSide::Neither,

        // Avoid using cached renames when directory rename detection is
        // turned off.  Cached renames are far less important in that case,
        // and they lead to testcases with an interesting intersection of
        // effects from relevant renames optimization, trivial directory
        // resolution optimization, and cached renames all converging when
        // the target of a cached rename is in a directory that
        // collect_merge_info() does not recurse into.  To avoid such
        // problems, simply disable cached renames for this case (similar
        // to the rename/rename(1to1) case; see the "disabling the
        // optimization" comment near that case).
        //
        // This could be revisited in the future; see the commit message
        // where this comment was added for some possible pointers, or the
        // later commit where this comment was added.
        _ if opt.detect_directory_renames == MergeDirectoryRenames::None => ValidSide::Neither,

        // Check if we meet a condition for re-using cached_pairs
        Some(old) if same(trees[0], Some(old[2])) && same(trees[1], result.tree) => ValidSide::One(MERGE_SIDE1),
        Some(old) if same(trees[0], Some(old[1])) && same(trees[2], result.tree) => ValidSide::One(MERGE_SIDE2),
        Some(_) => ValidSide::Neither,
    };
}

/*** Function Grouping: merge_incore_*() and their internal variants ***/

impl Merge<'_> {
    /// Originally from merge_trees_internal(); heavily adapted, though.
    fn merge_ort_nonrecursive_internal(
        &mut self,
        mut merge_base: TreeRef,
        side1: TreeRef,
        mut side2: TreeRef,
        result: &mut MergeResult,
    ) {
        let repo = self.repo;
        if let Some(subtree_shift) = &self.opt.subtree_shift {
            side2 = shift_tree_object(repo, side1, side2, subtree_shift);
            merge_base = shift_tree_object(repo, side1, merge_base, subtree_shift);
        }

        loop {
            trace2::region_enter("merge", "collect_merge_info", Some(repo));
            if self.collect_merge_info([merge_base, side1, side2]) != 0 {
                error!(
                    "collecting merge info failed for trees {}, {}, {}",
                    merge_base.object.oid, side1.object.oid, side2.object.oid
                );
                result.clean = -1;
                return;
            }
            trace2::region_leave("merge", "collect_merge_info", Some(repo));

            trace2::region_enter("merge", "renames", Some(repo));
            result.clean = i32::from(self.detect_and_process_renames());
            trace2::region_leave("merge", "renames", Some(repo));
            if self.p.renames.redo_after_renames != Redo::Done {
                break;
            }
            trace2::region_enter("merge", "reset_maps", Some(repo));
            reinit_internal_opts(&mut self.p);
            trace2::region_leave("merge", "reset_maps", Some(repo));
        }

        trace2::region_enter("merge", "process_entries", Some(repo));
        let working_tree_oid = self.process_entries();
        trace2::region_leave("merge", "process_entries", Some(repo));

        // Set return values
        result.path_messages = Some(self.p.conflicts.clone());
        match working_tree_oid {
            None => result.clean = -1,
            Some(oid) => {
                if !self.opt.mergeability_only {
                    result.tree = parse_tree_indirect(repo, &oid);
                    if result.tree.is_none() {
                        die!("unable to read tree ({})", oid);
                    }
                }
                // existence of conflicted entries implies unclean
                result.clean &= i32::from(self.p.conflicted.is_empty());
            }
        }
        if self.p.call_depth == 0 && result.clean == 0 {
            let ancestor = self.opt.ancestor.clone().unwrap_or_default();
            self.p.labels = [ancestor, self.opt.branch1.clone(), self.opt.branch2.clone()];
        }
    }

    /// Originally from merge_recursive_internal(); somewhat adapted, though.
    /// Without merge bases, they are computed.
    fn merge_ort_internal(
        &mut self,
        merge_bases: &[CommitRef],
        h1: CommitRef,
        h2: CommitRef,
        result: &mut MergeResult,
    ) {
        let repo = self.repo;
        // The next one to merge is at the end.
        let mut merge_bases: Vec<CommitRef> = merge_bases.iter().rev().copied().collect();
        if merge_bases.is_empty() {
            // See merge_incore_recursive() NOTE about the order
            match repo_get_merge_bases(repo, h1, h2) {
                Some(bases) => merge_bases = bases,
                None => {
                    result.clean = -1;
                    return;
                }
            }
        }

        let mut merged_merge_bases;
        let ancestor_name;
        if let Some(base) = merge_bases.pop() {
            merged_merge_bases = base;
            ancestor_name = if !merge_bases.is_empty() {
                b"merged common ancestors".to_vec()
            } else if let Some(ancestor) = &self.opt.ancestor {
                ancestor.clone()
            } else {
                repo_find_unique_abbrev(repo, &base.object.oid, DEFAULT_ABBREV.get()).into_bytes()
            };
        } else {
            // if there is no common ancestor, use an empty tree
            let tree = lookup_tree(repo, repo.hash_algo().empty_tree());
            merged_merge_bases = make_virtual_commit(repo, tree, b"ancestor");
            ancestor_name = b"empty tree".to_vec();
        }

        while let Some(next) = merge_bases.pop() {
            let prev = merged_merge_bases;
            self.p.call_depth += 1;
            // When the merge fails, the result contains files
            // with conflict markers. The cleanness flag is
            // ignored (unless indicating an error), it was never
            // actually used, as result of merge_trees has always
            // overwritten it: the committed "conflicts" were
            // already resolved.
            let saved_b1 = std::mem::replace(&mut self.opt.branch1, b"Temporary merge branch 1".to_vec());
            let saved_b2 = std::mem::replace(&mut self.opt.branch2, b"Temporary merge branch 2".to_vec());
            self.merge_ort_internal(&[], prev, next, result);
            self.opt.branch1 = saved_b1;
            self.opt.branch2 = saved_b2;
            self.p.call_depth -= 1;
            if result.clean < 0 {
                return;
            }

            merged_merge_bases = make_virtual_commit(repo, result.tree, b"merged tree");
            merged_merge_bases.set_parents(list_from([prev, next]));
            reinit_internal_opts(&mut self.p);
        }

        self.opt.ancestor = Some(ancestor_name);
        let [base, side1, side2] = [merged_merge_bases, h1, h2]
            .map(|c| c.tree(repo).unwrap_or_else(|| die!("unable to read tree of commit {}", c.object.oid)));
        self.merge_ort_nonrecursive_internal(base, side1, side2, result);
        self.opt.ancestor = None; // avoid accidental re-use of opt->ancestor
    }
}

/// rename-detecting three-way merge, no recursion.
/// working tree and index are untouched.
pub fn merge_incore_nonrecursive(
    opt: &mut MergeOptions,
    merge_base: TreeRef,
    side1: TreeRef,
    side2: TreeRef,
    result: &mut MergeResult,
) {
    let repo = opt.repo;
    trace2::region_enter("merge", "incore_nonrecursive", Some(repo));

    trace2::region_enter("merge", "merge_start", Some(repo));
    assert!(opt.ancestor.is_some());
    let trees = [merge_base, side1, side2];
    merge_check_renames_reusable(opt, result, &trees);
    let mut merge = merge_start(opt, result);
    // Record the trees used in this merge, so if there's a next merge in
    // a cherry-pick or rebase sequence it might be able to take advantage
    // of the cached_pairs in that next merge.
    merge.p.renames.merge_trees = Some(trees);
    trace2::region_leave("merge", "merge_start", Some(repo));

    merge.merge_ort_nonrecursive_internal(merge_base, side1, side2, result);
    result.internal = Some(merge.p);
    trace2::region_leave("merge", "incore_nonrecursive", Some(repo));
}

/// rename-detecting three-way merge with recursive ancestor consolidation.
/// working tree and index are untouched.
///
/// The merge bases are computed if there are none.
///
/// NOTE: empirically, the recursive algorithm will perform better if you
///       pass the merge_bases in the order of oldest commit to the
///       newest[1][2].
///
///       [1] https://lore.kernel.org/git/nycvar.QRO.7.76.6.1907252055500.21907@tvgsbejvaqbjf.bet/
///       [2] commit 8918b0c9c2 ("merge-recur: try to merge older merge bases
///           first", 2006-08-09)
pub fn merge_incore_recursive(
    opt: &mut MergeOptions,
    merge_bases: &[CommitRef],
    side1: CommitRef,
    side2: CommitRef,
    result: &mut MergeResult,
) {
    let repo = opt.repo;
    trace2::region_enter("merge", "incore_recursive", Some(repo));

    // We set the ancestor label based on the merge_bases...but we
    // allow one exception through so that builtin/am can override
    // with its constructed fake ancestor.
    assert!(opt.ancestor.is_none() || merge_bases.len() == 1);

    trace2::region_enter("merge", "merge_start", Some(repo));
    let mut merge = merge_start(opt, result);
    trace2::region_leave("merge", "merge_start", Some(repo));

    merge.merge_ort_internal(merge_bases, side1, side2, result);
    result.internal = Some(merge.p);
    trace2::region_leave("merge", "incore_recursive", Some(repo));
}

impl MergeOptions {
    fn new(repo: &'static Repository, ui: bool) -> MergeOptions {
        let mut opt = MergeOptions {
            repo,
            ancestor: None,
            branch1: Vec::new(),
            branch2: Vec::new(),
            detect_renames: -1,
            detect_directory_renames: MergeDirectoryRenames::Conflict,
            rename_limit: -1,
            rename_score: 0,
            show_rename_progress: false,
            xdl_opts: XDF_HISTOGRAM_DIFF,
            conflict_style: -1,
            recursive_variant: MergeVariant::Normal,
            verbosity: 2,
            subtree_shift: None,
            renormalize: false,
            mergeability_only: false,
            record_conflict_msgs_as_headers: false,
            msg_header_prefix: None,
        };
        opt.read_config(ui);
        if let Some(merge_verbosity) = getenv("GIT_MERGE_VERBOSITY") {
            opt.verbosity = crate::cstdlib::strtol(&merge_verbosity).0 as i32;
        }
        opt
    }

    /// `init_ui_merge_options()`: for use by porcelain commands
    pub fn new_ui(repo: &'static Repository) -> MergeOptions {
        MergeOptions::new(repo, true)
    }

    /// `init_basic_merge_options()`: for use by plumbing commands
    pub fn new_basic(repo: &'static Repository) -> MergeOptions {
        MergeOptions::new(repo, false)
    }

    /// `merge_recursive_config()`
    fn read_config(&mut self, ui: bool) {
        let repo = self.repo;
        if let Some(verbosity) = repo.config_get_int("merge.verbosity") {
            self.verbosity = verbosity;
        }
        for key in ["diff.renamelimit", "merge.renamelimit"] {
            if let Some(limit) = repo.config_get_int(key) {
                self.rename_limit = limit;
            }
        }
        self.renormalize = repo.config_get_bool("merge.renormalize").unwrap_or(false);
        for key in ["diff.renames", "merge.renames"] {
            if let Some(v) = repo.config_get_value(key) {
                self.detect_renames = git_config_rename(key.as_bytes(), v.as_deref());
            }
        }
        if let Some(v) = repo.config_get_value("merge.directoryrenames") {
            match git_parse_maybe_bool(v.as_deref()) {
                Some(true) => self.detect_directory_renames = MergeDirectoryRenames::True,
                Some(false) => self.detect_directory_renames = MergeDirectoryRenames::None,
                None if v.is_some_and(|v| v.strcaseeq(b"conflict")) => {
                    self.detect_directory_renames = MergeDirectoryRenames::Conflict;
                }
                None => {} // avoid erroring on values from future versions of git
            }
        }
        if ui && let Some(value) = repo.config_get_string("diff.algorithm") {
            let Some(algorithm) = parse_algorithm_value(&value) else {
                die!("unknown value for config '{}': {}", "diff.algorithm", b(&value));
            };
            self.set_algorithm(algorithm);
        }
        repo_config(Some(repo), &mut |var, value, kvi| git_xmerge_config(var, value, kvi));
    }

    /// `DIFF_WITH_ALG()`
    fn set_algorithm(&mut self, algorithm: u64) {
        self.xdl_opts = self.xdl_opts & !XDF_DIFF_ALGORITHM_MASK | algorithm;
    }

    /// `parse_merge_opt()`: parse the option in s and update the relevant field;
    /// returns whether it is valid.
    pub fn parse(&mut self, s: &[u8]) -> bool {
        let value_of = |names: &[&str]| names.iter().find_map(|name| s.strip_prefix(name.as_bytes()));
        match s {
            b"ours" => self.recursive_variant = MergeVariant::Ours,
            b"theirs" => self.recursive_variant = MergeVariant::Theirs,
            b"subtree" => self.subtree_shift = Some(Vec::new()),
            b"patience" => self.set_algorithm(XDF_PATIENCE_DIFF),
            b"histogram" => self.set_algorithm(XDF_HISTOGRAM_DIFF),
            b"ignore-space-change" => self.xdl_opts |= XDF_IGNORE_WHITESPACE_CHANGE,
            b"ignore-all-space" => self.xdl_opts |= XDF_IGNORE_WHITESPACE,
            b"ignore-space-at-eol" => self.xdl_opts |= XDF_IGNORE_WHITESPACE_AT_EOL,
            b"ignore-cr-at-eol" => self.xdl_opts |= XDF_IGNORE_CR_AT_EOL,
            b"renormalize" => self.renormalize = true,
            b"no-renormalize" => self.renormalize = false,
            b"no-renames" => self.detect_renames = 0,
            b"find-renames" => {
                self.detect_renames = 1;
                self.rename_score = 0;
            }
            _ => {
                if let Some(arg) = value_of(&["subtree="]) {
                    self.subtree_shift = Some(arg.to_vec());
                } else if let Some(arg) = value_of(&["diff-algorithm="]) {
                    let Some(algorithm) = parse_algorithm_value(arg) else { return false };
                    self.set_algorithm(algorithm);
                } else if let Some(arg) = value_of(&["find-renames=", "rename-threshold="]) {
                    let (score, rest) = parse_rename_score(arg);
                    self.rename_score = score;
                    if score == -1 || !rest.is_empty() {
                        return false;
                    }
                    self.detect_renames = 1;
                } else {
                    return false;
                }
            }
        }
        true
    }
}

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::tree::{any_entry, check_sorted};

    #[kani::proof]
    #[kani::unwind(34)]
    #[kani::stub(crate::tree::write::append_tree_entry, crate::proofs::tree::append_record)]
    fn o07_merge() {
        let directory_name: Rc<[u8]> = Rc::new([]);
        use crate::hash::HashAlgo;
        let algo = if kani::any() { HashAlgo::Sha1 } else { HashAlgo::Sha256 };
        let entry = |len| {
            let (mode, name, oid) = any_entry(len, algo);
            let known = (mode, [name[0], name.get(1).copied().unwrap_or(0)], oid);
            let (result, directory_name) = (VersionInfo { oid, mode }, directory_name.clone());
            let info = MergedInfo { result, is_null: false, clean: true, basename_offset: 0, directory_name, ci: None };
            (info, name, known)
        };
        let ((info1, name1, known1), (info2, name2, known2), (info3, name3, known3)) = (entry(1), entry(2), entry(1));
        let known = [known1, known2, known3];
        // On the heap, as in `Merge`.
        let infos = vec![info1, info2, info3];
        let buf = sorted_tree(&infos, &mut [(name1, 0), (name2, 1), (name3, 2)]);
        check_sorted(&buf, known);
        kani::cover!(true, "the end is reached");
    }
}
