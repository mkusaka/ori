//! Walking the history. Ported from revision.c and revision.h.
//!
//! - `revision.rs`: the options, pending objects, marking, simplification and walking
//! - `revision/setup.rs`: parsing the command line

mod setup;
mod walk;

pub use setup::*;
pub use walk::*;

use crate::alloc::{BlobRef, CommitRef, ObjectRef, TreeRef};
use crate::blob::lookup_blob;
use crate::bloom::{BloomFilterSettings, BloomKey, bloom_keyvec_new, get_bloom_filter};
use crate::commit::{
    CommitList, CommitListNode, GENERATION_NUMBER_INFINITY, RevSortOrder, compare_commits_by_commit_date, list_count,
    list_free, list_iter, pop_commit,
};
use crate::commit_graph::{commit_graph_generation, generation_numbers_enabled, get_bloom_filter_settings};
use crate::commit_slab::CommitSlab;
use crate::date::{DateMode, Timestamp};
use crate::diff::{DiffOptions, diff_free};
use crate::environment::DEFAULT_ABBREV;
use crate::graph::Graph;
use crate::grep::GrepOpt;
use crate::hash::ObjectId;
use crate::ident::IdentSplit;
use crate::json_writer::JsonWriter;
use crate::line_log::LineLogData;
use crate::list_objects_filter_options::ListObjectsFilterOptions;
use crate::log_tree::{LogInfo, has_name_decoration};
use crate::mailmap::Mailmap;
use crate::notes::DisplayNotesOpt;
use crate::object::{
    ObjectArray, ObjectArrayEntry, ObjectType, PARSE_OBJECT_DISCARD_TREE, PARSE_OBJECT_SKIP_HASH_CHECK, S_IFINVALID,
};
use crate::object_name::{InterpretBranchNameOptions, repo_get_oid, repo_interpret_branch_name};
use crate::oidset::OidSet;
use crate::packfile::is_promisor_object;
use crate::pathspec::{
    PATHSPEC_ATTR, PATHSPEC_FROMTOP, PATHSPEC_GLOB, PATHSPEC_LITERAL, PATHSPEC_MAXDEPTH, Pathspec, PathspecItem,
};
use crate::pretty::CmitFmt;
use crate::prio_queue::PrioQueue;
use crate::reflog_walk::ReflogWalkInfo;
use crate::repository::{Repository, the_repository};
use crate::stdio;
use crate::string_list::StringList;
use crate::tmp_objdir::TmpObjdir;
use crate::trace2;
use crate::tree::lookup_tree;
use crate::tree_diff::diff_tree_oid;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

// Remember to update object flag allocation in object.rs
pub const SEEN: u32 = 1 << 0;
pub const UNINTERESTING: u32 = 1 << 1;
pub const TREESAME: u32 = 1 << 2;
pub const SHOWN: u32 = 1 << 3;
/// for isolated cases; clean after use
pub const TMP_MARK: u32 = 1 << 4;
pub const BOUNDARY: u32 = 1 << 5;
pub const CHILD_SHOWN: u32 = 1 << 6;
/// Parents already parsed and added?
pub const ADDED: u32 = 1 << 7;
pub const SYMMETRIC_LEFT: u32 = 1 << 8;
pub const PATCHSAME: u32 = 1 << 9;
pub const BOTTOM: u32 = 1 << 10;
/// Indicates commits that are not TREESAME to their first parent
pub const PULL_MERGE: u32 = 1 << 15;
pub const TOPO_WALK_EXPLORED: u32 = 1 << 23;
pub const TOPO_WALK_INDEGREE: u32 = 1 << 24;
/// Indicates object was reached by traversal, i.e. not given by user on
/// command-line or stdin.
pub const NOT_USER_GIVEN: u32 = 1 << 25;
pub const TRACK_LINEAR: u32 = 1 << 26;
pub const ANCESTRY_PATH: u32 = 1 << 27;
pub const CHILD_VISITED: u32 = 1 << 28;
pub const ALL_REV_FLAGS: u32 = ((1 << 11) - 1) | NOT_USER_GIVEN | TRACK_LINEAR | PULL_MERGE | CHILD_VISITED;

pub const DECORATE_SHORT_REFS: i32 = 1;
pub const DECORATE_FULL_REFS: i32 = 2;

pub const REVARG_CANNOT_BE_FILENAME: u32 = 1;
pub const REVARG_COMMITTISH: u32 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RevCmd {
    Ref,
    ParentsOnly,
    Left,
    Right,
    MergeBase,
    Rev,
}

/// `struct rev_cmdline_entry`
#[derive(Clone, Debug)]
pub struct RevCmdlineEntry {
    /// `None` for an object that is missing.
    pub item: Option<ObjectRef>,
    pub name: Vec<u8>,
    pub whence: RevCmd,
    pub flags: u32,
}

/// `struct ref_exclusions`
#[derive(Clone, Debug, Default)]
pub struct RefExclusions {
    /// Excluded refs is a list of wildmatch patterns. If any of the
    /// patterns match, the reference will be excluded.
    pub excluded_refs: Vec<Vec<u8>>,
    /// Hidden refs is a list of patterns that is to be hidden via
    /// `ref_is_hidden()`.
    pub hidden_refs: Vec<Vec<u8>>,
    /// Indicates whether hidden refs have been configured. This is to
    /// distinguish between no hidden refs existing and hidden refs not
    /// being parsed.
    pub hidden_refs_configured: bool,
}

/// `struct ident_split`, owned
#[derive(Clone, Debug, Default)]
pub struct FromIdent {
    pub name: Vec<u8>,
    pub mail: Vec<u8>,
}

impl FromIdent {
    pub fn split(&self) -> IdentSplit<'_> {
        IdentSplit { name: &self.name, mail: &self.mail, date: None }
    }
}

/// The state that the callbacks of the pruning diff share with its users:
/// `tree_difference`, and a copy of `remove_empty_trees`.
#[derive(Default)]
struct PruneState {
    tree_difference: Cell<u8>,
    remove_empty_trees: Cell<bool>,
}

type IncludeCheck = Rc<dyn Fn(CommitRef) -> bool>;
type IncludeCheckObj = Rc<dyn Fn(ObjectRef) -> bool>;

/// `struct rev_info`
pub struct RevInfo {
    /// Work queue of commits, stored as either a linked list or a
    /// priority queue, but never both at the same time.
    /// [`RevInfo::commit_list_to_queue`] converts list to queue.
    pub commits: Cell<CommitList>,
    pub commit_queue: PrioQueue<'static, CommitRef>,

    pub pending: ObjectArray,
    pub repo: &'static Repository,

    /// Parents of shown commits
    pub boundary_commits: ObjectArray,

    /// The end-points specified by the end user
    pub cmdline: Vec<RevCmdlineEntry>,

    /// Object filter options. No filtering is specified if and only if
    /// `filter.choice` is `Disabled`.
    pub filter: ListObjectsFilterOptions,

    /// excluding from --branches, --refs, etc. expansion
    pub ref_excludes: RefExclusions,

    // Basic information
    pub prefix: Option<Vec<u8>>,
    pub def: Option<Vec<u8>>,
    /// optionally record matches of prune_data
    pub ps_matched: Option<Vec<u8>>,
    pub prune_data: Pathspec,

    /// Whether the arguments parsed by setup_revisions() included any
    /// "input" revisions that might still have yielded an empty pending
    /// list (e.g., patterns like "--all" or "--glob").
    pub rev_input_given: bool,

    /// Whether we read from stdin due to the --stdin option.
    pub read_from_stdin: bool,

    /// topo-sort
    pub sort_order: RevSortOrder,

    pub ignore_missing: bool,
    pub ignore_missing_links: bool,

    // Traversal flags
    pub dense: bool,
    pub prune: bool,
    pub no_walk: bool,
    pub unsorted_input: bool,
    pub remove_empty_trees: bool,
    pub simplify_history: bool,
    pub show_pulls: bool,
    pub topo_order: bool,
    pub simplify_merges: bool,
    pub simplify_by_decoration: bool,
    pub single_worktree: bool,
    pub tag_objects: bool,
    pub tree_objects: bool,
    pub blob_objects: bool,
    pub verify_objects: bool,
    pub edge_hint: bool,
    pub edge_hint_aggressive: bool,
    pub limited: bool,
    pub unpacked: bool,
    pub no_kept_objects: bool,
    /// 2 once the boundary commits are being returned.
    pub boundary: u8,
    pub count: bool,
    pub left_right: bool,
    pub left_only: bool,
    pub right_only: bool,
    pub maximal_only: bool,
    pub rewrite_parents: bool,
    pub print_parents: bool,
    pub show_decorations: bool,
    pub reverse: bool,
    pub reverse_output_stage: bool,
    pub cherry_pick: bool,
    pub cherry_mark: bool,
    pub bisect: bool,
    pub ancestry_path: bool,
    /// True if --ancestry-path was specified without an
    /// argument. The bottom revisions are implicitly
    /// the arguments in this case.
    pub ancestry_path_implicit_bottoms: bool,
    pub first_parent_only: bool,
    pub exclude_first_parent_only: bool,
    pub line_level_traverse: bool,
    pub tree_blobs_in_commit_order: bool,
    /// Blobs are shown without regard for their existence.
    /// But not so for trees/commits: unless exclude_promisor_objects
    /// is set and the tree in question is a promisor object;
    /// OR ignore_missing_links is set, the revision walker
    /// dies with a "bad <type> object HASH" message when
    /// encountering a missing object. For callers that can
    /// handle missing trees/commits and want them to be filterable
    /// and showable, set this to true. The revision walker
    /// will filter and show such a missing object as usual,
    /// but will not attempt to recurse into this tree/commit
    /// object. The revision walker will also set the MISSING
    /// flag for such objects.
    pub do_not_die_on_missing_objects: bool,
    /// for internal use only
    pub exclude_promisor_objects: bool,

    // Diff flags
    pub diff: bool,
    pub full_diff: bool,
    pub show_root_diff: bool,
    pub match_missing: bool,
    pub no_commit_id: bool,
    pub verbose_header: bool,
    pub always_show_header: bool,
    // Diff-merge flags
    pub explicit_diff_merges: bool,
    pub merges_need_diff: bool,
    pub merges_imply_patch: bool,
    pub separate_merges: bool,
    pub combine_merges: bool,
    pub combined_all_paths: bool,
    pub dense_combined_merges: bool,
    pub first_parent_merges: bool,
    pub remerge_diff: bool,

    // Format info
    pub show_notes: bool,
    pub shown_one: bool,
    pub shown_dashes: bool,
    pub show_merge: bool,
    pub show_notes_given: bool,
    pub show_notes_by_default: bool,
    pub show_signature: bool,
    pub pretty_given: bool,
    pub abbrev_commit: bool,
    pub abbrev_commit_given: bool,
    pub zero_commit: bool,
    pub use_terminator: bool,
    pub missing_newline: bool,
    pub date_mode_explicit: bool,
    pub preserve_subject: bool,
    pub force_in_body_from: bool,
    pub encode_email_headers: bool,
    pub include_header: bool,
    pub disable_stdin: bool,
    // --show-linear-break
    pub track_linear: bool,
    pub track_first_time: bool,
    pub linear: bool,

    pub date_mode: DateMode,
    /// unset if negative
    pub expand_tabs_in_log: i32,
    pub expand_tabs_in_log_default: i32,

    pub abbrev: i32,
    pub commit_format: CmitFmt,
    pub loginfo: Option<LogInfo>,
    pub nr: i32,
    pub total: i32,
    pub mime_boundary: Option<Vec<u8>>,
    pub patch_suffix: Option<Vec<u8>>,
    pub numbered_files: bool,
    pub reroll_count: Option<Vec<u8>>,
    pub message_id: Option<Vec<u8>>,
    pub from_ident: Option<FromIdent>,
    pub ref_message_ids: Option<StringList>,
    pub add_signoff: bool,
    pub extra_headers: Option<Vec<u8>>,
    pub subject_prefix: Option<Vec<u8>>,
    pub patch_name_max: i32,
    pub no_inline: bool,
    pub show_log_size: bool,
    pub mailmap: Option<Rc<Mailmap>>,

    /// Filter by commit log message
    pub grep_filter: GrepOpt,

    /// Display history graph
    pub graph: Option<Rc<RefCell<Graph>>>,
    pub graph_max_lanes: i32,
    pub no_graph_indent: bool,
    pub graph_indent_set: bool,

    // special limits
    pub skip_count: i32,
    pub max_count: i32,
    /// `max_count_type`: --max-count-oldest instead of --max-count
    pub max_count_oldest: bool,
    pub max_count_stage: bool,
    /// `TIME_MAX`, which is -1 in C, for no limit
    pub max_age: Timestamp,
    pub max_age_as_filter: Timestamp,
    pub min_age: Timestamp,
    pub min_parents: i32,
    pub max_parents: i32,
    pub include_check: Option<IncludeCheck>,
    pub include_check_obj: Option<IncludeCheckObj>,

    // diff info for patches and for paths limiting
    pub diffopt: DiffOptions,
    pub pruning: DiffOptions,
    prune_state: Rc<PruneState>,

    pub reflog_info: Option<Box<ReflogWalkInfo>>,
    pub children: Option<HashMap<CommitRef, CommitList>>,
    merge_simplification: HashMap<CommitRef, CommitRef>,
    /// Whether a merge is the same as each of its parents.
    treesame: Option<HashMap<CommitRef, Vec<bool>>>,

    /// notes-specific options: which refs to show
    pub notes_opt: DisplayNotesOpt,

    // interdiff
    pub idiff_oid1: Option<ObjectId>,
    pub idiff_oid2: Option<ObjectId>,
    pub idiff_title: Option<Vec<u8>>,

    // range-diff
    pub rdiff1: Option<Vec<u8>>,
    pub rdiff2: Option<Vec<u8>>,
    pub rdiff_log_arg: Vec<Vec<u8>>,
    pub creation_factor: i32,
    pub rdiff_title: Option<Vec<u8>>,

    // commit counts
    pub count_left: i32,
    pub count_right: i32,
    pub count_same: i32,

    /// line level range that we are chasing
    pub line_log_data: HashMap<CommitRef, Vec<LineLogData>>,

    /// copies of the parent lists, for --full-diff display
    saved_parents_slab: Option<CommitSlab<Option<CommitList>>>,

    /// per-commit pathspec for --follow across merges
    pub follow_pathspec_slab: Option<CommitSlab<Option<Vec<u8>>>>,

    previous_parents: CommitList,
    pub ancestry_path_bottoms: Cell<CommitList>,
    pub break_bar: Option<Vec<u8>>,

    pub sources: Option<CommitSlab<Option<Rc<[u8]>>>>,

    topo_walk_info: Option<Box<TopoWalkInfo>>,

    // Commit graph bloom filter fields
    /// Whether there are filters that can be used, `bloom_filter_settings` in C
    has_bloom_filter_settings: bool,
    /// The bloom filter key(s) for the pathspec
    bloom_keyvecs: Vec<Vec<BloomKey>>,

    /// misc. flags related to '--no-kept-objects'
    pub keep_pack_cache_flags: u32,

    /// Location where temporary objects for remerge-diff are written.
    pub remerge_objdir: Option<TmpObjdir>,

    /// Missing commits to be tracked without failing traversal.
    pub missing_commits: OidSet,
}

fn new_commit_queue() -> PrioQueue<'static, CommitRef> {
    PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b))
}

impl RevInfo {
    /// `repo_init_revisions()`
    pub fn new(r: &'static Repository, prefix: Option<&[u8]>) -> RevInfo {
        let prune_state = Rc::new(PruneState::default());
        let mut pruning = DiffOptions::new(r);
        pruning.flags.recursive = true;
        pruning.flags.quick = true;
        let state = prune_state.clone();
        // The goal is to get REV_TREE_NEW as the result only if the
        // diff consists of all '+' (and no other changes), REV_TREE_OLD
        // if the whole diff is removal of old data, and otherwise
        // REV_TREE_DIFFERENT (of course if the trees are the same we
        // want REV_TREE_SAME).
        //
        // The only time we care about the distinction is when
        // remove_empty_trees is in effect, in which case we care only about
        // whether the whole change is REV_TREE_NEW, or if there's another type
        // of change. Which means we can stop the diff early in either of these
        // cases:
        //
        //   1. We're not using remove_empty_trees at all.
        //
        //   2. We saw anything except REV_TREE_NEW.
        pruning.add_remove = Some(Rc::new(move |options, change| {
            let diff = if change.addremove == b'+' { REV_TREE_NEW } else { REV_TREE_OLD };
            let difference = state.tree_difference.get() | diff;
            state.tree_difference.set(difference);
            if !state.remove_empty_trees.get() || difference != REV_TREE_NEW {
                options.flags.has_changes = true;
            }
        }));
        let state = prune_state.clone();
        pruning.change = Some(Rc::new(move |options, _| {
            state.tree_difference.set(REV_TREE_DIFFERENT);
            options.flags.has_changes = true;
        }));

        let mut grep_filter = GrepOpt::new(r);
        grep_filter.status_only = true;

        let mut diffopt = DiffOptions::new(r);
        if let Some(prefix) = prefix
            && diffopt.prefix.is_none()
        {
            diffopt.prefix = Some(prefix.to_vec());
            diffopt.prefix_length = prefix.len();
        }

        RevInfo {
            commits: Cell::new(None),
            commit_queue: new_commit_queue(),
            pending: Vec::new(),
            repo: r,
            boundary_commits: Vec::new(),
            cmdline: Vec::new(),
            filter: ListObjectsFilterOptions::default(),
            ref_excludes: RefExclusions::default(),
            prefix: prefix.map(<[u8]>::to_vec),
            def: None,
            ps_matched: None,
            prune_data: Pathspec::default(),
            rev_input_given: false,
            read_from_stdin: false,
            sort_order: RevSortOrder::InGraphOrder,
            ignore_missing: false,
            ignore_missing_links: false,
            dense: true,
            prune: false,
            no_walk: false,
            unsorted_input: false,
            remove_empty_trees: false,
            simplify_history: true,
            show_pulls: false,
            topo_order: false,
            simplify_merges: false,
            simplify_by_decoration: false,
            single_worktree: false,
            tag_objects: false,
            tree_objects: false,
            blob_objects: false,
            verify_objects: false,
            edge_hint: false,
            edge_hint_aggressive: false,
            limited: false,
            unpacked: false,
            no_kept_objects: false,
            boundary: 0,
            count: false,
            left_right: false,
            left_only: false,
            right_only: false,
            maximal_only: false,
            rewrite_parents: false,
            print_parents: false,
            show_decorations: false,
            reverse: false,
            reverse_output_stage: false,
            cherry_pick: false,
            cherry_mark: false,
            bisect: false,
            ancestry_path: false,
            ancestry_path_implicit_bottoms: false,
            first_parent_only: false,
            exclude_first_parent_only: false,
            line_level_traverse: false,
            tree_blobs_in_commit_order: false,
            do_not_die_on_missing_objects: false,
            exclude_promisor_objects: false,
            diff: false,
            full_diff: false,
            show_root_diff: false,
            match_missing: false,
            no_commit_id: false,
            verbose_header: false,
            always_show_header: false,
            explicit_diff_merges: false,
            merges_need_diff: false,
            merges_imply_patch: false,
            separate_merges: false,
            combine_merges: false,
            combined_all_paths: false,
            dense_combined_merges: false,
            first_parent_merges: false,
            remerge_diff: false,
            show_notes: false,
            shown_one: false,
            shown_dashes: false,
            show_merge: false,
            show_notes_given: false,
            show_notes_by_default: false,
            show_signature: false,
            pretty_given: false,
            abbrev_commit: false,
            abbrev_commit_given: false,
            zero_commit: false,
            use_terminator: false,
            missing_newline: false,
            date_mode_explicit: false,
            preserve_subject: false,
            force_in_body_from: false,
            encode_email_headers: false,
            include_header: false,
            disable_stdin: false,
            track_linear: false,
            track_first_time: false,
            linear: false,
            date_mode: DateMode::default(),
            expand_tabs_in_log: -1,
            expand_tabs_in_log_default: 8,
            abbrev: DEFAULT_ABBREV.get(),
            commit_format: CmitFmt::default(),
            loginfo: None,
            nr: 0,
            total: 0,
            mime_boundary: None,
            patch_suffix: None,
            numbered_files: false,
            reroll_count: None,
            message_id: None,
            from_ident: None,
            ref_message_ids: None,
            add_signoff: false,
            extra_headers: None,
            subject_prefix: None,
            patch_name_max: 0,
            no_inline: false,
            show_log_size: false,
            mailmap: None,
            grep_filter,
            graph: None,
            graph_max_lanes: 0,
            no_graph_indent: false,
            graph_indent_set: false,
            skip_count: -1,
            max_count: -1,
            max_count_oldest: false,
            max_count_stage: false,
            max_age: NO_AGE,
            max_age_as_filter: NO_AGE,
            min_age: NO_AGE,
            min_parents: 0,
            max_parents: -1,
            include_check: None,
            include_check_obj: None,
            diffopt,
            pruning,
            prune_state,
            reflog_info: None,
            children: None,
            merge_simplification: HashMap::new(),
            treesame: None,
            notes_opt: DisplayNotesOpt::new(),
            idiff_oid1: None,
            idiff_oid2: None,
            idiff_title: None,
            rdiff1: None,
            rdiff2: None,
            rdiff_log_arg: Vec::new(),
            creation_factor: 0,
            rdiff_title: None,
            count_left: 0,
            count_right: 0,
            count_same: 0,
            line_log_data: HashMap::new(),
            saved_parents_slab: None,
            follow_pathspec_slab: None,
            previous_parents: None,
            ancestry_path_bottoms: Cell::new(None),
            break_bar: None,
            sources: None,
            topo_walk_info: None,
            has_bloom_filter_settings: false,
            bloom_keyvecs: Vec::new(),
            keep_pack_cache_flags: 0,
            remerge_objdir: None,
            missing_commits: OidSet::default(),
        }
    }
}

/// Unlimited; -1 in C.
pub const NO_AGE: Timestamp = Timestamp::MAX;

/// `release_revisions()`: what the C function frees that does not free itself.
impl Drop for RevInfo {
    fn drop(&mut self) {
        list_free(self.commits.take());
        list_free(self.ancestry_path_bottoms.take());
        list_free(self.previous_parents.take());
        for list in self.children.take().into_iter().flat_map(HashMap::into_values) {
            list_free(list);
        }
        diff_free(&mut self.diffopt);
        diff_free(&mut self.pruning);
    }
}

/// Appends to a commit list.
#[derive(Default)]
pub(crate) struct ListAppender {
    head: Cell<CommitList>,
    tail: Option<&'static Cell<CommitList>>,
}

impl ListAppender {
    pub(crate) fn push(&mut self, item: CommitRef) {
        self.tail = Some(crate::commit::list_append(item, self.tail.unwrap_or(&self.head)));
    }

    pub(crate) fn list(self) -> CommitList {
        self.head.get()
    }
}

fn list_nodes(list: CommitList) -> impl Iterator<Item = &'static CommitListNode> {
    std::iter::successors(list, |n| n.next.get())
}

fn mark_blob_uninteresting(blob: Option<BlobRef>) {
    if let Some(blob) = blob {
        blob.object.set_flags(UNINTERESTING);
    }
}

fn mark_tree_contents_uninteresting(r: &'static Repository, tree: TreeRef) {
    if tree.parse_gently(the_repository(), true) < 0 {
        return;
    }
    let buffer = tree.buffer().unwrap_or_default();
    let mut desc = TreeDesc::new(tree.object.oid.algo(), &buffer);
    while let Some(entry) = desc.next_entry() {
        match ObjectType::from_mode(entry.mode) {
            ObjectType::Tree => mark_tree_uninteresting(r, lookup_tree(r, &entry.oid)),
            ObjectType::Blob => mark_blob_uninteresting(lookup_blob(r, &entry.oid)),
            // Subproject commit - not in this repository
            _ => {}
        }
    }
    // We don't care about the tree any more
    // after it has been marked uninteresting.
    tree.free_buffer();
}

pub fn mark_tree_uninteresting(r: &'static Repository, tree: Option<TreeRef>) {
    let Some(tree) = tree else { return };
    if tree.object.has(UNINTERESTING) {
        return;
    }
    tree.object.set_flags(UNINTERESTING);
    mark_tree_contents_uninteresting(r, tree);
}

fn add_children_by_path(r: &'static Repository, tree: Option<TreeRef>, map: &mut HashMap<Vec<u8>, OidSet>) {
    let Some(tree) = tree else { return };
    if tree.parse_gently(the_repository(), true) < 0 {
        return;
    }
    let uninteresting = tree.object.has(UNINTERESTING);
    let buffer = tree.buffer().unwrap_or_default();
    let mut desc = TreeDesc::new(tree.object.oid.algo(), &buffer);
    while let Some(entry) = desc.next_entry() {
        match ObjectType::from_mode(entry.mode) {
            ObjectType::Tree => {
                match map.get_mut(entry.path) {
                    Some(trees) => _ = trees.insert(entry.oid),
                    None => _ = map.insert(entry.path.to_vec(), OidSet::from_iter([entry.oid])),
                }
                if uninteresting && let Some(child) = lookup_tree(r, &entry.oid) {
                    child.object.set_flags(UNINTERESTING);
                }
            }
            ObjectType::Blob => {
                if uninteresting && let Some(child) = lookup_blob(r, &entry.oid) {
                    child.object.set_flags(UNINTERESTING);
                }
            }
            // Subproject commit - not in this repository
            _ => {}
        }
    }
    tree.free_buffer();
}

pub fn mark_trees_uninteresting_sparse(r: &'static Repository, trees: &OidSet) {
    let (mut has_interesting, mut has_uninteresting) = (false, false);
    for oid in trees {
        let Some(tree) = lookup_tree(r, oid) else { continue };
        if tree.object.has(UNINTERESTING) {
            has_uninteresting = true;
        } else {
            has_interesting = true;
        }
        if has_interesting && has_uninteresting {
            break;
        }
    }

    // Do not walk unless we have both types of trees.
    if !has_uninteresting || !has_interesting {
        return;
    }
    let mut map = HashMap::new();
    for oid in trees {
        add_children_by_path(r, lookup_tree(r, oid), &mut map);
    }
    for trees in map.values() {
        mark_trees_uninteresting_sparse(r, trees);
    }
}

fn mark_one_parent_uninteresting(first_parent_only: bool, commit: CommitRef, pending: &mut Vec<CommitRef>) {
    if commit.object.has(UNINTERESTING) {
        return;
    }
    commit.object.set_flags(UNINTERESTING);

    // Normally we haven't parsed the parent
    // yet, so we won't have a parent of a parent
    // here. However, it may turn out that we've
    // reached this commit some other way (where it
    // wasn't uninteresting), in which case we need
    // to mark its parents recursively too..
    pending.extend(list_iter(commit.parents()).take(if first_parent_only { 1 } else { usize::MAX }));
}

/// `mark_parents_uninteresting()`; `exclude_first_parent_only` is that of the
/// revisions.
pub fn mark_parents_uninteresting(exclude_first_parent_only: bool, commit: CommitRef) {
    let mut pending = Vec::new();
    let limit = if exclude_first_parent_only { 1 } else { usize::MAX };
    for parent in list_iter(commit.parents()).take(limit) {
        mark_one_parent_uninteresting(exclude_first_parent_only, parent, &mut pending);
    }
    while let Some(commit) = pending.pop() {
        mark_one_parent_uninteresting(exclude_first_parent_only, commit, &mut pending);
    }
}

impl RevInfo {
    fn add_pending_object_with_path(&mut self, obj: Option<ObjectRef>, name: &[u8], mode: u32, path: Option<&[u8]>) {
        let Some(obj) = obj else { return };
        if self.no_walk && obj.has(UNINTERESTING) {
            self.no_walk = false;
        }
        if let Some(info) = &mut self.reflog_info
            && let Some(commit) = obj.as_commit()
        {
            let mut buf = Vec::new();
            let options = InterpretBranchNameOptions::default();
            let len = repo_interpret_branch_name(the_repository(), name, &mut buf, &options);
            if let Ok(len) = usize::try_from(len)
                && 0 < len
                && len < name.len()
                && !buf.is_empty()
            {
                buf.extend_from_slice(&name[len..]);
            }
            info.add(commit, if buf.is_empty() { name } else { &buf });
            return; // do not add the commit itself
        }
        self.pending.push(ObjectArrayEntry {
            item: obj,
            name: Some(name.to_vec()),
            path: path.map(<[u8]>::to_vec),
            mode,
        });
    }

    /// `add_pending_object()`
    pub fn add_pending_object(&mut self, obj: Option<ObjectRef>, name: &[u8]) {
        self.add_pending_object_with_path(obj, name, S_IFINVALID, None);
    }

    /// `add_head_to_pending()`
    pub fn add_head_to_pending(&mut self) {
        if let Some(oid) = repo_get_oid(the_repository(), b"HEAD")
            && let Some(obj) = self.repo.parse_object(&oid)
        {
            self.add_pending_object(Some(obj), b"HEAD");
        }
    }

    /// `get_reference()`: `None` for a missing object that was asked to be ignored.
    fn get_reference(&mut self, name: &[u8], oid: &ObjectId, flags: u32) -> Option<ObjectRef> {
        let parse_flags =
            if self.verify_objects { 0 } else { PARSE_OBJECT_SKIP_HASH_CHECK | PARSE_OBJECT_DISCARD_TREE };
        let Some(object) = self.repo.parse_object_with_flags(oid, parse_flags) else {
            if self.ignore_missing || self.exclude_promisor_objects && is_promisor_object(self.repo, oid) {
                return None;
            }
            if self.do_not_die_on_missing_objects {
                self.missing_commits.insert(*oid);
                return None;
            }
            die!("bad object {}", b(name));
        };
        object.set_flags(flags);
        Some(object)
    }

    /// `add_pending_oid()`
    pub fn add_pending_oid(&mut self, name: &[u8], oid: &ObjectId, flags: u32) {
        let object = self.get_reference(name, oid, flags);
        self.add_pending_object(object, name);
    }

    fn handle_commit(&mut self, entry: &ObjectArrayEntry) -> Option<CommitRef> {
        let mut object = entry.item;
        let name = entry.name.as_deref().unwrap_or_default();
        let mut path = entry.path.as_deref();
        let mut mode = entry.mode;
        let flags = object.flags();
        let uninteresting = flags & UNINTERESTING != 0;

        // Tag object? Look what it points to..
        while let Some(tag) = object.as_tag() {
            if self.tag_objects && !uninteresting {
                self.add_pending_object(Some(object), tag.tag().unwrap_or_default());
            }
            let oid = tag.tagged_oid();
            object = match self.repo.parse_object(&oid) {
                Some(object) => object,
                None => {
                    if self.ignore_missing_links
                        || uninteresting
                        || self.exclude_promisor_objects && is_promisor_object(self.repo, &oid)
                    {
                        return None;
                    }
                    if self.do_not_die_on_missing_objects {
                        self.missing_commits.insert(oid);
                        return None;
                    }
                    die!("bad object {}", oid);
                }
            };
            object.set_flags(flags);
            // We'll handle the tagged object by looping or dropping
            // through to the non-tag handlers below. Do not
            // propagate path data from the tag's pending entry.
            path = None;
            mode = 0;
        }

        // Commit object? Just return it, we'll do all the complex
        // reachability crud.
        if let Some(commit) = object.as_commit() {
            if commit.parse(self.repo) < 0 {
                die!(raw "unable to parse commit {}", b(name));
            }
            if uninteresting {
                mark_parents_uninteresting(self.exclude_first_parent_only, commit);
                if !self.topo_order || !generation_numbers_enabled(the_repository()) {
                    self.limited = true;
                }
            }
            if let Some(sources) = &mut self.sources {
                sources.at(commit).get_or_insert_with(|| name.into());
            }
            return Some(commit);
        }

        // Tree object? Either mark it uninteresting, or add it
        // to the list of objects to look at later..
        if let Some(tree) = object.as_tree() {
            if self.tree_objects {
                if uninteresting {
                    mark_tree_contents_uninteresting(self.repo, tree);
                } else {
                    self.add_pending_object_with_path(Some(object), name, mode, path);
                }
            }
            return None;
        }

        // Blob object? You know the drill by now..
        if object.as_blob().is_some() {
            if self.blob_objects && !uninteresting {
                self.add_pending_object_with_path(Some(object), name, mode, path);
            }
            return None;
        }
        die!("{} is unknown object", b(name));
    }
}

/// A definition of "relevant" commit that we can use to simplify limited graphs
/// by eliminating side branches.
///
/// A "relevant" commit is one that is !UNINTERESTING (ie we are including it
/// in our list), or that is a specified BOTTOM commit. Then after computing
/// a limited list, during processing we can generally ignore boundary merges
/// coming from outside the graph, (ie from irrelevant parents), and treat
/// those merges as if they were single-parent. TREESAME is defined to consider
/// only relevant parents, if any. If we are TREESAME to our on-graph parents,
/// we don't care if we were !TREESAME to non-graph parents.
///
/// Treating bottom commits as relevant ensures that a limited graph's
/// connection to the actual bottom commit is not viewed as a side branch, but
/// treated as part of the graph. For example:
///
/// ```text
///   ....Z...A---X---o---o---B
///        .     /
///         W---Y
/// ```
///
/// When computing "A..B", the A-X connection is at least as important as
/// Y-X, despite A being flagged UNINTERESTING.
///
/// And when computing --ancestry-path "A..B", the A-X connection is more
/// important than Y-X, despite both A and Y being flagged UNINTERESTING.
fn relevant_commit(commit: CommitRef) -> bool {
    commit.object.flags() & (UNINTERESTING | BOTTOM) != UNINTERESTING
}

const REV_TREE_SAME: u8 = 0;
/// Only new files
const REV_TREE_NEW: u8 = 1;
/// Only files removed
const REV_TREE_OLD: u8 = 2;
/// Mixed changes
const REV_TREE_DIFFERENT: u8 = 3;

thread_local! {
    static BLOOM_FILTER_ATEXIT_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static COUNT_BLOOM_FILTER_MAYBE: Cell<i64> = const { Cell::new(0) };
    static COUNT_BLOOM_FILTER_DEFINITELY_NOT: Cell<i64> = const { Cell::new(0) };
    static COUNT_BLOOM_FILTER_FALSE_POSITIVE: Cell<i64> = const { Cell::new(0) };
    static COUNT_BLOOM_FILTER_NOT_PRESENT: Cell<i64> = const { Cell::new(0) };
}

fn count(counter: &'static std::thread::LocalKey<Cell<i64>>) {
    counter.set(counter.get() + 1);
}

fn trace2_bloom_filter_statistics_atexit() {
    let mut jw = JsonWriter::new();
    jw.object_begin(false);
    jw.object_intmax("filter_not_present", COUNT_BLOOM_FILTER_NOT_PRESENT.get());
    jw.object_intmax("maybe", COUNT_BLOOM_FILTER_MAYBE.get());
    jw.object_intmax("definitely_not", COUNT_BLOOM_FILTER_DEFINITELY_NOT.get());
    jw.object_intmax("false_positive", COUNT_BLOOM_FILTER_FALSE_POSITIVE.get());
    jw.end();
    trace2::data_json("bloom", Some(the_repository()), "statistics", &jw);
}

fn forbid_bloom_filters(spec: &Pathspec) -> bool {
    let allowed_magic = PATHSPEC_FROMTOP | PATHSPEC_MAXDEPTH | PATHSPEC_LITERAL | PATHSPEC_GLOB | PATHSPEC_ATTR;
    spec.magic & !allowed_magic != 0 || spec.items.iter().any(|item| item.magic & !allowed_magic != 0)
}

fn convert_pathspec_to_bloom_keyvec(pi: &PathspecItem, settings: &BloomFilterSettings) -> Option<Vec<BloomKey>> {
    let mut path = &pi.match_[..pi.nowildcard_len];
    if path.len() != pi.match_.len() {
        // for path like "dir/file*", nowildcard part would be
        // "dir/file", but only "dir" should be used for the
        // bloom filter.
        path = &path[..path.iter().rposition(|&c| c == b'/').map_or(0, |slash| slash + 1)];
    }
    // remove single trailing slash from path, if needed
    path = path.strip_suffix(b"/").unwrap_or(path);
    (!path.is_empty()).then(|| bloom_keyvec_new(path, settings))
}

impl RevInfo {
    /// Return a single relevant commit from a parent list. If we are a TREESAME
    /// commit, and this selects one of our parents, then we can safely simplify to
    /// that parent.
    fn one_relevant_parent(&self, orig: CommitList) -> Option<CommitRef> {
        let first = orig?;
        // For 1-parent commits, or if first-parent-only, then return that
        // first parent (even if not "relevant" by the above definition).
        // TREESAME will have been set purely on that parent.
        if self.first_parent_only || first.next.get().is_none() {
            return Some(first.item.get());
        }

        // For multi-parent commits, identify a sole relevant parent, if any.
        // If we have only one relevant parent, then TREESAME will be set purely
        // with regard to that parent, and we can simplify accordingly.
        //
        // If we have more than one relevant parent, or no relevant parents
        // (and multiple irrelevant ones), then we can't select a parent here
        // and return None.
        let mut relevant = list_iter(orig).filter(|&c| relevant_commit(c));
        let only = relevant.next()?;
        relevant.next().is_none().then_some(only)
    }

    fn prepare_to_use_bloom_filter(&mut self) {
        self.bloom_keyvecs.clear();
        let Some(first) = self.commits.get() else { return };
        if forbid_bloom_filters(&self.prune_data) {
            return;
        }
        first.item.get().parse(self.repo);
        let settings = get_bloom_filter_settings(self.repo);
        self.has_bloom_filter_settings = settings.is_some();
        let Some(settings) = settings else { return };
        if self.pruning.pathspec.items.is_empty() {
            return;
        }
        let keyvecs: Option<Vec<_>> =
            self.pruning.pathspec.items.iter().map(|item| convert_pathspec_to_bloom_keyvec(item, &settings)).collect();
        self.has_bloom_filter_settings = keyvecs.is_some();
        let Some(keyvecs) = keyvecs else { return };
        self.bloom_keyvecs = keyvecs;

        if trace2::is_enabled() && !BLOOM_FILTER_ATEXIT_REGISTERED.replace(true) {
            stdio::atexit(trace2_bloom_filter_statistics_atexit);
        }
    }

    pub(crate) fn has_bloom_filter_settings(&self) -> bool {
        self.has_bloom_filter_settings
    }

    /// `None` if there is no filter.
    fn check_maybe_different_in_bloom_filter(&self, commit: CommitRef) -> Option<bool> {
        if commit_graph_generation(commit) == GENERATION_NUMBER_INFINITY {
            return None;
        }
        let Some(filter) = get_bloom_filter(self.repo, commit) else {
            count(&COUNT_BLOOM_FILTER_NOT_PRESENT);
            return None;
        };
        // A filter that cannot answer (-1 in C) means "maybe".
        let result = self.bloom_keyvecs.iter().map(|keys| filter.contains_vec(keys)).find(|r| *r != Some(false));
        count(if result.is_some() { &COUNT_BLOOM_FILTER_MAYBE } else { &COUNT_BLOOM_FILTER_DEFINITELY_NOT });
        match result {
            Some(result) => result,
            None => Some(false),
        }
    }

    fn diff_for_pruning(&mut self, old: Option<&ObjectId>, new: &ObjectId) -> u8 {
        self.prune_state.tree_difference.set(REV_TREE_SAME);
        self.prune_state.remove_empty_trees.set(self.remove_empty_trees);
        self.pruning.flags.has_changes = false;
        diff_tree_oid(old, Some(new), b"", &mut self.pruning);
        self.prune_state.tree_difference.get()
    }

    fn compare_tree(&mut self, parent: CommitRef, commit: CommitRef, nth_parent: usize) -> u8 {
        let Some(t1) = parent.tree(the_repository()) else { return REV_TREE_NEW };
        let Some(t2) = commit.tree(the_repository()) else { return REV_TREE_OLD };

        if self.simplify_by_decoration {
            // If we are simplifying by decoration, then the commit
            // is worth showing if it has a tag pointing at it.
            if has_name_decoration(commit.obj()) {
                return REV_TREE_DIFFERENT;
            }
            // A commit that is not pointed by a tag is uninteresting
            // if we are not limited by path.  This means that you will
            // see the usual "commits that touch the paths" plus any
            // tagged commit by specifying both --simplify-by-decoration
            // and pathspec.
            if self.prune_data.items.is_empty() {
                return REV_TREE_SAME;
            }
        }

        let mut bloom_ret = Some(true);
        if !self.bloom_keyvecs.is_empty() && nth_parent == 0 {
            bloom_ret = self.check_maybe_different_in_bloom_filter(commit);
            if bloom_ret == Some(false) {
                return REV_TREE_SAME;
            }
        }

        let difference = self.diff_for_pruning(Some(&t1.object.oid), &t2.object.oid);
        if nth_parent == 0 && bloom_ret == Some(true) && difference == REV_TREE_SAME {
            count(&COUNT_BLOOM_FILTER_FALSE_POSITIVE);
        }
        difference
    }

    fn same_tree_as_empty(&mut self, commit: CommitRef, nth_parent: usize) -> bool {
        let Some(t1) = commit.tree(the_repository()) else { return false };
        let mut bloom_ret = None;
        if nth_parent == 0 && !self.bloom_keyvecs.is_empty() {
            bloom_ret = self.check_maybe_different_in_bloom_filter(commit);
            if bloom_ret == Some(false) {
                return true;
            }
        }
        let same = self.diff_for_pruning(None, &t1.object.oid) == REV_TREE_SAME;
        if bloom_ret == Some(true) && same {
            count(&COUNT_BLOOM_FILTER_FALSE_POSITIVE);
        }
        same
    }

    fn treesame_mut(&mut self, commit: CommitRef) -> Option<&mut Vec<bool>> {
        self.treesame.as_mut()?.get_mut(&commit)
    }

    /// Must be called immediately after removing the nth_parent from a commit's
    /// parent list, if we are maintaining the per-parent treesame decoration.
    /// This does not recalculate the master TREESAME flag - update_treesame()
    /// should be called to update it after a sequence of treesame modifications
    /// that may have affected it.
    fn compact_treesame(&mut self, commit: CommitRef, nth_parent: usize) {
        let set = |same: bool| {
            if same {
                commit.object.set_flags(TREESAME);
            } else {
                commit.object.clear_flags(TREESAME);
            }
        };
        let Some(first) = commit.parents() else {
            // Have just removed the only parent from a non-merge.
            // Different handling, as we lack decoration.
            if nth_parent != 0 {
                die!("compact_treesame {}", nth_parent);
            }
            set(self.same_tree_as_empty(commit, nth_parent));
            return;
        };

        let dense = self.dense;
        let Some(st) = self.treesame_mut(commit).filter(|st| nth_parent < st.len()) else {
            die!("compact_treesame {}", nth_parent);
        };
        st.remove(nth_parent);

        // If we've just become a non-merge commit, update TREESAME
        // immediately, and remove the no-longer-needed decoration.
        // If still a merge, defer update until update_treesame().
        if let [same] = st[..] {
            if first.next.get().is_some() {
                die!("compact_treesame parents mismatch");
            }
            set(same && dense);
            self.treesame.as_mut().map(|map| map.remove(&commit));
        }
    }

    fn update_treesame(&mut self, commit: CommitRef) {
        if commit.parents().is_none_or(|first| first.next.get().is_none()) {
            return;
        }
        let Some(st) = self.treesame_mut(commit) else { die!("update_treesame {}", commit.object.oid) };
        let mut relevant_parents = false;
        let (mut relevant_change, mut irrelevant_change) = (false, false);
        for (parent, &same) in list_iter(commit.parents()).zip(&*st) {
            if relevant_commit(parent) {
                relevant_change |= !same;
                relevant_parents = true;
            } else {
                irrelevant_change |= !same;
            }
        }
        if if relevant_parents { relevant_change } else { irrelevant_change } {
            commit.object.clear_flags(TREESAME);
        } else {
            commit.object.set_flags(TREESAME);
        }
    }

    /// TREESAME is irrelevant unless prune && dense;
    /// if simplify_history is set, we can't have a mixture of TREESAME and
    ///    !TREESAME INTERESTING parents (and we don't have treesame
    ///    decoration anyway);
    /// if first_parent_only is set, then the TREESAME flag is locked
    ///    against the first parent (and again we lack treesame decoration).
    fn limiting_can_increase_treesame(&self) -> bool {
        self.prune && self.dense && !self.simplify_history && !self.first_parent_only
    }

    fn try_to_simplify_commit(&mut self, commit: CommitRef) {
        // If we don't do pruning, everything is interesting
        if !self.prune || commit.tree(the_repository()).is_none() {
            return;
        }

        let Some(first) = commit.parents() else {
            // Pretend as if we are comparing ourselves to the
            // (non-existent) first parent of this commit object. Even
            // though no such parent exists, its changed-path Bloom filter
            // (if one exists) is relative to the empty tree, using Bloom
            // filters is allowed here.
            if self.same_tree_as_empty(commit, 0) {
                commit.object.set_flags(TREESAME);
            }
            return;
        };

        // Normal non-merge commit? If we don't want to make the
        // history dense, we consider it always to be a change..
        if !self.dense && first.next.get().is_none() {
            return;
        }

        let mut have_treesame = false;
        let (mut relevant_change, mut irrelevant_change) = (false, false);
        let mut relevant_parents = false;
        for (nth_parent, node) in list_nodes(Some(first)).enumerate() {
            let p = node.item.get();
            relevant_parents |= relevant_commit(p);

            if nth_parent == 1 {
                // This our second loop iteration - so we now know
                // we're dealing with a merge.
                //
                // Do not compare with later parents when we care only about
                // the first parent chain, in order to avoid derailing the
                // traversal to follow a side branch that brought everything
                // in the path we are limited to by the pathspec.
                if self.first_parent_only {
                    break;
                }
                // If this will remain a potentially-simplifiable
                // merge, remember per-parent treesame if needed.
                // Initialise the array with the comparison from our
                // first iteration.
                if let Some(treesame) = &mut self.treesame
                    && !self.simplify_history
                    && !commit.object.has(UNINTERESTING)
                {
                    let mut st = vec![false; list_count(commit.parents())];
                    st[0] = !(irrelevant_change || relevant_change);
                    treesame.insert(commit, st);
                    have_treesame = true;
                }
            }
            if p.parse(self.repo) < 0 {
                die!("cannot simplify commit {} (because of {})", commit.object.oid, p.object.oid);
            }
            let difference = self.compare_tree(p, commit, nth_parent);
            if difference == REV_TREE_SAME {
                if !self.simplify_history || !relevant_commit(p) {
                    // Even if a merge with an uninteresting
                    // side branch brought the entire change
                    // we are interested in, we do not want
                    // to lose the other branches of this
                    // merge, so we just keep going.
                    if have_treesame && let Some(st) = self.treesame_mut(commit) {
                        st[nth_parent] = true;
                    }
                    continue;
                }

                list_free(node.next.take());
                while commit.parents().is_some_and(|head| !std::ptr::eq(head, node)) {
                    pop_commit(commit.parents_cell());
                }

                // A merge commit is a "diversion" if it is not
                // TREESAME to its first parent but is TREESAME
                // to a later parent. In the simplified history,
                // we "divert" the history walk to the later
                // parent. These commits are shown when "show_pulls"
                // is enabled, so do not mark the object as
                // TREESAME here.
                if !self.show_pulls || nth_parent == 0 {
                    commit.object.set_flags(TREESAME);
                }
                return;
            }

            if difference == REV_TREE_NEW && self.remove_empty_trees && self.same_tree_as_empty(p, nth_parent) {
                // We are adding all the specified
                // paths from this parent, so the
                // history beyond this parent is not
                // interesting.  Remove its parents
                // (they are grandparents for us).
                // IOW, we pretend this parent is a
                // "root" commit.
                if p.parse(self.repo) < 0 {
                    die!("cannot simplify commit {} (invalid {})", commit.object.oid, p.object.oid);
                }
                list_free(p.parents_cell().take());
            }

            if relevant_commit(p) {
                relevant_change = true;
            } else {
                irrelevant_change = true;
            }
            if nth_parent == 0 {
                commit.object.set_flags(PULL_MERGE);
            }
        }

        // TREESAME is straightforward for single-parent commits. For merge
        // commits, it is most useful to define it so that "irrelevant"
        // parents cannot make us !TREESAME - if we have any relevant
        // parents, then we only consider TREESAMEness with respect to them,
        // allowing irrelevant merges from uninteresting branches to be
        // simplified away. Only if we have only irrelevant parents do we
        // base TREESAME on them. Note that this logic is replicated in
        // update_treesame, which should be kept in sync.
        if !(if relevant_parents { relevant_change } else { irrelevant_change }) {
            commit.object.set_flags(TREESAME);
        }
    }
}
