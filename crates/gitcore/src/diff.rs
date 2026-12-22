//! Showing differences. Ported from diff.c and diff.h, in parts:
//!
//! * [`config`]: configuration and the values it shares with options
//! * [`emit`]: output of lines, buffered to detect moved ones
//! * [`words`][]: `--word-diff`
//! * [`stat`]: `--stat` and its relatives, `--dirstat`
//! * [`filespec`]: contents of files, textconv, external programs
//! * [`patch`]: patches, `--check`
//! * [`options`]: set-up and parsing
//! * [`flush`]: the queue and its output
//!
//! Upstream queues pairs in the global `diff_queued_diff`; here the queue is
//! part of the options.
//!
//! Copyright (C) 2005 Junio C Hamano

mod config;
mod emit;
mod filespec;
mod flush;
mod options;
mod patch;
mod stat;
mod words;

pub use config::*;
pub use emit::*;
pub use filespec::*;
pub use flush::*;
pub use options::*;
pub use patch::*;
pub use stat::*;

use crate::color::{GitColorbool, want_color_fd};
use crate::diffcore::{DiffFilespec, DiffQueue};
use crate::environment::PAGER_USE_COLOR;
use crate::hash::ObjectId;
use crate::oidset::OidSet;
use crate::pager::pager_in_use;
use crate::pathspec::Pathspec;
use crate::pending::IndexState;
use crate::regex::Regex;
use crate::repository::Repository;
use crate::stdio::Stream;
use crate::string_list::StringList;
use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::MutexGuard;

pub const DIFF_FORMAT_RAW: u32 = 0x0001;
pub const DIFF_FORMAT_DIFFSTAT: u32 = 0x0002;
pub const DIFF_FORMAT_NUMSTAT: u32 = 0x0004;
pub const DIFF_FORMAT_SUMMARY: u32 = 0x0008;
pub const DIFF_FORMAT_PATCH: u32 = 0x0010;
pub const DIFF_FORMAT_SHORTSTAT: u32 = 0x0020;
pub const DIFF_FORMAT_DIRSTAT: u32 = 0x0040;
// These override all above
pub const DIFF_FORMAT_NAME: u32 = 0x0100;
pub const DIFF_FORMAT_NAME_STATUS: u32 = 0x0200;
pub const DIFF_FORMAT_CHECKDIFF: u32 = 0x0400;
/// Same as `output_format = 0` but we know that `-s` flag was given
/// and we should not give default value to `output_format`.
pub const DIFF_FORMAT_NO_OUTPUT: u32 = 0x0800;
pub const DIFF_FORMAT_CALLBACK: u32 = 0x1000;

macro_rules! diff_flags {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// Boolean options that affect the operation, but some do
        /// not have anything to do with the diffcore library.
        #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
        pub struct DiffFlags {
            $($(#[$doc])* pub $name: bool,)*
        }
        impl DiffFlags {
            /// `diff_flags_or()`
            pub fn or(&mut self, other: &DiffFlags) {
                $(self.$name |= other.$name;)*
            }
        }
    };
}
diff_flags! {
    /// Tells if tree traversal done by tree-diff should recursively descend
    /// into a tree object pair that are different in preimage and postimage set.
    recursive,
    tree_in_recursive,
    /// Historically diff_tree_combined() overrides recursive to 1. To
    /// suppress this behavior, set the flag below.
    /// It has no effect if recursive is already set to 1.
    no_recursive_diff_tree_combined,
    /// Affects the way how a file that is seemingly binary is treated.
    binary,
    text,
    /// Tells the patch output format not to use abbreviated object names on the
    /// "index" lines.
    full_index,
    /// Affects if diff-files shows removed files.
    silent_on_remove,
    /// Tells the diffcore library that the caller is feeding unchanged
    /// filepairs to allow copies from unmodified files be detected.
    find_copies_harder,
    follow_renames,
    follow_merges,
    rename_empty,
    /// Internal; used for optimization to see if there is any change.
    has_changes,
    quick,
    /// Tells diff-files that the input is not tracked files but files in random
    /// locations on the filesystem.
    no_index,
    /// Tells output routine that it is Ok to call user specified patch output
    /// routine. Plumbing disables this to ensure stable output.
    allow_external,
    /// For communication between the calling program and the options parser;
    /// tell the calling program to signal the presence of difference using
    /// program exit code.
    exit_with_status,
    /// Tells the library that the calling program is feeding the filepairs
    /// reversed; `one` is two, and `two` is one.
    reverse_diff,
    check_failed,
    relative_name,
    ignore_submodules,
    dirstat_cumulative,
    dirstat_by_file,
    allow_textconv,
    textconv_set_via_cmdline,
    diff_from_contents,
    dirty_submodules,
    ignore_untracked_in_submodules,
    ignore_submodule_set,
    ignore_dirty_submodules,
    override_submodule_config,
    dirstat_by_line,
    funccontext,
    default_follow_renames,
    default_follow_merges,
    stat_with_summary,
    suppress_diff_headers,
    dual_color_diffed_diffs,
    suppress_hunk_header_line_count,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DiffWordsType {
    #[default]
    None,
    Porcelain,
    Plain,
    Color,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DiffSubmoduleFormat {
    #[default]
    Short,
    Log,
    InlineDiff,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum ColorMoved {
    No,
    Plain,
    Blocks,
    Zebra,
    ZebraDim,
}
pub const COLOR_MOVED_DEFAULT: ColorMoved = ColorMoved::Zebra;
pub(crate) const COLOR_MOVED_MIN_ALNUM_COUNT: i32 = 20;

// XDF_WHITESPACE_FLAGS regarding block detection are set at 2, 3, 4
pub const COLOR_MOVED_WS_ALLOW_INDENTATION_CHANGE: u64 = 1 << 5;
pub const COLOR_MOVED_WS_ERROR: u64 = 1 << 0;

// white-space error highlighting
pub const WSEH_NEW: u32 = 1 << 16;
pub const WSEH_CONTEXT: u32 = 1 << 17;
pub const WSEH_OLD: u32 = 1 << 18;

pub const OUTPUT_INDICATOR_NEW: usize = 0;
pub const OUTPUT_INDICATOR_OLD: usize = 1;
pub const OUTPUT_INDICATOR_CONTEXT: usize = 2;

pub const DIFF_DETECT_RENAME: i32 = 1;
pub const DIFF_DETECT_COPY: i32 = 2;

pub const DIFF_PICKAXE_ALL: u32 = 1;
pub const DIFF_PICKAXE_REGEX: u32 = 2;
/// traditional plumbing counter
pub const DIFF_PICKAXE_KIND_S: u32 = 4;
/// grep in the patch
pub const DIFF_PICKAXE_KIND_G: u32 = 8;
/// specific object IDs
pub const DIFF_PICKAXE_KIND_OBJFIND: u32 = 16;
pub const DIFF_PICKAXE_KINDS_MASK: u32 = DIFF_PICKAXE_KIND_S | DIFF_PICKAXE_KIND_G | DIFF_PICKAXE_KIND_OBJFIND;
pub const DIFF_PICKAXE_KINDS_G_REGEX_MASK: u32 = DIFF_PICKAXE_KIND_G | DIFF_PICKAXE_REGEX;
pub const DIFF_PICKAXE_KINDS_ALL_OBJFIND_MASK: u32 = DIFF_PICKAXE_ALL | DIFF_PICKAXE_KIND_OBJFIND;
pub const DIFF_PICKAXE_IGNORE_CASE: u32 = 32;

// diff-raw status letters
pub const DIFF_STATUS_ADDED: u8 = b'A';
pub const DIFF_STATUS_COPIED: u8 = b'C';
pub const DIFF_STATUS_DELETED: u8 = b'D';
pub const DIFF_STATUS_MODIFIED: u8 = b'M';
pub const DIFF_STATUS_RENAMED: u8 = b'R';
pub const DIFF_STATUS_TYPE_CHANGED: u8 = b'T';
pub const DIFF_STATUS_UNKNOWN: u8 = b'X';
pub const DIFF_STATUS_UNMERGED: u8 = b'U';
// these are not diff-raw status letters proper, but used by
// diffcore-filter insn to specify additional restrictions.
pub const DIFF_STATUS_FILTER_AON: u8 = b'*';
pub const DIFF_STATUS_FILTER_BROKEN: u8 = b'B';

pub const COMMON_DIFF_OPTIONS_HELP: &str = "
common diff options:
  -z            output diff-raw with lines terminated with NUL.
  -p            output patch format.
  -u            synonym for -p.
  --patch-with-raw
                output both a patch and the diff-raw format.
  --stat        show diffstat instead of patch.
  --numstat     show numeric diffstat instead of patch.
  --patch-with-stat
                output a patch and prepend its diffstat.
  --name-only   show only names of changed files.
  --name-status show names and status of changed files.
  --full-index  show full object name on index lines.
  --abbrev=<n>  abbreviate object names in diff-tree header and diff-raw.
  -R            swap input file pairs.
  -B            detect complete rewrites.
  -M            detect renames.
  -C            detect copies.
  --find-copies-harder
                try unchanged files as candidate for copy detection.
  -l<n>         limit rename attempts up to <n> paths.
  -O<file>      reorder diffs according to the <file>.
  -S<string>    find filepair whose only one side contains the string.
  --pickaxe-all
                show all files diff when -S is used and hit is found.
  -a  --text    treat all files as text.
";

/// The arguments of `change_fn_t`.
#[derive(Clone, Copy)]
pub struct DiffChange<'a> {
    pub old_mode: u32,
    pub new_mode: u32,
    pub old_oid: &'a ObjectId,
    pub new_oid: &'a ObjectId,
    pub old_oid_valid: bool,
    pub new_oid_valid: bool,
    pub fullpath: &'a [u8],
    pub old_dirty_submodule: u32,
    pub new_dirty_submodule: u32,
}

/// The arguments of `add_remove_fn_t`.
#[derive(Clone, Copy)]
pub struct DiffAddRemove<'a> {
    /// `+` or `-`
    pub addremove: u8,
    pub mode: u32,
    pub oid: &'a ObjectId,
    pub oid_valid: bool,
    pub fullpath: &'a [u8],
    pub dirty_submodule: u32,
}

pub type ChangeFn = Rc<dyn Fn(&mut DiffOptions, &DiffChange<'_>)>;
pub type AddRemoveFn = Rc<dyn Fn(&mut DiffOptions, &DiffAddRemove<'_>)>;
/// `pathchange_fn_t`: returns whether to keep the path in the resulting list.
pub type PathchangeFn = Rc<dyn Fn(&mut DiffOptions, &CombineDiffPath) -> bool>;
pub type DiffFormatFn = Rc<dyn Fn(&DiffQueue, &mut DiffOptions)>;
pub type DiffPrefixFn = Rc<dyn Fn(&DiffOptions) -> Vec<u8>>;

/// `struct combine_diff_path`; the list is a `Vec`.
#[derive(Clone, Debug)]
pub struct CombineDiffPath {
    pub path: Vec<u8>,
    pub mode: u32,
    pub oid: ObjectId,
    pub parent: Vec<CombineDiffParent>,
}

#[derive(Clone, Debug)]
pub struct CombineDiffParent {
    pub status: u8,
    pub mode: u32,
    pub oid: ObjectId,
    /// This per-parent path is filled only when doing a combined
    /// diff with `combined_all_paths` set, and only if the path
    /// differs from the post-image (e.g., a rename or copy).
    pub path: Option<Vec<u8>>,
}

/// `diff_options.file`
#[derive(Clone)]
pub enum DiffFile {
    Stdout,
    Stream(Rc<RefCell<Stream>>),
    /// `NULL`: only find out whether there are changes.
    None,
}

/// A locked output stream. Do not call back into other code while holding it.
pub enum DiffOut<'a> {
    Stdout(MutexGuard<'static, Stream>),
    Stream(RefMut<'a, Stream>),
}

impl Deref for DiffOut<'_> {
    type Target = Stream;
    fn deref(&self) -> &Stream {
        match self {
            DiffOut::Stdout(s) => s,
            DiffOut::Stream(s) => s,
        }
    }
}

impl DerefMut for DiffOut<'_> {
    fn deref_mut(&mut self) -> &mut Stream {
        match self {
            DiffOut::Stdout(s) => s,
            DiffOut::Stream(s) => s,
        }
    }
}

/// `struct diff_options`: the set of options the calling program wants to affect
/// the operation of diffcore library with.
pub struct DiffOptions {
    /// `diff_queued_diff`
    pub queue: DiffQueue,

    pub orderfile: Option<Vec<u8>>,
    /// `--rotate-to=<file>` would start showing at `<file>` and when
    /// the output reaches the end, wrap around by default.
    /// Setting `skip_instead_of_rotate` to true stops the output at the
    /// end, effectively discarding the earlier part of the output
    /// before `<file>`'s diff (this is used to implement the
    /// `--skip-to=<file>` option).
    ///
    /// When `rotate_to_strict` is set, it is an error if there is no
    /// `<file>` in the diff. Otherwise, the output starts at the
    /// path that is the same as, or first path that sorts after,
    /// `<file>`. Because it is unreasonable to require the exact
    /// match for `git log -p --rotate-to=<file>` (i.e. not all
    /// commit would touch that single `<file>`), `git log` sets it
    /// to false. `git diff` sets it to true to detect an error
    /// in the command line option.
    pub rotate_to: Option<Vec<u8>>,
    pub skip_instead_of_rotate: bool,
    pub rotate_to_strict: bool,
    /// A constant string (can and typically does contain newlines to look for
    /// a block of text, not just a single line) to filter out the filepairs
    /// that do not change the number of strings contained in its preimage and
    /// postimage of the diff_queue.
    pub pickaxe: Option<Vec<u8>>,
    pub pickaxe_opts: u32,
    /// `-I<regex>`
    pub ignore_regex: Vec<Rc<Regex>>,

    pub single_follow: Option<Vec<u8>>,
    pub a_prefix: Option<Vec<u8>>,
    pub b_prefix: Option<Vec<u8>>,
    pub line_prefix: Option<Vec<u8>>,

    pub flags: DiffFlags,

    // diff-filter bits
    pub filter: u32,
    pub filter_not: u32,

    pub use_color: GitColorbool,

    /// Number of context lines to generate in patch output.
    pub context: u32,
    pub interhunkcontext: u32,

    // Affects the way detection logic for complete rewrites, renames and
    // copies.
    pub break_opt: i32,
    pub detect_rename: i32,

    pub irreversible_delete: bool,
    pub skip_stat_unmatch: i32,
    pub line_termination: u8,

    /// The output format used when `diff_flush()` is run.
    pub output_format: u32,

    pub rename_score: i32,
    pub rename_limit: i32,

    pub needed_rename_limit: i32,
    pub degraded_cc_to_c: bool,
    pub show_rename_progress: bool,
    pub dirstat_permille: i32,

    /// Number of hexdigits to abbreviate raw format output to.
    pub abbrev: i32,

    /// If non-zero, then stop computing after this many changes.
    pub max_changes: i32,

    pub ita_invisible_in_index: bool,
    pub ws_error_highlight: u32,
    pub prefix: Option<Vec<u8>>,
    pub prefix_length: usize,
    pub stat_sep: Option<Vec<u8>>,
    pub xdl_opts: u64,
    pub ignore_driver_algorithm: bool,

    /// see Documentation/diff-options.adoc
    pub anchors: Vec<Vec<u8>>,

    pub stat_width: i32,
    pub stat_name_width: i32,
    pub stat_graph_width: i32,
    pub stat_count: i32,
    pub word_regex: Option<Vec<u8>>,
    pub word_diff: DiffWordsType,
    pub submodule_format: DiffSubmoduleFormat,

    pub objfind: Option<Rc<OidSet>>,

    /// this is set by diffcore for DIFF_FORMAT_PATCH
    pub found_changes: bool,

    /// to support internal diff recursion by --follow hack
    pub found_follow: bool,

    /// By default, diffcore_std() resolves the statuses for queued diff file
    /// pairs by calling diff_resolve_rename_copy(). If status information
    /// has already been manually set, this option prevents diffcore_std()
    /// from resetting statuses.
    pub skip_resolving_statuses: bool,

    /// Callback which allows tweaking the options in diff_setup_done().
    pub set_default: Option<Rc<dyn Fn(&mut DiffOptions)>>,

    pub file: DiffFile,
    pub close_file: bool,

    pub output_indicators: [u8; 3],

    pub pathspec: Pathspec,
    pub pathchange: Option<PathchangeFn>,
    /// `None` is `diff_change()`.
    pub change: Option<ChangeFn>,
    /// `None` is `diff_addremove()`.
    pub add_remove: Option<AddRemoveFn>,
    pub format_callback: Option<DiffFormatFn>,
    pub output_prefix: Option<DiffPrefixFn>,

    pub diff_path_counter: i32,

    pub emitted_symbols: Option<Vec<EmittedSymbol>>,
    pub color_moved: ColorMoved,
    pub color_moved_ws_handling: u64,

    pub repo: &'static Repository,
    pub additional_path_headers: Option<Rc<HashMap<Vec<u8>, StringList>>>,

    pub no_free: bool,

    /// The value '0' is a valid max-depth (for no recursion), and value '-1'
    /// also (for unlimited recursion), so the extra "valid" flag is used to
    /// determined whether the user specified option --max-depth.
    pub max_depth: i32,
    pub max_depth_valid: bool,
}

/// `struct diffstat_t`
pub type Diffstat = Vec<DiffstatFile>;

/// `diff_get_color()`
pub fn diff_get_color(use_color: GitColorbool, ix: ColorDiff) -> &'static [u8] {
    if want_color(use_color) { diff_color(ix) } else { b"" }
}

/// `want_color()` for the standard output.
pub fn want_color(use_color: GitColorbool) -> bool {
    want_color_fd(1, use_color, || pager_in_use() && PAGER_USE_COLOR.get())
}

impl DiffOptions {
    /// `diff_get_color_opt()`
    pub fn color(&self, ix: ColorDiff) -> &'static [u8] {
        diff_get_color(self.use_color, ix)
    }

    /// `diff_line_prefix()`
    pub fn prefix(&self) -> Vec<u8> {
        self.output_prefix.as_ref().map_or_else(Vec::new, |f| f(self))
    }

    /// Whether there is a stream to write to.
    pub fn has_file(&self) -> bool {
        !matches!(self.file, DiffFile::None)
    }

    /// The stream to write to.
    pub fn out(&self) -> DiffOut<'_> {
        match &self.file {
            DiffFile::Stdout => DiffOut::Stdout(crate::stdio::stdout()),
            DiffFile::Stream(s) => DiffOut::Stream(s.borrow_mut()),
            DiffFile::None => BUG!("diff output without a file"),
        }
    }

    /// The index, if it has been read.
    pub(crate) fn index(&self) -> Option<Rc<IndexState>> {
        loaded_index(self.repo)
    }

    /// A copy with an empty queue; `memcpy()` of the options in C, where the
    /// queue is global.
    pub fn copy(&self) -> DiffOptions {
        DiffOptions {
            queue: Vec::new(),
            orderfile: self.orderfile.clone(),
            rotate_to: self.rotate_to.clone(),
            pickaxe: self.pickaxe.clone(),
            ignore_regex: self.ignore_regex.clone(),
            single_follow: self.single_follow.clone(),
            a_prefix: self.a_prefix.clone(),
            b_prefix: self.b_prefix.clone(),
            line_prefix: self.line_prefix.clone(),
            prefix: self.prefix.clone(),
            stat_sep: self.stat_sep.clone(),
            anchors: self.anchors.clone(),
            word_regex: self.word_regex.clone(),
            objfind: self.objfind.clone(),
            set_default: self.set_default.clone(),
            file: self.file.clone(),
            pathspec: self.pathspec.clone(),
            pathchange: self.pathchange.clone(),
            change: self.change.clone(),
            add_remove: self.add_remove.clone(),
            format_callback: self.format_callback.clone(),
            output_prefix: self.output_prefix.clone(),
            emitted_symbols: self.emitted_symbols.clone(),
            additional_path_headers: self.additional_path_headers.clone(),
            ..*self
        }
    }

    /// Calls `change`.
    pub fn call_change(&mut self, change: &DiffChange<'_>) {
        match self.change.clone() {
            Some(f) => f(self, change),
            None => diff_change(self, change),
        }
    }

    /// Calls `add_remove`.
    pub fn call_add_remove(&mut self, change: &DiffAddRemove<'_>) {
        match self.add_remove.clone() {
            Some(f) => f(self, change),
            None => diff_addremove(self, change),
        }
    }
}

/// The index of a repository if it has been read, which these functions never do
/// themselves.
pub(crate) fn loaded_index(_r: &'static Repository) -> Option<Rc<IndexState>> {
    None
}

/// Whether two filespecs are known to have the same contents.
pub(crate) fn same_valid_oid(one: &DiffFilespec, two: &DiffFilespec) -> bool {
    one.oid_valid.get() && two.oid_valid.get() && one.oid.get() == two.oid.get()
}
