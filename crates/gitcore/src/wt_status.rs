//! The state of the work tree. Ported from wt-status.c.

use crate::advice::{Advice, advice_enabled};
use crate::color::{
    GIT_COLOR_GREEN, GIT_COLOR_NIL, GIT_COLOR_NORMAL, GIT_COLOR_RED, GIT_COLOR_RESET, GitColorbool, color_fprintf,
    color_fprintf_ln, color_is_nil, color_print_strbuf,
};
use crate::column::{ColumnOptions, column_active, print_columns};
use crate::commit::lookup_commit_reference_gently;
use crate::ctype::isspace;
use crate::diff::*;
use crate::diff_lib::{DIFF_INDEX_CACHED, rev_result_code, run_diff_files, run_diff_index};
use crate::diffcore::{DIRTY_SUBMODULE_MODIFIED, DIRTY_SUBMODULE_UNTRACKED, DiffFilepair, MAX_SCORE};
use crate::dir::*;
use crate::environment::{DEFAULT_ABBREV, comment_line_str};
use crate::fsmonitor_settings::FsmonitorMode;
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::lockfile::LockFile;
use crate::object::{s_isdir, s_isgitlink, s_issparsedir};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::pager::term_columns;
use crate::path::{repo_git_path, worktree_git_path};
use crate::pathspec::{Pathspec, ce_path_match};
use crate::quote::{QUOTE_PATH_QUOTE_SP, quote_path};
use crate::read_cache::REFRESH_QUIET;
use crate::refs::{REF_ISSYMREF, RESOLVE_REF_NO_RECURSE, RESOLVE_REF_READING, get_main_ref_store, repo_dwim_ref};
use crate::remote::{AheadBehindFlags, branch_get, format_tracking_info, stat_tracking_info};
use crate::repository::{Repository, git_path_merge_head, git_path_merge_msg, the_repository};
use crate::revision::{RevInfo, SetupRevisionOpt, setup_revisions};
use crate::run_command::{ChildProcess, capture_command};
use crate::sequencer::{ReplayAction, TodoCommand, sequencer_get_last_command, sequencer_parse_todo_command};
use crate::setup::setup_work_tree;
use crate::stdio;
use crate::strbuf::{self, add_commented_lines, commented_addf, getdelim, read_file, trim};
use crate::string_list::StringList;
use crate::trace::getnanotime;
use crate::trace2;
use crate::tree::{ReadTree, lookup_tree, read_tree_at};
use crate::tree_diff::diff_tree_oid;
use crate::usage::{b, errno};
use crate::utf8::utf8_strwidth;
use crate::worktree::{Worktree, get_current_worktree};
use crate::wrapper::{fopen_or_warn, fopen_read, getenv, stat};
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

const AB_DELAY_WARNING_IN_MS: u64 = 2 * 1000;
const UF_DELAY_WARNING_IN_MS: u64 = 2 * 1000;

const CUT_LINE: &str = "------------------------ >8 ------------------------\n";

/// `enum color_wt_status`: the index of `WtStatus::color_palette`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorWtStatus {
    Header,
    Updated,
    Changed,
    Untracked,
    NoBranch,
    Unmerged,
    LocalBranch,
    RemoteBranch,
    OnBranch,
}
use ColorWtStatus as Slot;

const WT_STATUS_MAXSLOT: usize = 9;
const DEFAULT_WT_STATUS_COLORS: [&[u8]; WT_STATUS_MAXSLOT] = [
    GIT_COLOR_NORMAL,
    GIT_COLOR_GREEN,
    GIT_COLOR_RED,
    GIT_COLOR_RED,
    GIT_COLOR_RED,
    GIT_COLOR_RED,
    GIT_COLOR_GREEN,
    GIT_COLOR_RED,
    GIT_COLOR_NIL,
];

/// `enum untracked_status_type`, without the error.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ShowUntrackedFiles {
    No,
    #[default]
    Normal,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ShowIgnored {
    #[default]
    No,
    Traditional,
    Matching,
}

/// from where does this commit originate
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CommitWhence {
    /// normal
    #[default]
    FromCommit,
    /// commit came from merge
    FromMerge,
    /// commit came from cherry-pick
    FromCherryPickSingle,
    /// commit came from a sequence of cherry-picks
    FromCherryPickMulti,
    /// commit came from a pick/reword/edit
    FromRebasePick,
}

impl CommitWhence {
    pub fn is_from_cherry_pick(self) -> bool {
        matches!(self, CommitWhence::FromCherryPickSingle | CommitWhence::FromCherryPickMulti)
    }

    pub fn is_from_rebase(self) -> bool {
        self == CommitWhence::FromRebasePick
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WtStatusFormat {
    #[default]
    None,
    Long,
    Short,
    Porcelain,
    PorcelainV2,
    Unspecified,
}

/// `struct wt_status_change_data`: a status is 0 if there is no change.
#[derive(Clone, Debug)]
pub struct WtStatusChangeData {
    pub worktree_status: u8,
    pub index_status: u8,
    pub stagemask: u32,
    pub mode_head: u32,
    pub mode_index: u32,
    pub mode_worktree: u32,
    pub oid_head: ObjectId,
    pub oid_index: ObjectId,
    pub rename_status: u8,
    pub rename_score: u32,
    pub rename_source: Option<Vec<u8>>,
    pub dirty_submodule: u32,
    pub new_submodule_commits: bool,
}

impl WtStatusChangeData {
    fn new() -> WtStatusChangeData {
        let null = the_repository().null_oid();
        WtStatusChangeData {
            worktree_status: 0,
            index_status: 0,
            stagemask: 0,
            mode_head: 0,
            mode_index: 0,
            mode_worktree: 0,
            oid_head: null,
            oid_index: null,
            rename_status: 0,
            rename_score: 0,
            rename_source: None,
            dirty_submodule: 0,
            new_submodule_commits: false,
        }
    }

    fn set_rename(&mut self, p: &DiffFilepair) {
        if self.rename_status != 0 {
            BUG!("multiple renames on the same target? how?");
        }
        self.rename_source = Some(p.one.path.borrow().to_vec());
        self.rename_score = u32::from(p.score.get()) * 100 / MAX_SCORE as u32;
        self.rename_status = p.status.get();
    }

    fn short_submodule_status(&self) -> u8 {
        if self.new_submodule_commits {
            b'M'
        } else if self.dirty_submodule & DIRTY_SUBMODULE_MODIFIED != 0 {
            b'm'
        } else if self.dirty_submodule & DIRTY_SUBMODULE_UNTRACKED != 0 {
            b'?'
        } else {
            self.worktree_status
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SparseCheckout {
    #[default]
    Disabled,
    SparseIndex,
    Percentage(usize),
}

#[derive(Clone, Debug, Default)]
pub struct WtStatusState {
    pub merge_in_progress: bool,
    pub am_in_progress: bool,
    pub am_empty_patch: bool,
    pub rebase_in_progress: bool,
    pub rebase_interactive_in_progress: bool,
    pub cherry_pick_in_progress: bool,
    pub bisect_in_progress: bool,
    pub revert_in_progress: bool,
    pub detached_at: bool,
    pub sparse_checkout: SparseCheckout,
    pub branch: Option<Vec<u8>>,
    pub onto: Option<Vec<u8>>,
    pub detached_from: Option<Vec<u8>>,
    pub bisecting_from: Option<Vec<u8>>,
    pub detached_oid: Option<ObjectId>,
    /// `None` is the null object name: the commit is not known.
    pub revert_head_oid: Option<ObjectId>,
    pub cherry_pick_head_oid: Option<ObjectId>,
}

pub struct WtStatus {
    pub repo: &'static Repository,
    pub is_initial: bool,
    pub branch: Option<Vec<u8>>,
    pub reference: Vec<u8>,
    pub pathspec: Pathspec,
    pub verbose: i32,
    pub amend: bool,
    pub whence: CommitWhence,
    pub nowarn: bool,
    pub use_color: GitColorbool,
    pub display_comment_prefix: bool,
    pub relative_paths: bool,
    pub submodule_summary: i32,
    pub show_ignored_mode: ShowIgnored,
    pub show_untracked_files: ShowUntrackedFiles,
    pub ignore_submodule_arg: Option<Vec<u8>>,
    pub color_palette: [Vec<u8>; WT_STATUS_MAXSLOT],
    pub colopts: u32,
    pub null_termination: bool,
    pub commit_template: bool,
    /// -1 is unspecified
    pub show_branch: i32,
    pub show_stash: bool,
    pub hints: bool,
    pub ahead_behind_flags: AheadBehindFlags,
    pub detect_rename: i32,
    pub rename_score: i32,
    pub rename_limit: i32,
    pub status_format: WtStatusFormat,
    pub added_cut_line: bool,
    pub state: WtStatusState,
    /// when not Initial
    pub oid_commit: Option<ObjectId>,

    // These are computed during processing of the individual sections
    pub committable: bool,
    pub workdir_dirty: bool,
    pub index_file: Vec<u8>,
    pub fp: DiffFile,
    pub prefix: Option<Vec<u8>>,
    pub change: StringList<WtStatusChangeData>,
    pub untracked: StringList,
    pub ignored: StringList,
    pub untracked_in_ms: u64,
    /// Set for output that scripts read.
    no_gettext: bool,
}

/// `status_printf_ln()`
macro_rules! ln {
    ($s:expr, $c:expr, $($a:tt)*) => { $s.printf_ln(&$c, fmt!($($a)*)) };
}

/// `fprintf(s->fp, ...)`
macro_rules! put {
    ($s:expr, $($a:tt)*) => { $s.put(fmt!($($a)*)) };
}

/// `color_fprintf(s->fp, ...)`
macro_rules! cput {
    ($s:expr, $c:expr, $($a:tt)*) => { $s.cput(&$c, fmt!($($a)*)) };
}

fn unmerged_status_string(stagemask: u32) -> Translated {
    match stagemask {
        1 => tr!("both deleted:"),
        2 => tr!("added by us:"),
        3 => tr!("deleted by them:"),
        4 => tr!("added by them:"),
        5 => tr!("deleted by us:"),
        6 => tr!("both added:"),
        7 => tr!("both modified:"),
        _ => BUG!("unhandled unmerged status {:x}", stagemask),
    }
}

fn unmerged_status_key(stagemask: u32) -> Option<&'static str> {
    Some(match stagemask {
        1 => "DD", // both deleted
        2 => "AU", // added by us
        3 => "UD", // deleted by them
        4 => "UA", // added by them
        5 => "DU", // deleted by us
        6 => "AA", // both added
        7 => "UU", // both modified
        _ => return None,
    })
}

fn diff_status_string(status: u8) -> Option<Translated> {
    Some(match status {
        DIFF_STATUS_ADDED => tr!("new file:"),
        DIFF_STATUS_COPIED => tr!("copied:"),
        DIFF_STATUS_DELETED => tr!("deleted:"),
        DIFF_STATUS_MODIFIED => tr!("modified:"),
        DIFF_STATUS_RENAMED => tr!("renamed:"),
        DIFF_STATUS_TYPE_CHANGED => tr!("typechange:"),
        DIFF_STATUS_UNKNOWN => tr!("unknown:"),
        DIFF_STATUS_UNMERGED => tr!("unmerged:"),
        _ => return None,
    })
}

/// Pads `label` to the width of the widest of `labels` and a space.
fn pad(label: Translated, labels: impl Iterator<Item = Translated>) -> Translated {
    let width = |s: &Translated| utf8_strwidth(&s.0) as usize;
    let widest = labels.map(|label| width(&label)).max().unwrap_or(0) + 1;
    let padding = widest - width(&label);
    Translated([label.0, vec![b' '; padding]].concat())
}

/// Collects the pairs which the diff machinery would show.
fn collecting_callback() -> (Rc<RefCell<Vec<Rc<DiffFilepair>>>>, DiffFormatFn) {
    let pairs: Rc<RefCell<Vec<Rc<DiffFilepair>>>> = Rc::default();
    let sink = pairs.clone();
    (pairs, Rc::new(move |q, _| sink.borrow_mut().extend(q.iter().cloned())))
}

impl WtStatus {
    /// `wt_status_prepare()`
    pub fn new(r: &'static Repository) -> WtStatus {
        WtStatus {
            repo: r,
            is_initial: false,
            branch: get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0).ok().map(|head| head.name),
            reference: b"HEAD".to_vec(),
            pathspec: Pathspec::default(),
            verbose: 0,
            amend: false,
            whence: CommitWhence::default(),
            nowarn: false,
            use_color: GitColorbool::Unknown,
            display_comment_prefix: false,
            relative_paths: true,
            submodule_summary: 0,
            show_ignored_mode: ShowIgnored::No,
            show_untracked_files: ShowUntrackedFiles::Normal,
            ignore_submodule_arg: None,
            color_palette: DEFAULT_WT_STATUS_COLORS.map(<[u8]>::to_vec),
            colopts: 0,
            null_termination: false,
            commit_template: false,
            show_branch: -1,
            show_stash: false,
            hints: false,
            ahead_behind_flags: AheadBehindFlags::Unspecified,
            detect_rename: -1,
            rename_score: -1,
            rename_limit: -1,
            status_format: WtStatusFormat::default(),
            added_cut_line: false,
            state: WtStatusState::default(),
            oid_commit: None,
            committable: false,
            workdir_dirty: false,
            index_file: r.index_file().to_vec(),
            fp: DiffFile::Stdout,
            prefix: None,
            change: StringList::default(),
            untracked: StringList::default(),
            ignored: StringList::default(),
            untracked_in_ms: 0,
            no_gettext: false,
        }
    }

    fn color(&self, slot: Slot) -> Vec<u8> {
        let c: &[u8] = if want_color(self.use_color) { &self.color_palette[slot as usize] } else { b"" };
        if slot == Slot::OnBranch && color_is_nil(c) {
            return self.color_palette[Slot::Header as usize].clone();
        }
        c.to_vec()
    }

    fn with_fp<T>(&self, f: impl FnOnce(&mut stdio::Stream) -> T) -> T {
        match &self.fp {
            DiffFile::Stdout => f(&mut stdio::stdout()),
            DiffFile::Stream(s) => f(&mut s.borrow_mut()),
            DiffFile::None => BUG!("status output without a file"),
        }
    }

    fn put(&self, args: fmt::Arguments<'_>) {
        let mut out = Vec::new();
        strbuf::addf(&mut out, args);
        self.with_fp(|fp| fp.write(&out));
    }

    fn cput(&self, color: &[u8], args: fmt::Arguments<'_>) {
        self.with_fp(|fp| color_fprintf(fp, color, args));
    }

    /// The end of a path in the short and porcelain formats.
    fn eol(&self) -> char {
        if self.null_termination { '\0' } else { '\n' }
    }

    fn vprintf(&self, mut at_bol: bool, color: &[u8], args: fmt::Arguments<'_>, trail: bool) {
        let mut sb = Vec::new();
        strbuf::addf(&mut sb, args);
        self.with_fp(|fp| {
            if sb.is_empty() {
                if self.display_comment_prefix {
                    sb.extend_from_slice(&comment_line_str());
                    if !trail {
                        sb.push(b' ');
                    }
                }
                color_print_strbuf(fp, color, &sb);
            } else {
                for line in sb.split_inclusive(|&c| c == b'\n') {
                    let mut linebuf = Vec::new();
                    if at_bol && self.display_comment_prefix {
                        linebuf.extend_from_slice(&comment_line_str());
                        if !matches!(line[0], b'\n' | b'\t') {
                            linebuf.push(b' ');
                        }
                    }
                    let text = line.strip_suffix(b"\n");
                    linebuf.extend_from_slice(text.unwrap_or(line));
                    color_print_strbuf(fp, color, &linebuf);
                    if text.is_some() {
                        fp.write(b"\n");
                    }
                    at_bol = true;
                }
            }
            if trail {
                fp.write(b"\n");
            }
        });
    }

    /// `status_printf_ln()`
    pub fn printf_ln(&self, color: &[u8], args: fmt::Arguments<'_>) {
        self.vprintf(true, color, args, true);
    }

    /// `status_printf()`
    pub fn printf(&self, color: &[u8], args: fmt::Arguments<'_>) {
        self.vprintf(true, color, args, false);
    }

    fn printf_more(&self, color: &[u8], args: fmt::Arguments<'_>) {
        self.vprintf(false, color, args, false);
    }

    fn change_data(&mut self, path: &[u8]) -> &mut WtStatusChangeData {
        self.change.insert(path).util.get_or_insert_with(WtStatusChangeData::new)
    }

    /// All changes.
    fn changes(&self) -> impl Iterator<Item = (&[u8], &WtStatusChangeData)> {
        self.change.iter().filter_map(|it| Some((it.string.as_slice(), it.util.as_ref()?)))
    }

    fn quote(&self, path: &[u8], flags: u32) -> Vec<u8> {
        quote_path(path, self.prefix.as_deref(), flags)
    }

    fn print_unstage_hint(&self, c: &[u8]) {
        if self.whence != CommitWhence::FromCommit {
            // NEEDSWORK: use "git reset --unresolve"???
        } else if self.is_initial {
            ln!(self, c, _("  (use \"git rm --cached <file>...\" to unstage)"));
        } else if self.reference == b"HEAD" {
            ln!(self, c, _("  (use \"git restore --staged <file>...\" to unstage)"));
        } else {
            ln!(self, c, _("  (use \"git restore --source={} --staged <file>...\" to unstage)"), b(&self.reference));
        }
    }

    fn print_unmerged_header(&self) {
        let (mut del_mod_conflict, mut both_deleted, mut not_deleted) = (false, false, false);
        let c = self.color(Slot::Header);
        ln!(self, c, _("Unmerged paths:"));
        for (_, d) in self.changes() {
            match d.stagemask {
                0 => {}
                1 => both_deleted = true,
                3 | 5 => del_mod_conflict = true,
                _ => not_deleted = true,
            }
        }
        if !self.hints {
            return;
        }
        self.print_unstage_hint(&c);
        if !both_deleted && !del_mod_conflict {
            ln!(self, c, _("  (use \"git add <file>...\" to mark resolution)"));
        } else if both_deleted && !del_mod_conflict && !not_deleted {
            ln!(self, c, _("  (use \"git rm <file>...\" to mark resolution)"));
        } else {
            ln!(self, c, _("  (use \"git add/rm <file>...\" as appropriate to mark resolution)"));
        }
    }

    fn print_cached_header(&self) {
        let c = self.color(Slot::Header);
        ln!(self, c, _("Changes to be committed:"));
        if self.hints {
            self.print_unstage_hint(&c);
        }
    }

    fn print_dirty_header(&self, has_deleted: bool, has_dirty_submodules: bool) {
        let c = self.color(Slot::Header);
        ln!(self, c, _("Changes not staged for commit:"));
        if !self.hints {
            return;
        }
        if has_deleted {
            ln!(self, c, _("  (use \"git add/rm <file>...\" to update what will be committed)"));
        } else {
            ln!(self, c, _("  (use \"git add <file>...\" to update what will be committed)"));
        }
        ln!(self, c, _("  (use \"git restore <file>...\" to discard changes in working directory)"));
        if has_dirty_submodules {
            ln!(self, c, _("  (commit or discard the untracked or modified content in submodules)"));
        }
    }

    fn print_other_header(&self, what: Translated, how: &str) {
        let c = self.color(Slot::Header);
        ln!(self, c, "{}:", what);
        if self.hints {
            ln!(self, c, _("  (use \"git {} <file>...\" to include in what will be committed)"), how);
        }
    }

    fn print_trailer(&self) {
        ln!(self, self.color(Slot::Header), "");
    }

    fn print_unmerged_data(&self, path: &[u8], d: &WtStatusChangeData) {
        let c = self.color(Slot::Unmerged);
        let one = self.quote(path, 0);
        self.printf(&self.color(Slot::Header), format_args!("\t"));
        let how = pad(unmerged_status_string(d.stagemask), (1..=7).map(unmerged_status_string));
        self.printf_more(&c, format_args!("{}{}\n", how, b(&one)));
    }

    fn print_change_data(&self, change_type: Slot, path: &[u8], d: &WtStatusChangeData) {
        let c = self.color(change_type);
        let mut extra = Vec::new();
        let status = match change_type {
            Slot::Updated => d.index_status,
            Slot::Changed => {
                if d.new_submodule_commits {
                    extra.extend(tr!("new commits, ").0);
                }
                if d.dirty_submodule & DIRTY_SUBMODULE_MODIFIED != 0 {
                    extra.extend(tr!("modified content, ").0);
                }
                if d.dirty_submodule & DIRTY_SUBMODULE_UNTRACKED != 0 {
                    extra.extend(tr!("untracked content, ").0);
                }
                d.worktree_status
            }
            _ => BUG!("unhandled change_type {} in wt_longstatus_print_change_data", change_type as i32),
        };

        // Only pick up the rename it's relevant. If the rename is for
        // the changed section and we're printing the updated section,
        // ignore it.
        let source = d.rename_source.as_ref().filter(|_| d.rename_status == status);
        let two = self.quote(path, 0);
        self.printf(&self.color(Slot::Header), format_args!("\t"));
        // If DIFF_STATUS_* uses outside the range [A..Z], we're in trouble
        let Some(what) = diff_status_string(status) else { BUG!("unhandled diff status {}", status as char) };
        let what = pad(what, (b'A'..=b'Z').filter_map(diff_status_string));
        match source {
            Some(one) => self.printf_more(&c, format_args!("{}{} -> {}", what, b(&self.quote(one, 0)), b(&two))),
            None => self.printf_more(&c, format_args!("{}{}", what, b(&two))),
        }
        if !extra.is_empty() {
            self.printf_more(&self.color(Slot::Header), format_args!(" ({})", b(&extra[..extra.len() - 2])));
        }
        self.printf_more(GIT_COLOR_NORMAL, format_args!("\n"));
    }

    /// `wt_status_collect_changed_cb()`
    fn collect_changed(&mut self, pairs: &[Rc<DiffFilepair>]) {
        if pairs.is_empty() {
            return;
        }
        self.workdir_dirty = true;
        let short = self.status_format == WtStatusFormat::Short;
        for p in pairs {
            let d = self.change_data(&p.two.path.borrow());
            let status = p.status.get();
            if d.worktree_status == 0 {
                d.worktree_status = status;
            }
            if s_isgitlink(p.two.mode.get()) {
                d.dirty_submodule = p.two.dirty_submodule.get();
                d.new_submodule_commits = p.one.oid.get() != p.two.oid.get();
                if short {
                    d.worktree_status = d.short_submodule_status();
                }
            }
            match status {
                DIFF_STATUS_ADDED => d.mode_worktree = p.two.mode.get(),
                DIFF_STATUS_DELETED => {
                    d.mode_index = p.one.mode.get();
                    d.oid_index = p.one.oid.get();
                    // mode_worktree is zero for a delete.
                }
                DIFF_STATUS_COPIED
                | DIFF_STATUS_RENAMED
                | DIFF_STATUS_MODIFIED
                | DIFF_STATUS_TYPE_CHANGED
                | DIFF_STATUS_UNMERGED => {
                    if matches!(status, DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED) {
                        d.set_rename(p);
                    }
                    d.mode_index = p.one.mode.get();
                    d.mode_worktree = p.two.mode.get();
                    d.oid_index = p.one.oid.get();
                }
                _ => BUG!("unhandled diff-files status '{}'", status as char),
            }
        }
    }

    fn unmerged_mask(&self, path: &[u8]) -> u32 {
        let index = self.repo.index();
        let Err(pos) = index.name_pos(path) else { return 0 };
        let entries = index.cache.borrow();
        let stages = entries[pos..].iter().take_while(|ce| ce.name() == path && ce.stage() != 0);
        stages.fold(0, |mask, ce| mask | 1 << (ce.stage() - 1))
    }

    /// `wt_status_collect_updated_cb()`
    fn collect_updated(&mut self, pairs: &[Rc<DiffFilepair>]) {
        for p in pairs {
            let path = p.two.path.borrow().clone();
            let status = p.status.get();
            let mask = if status == DIFF_STATUS_UNMERGED { self.unmerged_mask(&path) } else { 0 };
            let d = self.change_data(&path);
            if d.index_status == 0 {
                d.index_status = status;
            }
            match status {
                DIFF_STATUS_ADDED => {
                    // Leave {mode,oid}_head zero for an add.
                    d.mode_index = p.two.mode.get();
                    d.oid_index = p.two.oid.get();
                }
                DIFF_STATUS_DELETED => {
                    d.mode_head = p.one.mode.get();
                    d.oid_head = p.one.oid.get();
                    // Leave {mode,oid}_index zero for a delete.
                }
                DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED | DIFF_STATUS_MODIFIED | DIFF_STATUS_TYPE_CHANGED => {
                    if matches!(status, DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED) {
                        d.set_rename(p);
                    }
                    d.mode_head = p.one.mode.get();
                    d.mode_index = p.two.mode.get();
                    d.oid_head = p.one.oid.get();
                    d.oid_index = p.two.oid.get();
                }
                DIFF_STATUS_UNMERGED => {
                    d.stagemask = mask;
                    // Don't bother setting {mode,oid}_{head,index} since the print
                    // code will output the stage values directly and not use the
                    // values in these fields.
                    continue;
                }
                _ => BUG!("unhandled diff-index status '{}'", status as char),
            }
            self.committable = true;
        }
    }

    fn set_rename_options(&self, opts: &mut DiffOptions) {
        if self.detect_rename >= 0 {
            opts.detect_rename = self.detect_rename;
        }
        if self.rename_limit >= 0 {
            opts.rename_limit = self.rename_limit;
        }
        if self.rename_score >= 0 {
            opts.rename_score = self.rename_score;
        }
    }

    /// Collect all changes between the two trees. Changes will be displayed as if
    /// they were staged into the index.
    pub fn collect_changes_trees(&mut self, old_treeish: &ObjectId, new_treeish: &ObjectId) {
        let mut opts = DiffOptions::new(self.repo);
        let (pairs, callback) = collecting_callback();
        opts.output_format = DIFF_FORMAT_CALLBACK;
        opts.format_callback = Some(callback);
        self.set_rename_options(&mut opts);
        opts.flags.recursive = true;
        diff_setup_done(&mut opts);

        diff_tree_oid(Some(old_treeish), Some(new_treeish), b"", &mut opts);
        diffcore_std(&mut opts);
        diff_flush(&mut opts);
        self.collect_updated(&pairs.take());
        self.state = wt_status_get_state(self.repo, false);
    }

    fn collect_changes_worktree(&mut self) {
        let mut rev = RevInfo::new(self.repo, None);
        setup_revisions(Vec::new(), &mut rev, None);
        let opts = &mut rev.diffopt;
        opts.output_format |= DIFF_FORMAT_CALLBACK;
        opts.flags.dirty_submodules = true;
        opts.ita_invisible_in_index = true;
        if self.show_untracked_files == ShowUntrackedFiles::No {
            opts.flags.ignore_untracked_in_submodules = true;
        }
        if let Some(arg) = &self.ignore_submodule_arg {
            opts.flags.override_submodule_config = true;
            handle_ignore_submodules_arg(&mut opts.flags, arg);
        } else if !opts.flags.ignore_submodule_set && self.show_untracked_files != ShowUntrackedFiles::No {
            handle_ignore_submodules_arg(&mut opts.flags, b"none");
        }
        let (pairs, callback) = collecting_callback();
        opts.format_callback = Some(callback);
        self.set_rename_options(opts);
        rev.prune_data = self.pathspec.clone();
        run_diff_files(&mut rev, 0);
        self.collect_changed(&pairs.take());
    }

    /// The revision that the index is compared with.
    fn setup_reference(&self, rev: &mut RevInfo) {
        let def = if self.is_initial {
            self.repo.hash_algo().empty_tree().to_string().into_bytes()
        } else {
            self.reference.clone()
        };
        setup_revisions(Vec::new(), rev, Some(&SetupRevisionOpt { def: Some(def), ..Default::default() }));
    }

    fn collect_changes_index(&mut self) {
        let mut rev = RevInfo::new(self.repo, None);
        self.setup_reference(&mut rev);
        let opts = &mut rev.diffopt;
        opts.flags.override_submodule_config = true;
        opts.ita_invisible_in_index = true;
        // Unless the user did explicitly request a submodule ignore
        // mode by passing a command line option we do not ignore any
        // changed submodule SHA-1s when comparing index and HEAD, no
        // matter what is configured. Otherwise the user won't be
        // shown any submodules manually added (and which are
        // staged to be committed), which would be really confusing.
        handle_ignore_submodules_arg(&mut opts.flags, self.ignore_submodule_arg.as_deref().unwrap_or(b"dirty"));

        opts.output_format |= DIFF_FORMAT_CALLBACK;
        let (pairs, callback) = collecting_callback();
        opts.format_callback = Some(callback);
        self.set_rename_options(opts);

        // The `recursive` option must be enabled to allow the diff to recurse
        // into subdirectories of sparse directory index entries. If it is not
        // enabled, a subdirectory containing file(s) with changes is reported
        // as "modified", rather than the modified files themselves.
        opts.flags.recursive = true;

        rev.prune_data = self.pathspec.clone();
        run_diff_index(&mut rev, DIFF_INDEX_CACHED);
        self.collect_updated(&pairs.take());
    }

    fn collect_added(&mut self, path: &[u8], mode: u32, oid: &ObjectId) {
        let d = self.change_data(path);
        d.index_status = DIFF_STATUS_ADDED;
        // Leave {mode,oid}_head zero for adds.
        d.mode_index = mode;
        d.oid_index = *oid;
        self.committable = true;
    }

    fn collect_changes_initial(&mut self) {
        let repo = self.repo;
        let index = repo.index();
        for ce in index.cache.borrow().iter() {
            if ce_path_match(&index, ce, &self.pathspec, None) == 0 || ce.intent_to_add() {
                continue;
            }
            if s_issparsedir(ce.mode()) {
                // This is a sparse directory entry, so we want to collect all
                // of the added files within the tree. This requires recursively
                // expanding the trees to find the elements that are new in this
                // tree and marking them with DIFF_STATUS_ADDED.
                let ps = Pathspec { recursive: true, has_wildcard: true, max_depth: -1, ..Default::default() };
                let Some(tree) = lookup_tree(repo, &ce.oid()) else { continue };
                let mut base = ce.name().to_vec();
                read_tree_at(repo, tree, &mut base, 0, &ps, &mut |oid, base, path, mode| {
                    if s_isdir(mode) {
                        return ReadTree::Recurse;
                    }
                    self.collect_added(&[base.as_slice(), path].concat(), mode, oid);
                    ReadTree::Continue
                });
                continue;
            }
            if ce.stage() != 0 {
                let d = self.change_data(ce.name());
                d.index_status = DIFF_STATUS_UNMERGED;
                d.stagemask |= 1 << (ce.stage() - 1);
                // Don't bother setting {mode,oid}_{head,index} since the print
                // code will output the stage values directly and not use the
                // values in these fields.
                self.committable = true;
            } else {
                self.collect_added(ce.name(), ce.mode(), &ce.oid());
            }
        }
    }

    fn collect_untracked(&mut self) {
        if self.show_untracked_files == ShowUntrackedFiles::No {
            return;
        }
        let t_begin = getnanotime();
        let index = self.repo.index();
        let mut dir = DirStruct::new(0);
        if self.show_untracked_files != ShowUntrackedFiles::All {
            dir.flags |= DIR_SHOW_OTHER_DIRECTORIES | DIR_HIDE_EMPTY_DIRECTORIES;
        }
        if self.show_ignored_mode != ShowIgnored::No {
            dir.flags |= DIR_SHOW_IGNORED_TOO;
            if self.show_ignored_mode == ShowIgnored::Matching {
                dir.flags |= DIR_SHOW_IGNORED_TOO_MODE_MATCHING;
            }
        } else {
            dir.untracked = index.untracked.borrow().clone();
        }
        dir.setup_standard_excludes();
        fill_directory(&mut dir, &index, &self.pathspec);

        for (found, list) in [(&dir.entries, &mut self.untracked), (&dir.ignored, &mut self.ignored)] {
            for name in found.iter().filter(|name| index.name_is_other(name)) {
                list.append(name.clone());
            }
            list.sort_u();
        }

        if advice_enabled(Advice::StatusUOption) {
            self.untracked_in_ms = (getnanotime() - t_begin) / 1_000_000;
        }
    }

    fn has_unmerged(&self) -> bool {
        self.changes().any(|(_, d)| d.stagemask != 0)
    }

    /// `wt_status_collect()`
    pub fn collect(&mut self) {
        let repo = self.repo;
        let region = |label: &str, f: &mut dyn FnMut()| {
            trace2::region_enter("status", label, Some(repo));
            f();
            trace2::region_leave("status", label, Some(repo));
        };
        region("worktrees", &mut || self.collect_changes_worktree());
        if self.is_initial {
            region("initial", &mut || self.collect_changes_initial());
        } else {
            region("index", &mut || self.collect_changes_index());
        }
        region("untracked", &mut || self.collect_untracked());

        self.state = wt_status_get_state(repo, self.branch.as_deref() == Some(b"HEAD"));
        if self.state.merge_in_progress && !self.has_unmerged() {
            self.committable = true;
        }
    }

    fn print_unmerged(&self) {
        let mut shown_header = false;
        for (path, d) in self.changes().filter(|(_, d)| d.stagemask != 0) {
            if !shown_header {
                self.print_unmerged_header();
                shown_header = true;
            }
            self.print_unmerged_data(path, d);
        }
        if shown_header {
            self.print_trailer();
        }
    }

    fn print_updated(&self) {
        let mut shown_header = false;
        for (path, d) in self.changes().filter(|(_, d)| !matches!(d.index_status, 0 | DIFF_STATUS_UNMERGED)) {
            if !shown_header {
                self.print_cached_header();
                shown_header = true;
            }
            self.print_change_data(Slot::Updated, path, d);
        }
        if shown_header {
            self.print_trailer();
        }
    }

    fn worktree_changes(&self) -> impl Iterator<Item = (&[u8], &WtStatusChangeData)> {
        self.changes().filter(|(_, d)| !matches!(d.worktree_status, 0 | DIFF_STATUS_UNMERGED))
    }

    fn print_changed(&self) {
        if self.worktree_changes().next().is_none() {
            return;
        }
        let has_deleted = self.worktree_changes().any(|(_, d)| d.worktree_status == DIFF_STATUS_DELETED);
        let dirty_submodules = self.worktree_changes().any(|(_, d)| d.dirty_submodule != 0);
        self.print_dirty_header(has_deleted, dirty_submodules);
        for (path, d) in self.worktree_changes() {
            self.print_change_data(Slot::Changed, path, d);
        }
        self.print_trailer();
    }

    fn print_stash_summary(&self) {
        let stash_count = count_stash_entries(self.repo);
        if stash_count > 0 {
            ln!(
                self,
                GIT_COLOR_NORMAL,
                "{}",
                trn!(
                    stash_count as u64,
                    "Your stash currently has {} entry",
                    "Your stash currently has {} entries",
                    stash_count
                )
            );
        }
    }

    fn print_submodule_summary(&self, uncommitted: bool) {
        let mut sm_summary = ChildProcess::new();
        sm_summary.env([b"GIT_INDEX_FILE=", self.index_file.as_slice()].concat());
        sm_summary.args(["submodule", "summary"]);
        sm_summary.arg(if uncommitted { "--files" } else { "--cached" });
        sm_summary.args(["--for-status", "--summary-limit"]).arg(self.submodule_summary.to_string());
        if !uncommitted {
            sm_summary.arg(if self.amend { "HEAD^" } else { "HEAD" });
        }
        sm_summary.git_cmd = true;
        sm_summary.no_stdin = true;

        let mut cmd_stdout = Vec::new();
        capture_command(&mut sm_summary, &mut cmd_stdout, 1024);

        // prepend header, only if there's an actual output
        let mut summary = Vec::new();
        if !cmd_stdout.is_empty() {
            summary.extend(if uncommitted {
                tr!("Submodules changed but not updated:").0
            } else {
                tr!("Submodule changes to be committed:").0
            });
            summary.extend_from_slice(b"\n\n");
        }
        summary.extend_from_slice(&cmd_stdout);
        if self.display_comment_prefix {
            let content = std::mem::take(&mut summary);
            add_commented_lines(&mut summary, &content, &comment_line_str());
        }
        self.with_fp(|fp| fp.write(&summary));
    }

    fn print_other(&self, l: &StringList, what: Translated, how: &str) {
        if l.is_empty() {
            return;
        }
        self.print_other_header(what, how);
        let paths = l.strings().map(|path| self.quote(path, 0));
        let (header, untracked) = (self.color(Slot::Header), self.color(Slot::Untracked));
        if column_active(self.colopts) {
            let comment: &[u8] = if self.display_comment_prefix { b"#" } else { b"" };
            let copts = ColumnOptions {
                padding: 1,
                indent: Some([header.as_slice(), comment, b"\t", &untracked].concat()),
                nl: want_color(self.use_color).then(|| [GIT_COLOR_RESET, b"\n"].concat()),
                ..Default::default()
            };
            print_columns(&paths.collect::<Vec<_>>(), self.colopts, Some(&copts), term_columns);
        } else {
            for path in paths {
                self.printf(&header, format_args!("\t"));
                self.printf_more(&untracked, format_args!("{}\n", b(&path)));
            }
        }
        ln!(self, GIT_COLOR_NORMAL, "");
    }

    /// `wt_status_add_cut_line()`
    pub fn add_cut_line(&mut self) {
        if self.added_cut_line {
            return;
        }
        self.added_cut_line = true;
        let mut buf = Vec::new();
        wt_status_append_cut_line(&mut buf);
        self.with_fp(|fp| fp.write(&buf));
    }

    fn print_verbose(&mut self) {
        let c = self.color(Slot::Header);
        let to_stdout = matches!(self.fp, DiffFile::Stdout);
        let mut rev = RevInfo::new(self.repo, None);
        rev.diffopt.flags.allow_textconv = true;
        rev.diffopt.ita_invisible_in_index = true;
        self.setup_reference(&mut rev);

        rev.diffopt.output_format |= DIFF_FORMAT_PATCH;
        self.set_rename_options(&mut rev.diffopt);
        rev.diffopt.file = self.fp.clone();
        rev.diffopt.close_file = false;
        // If we're not going to stdout, then we definitely don't
        // want color, since we are going to the commit message
        // file (and even the "auto" setting won't work, since it
        // will have checked isatty on stdout). But we then do want
        // to insert the scissor line here to reliably remove the
        // diff before committing, if we didn't already include one
        // before.
        if !to_stdout {
            rev.diffopt.use_color = GitColorbool::Never;
            self.add_cut_line();
        }
        if self.verbose > 1 && self.committable {
            // print_updated() printed a header, so do we
            if !to_stdout {
                self.print_trailer();
            }
            ln!(self, c, _("Changes to be committed:"));
            rev.diffopt.a_prefix = Some(b"c/".to_vec());
            rev.diffopt.b_prefix = Some(b"i/".to_vec());
        } // else use prefix as per user config
        run_diff_index(&mut rev, DIFF_INDEX_CACHED);
        if self.verbose > 1 && self.worktree_changes().next().is_some() {
            ln!(self, c, "--------------------------------------------------");
            ln!(self, c, _("Changes not staged for commit:"));
            setup_work_tree(the_repository());
            rev.diffopt.a_prefix = Some(b"i/".to_vec());
            rev.diffopt.b_prefix = Some(b"w/".to_vec());
            run_diff_files(&mut rev, 0);
        }
    }

    fn print_tracking(&self) {
        let Some(branch_name) = self.branch.as_ref().and_then(|name| name.strip_prefix(b"refs/heads/")) else {
            return;
        };
        let Some(branch) = branch_get(Some(branch_name)) else { return };
        let t_begin = getnanotime();
        let mut sb = Vec::new();
        if !format_tracking_info(branch, &mut sb, self.ahead_behind_flags, !self.commit_template) {
            return;
        }
        if advice_enabled(Advice::StatusAheadBehindWarning) && self.ahead_behind_flags == AheadBehindFlags::Full {
            let t_delta_in_ms = (getnanotime() - t_begin) / 1_000_000;
            if t_delta_in_ms > AB_DELAY_WARNING_IN_MS {
                addf!(
                    sb,
                    _("\nIt took {:.2} seconds to compute the branch ahead/behind values.\n\
                     You can use '--no-ahead-behind' to avoid this.\n"),
                    t_delta_in_ms as f64 / 1000.0
                );
            }
        }

        let c = self.color(Slot::Header);
        let comment = if self.display_comment_prefix { comment_line_str() } else { Vec::new() };
        let space = if self.display_comment_prefix { " " } else { "" };
        self.with_fp(|fp| {
            for line in sb.split_inclusive(|&c| c == b'\n').filter_map(|line| line.strip_suffix(b"\n")) {
                color_fprintf_ln(fp, &c, format_args!("{}{}{}", b(&comment), space, b(line)));
            }
            if self.display_comment_prefix {
                color_fprintf_ln(fp, &c, format_args!("{}", b(&comment)));
            } else {
                fp.write(b"\n");
            }
        });
    }

    fn uf_was_slow(&mut self) -> bool {
        if getenv("GIT_TEST_UF_DELAY_WARNING").is_some() {
            self.untracked_in_ms = 3250;
        }
        UF_DELAY_WARNING_IN_MS < self.untracked_in_ms
    }

    fn show_merge_in_progress(&self, color: &[u8]) {
        if self.has_unmerged() {
            ln!(self, color, _("You have unmerged paths."));
            if self.hints {
                ln!(self, color, _("  (fix conflicts and run \"git merge --continue\")"));
                ln!(self, color, _("  (use \"git merge --abort\" to abort the merge)"));
            }
        } else {
            ln!(self, color, _("All conflicts fixed but you are still merging."));
            if self.hints {
                ln!(self, color, _("  (use \"git merge --continue\" to conclude the merge)"));
            }
        }
        self.print_trailer();
    }

    fn show_am_in_progress(&self, color: &[u8]) {
        ln!(self, color, _("You are in the middle of an am session."));
        if self.state.am_empty_patch {
            ln!(self, color, _("The current patch is empty."));
        }
        if self.hints {
            if !self.state.am_empty_patch {
                ln!(self, color, _("  (fix conflicts and then run \"git am --continue\")"));
            }
            ln!(self, color, _("  (use \"git am --skip\" to skip this patch)"));
            if self.state.am_empty_patch {
                ln!(self, color, _("  (use \"git am --allow-empty\" to record this patch as an empty commit)"));
            }
            ln!(self, color, _("  (use \"git am --abort\" to restore the original branch)"));
        }
        self.print_trailer();
    }

    fn split_commit_in_progress(&self) -> bool {
        if (!self.amend && !self.nowarn && !self.workdir_dirty) || self.branch.as_deref() != Some(b"HEAD") {
            return false;
        }
        let store = get_main_ref_store(self.repo);
        let read = |name: &[u8]| store.resolve_ref_unsafe(name, RESOLVE_REF_READING | RESOLVE_REF_NO_RECURSE);
        let (Ok(head), Ok(orig_head)) = (read(b"HEAD"), read(b"ORIG_HEAD")) else { return false };
        if head.flags & REF_ISSYMREF != 0 || orig_head.flags & REF_ISSYMREF != 0 {
            return false;
        }
        let rebase_amend = read_line_from_git_path(self.repo, "rebase-merge/amend");
        let rebase_orig_head = read_line_from_git_path(self.repo, "rebase-merge/orig-head");
        // Without one of them no split is in progress.
        let (Some(rebase_amend), Some(rebase_orig_head)) = (rebase_amend, rebase_orig_head) else { return false };
        if rebase_amend == rebase_orig_head {
            head.oid.to_string().as_bytes() != rebase_amend
        } else {
            orig_head.oid.to_string().as_bytes() != rebase_orig_head
        }
    }

    fn show_rebase_information(&self, color: &[u8]) {
        const NR_LINES_TO_SHOW: usize = 2;
        if !self.state.rebase_interactive_in_progress {
            return;
        }
        let have_done = read_rebase_todolist(self.repo, "rebase-merge/done").unwrap_or_default();
        let yet_to_do = read_rebase_todolist(self.repo, "rebase-merge/git-rebase-todo");
        if yet_to_do.is_none() {
            ln!(self, color, _("git-rebase-todo is missing."));
        }
        let yet_to_do = yet_to_do.unwrap_or_default();
        match have_done.len() {
            0 => ln!(self, color, _("No commands done.")),
            nr => {
                let header = trn!(
                    nr as u64,
                    "Last command done ({} command done):",
                    "Last commands done ({} commands done):",
                    nr
                );
                ln!(self, color, "{}", header);
            }
        }
        for line in &have_done[have_done.len().saturating_sub(NR_LINES_TO_SHOW)..] {
            ln!(self, color, "   {}", b(line));
        }
        if have_done.len() > NR_LINES_TO_SHOW && self.hints {
            let path = repo_git_path(self.repo, "rebase-merge/done");
            ln!(self, color, _("  (see more in file {})"), b(&path));
        }

        if yet_to_do.is_empty() {
            ln!(self, color, _("No commands remaining."));
            return;
        }
        let header = trn!(
            yet_to_do.len() as u64,
            "Next command to do ({} remaining command):",
            "Next commands to do ({} remaining commands):",
            yet_to_do.len()
        );
        ln!(self, color, "{}", header);
        for line in yet_to_do.iter().take(NR_LINES_TO_SHOW) {
            ln!(self, color, "   {}", b(line));
        }
        if self.hints {
            ln!(self, color, _("  (use \"git rebase --edit-todo\" to view and edit)"));
        }
    }

    /// Prints `named` for the branch that is rebased and its new base, or
    /// `otherwise` if they are not known.
    fn print_rebase_state(
        &self,
        color: &[u8],
        named: impl FnOnce(fmt::Arguments<'_>, fmt::Arguments<'_>) -> Translated,
        otherwise: Translated,
    ) {
        let what = match &self.state.branch {
            Some(branch) => {
                let onto = self.state.onto.as_deref().unwrap_or(b"(null)");
                named(format_args!("{}", b(branch)), format_args!("{}", b(onto)))
            }
            None => otherwise,
        };
        ln!(self, color, "{}", what);
    }

    fn show_rebase_in_progress(&self, color: &[u8]) {
        self.show_rebase_information(color);
        let rebasing = || {
            self.print_rebase_state(
                color,
                |branch, onto| tr!("You are currently rebasing branch '{}' on '{}'.", branch, onto),
                tr!("You are currently rebasing."),
            );
        };
        if self.has_unmerged() {
            rebasing();
            if self.hints {
                ln!(self, color, _("  (fix conflicts and then run \"git rebase --continue\")"));
                ln!(self, color, _("  (use \"git rebase --skip\" to skip this patch)"));
                ln!(self, color, _("  (use \"git rebase --abort\" to check out the original branch)"));
            }
        } else if self.state.rebase_in_progress || stat(git_path_merge_msg(self.repo)).is_some() {
            rebasing();
            if self.hints {
                ln!(self, color, _("  (all conflicts fixed: run \"git rebase --continue\")"));
            }
        } else if self.split_commit_in_progress() {
            self.print_rebase_state(
                color,
                |branch, onto| {
                    tr!("You are currently splitting a commit while rebasing branch '{}' on '{}'.", branch, onto)
                },
                tr!("You are currently splitting a commit during a rebase."),
            );
            if self.hints {
                ln!(self, color, _("  (Once your working directory is clean, run \"git rebase --continue\")"));
            }
        } else {
            self.print_rebase_state(
                color,
                |branch, onto| {
                    tr!("You are currently editing a commit while rebasing branch '{}' on '{}'.", branch, onto)
                },
                tr!("You are currently editing a commit during a rebase."),
            );
            if self.hints && !self.amend {
                ln!(self, color, _("  (use \"git commit --amend\" to amend the current commit)"));
                ln!(self, color, _("  (use \"git rebase --continue\" once you are satisfied with your changes)"));
            }
        }
        self.print_trailer();
    }

    fn show_cherry_pick_in_progress(&self, color: &[u8]) {
        match &self.state.cherry_pick_head_oid {
            None => ln!(self, color, _("Cherry-pick currently in progress.")),
            Some(oid) => {
                let oid = repo_find_unique_abbrev(self.repo, oid, DEFAULT_ABBREV.get());
                ln!(self, color, _("You are currently cherry-picking commit {}."), oid);
            }
        }
        if self.hints {
            if self.has_unmerged() {
                ln!(self, color, _("  (fix conflicts and run \"git cherry-pick --continue\")"));
            } else if self.state.cherry_pick_head_oid.is_none() {
                ln!(self, color, _("  (run \"git cherry-pick --continue\" to continue)"));
            } else {
                ln!(self, color, _("  (all conflicts fixed: run \"git cherry-pick --continue\")"));
            }
            ln!(self, color, _("  (use \"git cherry-pick --skip\" to skip this patch)"));
            ln!(self, color, _("  (use \"git cherry-pick --abort\" to cancel the cherry-pick operation)"));
        }
        self.print_trailer();
    }

    fn show_revert_in_progress(&self, color: &[u8]) {
        match &self.state.revert_head_oid {
            None => ln!(self, color, _("Revert currently in progress.")),
            Some(oid) => {
                let oid = repo_find_unique_abbrev(self.repo, oid, DEFAULT_ABBREV.get());
                ln!(self, color, _("You are currently reverting commit {}."), oid);
            }
        }
        if self.hints {
            if self.has_unmerged() {
                ln!(self, color, _("  (fix conflicts and run \"git revert --continue\")"));
            } else if self.state.revert_head_oid.is_none() {
                ln!(self, color, _("  (run \"git revert --continue\" to continue)"));
            } else {
                ln!(self, color, _("  (all conflicts fixed: run \"git revert --continue\")"));
            }
            ln!(self, color, _("  (use \"git revert --skip\" to skip this patch)"));
            ln!(self, color, _("  (use \"git revert --abort\" to cancel the revert operation)"));
        }
        self.print_trailer();
    }

    fn show_bisect_in_progress(&self, color: &[u8]) {
        match &self.state.bisecting_from {
            Some(from) => ln!(self, color, _("You are currently bisecting, started from branch '{}'."), b(from)),
            None => ln!(self, color, _("You are currently bisecting.")),
        }
        if self.hints {
            ln!(self, color, _("  (use \"git bisect reset\" to get back to the original branch)"));
        }
        self.print_trailer();
    }

    fn print_state(&self) {
        let color = &self.color(Slot::Header);
        let state = &self.state;
        if state.merge_in_progress {
            if state.rebase_interactive_in_progress {
                self.show_rebase_information(color);
                put!(self, "\n");
            }
            self.show_merge_in_progress(color);
        } else if state.am_in_progress {
            self.show_am_in_progress(color);
        } else if state.rebase_in_progress || state.rebase_interactive_in_progress {
            self.show_rebase_in_progress(color);
        } else if state.cherry_pick_in_progress {
            self.show_cherry_pick_in_progress(color);
        } else if state.revert_in_progress {
            self.show_revert_in_progress(color);
        }
        if state.bisect_in_progress {
            self.show_bisect_in_progress(color);
        }
        match state.sparse_checkout {
            SparseCheckout::Disabled => return,
            SparseCheckout::SparseIndex => ln!(self, color, _("You are in a sparse checkout.")),
            SparseCheckout::Percentage(percentage) => {
                ln!(self, color, _("You are in a sparse checkout with {}% of tracked files present."), percentage);
            }
        }
        self.print_trailer();
    }

    fn print_branch(&self) {
        let Some(branch) = &self.branch else { return };
        let mut on_what = tr!("On branch ");
        let mut branch_status_color = self.color(Slot::Header);
        let mut branch_name = branch.strip_prefix(b"refs/heads/").unwrap_or(branch);
        if branch == b"HEAD" {
            branch_status_color = self.color(Slot::NoBranch);
            if self.state.rebase_in_progress || self.state.rebase_interactive_in_progress {
                on_what = if self.state.rebase_interactive_in_progress {
                    tr!("interactive rebase in progress; onto ")
                } else {
                    tr!("rebase in progress; onto ")
                };
                branch_name = self.state.onto.as_deref().unwrap_or(b"(null)");
            } else if let Some(from) = &self.state.detached_from {
                branch_name = from;
                on_what = if self.state.detached_at { tr!("HEAD detached at ") } else { tr!("HEAD detached from ") };
            } else {
                branch_name = b"";
                on_what = tr!("Not currently on any branch.");
            }
        }
        self.printf(&self.color(Slot::Header), format_args!(""));
        self.printf_more(&branch_status_color, format_args!("{}", on_what));
        self.printf_more(&self.color(Slot::OnBranch), format_args!("{}\n", b(branch_name)));
        if !self.is_initial {
            self.print_tracking();
        }
    }

    fn print_long(&mut self) {
        let fsm_mode = self.repo.fsmonitor_mode();
        self.print_branch();
        self.print_state();
        if self.is_initial {
            let c = self.color(Slot::Header);
            ln!(self, c, "");
            ln!(self, c, "{}", if self.commit_template { tr!("Initial commit") } else { tr!("No commits yet") });
            ln!(self, c, "");
        }

        self.print_updated();
        self.print_unmerged();
        self.print_changed();
        if self.submodule_summary != 0 && self.ignore_submodule_arg.as_deref() != Some(b"all") {
            self.print_submodule_summary(false); // staged
            self.print_submodule_summary(true); // unstaged
        }
        if self.show_untracked_files != ShowUntrackedFiles::No {
            self.print_other(&self.untracked, tr!("Untracked files"), "add");
            if self.show_ignored_mode != ShowIgnored::No {
                self.print_other(&self.ignored, tr!("Ignored files"), "add -f");
            }
            if advice_enabled(Advice::StatusUOption) && self.uf_was_slow() {
                let seconds = self.untracked_in_ms as f64 / 1000.0;
                ln!(self, GIT_COLOR_NORMAL, "");
                if matches!(fsm_mode, FsmonitorMode::Hook | FsmonitorMode::Ipc) {
                    ln!(
                        self,
                        GIT_COLOR_NORMAL,
                        _("It took {:.2} seconds to enumerate untracked files,\n\
                         but the results were cached, and subsequent runs may be faster."),
                        seconds
                    );
                } else {
                    ln!(self, GIT_COLOR_NORMAL, _("It took {:.2} seconds to enumerate untracked files."), seconds);
                }
                let see = tr!("See 'git help status' for information on how to improve this.");
                ln!(self, GIT_COLOR_NORMAL, "{}", see);
                ln!(self, GIT_COLOR_NORMAL, "");
            }
        } else if self.committable {
            let hint = if self.hints { tr!(" (use -u option to show untracked files)") } else { tr!("") };
            ln!(self, GIT_COLOR_NORMAL, _("Untracked files not listed{}"), hint);
        }

        if self.verbose != 0 {
            self.print_verbose();
        }
        if !self.committable {
            self.print_no_changes();
        }
        if self.show_stash {
            self.print_stash_summary();
        }
    }

    /// Why there is nothing to commit.
    fn print_no_changes(&self) {
        if self.amend {
            ln!(self, GIT_COLOR_NORMAL, _("No changes"));
        } else if self.nowarn {
            // nothing
        } else if self.workdir_dirty {
            if self.hints {
                put!(self, _("no changes added to commit (use \"git add\" and/or \"git commit -a\")\n"));
            } else {
                put!(self, _("no changes added to commit\n"));
            }
        } else if !self.untracked.is_empty() {
            if self.hints {
                put!(self, _("nothing added to commit but untracked files present (use \"git add\" to track)\n"));
            } else {
                put!(self, _("nothing added to commit but untracked files present\n"));
            }
        } else if self.is_initial {
            if self.hints {
                put!(self, _("nothing to commit (create/copy files and use \"git add\" to track)\n"));
            } else {
                put!(self, _("nothing to commit\n"));
            }
        } else if self.show_untracked_files == ShowUntrackedFiles::No {
            if self.hints {
                put!(self, _("nothing to commit (use -u to show untracked files)\n"));
            } else {
                put!(self, _("nothing to commit\n"));
            }
        } else {
            put!(self, _("nothing to commit, working tree clean\n"));
        }
    }

    fn short_unmerged(&self, path: &[u8], d: &WtStatusChangeData) {
        cput!(self, self.color(Slot::Unmerged), "{}", unmerged_status_key(d.stagemask).unwrap_or("??"));
        self.put_short_path(b" ", path);
    }

    fn put_short_path(&self, before: &[u8], path: &[u8]) {
        if self.null_termination {
            put!(self, "{}{}\0", b(before), b(path));
        } else {
            put!(self, "{}{}\n", b(before), b(&self.quote(path, QUOTE_PATH_QUOTE_SP)));
        }
    }

    fn short_status(&self, path: &[u8], d: &WtStatusChangeData) {
        for (status, slot) in [(d.index_status, Slot::Updated), (d.worktree_status, Slot::Changed)] {
            if status != 0 {
                cput!(self, self.color(slot), "{}", status as char);
            } else {
                put!(self, " ");
            }
        }
        put!(self, " ");
        if self.null_termination {
            self.put_short_path(b"", path);
            if let Some(source) = &d.rename_source {
                self.put_short_path(b"", source);
            }
        } else {
            if let Some(source) = &d.rename_source {
                put!(self, "{} -> ", b(&self.quote(source, QUOTE_PATH_QUOTE_SP)));
            }
            self.put_short_path(b"", path);
        }
    }

    fn short_print_tracking(&self) {
        let header = self.color(Slot::Header);
        let local = self.color(Slot::LocalBranch);
        let remote = self.color(Slot::RemoteBranch);
        let label = |translated: Translated, text: &str| {
            if self.no_gettext { Translated(text.into()) } else { translated }
        };
        cput!(self, header, "## ");
        let Some(name) = &self.branch else { return };
        if self.is_initial {
            cput!(self, header, "{}", label(tr!("No commits yet on "), "No commits yet on "));
        }
        if name == b"HEAD" {
            cput!(self, self.color(Slot::NoBranch), "{}", label(tr!("HEAD (no branch)"), "HEAD (no branch)"));
            put!(self, "{}", self.eol());
            return;
        }
        let branch_name = name.strip_prefix(b"refs/heads/").unwrap_or(name);
        cput!(self, local, "{}", b(branch_name));
        let (base, stat) = match branch_get(Some(branch_name)) {
            Some(branch) => stat_tracking_info(branch, false, self.ahead_behind_flags),
            None => (None, None),
        };
        if let Some(base) = base {
            let short_base = get_main_ref_store(self.repo).shorten_unambiguous_ref(&base, false);
            cput!(self, header, "...");
            cput!(self, remote, "{}", b(&short_base));
            if stat.is_none_or(|stat| stat.differs) {
                cput!(self, header, " [");
                match stat {
                    None => cput!(self, header, "{}", label(tr!("gone"), "gone")),
                    Some(_) if self.ahead_behind_flags == AheadBehindFlags::Quick => {
                        cput!(self, header, "{}", label(tr!("different"), "different"))
                    }
                    Some(stat) => {
                        if stat.ours != 0 {
                            cput!(self, header, "{}", label(tr!("ahead "), "ahead "));
                            cput!(self, local, "{}", stat.ours);
                        }
                        if stat.ours != 0 && stat.theirs != 0 {
                            cput!(self, header, ", {}", label(tr!("behind "), "behind "));
                        } else if stat.ours == 0 {
                            cput!(self, header, "{}", label(tr!("behind "), "behind "));
                        }
                        if stat.theirs != 0 || stat.ours == 0 {
                            cput!(self, remote, "{}", stat.theirs);
                        }
                    }
                }
                cput!(self, header, "]");
            }
        }
        put!(self, "{}", self.eol());
    }

    fn print_short(&self) {
        if self.show_branch != 0 {
            self.short_print_tracking();
        }
        for (path, d) in self.changes() {
            if d.stagemask != 0 {
                self.short_unmerged(path, d);
            } else {
                self.short_status(path, d);
            }
        }
        for (list, sign) in [(&self.untracked, "??"), (&self.ignored, "!!")] {
            for path in list.strings() {
                cput!(self, self.color(Slot::Untracked), "{}", sign);
                self.put_short_path(b" ", path);
            }
        }
    }

    fn print_porcelain(&mut self) {
        self.use_color = GitColorbool::Never;
        self.relative_paths = false;
        self.prefix = None;
        self.no_gettext = true;
        self.print_short();
    }

    /// Print branch information for porcelain v2 output.  These lines
    /// are printed when the '--branch' parameter is given.
    ///
    /// ```text
    ///    # branch.oid <commit><eol>
    ///    # branch.head <head><eol>
    ///   [# branch.upstream <upstream><eol>
    ///   [# branch.ab +<ahead> -<behind><eol>]]
    ///
    ///      <commit> ::= the current commit hash or the literal
    ///                   "(initial)" to indicate an initialized repo
    ///                   with no commits.
    ///
    ///        <head> ::= <branch_name> the current branch name or
    ///                   "(detached)" literal when detached head or
    ///                   "(unknown)" when something is wrong.
    ///
    ///    <upstream> ::= the upstream branch name, when set.
    ///
    ///       <ahead> ::= integer ahead value or '?'.
    ///
    ///      <behind> ::= integer behind value or '?'.
    ///
    /// The end-of-line is defined by the -z flag.
    ///
    ///                 <eol> ::= NUL when -z,
    ///                           LF when NOT -z.
    /// ```
    ///
    /// When an upstream is set and present, the 'branch.ab' line will
    /// be printed with the ahead/behind counts for the branch and the
    /// upstream.  When `AheadBehindFlags::Quick` is requested and the branches
    /// are different, '?' will be substituted for the actual count.
    fn porcelain_v2_print_tracking(&self) {
        let eol = self.eol();
        match &self.oid_commit {
            Some(oid) if !self.is_initial => put!(self, "# branch.oid {}{}", oid, eol),
            _ => put!(self, "# branch.oid (initial){}", eol),
        }
        let Some(branch) = &self.branch else {
            put!(self, "# branch.head (unknown){}", eol);
            return;
        };
        let branch_name = if branch == b"HEAD" {
            put!(self, "# branch.head (detached){}", eol);
            if self.state.rebase_in_progress || self.state.rebase_interactive_in_progress {
                self.state.onto.as_deref()
            } else {
                Some(self.state.detached_from.as_deref().unwrap_or_default())
            }
        } else {
            let name = branch.strip_prefix(b"refs/heads/");
            put!(self, "# branch.head {}{}", b(name.unwrap_or(b"(null)")), eol);
            name
        };

        // Lookup stats on the upstream tracking branch, if set.
        let Some(branch) = branch_get(branch_name) else { return };
        let (base, ab_info) = stat_tracking_info(branch, false, self.ahead_behind_flags);
        let Some(base) = base else { return };
        let base = get_main_ref_store(self.repo).shorten_unambiguous_ref(&base, false);
        put!(self, "# branch.upstream {}{}", b(&base), eol);
        match ab_info {
            Some(stat) if stat.differs && stat.ours == 0 && stat.theirs == 0 => put!(self, "# branch.ab +? -?{}", eol),
            Some(stat) => put!(self, "# branch.ab +{} -{}{}", stat.ours, stat.theirs, eol),
            None => {}
        }
    }

    /// Print porcelain v2 info for tracked entries with changes.
    fn porcelain_v2_print_changed_entry(&self, path: &[u8], d: &WtStatusChangeData) {
        let mut d = d.clone();
        // Fix-up changed entries before we print them.
        if d.index_status == 0 {
            // This entry is unchanged in the index (relative to the head).
            // Therefore, the collect_updated_cb was never called for this
            // entry (during the head-vs-index scan) and so the head column
            // fields were never set.
            //
            // We must have data for the index column (from the
            // index-vs-worktree scan (otherwise, this entry should not be
            // in the list of changes)).
            //
            // Copy index column fields to the head column, so that our
            // output looks complete.
            assert_eq!(d.mode_head, 0);
            d.mode_head = d.mode_index;
            d.oid_head = d.oid_index;
        }
        if d.worktree_status == 0 {
            // This entry is unchanged in the worktree (relative to the index).
            // Therefore, the collect_changed_cb was never called for this entry
            // (during the index-vs-worktree scan) and so the worktree column
            // fields were never set.
            //
            // We must have data for the index column (from the head-vs-index
            // scan).
            //
            // Copy the index column fields to the worktree column so that
            // our output looks complete.
            //
            // Note that we only have a mode field in the worktree column
            // because the scan code tries really hard to not have to compute it.
            assert_eq!(d.mode_worktree, 0);
            d.mode_worktree = d.mode_index;
        }

        let key = |status: u8| if status != 0 { status as char } else { '.' };
        // In -z mode, we DO NOT C-quote pathnames.  Current path is ALWAYS first.
        // A single NUL character separates them.
        //
        // Otherwise path(s) are C-quoted if necessary. Current path is ALWAYS first.
        // The source path is only present when necessary.
        // A single TAB separates them (because paths can contain spaces
        // which are not escaped and C-quoting does escape TAB characters).
        let quote = |path: &[u8]| if self.null_termination { path.to_vec() } else { self.quote(path, 0) };
        let mut line = Vec::new();
        addf!(
            line,
            "{} {}{} {} {:06o} {:06o} {:06o} {} {} ",
            if d.rename_source.is_some() { 2 } else { 1 },
            key(d.index_status),
            key(d.worktree_status),
            submodule_state(&d),
            d.mode_head,
            d.mode_index,
            d.mode_worktree,
            d.oid_head,
            d.oid_index
        );
        if let Some(from) = &d.rename_source {
            let sep = if self.null_termination { '\0' } else { '\t' };
            addf!(line, "{}{} {}{}{}", d.rename_status as char, d.rename_score, b(&quote(path)), sep, b(&quote(from)));
        } else {
            line.extend_from_slice(&quote(path));
        }
        put!(self, "{}{}", b(&line), self.eol());
    }

    /// Print porcelain v2 status info for unmerged entries.
    fn porcelain_v2_print_unmerged_entry(&self, path: &[u8], d: &WtStatusChangeData) {
        let Some(key) = unmerged_status_key(d.stagemask) else {
            BUG!("unhandled unmerged status {:x}", d.stagemask);
        };
        // Disregard d.aux.porcelain_v2 data that we accumulated
        // for the head and index columns during the scans and
        // replace with the actual stage data.
        //
        // Note that this is a last-one-wins for each the individual
        // stage [123] columns in the event of multiple cache entries
        // for same stage.
        let index = self.repo.index();
        let mut stages = [(0, self.repo.null_oid()); 3];
        let mut sum = 0;
        let pos = index.name_pos(path).expect_err("an unmerged path has no merged entry");
        for ce in index.cache.borrow()[pos..].iter().take_while(|ce| ce.name() == path && ce.stage() != 0) {
            let stage = ce.stage() as usize - 1;
            stages[stage] = (ce.mode(), ce.oid());
            sum |= 1 << stage;
        }
        if sum != d.stagemask {
            BUG!("observed stagemask 0x{:x} != expected stagemask 0x{:x}", sum, d.stagemask);
        }
        let path = if self.null_termination { path.to_vec() } else { self.quote(path, 0) };
        put!(
            self,
            "u {} {} {:06o} {:06o} {:06o} {:06o} {} {} {} {}{}",
            key,
            submodule_state(d),
            stages[0].0,
            stages[1].0,
            stages[2].0,
            d.mode_worktree,
            stages[0].1,
            stages[1].1,
            stages[2].1,
            b(&path),
            self.eol()
        );
    }

    /// Print porcelain V2 status.
    ///
    /// ```text
    /// [<v2_branch>]
    /// [<v2_changed_items>]*
    /// [<v2_unmerged_items>]*
    /// [<v2_untracked_items>]*
    /// [<v2_ignored_items>]*
    /// ```
    fn print_porcelain_v2(&self) {
        if self.show_branch != 0 {
            self.porcelain_v2_print_tracking();
        }
        if self.show_stash {
            let stash_count = count_stash_entries(self.repo);
            if stash_count > 0 {
                put!(self, "# stash {}{}", stash_count, self.eol());
            }
        }
        for (path, d) in self.changes().filter(|(_, d)| d.stagemask == 0) {
            self.porcelain_v2_print_changed_entry(path, d);
        }
        for (path, d) in self.changes().filter(|(_, d)| d.stagemask != 0) {
            self.porcelain_v2_print_unmerged_entry(path, d);
        }
        for (list, prefix) in [(&self.untracked, '?'), (&self.ignored, '!')] {
            for path in list.strings() {
                let path = if self.null_termination { path.to_vec() } else { self.quote(path, 0) };
                put!(self, "{} {}{}", prefix, b(&path), self.eol());
            }
        }
    }

    /// `wt_status_print()`
    pub fn print(&mut self) {
        let repo = Some(self.repo);
        trace2::data_intmax("status", repo, "count/changed", self.change.len() as i64);
        trace2::data_intmax("status", repo, "count/untracked", self.untracked.len() as i64);
        trace2::data_intmax("status", repo, "count/ignored", self.ignored.len() as i64);

        trace2::region_enter("status", "print", repo);
        match self.status_format {
            WtStatusFormat::Short => self.print_short(),
            WtStatusFormat::Porcelain => self.print_porcelain(),
            WtStatusFormat::PorcelainV2 => self.print_porcelain_v2(),
            WtStatusFormat::Unspecified => BUG!("finalize_deferred_config() should have been called"),
            WtStatusFormat::None | WtStatusFormat::Long => self.print_long(),
        }
        trace2::region_leave("status", "print", repo);
    }
}

/// Convert various submodule status values into a
/// fixed-length string of characters.
fn submodule_state(d: &WtStatusChangeData) -> String {
    if ![d.mode_head, d.mode_index, d.mode_worktree].into_iter().any(s_isgitlink) {
        return "N...".to_owned();
    }
    let flag = |set: bool, c: char| if set { c } else { '.' };
    [
        'S',
        flag(d.new_submodule_commits, 'C'),
        flag(d.dirty_submodule & DIRTY_SUBMODULE_MODIFIED != 0, 'M'),
        flag(d.dirty_submodule & DIRTY_SUBMODULE_UNTRACKED != 0, 'U'),
    ]
    .iter()
    .collect()
}

fn count_stash_entries(r: &'static Repository) -> i32 {
    let mut n = 0;
    get_main_ref_store(r).for_each_reflog_ent(b"refs/stash", &mut |_| {
        n += 1;
        0
    });
    n
}

/// The length of `s` without what follows the cut line.
pub fn wt_status_locate_end(s: &[u8]) -> usize {
    let mut pattern = Vec::new();
    addf!(pattern, "\n{} {}", b(&comment_line_str()), CUT_LINE);
    if s.starts_with(&pattern[1..]) {
        return 0;
    }
    s.windows(pattern.len()).position(|w| w == pattern).map_or(s.len(), |at| at + 1)
}

pub fn wt_status_append_cut_line(buf: &mut Vec<u8>) {
    let explanation = tr!("Do not modify or remove the line above.\nEverything below it will be ignored.");
    commented_addf(buf, &comment_line_str(), format_args!("{}", CUT_LINE));
    add_commented_lines(buf, &explanation.0, &comment_line_str());
}

fn read_line_from_git_path(r: &'static Repository, filename: &str) -> Option<Vec<u8>> {
    let mut fp = fopen_or_warn(&repo_git_path(r, filename))?;
    let mut buf = Vec::new();
    getdelim(&mut buf, &mut fp, b'\n');
    fp.close().then(|| strbuf::until_nul(&buf).to_vec())
}

/// If the whitespace-delimited token starting at or just after `p`
/// is a hex object id that is longer than its default abbreviation,
/// abbreviate it in-place, shrinking `line` accordingly. Returns the position
/// past the (possibly abbreviated) token. Leaves
/// `line` unchanged in all other cases
/// (non-hex token, label name, unresolvable, or a refname that happens
/// to consist only of hex digits).
fn abbrev_oid_in_line(r: &'static Repository, line: &mut Vec<u8>, maybe_label: bool, p: usize) -> usize {
    let is_space = |c: &u8| matches!(c, b' ' | b'\t');
    let p = p + line[p..].iter().take_while(|c| is_space(c)).count();
    let end = p + line[p..].iter().take_while(|c| !is_space(c)).count();
    let name = &line[p..end];
    // For "merge" and "reset" the object name may be a label or
    // ref rather than a hex object id. Only abbreviate the object
    // name if it is a hex object id.
    if !name.iter().all(u8::is_ascii_hexdigit) {
        return end;
    }
    if maybe_label && get_main_ref_store(r).ref_exists(&[b"refs/rewritten/", name].concat()) {
        return end; // object name was a label
    }
    let Some(oid) = repo_get_oid(r, name) else { return end }; // invalid object name
    let abbrev = repo_find_unique_abbrev(r, &oid, DEFAULT_ABBREV.get());
    if !line[p..].starts_with(abbrev.as_bytes()) {
        return end; // object name was a refname containing only xdigits
    }
    let p = p + abbrev.len();
    line.drain(p..end);
    p
}

/// Skip "[ \t]*(-[cC])?", returns true if "-c/-C" was skipped.
fn skip_dash_c(line: &[u8], p: &mut usize) -> bool {
    *p += line[*p..].iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
    let found = line[*p..].starts_with(b"-C") || line[*p..].starts_with(b"-c");
    if found {
        *p += 2;
    }
    found
}

/// Turn
/// "pick d6a2f0303e897ec257dd0e0a39a5ccb709bc2047 some message"
/// into
/// "pick d6a2f03 some message"
///
/// Returns false on comment lines, true otherwise
fn format_todo_line(r: &'static Repository, line: &mut Vec<u8>) -> bool {
    let Some((cmd, mut p)) = sequencer_parse_todo_command(line) else {
        return true; // keep invalid lines
    };
    match cmd {
        TodoCommand::Comment => return false,
        TodoCommand::Merge => {
            // The argument to -C cannot be a label, but the parents
            // can be labels.
            let mut maybe_label = !skip_dash_c(line, &mut p);
            loop {
                p += line[p..].iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
                match line[p..] {
                    [] | [b'#'] => break,
                    [b'#', c, ..] if isspace(c) => break,
                    _ => {}
                }
                p = abbrev_oid_in_line(r, line, maybe_label, p);
                maybe_label = true;
            }
        }
        TodoCommand::Fixup => {
            skip_dash_c(line, &mut p);
            abbrev_oid_in_line(r, line, false, p);
        }
        TodoCommand::Drop
        | TodoCommand::Edit
        | TodoCommand::Pick
        | TodoCommand::Revert
        | TodoCommand::Reword
        | TodoCommand::Squash => {
            abbrev_oid_in_line(r, line, false, p);
        }
        TodoCommand::Reset => {
            abbrev_oid_in_line(r, line, true, p);
        }
        TodoCommand::Break
        | TodoCommand::Exec
        | TodoCommand::Label
        | TodoCommand::Noop
        | TodoCommand::UpdateRef
        | TodoCommand::Invalid => {}
    }
    true
}

/// `None` if there is no such file.
fn read_rebase_todolist(r: &'static Repository, fname: &str) -> Option<Vec<Vec<u8>>> {
    let path = repo_git_path(r, fname);
    let Some(mut f) = fopen_read(&path) else {
        if errno() == libc::ENOENT {
            return None;
        }
        die_errno!("Could not open file {} for reading", b(&path));
    };
    let (mut lines, mut buf) = (Vec::new(), Vec::new());
    while getdelim(&mut buf, &mut f, b'\n') {
        trim(&mut buf);
        if format_todo_line(r, &mut buf) {
            lines.push(strbuf::until_nul(&buf).to_vec());
        }
    }
    Some(lines)
}

fn worktree_path(wt: &Worktree, path: &str) -> Vec<u8> {
    worktree_git_path(wt.repo, wt.id.as_deref(), path)
}

/// Extract branch information from rebase/bisect
fn get_branch(wt: &Worktree, path: &str) -> Option<Vec<u8>> {
    let mut sb = Vec::new();
    if read_file(&mut sb, &worktree_path(wt, path)) <= 0 {
        return None;
    }
    while sb.last() == Some(&b'\n') {
        sb.pop();
    }
    if sb.is_empty() {
        return None;
    }
    sb.truncate(strbuf::until_nul(&sb).len());
    if let Some(branch_name) = sb.strip_prefix(b"refs/heads/") {
        Some(branch_name.to_vec())
    } else if sb.starts_with(b"refs/") {
        Some(sb)
    } else if let Some(oid) = get_oid_hex(&sb, wt.repo.hash_algo()) {
        Some(repo_find_unique_abbrev(the_repository(), &oid, DEFAULT_ABBREV.get()).into_bytes())
    } else if sb == b"detached HEAD" {
        None // rebase
    } else {
        Some(sb) // bisect
    }
}

fn wt_status_get_detached_from(r: &'static Repository, state: &mut WtStatusState) {
    let store = get_main_ref_store(r);
    let abbrev = |oid: &ObjectId| repo_find_unique_abbrev(r, oid, DEFAULT_ABBREV.get()).into_bytes();
    let mut found = None;
    // grab_1st_switch()
    store.for_each_reflog_ent_reverse(b"HEAD", &mut |ent| {
        let Some(message) = ent.msg.strip_prefix(b"checkout: moving from ") else { return 0 };
        let Some(at) = message.windows(4).position(|w| w == b" to ") else { return 0 };
        let target = message[at + 4..].split(|&c| c == b'\n').next().unwrap_or_default();
        // HEAD is relative. Resolve it to the right reflog entry.
        let target = if target == b"HEAD" { abbrev(&ent.new_oid) } else { target.to_vec() };
        found = Some((target, ent.new_oid));
        1
    });
    let Some((name, noid)) = found else { return };

    state.detached_from = Some(match repo_dwim_ref(r, &name, true) {
        // oid is a commit? match without further lookup
        (1, Some((oid, ref_)))
            if noid == oid
                // perhaps oid is a tag, try to dereference to a commit
                || lookup_commit_reference_gently(r, &oid, true).is_some_and(|commit| noid == commit.object.oid) =>
        {
            let short = ref_.strip_prefix(b"refs/tags/").or_else(|| ref_.strip_prefix(b"refs/remotes/"));
            short.unwrap_or(&ref_).to_vec()
        }
        _ => abbrev(&noid),
    });
    state.detached_oid = Some(noid);
    state.detached_at = repo_get_oid(r, b"HEAD") == Some(noid);
}

/// Returns whether a rebase or am is in progress.
pub fn wt_status_check_rebase(wt: &Worktree, state: &mut WtStatusState) -> bool {
    let stat = |path| stat(&worktree_path(wt, path));
    if stat("rebase-apply").is_some() {
        if stat("rebase-apply/applying").is_some() {
            state.am_in_progress = true;
            if stat("rebase-apply/patch").is_some_and(|st| st.st_size == 0) {
                state.am_empty_patch = true;
            }
        } else {
            state.rebase_in_progress = true;
            state.branch = get_branch(wt, "rebase-apply/head-name");
            state.onto = get_branch(wt, "rebase-apply/onto");
        }
    } else if stat("rebase-merge").is_some() {
        if stat("rebase-merge/interactive").is_some() {
            state.rebase_interactive_in_progress = true;
        } else {
            state.rebase_in_progress = true;
        }
        state.branch = get_branch(wt, "rebase-merge/head-name");
        state.onto = get_branch(wt, "rebase-merge/onto");
    } else {
        return false;
    }
    true
}

pub fn wt_status_check_bisect(wt: &Worktree, state: &mut WtStatusState) -> bool {
    if stat(&worktree_path(wt, "BISECT_LOG")).is_none() {
        return false;
    }
    state.bisect_in_progress = true;
    state.bisecting_from = get_branch(wt, "BISECT_START");
    true
}

fn check_sparse_checkout(r: &'static Repository) -> SparseCheckout {
    let index = r.index();
    let entries = index.cache.borrow();
    if !the_repository().cfg().apply_sparse_checkout.get() || entries.is_empty() {
        // Don't compute percentage of checked out files if we
        // aren't in a sparse checkout or would get division by 0.
        return SparseCheckout::Disabled;
    }
    if index.is_sparse() {
        return SparseCheckout::SparseIndex;
    }
    let skip_worktree = entries.iter().filter(|ce| ce.skip_worktree()).count();
    SparseCheckout::Percentage(100 - (100 * skip_worktree) / entries.len())
}

pub fn wt_status_get_state(r: &'static Repository, get_detached_from: bool) -> WtStatusState {
    let mut state = WtStatusState::default();
    let store = get_main_ref_store(r);
    let read_head = |name: &[u8]| if store.ref_exists(name) { repo_get_oid(r, name) } else { None };
    let wt = get_current_worktree(r);

    if stat(git_path_merge_head(r)).is_some() {
        wt_status_check_rebase(&wt, &mut state);
        state.merge_in_progress = true;
    } else if wt_status_check_rebase(&wt, &mut state) {
        // all set
    } else if let Some(oid) = read_head(b"CHERRY_PICK_HEAD") {
        state.cherry_pick_in_progress = true;
        state.cherry_pick_head_oid = Some(oid);
    }
    wt_status_check_bisect(&wt, &mut state);
    if let Some(oid) = read_head(b"REVERT_HEAD") {
        state.revert_in_progress = true;
        state.revert_head_oid = Some(oid);
    }
    match sequencer_get_last_command(r) {
        Some(ReplayAction::Pick) => state.cherry_pick_in_progress = true,
        Some(ReplayAction::Revert) => state.revert_in_progress = true,
        _ => {}
    }
    if get_detached_from {
        wt_status_get_detached_from(r, &mut state);
    }
    state.sparse_checkout = check_sparse_checkout(r);
    state
}

/// Returns whether there are unstaged changes. The caller must have read the
/// index.
pub fn has_unstaged_changes(r: &'static Repository, ignore_submodules: bool) -> bool {
    let mut rev_info = RevInfo::new(r, None);
    if ignore_submodules {
        rev_info.diffopt.flags.ignore_submodules = true;
        rev_info.diffopt.flags.override_submodule_config = true;
    }
    rev_info.diffopt.flags.quick = true;
    diff_setup_done(&mut rev_info.diffopt);
    run_diff_files(&mut rev_info, 0);
    rev_result_code(&mut rev_info) != 0
}

/// Returns whether there are uncommitted changes. The caller must have read the
/// index.
pub fn has_uncommitted_changes(r: &'static Repository, ignore_submodules: bool) -> bool {
    if r.index().is_unborn() {
        return false;
    }
    let mut rev_info = RevInfo::new(r, None);
    if ignore_submodules {
        rev_info.diffopt.flags.ignore_submodules = true;
    }
    rev_info.diffopt.flags.quick = true;

    rev_info.add_head_to_pending();
    if rev_info.pending.is_empty() {
        // We have no head (or it's corrupt); use the empty tree,
        // which will complain if the index is non-empty.
        let tree = lookup_tree(r, r.hash_algo().empty_tree());
        rev_info.add_pending_object(tree.map(|tree| tree.obj()), b"");
    }

    diff_setup_done(&mut rev_info.diffopt);
    run_diff_index(&mut rev_info, DIFF_INDEX_CACHED);
    rev_result_code(&mut rev_info) != 0
}

/// If the work tree has unstaged or uncommitted changes, dies with the
/// appropriate message; returns true instead if `gently` is set.
pub fn require_clean_work_tree(
    r: &'static Repository,
    action: Translated,
    hint: Option<Translated>,
    ignore_submodules: bool,
    gently: bool,
) -> bool {
    let mut lock_file = LockFile::new();
    let fd = r.hold_locked_index(&mut lock_file, 0);
    r.index().refresh(REFRESH_QUIET, None, None, None);
    if fd >= 0 {
        r.update_index_if_able(&mut lock_file);
    }
    lock_file.rollback();

    let mut err = false;
    if has_unstaged_changes(r, ignore_submodules) {
        error!("cannot {}: You have unstaged changes.", action);
        err = true;
    }
    if has_uncommitted_changes(r, ignore_submodules) {
        if err {
            error!("additionally, your index contains uncommitted changes.");
        } else {
            error!("cannot {}: Your index contains uncommitted changes.", action);
        }
        err = true;
    }
    if err {
        if let Some(hint) = hint {
            if hint.0.is_empty() {
                BUG!("empty hint passed to require_clean_work_tree(); use NULL instead");
            }
            error!("{}", hint);
        }
        if !gently {
            stdio::exit(128);
        }
    }
    err
}
