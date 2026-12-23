//! `git commit` and `git status`. Ported from builtin/commit.c.
//!
//! Copyright (c) 2007 Kristian Høgsberg <krh@redhat.com>
//! Based on git-commit.sh by Junio C Hamano and Linus Torvalds

use crate::add_patch::{InteractiveOptions, with_index_file};
use crate::advice::{Advice, advice_enabled, die_resolve_conflict};
use crate::alloc::CommitRef;
use crate::builtin::add::interactive_add;
use crate::cache_entry::CE_UPDATE;
use crate::cache_tree::WRITE_TREE_SILENT;
use crate::color::{GIT_COLOR_NORMAL, GitColorbool, color_parse, git_config_colorbool};
use crate::column::{finalize_colopts, git_column_config, parseopt_column_callback};
use crate::commit::{
    append_merge_tag_headers, commit_subject_length, commit_tree_extended, find_commit_header, find_commit_subject,
    get_merge_parent, ignored_log_message_bytes, list_copy, list_count, list_from, lookup_commit_or_die,
    lookup_commit_reference_by_name, read_commit_extra_headers, run_commit_hook, skip_blank_lines,
};
use crate::commit_graph::git_test_write_commit_graph_or_die;
use crate::commit_reach::reduce_heads;
use crate::config::{
    KeyValueInfo, config_error_nonbool, git_config_bool, git_config_bool_or_int, git_config_int, git_config_pathname,
    git_config_string, lookup_config, repo_config,
};
use crate::cstdlib::c_str;
use crate::date::{DateMode, approxidate_careful, parse_date};
use crate::diff::{
    DIFF_DETECT_RENAME, DiffFile, DiffFlags, git_config_rename, git_diff_ui_config, init_diff_ui_defaults,
    parse_rename_score,
};
use crate::diff_lib::index_differs_from;
use crate::dir::{common_prefix, report_path_error};
use crate::editor::launch_editor;
use crate::environment::{
    AUTO_COMMENT_LINE_CHAR, WARN_ON_AUTO_COMMENT_CHAR, comment_line_str, get_commit_output_encoding,
    set_comment_line_str, use_optional_locks,
};
use crate::gettext::translated;
use crate::ident::{
    IDENT_STRICT, IdentSplit, WantIdent, committer_ident_sufficiently_given, fmt_ident, git_committer_info, ident_cmp,
    split_ident_line,
};
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::mailmap::Mailmap;
use crate::object_name::repo_get_oid;
use crate::pager::{isatty, pager_in_use};
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::{
    Opt, OptString, PARSE_OPT_NONEG, PARSE_OPT_OPTARG, die_for_incompatible_opts, opt_bool, opt_callback, opt_filename,
    opt_group, opt_hidden_bool, opt_set_int, opt_string, parse_options, show_usage_with_options_if_asked,
};
use crate::parse_options_cb::{
    opt_cleanup, opt_column, opt_diff_interhunk_context, opt_diff_unified, opt_pathspec_file_nul,
    opt_pathspec_from_file, opt_quiet, opt_strvec, opt_verbose,
};
use crate::path::{file_exists, repo_git_path};
use crate::pathspec::{PATHSPEC_PREFER_FULL, Pathspec, ce_path_match, parse_pathspec, parse_pathspec_file};
use crate::pretty::{PrettyPrintContext, repo_format_commit_message, repo_logmsg_reencode, show_ident_date};
use crate::read_cache::{
    COMMIT_LOCK, REFRESH_IN_PORCELAIN, REFRESH_PROGRESS, REFRESH_QUIET, REFRESH_UNMERGED, SKIP_IF_UNCHANGED,
    add_files_to_cache,
};
use crate::remote::AheadBehindFlags;
use crate::repository::{
    Repository, git_path_merge_head, git_path_merge_labels, git_path_merge_mode, git_path_merge_msg,
    git_path_squash_msg, the_repository,
};
use crate::rerere::repo_rerere;
use crate::revision::{RevInfo, setup_revisions};
use crate::run_command::run_auto_maintenance;
use crate::sequencer::{
    CommitMsgCleanupMode, SUMMARY_INITIAL_COMMIT, SUMMARY_SHOW_AUTHOR_DATE, StashLabels, append_signoff,
    apply_autostash_ref, cleanup_message, commit_post_rewrite, get_cleanup_mode, git_path_commit_editmsg,
    message_is_empty, print_commit_summary, sequencer_determine_whence, sequencer_post_commit_cleanup,
    template_untouched, update_head_with_reflog,
};
use crate::stdio::exit;
use crate::strbuf::{self, complete_line, getdelim, stripspace};
use crate::string_list::StringList;
use crate::trailer::{amend_file_with_trailers, trailer_config_init};
use crate::tree::parse_tree_indirect;
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{UnpackTreesOptions, oneway_merge, unpack_trees};
use crate::usage::{b, errno, strerror};
use crate::wrapper::{fopen_for_writing, getenv, lstat, setenv, stat, unlink, xfopen_read};
use crate::wt_status::{
    ColorWtStatus, CommitWhence, ShowIgnored, ShowUntrackedFiles, WtStatus, WtStatusFormat, wt_status_locate_end,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const COMMIT_USAGE: &[&str] = &["git commit [-a | --interactive | --patch] [-s] [-v] [-u[<mode>]] [--amend]
           [--dry-run] [(-c | -C | --squash) <commit> | --fixup [(amend|reword):]<commit>]
           [-F <file> | -m <msg>] [--reset-author] [--allow-empty]
           [--allow-empty-message] [--no-verify] [-e] [--author=<author>]
           [--date=<date>] [--cleanup=<mode>] [--[no-]status]
           [-i | -o] [--pathspec-from-file=<file> [--pathspec-file-nul]]
           [(--trailer <token>[(=|:)<value>])...] [-S[<keyid>]]
           [--] [<pathspec>...]"];

const STATUS_USAGE: &[&str] = &["git status [<options>] [--] [<pathspec>...]"];

const EMPTY_AMEND_ADVICE: &str = "You asked to amend the most recent commit, but doing so would make
it empty. You can repeat your command with --allow-empty, or you can
remove the commit entirely with \"git reset HEAD^\".
";

const EMPTY_CHERRY_PICK_ADVICE: &str = "The previous cherry-pick is now empty, possibly due to conflict resolution.
If you wish to commit it anyway, use:

    git commit --allow-empty

";

const EMPTY_REBASE_PICK_ADVICE: &str = "Otherwise, please use 'git rebase --skip'\n";

const EMPTY_CHERRY_PICK_ADVICE_SINGLE: &str = "Otherwise, please use 'git cherry-pick --skip'\n";

const EMPTY_CHERRY_PICK_ADVICE_MULTI: &str = "and then use:

    git cherry-pick --continue

to resume cherry-picking the remaining commits.
If you wish to skip this commit, use:

    git cherry-pick --skip

";

/// `color_status_slots`, in the order of [`ColorWtStatus`].
pub const COLOR_STATUS_SLOTS: [Option<&str>; 9] = [
    Some("header"),
    Some("updated"),
    Some("changed"),
    Some("untracked"),
    Some("noBranch"),
    Some("unmerged"),
    Some("localBranch"),
    Some("remoteBranch"),
    Some("branch"),
];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum CommitStyle {
    #[default]
    AsIs,
    Normal,
    Partial,
}

/// The file-scope variables of builtin/commit.c.
struct State {
    index_lock: LockFile, // real index
    false_lock: LockFile, // used only for partial commits
    commit_style: CommitStyle,

    force_author: RefCell<OptString>,
    logfile: RefCell<OptString>,
    template_file: RefCell<OptString>,
    /// The commit from which to take the authorship, and its contents.
    author_message: Option<(Vec<u8>, Rc<Vec<u8>>)>,
    use_message_buffer: Option<Rc<Vec<u8>>>,
    edit_message: RefCell<OptString>,
    use_message: RefCell<OptString>,
    /// The kind of fixup is cut off when the options are validated.
    fixup_message: RefCell<OptString>,
    fixup_commit: Vec<u8>,
    squash_message: RefCell<OptString>,
    fixup_prefix: &'static str,
    all: Cell<bool>,
    also: Cell<bool>,
    interactive: Cell<bool>,
    patch_interactive: Cell<bool>,
    only: Cell<bool>,
    amend: Cell<bool>,
    signoff: Cell<bool>,
    context: Cell<i32>,
    interhunkcontext: Cell<i32>,
    edit_flag: Cell<Option<bool>>,
    quiet: Cell<i32>,
    /// -1 is unspecified
    verbose: Cell<i32>,
    no_verify: Cell<bool>,
    allow_empty: Cell<bool>,
    dry_run: Cell<bool>,
    renew_authorship: Cell<bool>,
    /// -1 is unspecified
    config_commit_verbose: i32,
    no_post_rewrite: Cell<bool>,
    allow_empty_message: Cell<bool>,
    pathspec_file_nul: Cell<bool>,
    untracked_files_arg: RefCell<OptString>,
    force_date: RefCell<OptString>,
    ignore_submodule_arg: RefCell<OptString>,
    ignored_arg: RefCell<OptString>,
    sign_commit: RefCell<OptString>,
    pathspec_from_file: RefCell<OptString>,
    trailer_args: RefCell<Vec<Vec<u8>>>,

    cleanup_mode: CommitMsgCleanupMode,
    cleanup_config: Option<Vec<u8>>,

    whence: CommitWhence,
    use_editor: bool,
    include_status: Cell<bool>,
    have_option_m: Cell<bool>,
    message: RefCell<Vec<u8>>,

    status_format: Cell<i32>,
    deferred_status_format: i32,
    deferred_show_branch: i32,
    deferred_ahead_behind: AheadBehindFlags,

    // Fields of struct wt_status which options store into
    show_branch: Cell<i32>,
    show_stash: Cell<bool>,
    ahead_behind: Cell<i32>,
    null_termination: Cell<bool>,
    colopts: Cell<u32>,
}

const FORMAT_NONE: i32 = WtStatusFormat::None as i32;
const FORMAT_LONG: i32 = WtStatusFormat::Long as i32;
const FORMAT_SHORT: i32 = WtStatusFormat::Short as i32;
const FORMAT_PORCELAIN: i32 = WtStatusFormat::Porcelain as i32;
const FORMAT_PORCELAIN_V2: i32 = WtStatusFormat::PorcelainV2 as i32;
const FORMAT_UNSPECIFIED: i32 = WtStatusFormat::Unspecified as i32;

fn status_format(value: i32) -> WtStatusFormat {
    match value {
        FORMAT_NONE => WtStatusFormat::None,
        FORMAT_LONG => WtStatusFormat::Long,
        FORMAT_SHORT => WtStatusFormat::Short,
        FORMAT_PORCELAIN => WtStatusFormat::Porcelain,
        FORMAT_PORCELAIN_V2 => WtStatusFormat::PorcelainV2,
        _ => WtStatusFormat::Unspecified,
    }
}

impl Default for State {
    fn default() -> State {
        State {
            index_lock: LockFile::default(),
            false_lock: LockFile::default(),
            commit_style: CommitStyle::default(),
            force_author: RefCell::default(),
            logfile: RefCell::default(),
            template_file: RefCell::default(),
            author_message: None,
            use_message_buffer: None,
            edit_message: RefCell::default(),
            use_message: RefCell::default(),
            fixup_message: RefCell::default(),
            fixup_commit: Vec::new(),
            squash_message: RefCell::default(),
            fixup_prefix: "",
            all: Cell::default(),
            also: Cell::default(),
            interactive: Cell::default(),
            patch_interactive: Cell::default(),
            only: Cell::default(),
            amend: Cell::default(),
            signoff: Cell::default(),
            context: Cell::new(-1),
            interhunkcontext: Cell::new(-1),
            edit_flag: Cell::default(),
            quiet: Cell::default(),
            verbose: Cell::default(),
            no_verify: Cell::default(),
            allow_empty: Cell::default(),
            dry_run: Cell::default(),
            renew_authorship: Cell::default(),
            config_commit_verbose: -1,
            no_post_rewrite: Cell::default(),
            allow_empty_message: Cell::default(),
            pathspec_file_nul: Cell::default(),
            untracked_files_arg: RefCell::default(),
            force_date: RefCell::default(),
            ignore_submodule_arg: RefCell::default(),
            ignored_arg: RefCell::default(),
            sign_commit: RefCell::default(),
            pathspec_from_file: RefCell::default(),
            trailer_args: RefCell::default(),
            cleanup_mode: CommitMsgCleanupMode::default(),
            cleanup_config: None,
            whence: CommitWhence::default(),
            use_editor: true,
            include_status: Cell::new(true),
            have_option_m: Cell::default(),
            message: RefCell::default(),
            status_format: Cell::new(FORMAT_UNSPECIFIED),
            deferred_status_format: FORMAT_UNSPECIFIED,
            deferred_show_branch: -1,
            deferred_ahead_behind: AheadBehindFlags::Unspecified,
            show_branch: Cell::new(-1),
            show_stash: Cell::default(),
            ahead_behind: Cell::new(-1),
            null_termination: Cell::default(),
            colopts: Cell::default(),
        }
    }
}

fn opt_parse_porcelain(value: &Cell<i32>, arg: Option<&[u8]>, unset: bool) -> i32 {
    value.set(match arg {
        _ if unset => FORMAT_NONE,
        None | Some(b"v1" | b"1") => FORMAT_PORCELAIN,
        Some(b"v2" | b"2") => FORMAT_PORCELAIN_V2,
        Some(arg) => die!("unsupported porcelain version '{}'", b(arg)),
    });
    0
}

fn opt_untracked_files(v: &RefCell<OptString>) -> Opt<'_> {
    let help = "show untracked files, optional modes: all, normal, no. (Default: all)";
    opt_string(b'u', "untracked-files", v, "mode", help).flags(PARSE_OPT_OPTARG).defval("all")
}

fn determine_whence(r: &'static Repository) -> CommitWhence {
    if file_exists(git_path_merge_head(r)) {
        CommitWhence::FromMerge
    } else {
        sequencer_determine_whence(r).unwrap_or(CommitWhence::FromCommit)
    }
}

fn is_a_merge(current_head: Option<CommitRef>) -> bool {
    current_head.is_some_and(|head| list_count(head.parents()) > 1)
}

fn our_ident(buf: &[u8]) -> IdentSplit<'_> {
    match split_ident_line(buf) {
        Some(id) if id.date.is_some() => id,
        _ => BUG!("unable to parse our own ident: {}", b(buf)),
    }
}

fn parse_force_date(date: &[u8]) -> Option<Vec<u8>> {
    let mut out = b"@".to_vec();
    if !parse_date(date, &mut out) {
        let (t, errors) = approxidate_careful(date);
        if errors {
            return None;
        }
        out.extend_from_slice(t.to_string().as_bytes());
    }
    Some(out)
}

/// Takes a comment character that starts no line of the message.
fn adjust_comment_line_char(sb: &[u8]) {
    let mut candidates = *b"#;@!$%^&|:";
    if !sb.contains(&candidates[0]) {
        set_comment_line_str(Some(&candidates[..1]));
        return;
    }

    // Ignore comment chars in trailing comments (e.g., Conflicts:)
    let cutoff = sb.len() - ignored_log_message_bytes(sb);
    let mut used = |c: u8| {
        if let Some(candidate) = candidates.iter_mut().find(|candidate| **candidate == c) {
            *candidate = b' ';
        }
    };
    used(sb[0]);
    for pair in sb[..cutoff].windows(2) {
        if matches!(pair[0], b'\n' | b'\r') {
            used(pair[1]);
        }
    }

    let Some(c) = candidates.iter().find(|&&c| c != b' ') else {
        die!("unable to select a comment character that is not used\nin the current commit message");
    };
    set_comment_line_str(Some(&[*c]));
}

fn prepare_amend_commit(r: &'static Repository, commit: CommitRef, sb: &mut Vec<u8>, ctx: &PrettyPrintContext<'_>) {
    let buffer = commit.buffer(r);
    // If we amend the 'amend!' commit then we don't want to
    // duplicate the subject line.
    let is_amend = find_commit_subject(&buffer).0.starts_with(b"amend!");
    repo_format_commit_message(r, commit, if is_amend { b"%b" } else { b"%B" }, sb, ctx);
}

fn find_author_by_nickname(r: &'static Repository, name: &[u8]) -> Vec<u8> {
    let mut revs = RevInfo::new(r, None);
    let author = [b"--author=", name].concat();
    setup_revisions(vec![Vec::new(), b"--all".to_vec(), b"-i".to_vec(), author], &mut revs, None);
    let mut mailmap = Mailmap::default();
    mailmap.read(r);
    revs.mailmap = Some(Rc::new(mailmap));

    if !revs.prepare_walk() {
        die!("revision walk setup failed");
    }
    let Some(commit) = revs.get_revision() else {
        die!("--author '{}' is not 'Name <email>' and matches no existing author", b(name));
    };
    let mut buf = Vec::new();
    repo_format_commit_message(r, commit, b"%aN <%aE>", &mut buf, &PrettyPrintContext::default());
    buf
}

/// `None` for an unknown mode.
fn parse_untracked_setting_name(u: &[u8]) -> Option<ShowUntrackedFiles> {
    // Please update $__git_untracked_file_modes in
    // git-completion.bash when you add new options
    match (git_parse_maybe_bool(Some(u)), u) {
        (Some(false), _) | (_, b"no") => Some(ShowUntrackedFiles::No),
        (Some(true), _) | (_, b"normal") => Some(ShowUntrackedFiles::Normal),
        (_, b"all") => Some(ShowUntrackedFiles::All),
        _ => None,
    }
}

fn read_commit_message(r: &'static Repository, name: &[u8]) -> Rc<Vec<u8>> {
    let Some(commit) = lookup_commit_reference_by_name(name) else { die!("could not lookup commit '{}'", b(name)) };
    repo_logmsg_reencode(r, commit, Some(&get_commit_output_encoding())).0
}

fn git_status_config(st: &mut State, s: &mut WtStatus, k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    if k.starts_with(b"column.") {
        return git_column_config(k, v, Some(b"status"), &mut s.colopts);
    }
    match k {
        b"status.submodulesummary" => {
            s.submodule_summary = match git_config_bool_or_int(k, v, kvi) {
                crate::config::BoolOrInt::Bool(true) => -1,
                value => value.as_int(),
            };
        }
        b"status.short" => {
            st.deferred_status_format = if git_config_bool(k, v) { FORMAT_SHORT } else { FORMAT_NONE };
        }
        b"status.branch" => st.deferred_show_branch = git_config_bool(k, v).into(),
        b"status.aheadbehind" => {
            st.deferred_ahead_behind =
                if git_config_bool(k, v) { AheadBehindFlags::Full } else { AheadBehindFlags::Quick };
        }
        b"status.showstash" => s.show_stash = git_config_bool(k, v),
        b"status.color" | b"color.status" => s.use_color = git_config_colorbool(Some(k), v, git_config_bool),
        b"status.displaycommentprefix" => s.display_comment_prefix = git_config_bool(k, v),
        b"status.relativepaths" => s.relative_paths = git_config_bool(k, v),
        b"status.showuntrackedfiles" => {
            let Some(value) = v else { return config_error_nonbool(k) };
            let Some(u) = parse_untracked_setting_name(value) else {
                return error!("Invalid untracked files mode '{}'", b(value));
            };
            s.show_untracked_files = u;
        }
        b"diff.renamelimit" => {
            if s.rename_limit == -1 {
                s.rename_limit = git_config_int(k, v, kvi);
            }
        }
        b"status.renamelimit" => s.rename_limit = git_config_int(k, v, kvi),
        b"diff.renames" => {
            if s.detect_rename == -1 {
                s.detect_rename = git_config_rename(k, v);
            }
        }
        b"status.renames" => s.detect_rename = git_config_rename(k, v),
        _ => {
            let Some(slot_name) = k.strip_prefix(b"status.color.").or_else(|| k.strip_prefix(b"color.status.")) else {
                return git_diff_ui_config(k, v, kvi);
            };
            let slot = if slot_name.eq_ignore_ascii_case(b"added") {
                ColorWtStatus::Updated as usize
            } else {
                match lookup_config(&COLOR_STATUS_SLOTS, slot_name) {
                    Some(slot) => slot,
                    None => return 0,
                }
            };
            let Some(v) = v else { return config_error_nonbool(k) };
            let Some(color) = color_parse(v) else { return -1 };
            s.color_palette[slot] = color;
        }
    }
    0
}

fn git_commit_config(st: &mut State, s: &mut WtStatus, k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    match k {
        b"commit.template" => return git_config_pathname(st.template_file.get_mut(), k, v),
        b"commit.status" => st.include_status.set(git_config_bool(k, v)),
        b"commit.cleanup" => return git_config_string(&mut st.cleanup_config, k, v),
        b"commit.gpgsign" => *st.sign_commit.get_mut() = git_config_bool(k, v).then(Vec::new),
        b"commit.verbose" => st.config_commit_verbose = git_config_bool_or_int(k, v, kvi).as_int(),
        _ => return git_status_config(st, s, k, v, kvi),
    }
    0
}

type StatusConfigFn = fn(&mut State, &mut WtStatus, &[u8], Option<&[u8]>, &KeyValueInfo) -> i32;

impl State {
    fn status_init_config(&mut self, r: &'static Repository, func: StatusConfigFn) -> WtStatus {
        let mut s = WtStatus::new(r);
        init_diff_ui_defaults();
        repo_config(Some(r), &mut |k, v, kvi| func(self, &mut s, k, v, kvi));
        self.whence = determine_whence(r);
        s.whence = self.whence;
        s.hints = advice_enabled(Advice::StatusHints); // must come after repo_config()
        self.show_stash.set(s.show_stash);
        self.colopts.set(s.colopts);
        s
    }

    /// Copies the values of options that C stores directly into `s`.
    fn take_status_options(&self, s: &mut WtStatus) {
        s.show_branch = self.show_branch.get();
        s.show_stash = self.show_stash.get();
        s.colopts = self.colopts.get();
        s.null_termination = self.null_termination.get();
        s.ahead_behind_flags = match self.ahead_behind.get() {
            0 => AheadBehindFlags::Quick,
            1 => AheadBehindFlags::Full,
            _ => AheadBehindFlags::Unspecified,
        };
    }

    fn rollback_index_files(&mut self) {
        match self.commit_style {
            CommitStyle::AsIs => {} // nothing to do
            CommitStyle::Normal => {
                self.index_lock.rollback();
            }
            CommitStyle::Partial => {
                self.index_lock.rollback();
                self.false_lock.rollback();
            }
        }
    }

    fn commit_index_files(&mut self) -> bool {
        match self.commit_style {
            CommitStyle::AsIs => true, // nothing to do
            CommitStyle::Normal => self.index_lock.commit(),
            CommitStyle::Partial => {
                let ok = self.index_lock.commit();
                self.false_lock.rollback();
                ok
            }
        }
    }

    /// Returns the name of the index file to commit from.
    fn prepare_index(
        &mut self,
        r: &'static Repository,
        args: &[Vec<u8>],
        prefix: Option<&[u8]>,
        current_head: Option<CommitRef>,
        is_status: bool,
    ) -> Vec<u8> {
        let index = r.index();
        if self.context.get() < -1 {
            die!("'{}' cannot be negative", "--unified");
        }
        if self.interhunkcontext.get() < -1 {
            die!("'{}' cannot be negative", "--inter-hunk-context");
        }

        let (all, also, only) = (self.all.get(), self.also.get(), self.only.get());
        let interactive = self.interactive.get();
        let refresh_flags = REFRESH_QUIET | if is_status { REFRESH_UNMERGED } else { 0 };
        let mut pathspec = parse_pathspec(0, PATHSPEC_PREFER_FULL, prefix, args);

        let nul = self.pathspec_file_nul.get();
        if let Some(file) = self.pathspec_from_file.get_mut() {
            if interactive {
                die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "--interactive/--patch");
            }
            if all {
                die!("options '{}' and '{}' cannot be used together", "--pathspec-from-file", "-a");
            }
            if !pathspec.items.is_empty() {
                die!("'{}' and pathspec arguments cannot be used together", "--pathspec-from-file");
            }
            pathspec = parse_pathspec_file(0, PATHSPEC_PREFER_FULL, prefix, file, nul);
        } else if nul {
            die!("the option '{}' requires '{}'", "--pathspec-file-nul", "--pathspec-from-file");
        }

        let no_paths = pathspec.items.is_empty();
        let is_fixup = self.fixup_message.get_mut().is_some() && self.fixup_prefix != "amend";
        if no_paths && (also || (only && !self.allow_empty.get() && (!self.amend.get() || is_fixup))) {
            die!("No paths with --include/--only does not make sense.");
        }

        r.read_index_preload(Some(&pathspec), 0);

        let refresh_cache_or_die = || {
            // refresh_flags contains REFRESH_QUIET, so the only errors
            // are for unmerged entries.
            if index.refresh(refresh_flags | REFRESH_IN_PORCELAIN, None, None, None) {
                die_resolve_conflict("commit");
            }
        };

        if interactive {
            r.hold_locked_index(&mut self.index_lock, LOCK_DIE_ON_ERROR);

            refresh_cache_or_die();

            if !index.write_locked(&mut self.index_lock, 0) {
                die!("unable to create temporary index");
            }

            let opts = InteractiveOptions {
                context: self.context.get(),
                interhunkcontext: self.interhunkcontext.get(),
                ..InteractiveOptions::default()
            };
            let path = self.index_lock.path().to_vec();
            let failed = with_index_file(r, path.clone().leak(), || {
                interactive_add(r, args, prefix, self.patch_interactive.get(), &opts) != 0
            });
            if failed {
                die!("interactive add failed");
            }

            index.discard();
            index.read_from(&path, r.git_dir());
            if index.cache_tree_update(WRITE_TREE_SILENT) {
                if self.index_lock.reopen() < 0 {
                    die!("unable to write index file");
                }
                if !index.write_locked(&mut self.index_lock, 0) {
                    die!("unable to update temporary index");
                }
            } else {
                warning!("Failed to update main cache tree");
            }

            self.commit_style = CommitStyle::Normal;
            return path;
        }
        if self.context.get() != -1 {
            die!("the option '{}' requires '{}'", "--unified", "--interactive/--patch");
        }
        if self.interhunkcontext.get() != -1 {
            die!("the option '{}' requires '{}'", "--inter-hunk-context", "--interactive/--patch");
        }

        // Non partial, non as-is commit.
        //
        // (1) get the real index;
        // (2) update the_index as necessary;
        // (3) write the_index out to the real index (still locked);
        // (4) return the name of the locked index file.
        //
        // The caller should run hooks on the locked real index, and
        // (A) if all goes well, commit the real index;
        // (B) on failure, rollback the real index.
        if all || (also && !no_paths) {
            let mut ps_matched = vec![0; pathspec.items.len()];
            r.hold_locked_index(&mut self.index_lock, LOCK_DIE_ON_ERROR);
            let base = if also { prefix } else { None };
            add_files_to_cache(r, base, Some(&pathspec), Some(&mut ps_matched), false, 0, false);
            if !all && report_path_error(&ps_matched, &pathspec) != 0 {
                exit(128);
            }

            refresh_cache_or_die();
            index.cache_tree_update(WRITE_TREE_SILENT);
            if !index.write_locked(&mut self.index_lock, 0) {
                die!("unable to write new index file");
            }
            self.commit_style = CommitStyle::Normal;
            return self.index_lock.path().to_vec();
        }

        // As-is commit.
        //
        // (1) return the name of the real index file.
        //
        // The caller should run hooks on the real index,
        // and create commit from the_index.
        // We still need to refresh the index here.
        if !only && no_paths {
            r.hold_locked_index(&mut self.index_lock, LOCK_DIE_ON_ERROR);
            refresh_cache_or_die();
            if index.cache_changed.get() != 0 || !index.cache_tree_fully_valid() {
                index.cache_tree_update(WRITE_TREE_SILENT);
            }
            if !index.write_locked(&mut self.index_lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
                die!("unable to write new index file");
            }
            self.commit_style = CommitStyle::AsIs;
            return r.index_file().to_vec();
        }

        // A partial commit.
        //
        // (0) find the set of affected paths;
        // (1) get lock on the real index file;
        // (2) update the_index with the given paths;
        // (3) write the_index out to the real index (still locked);
        // (4) get lock on the false index file;
        // (5) reset the_index from HEAD;
        // (6) update the_index the same way as (2);
        // (7) write the_index out to the false index file;
        // (8) return the name of the false index file (still locked);
        //
        // The caller should run hooks on the locked false index, and
        // create commit from it.  Then
        // (A) if all goes well, commit the real index;
        // (B) on failure, rollback the real index;
        // In either case, rollback the false index.
        self.commit_style = CommitStyle::Partial;

        match self.whence {
            CommitWhence::FromCommit => {}
            CommitWhence::FromMerge => die!("cannot do a partial commit during a merge."),
            CommitWhence::FromCherryPickSingle | CommitWhence::FromCherryPickMulti => {
                die!("cannot do a partial commit during a cherry-pick.")
            }
            CommitWhence::FromRebasePick => die!("cannot do a partial commit during a rebase."),
        }

        let Some(partial) = list_paths(r, current_head.map(|_| &b"HEAD"[..]), &pathspec) else { exit(1) };

        index.discard();
        r.read_index();

        r.hold_locked_index(&mut self.index_lock, LOCK_DIE_ON_ERROR);
        add_remove_files(r, &partial);
        index.refresh(REFRESH_QUIET, None, None, None);
        index.cache_tree_update(WRITE_TREE_SILENT);
        if !index.write_locked(&mut self.index_lock, 0) {
            die!("unable to write new index file");
        }

        let path = repo_git_path(r, format!("next-index-{}", std::process::id()));
        self.false_lock.hold(r, &path, LOCK_DIE_ON_ERROR);

        create_base_index(r, current_head);
        add_remove_files(r, &partial);
        index.refresh(REFRESH_QUIET, None, None, None);

        if !index.write_locked(&mut self.false_lock, 0) {
            die!("unable to write temporary index file");
        }

        index.discard();
        let ret = self.false_lock.path().to_vec();
        index.read_from(&ret, r.git_dir());
        ret
    }

    fn run_status(
        &self,
        r: &'static Repository,
        fp: DiffFile,
        index_file: &[u8],
        prefix: Option<&[u8]>,
        nowarn: bool,
        s: &mut WtStatus,
    ) -> bool {
        if s.relative_paths {
            s.prefix = prefix.map(<[u8]>::to_vec);
        }
        if self.amend.get() {
            s.amend = true;
            s.reference = b"HEAD^1".to_vec();
        }
        s.verbose = self.verbose.get();
        s.index_file = index_file.to_vec();
        s.fp = fp;
        s.nowarn = nowarn;
        s.oid_commit = repo_get_oid(r, &s.reference);
        s.is_initial = s.oid_commit.is_none();
        s.status_format = status_format(self.status_format.get());
        s.ignore_submodule_arg = self.ignore_submodule_arg.borrow().clone();

        s.collect();
        s.print();
        s.committable
    }

    fn determine_author_info(&self) -> Vec<u8> {
        let mut name = getenv("GIT_AUTHOR_NAME");
        let mut email = getenv("GIT_AUTHOR_EMAIL");
        let mut date = getenv("GIT_AUTHOR_DATE");

        if let Some((message, buffer)) = &self.author_message {
            let Some(a) = find_commit_header(buffer, "author") else {
                die!("commit '{}' lacks author header", b(message));
            };
            let Some(ident) = split_ident_line(a) else {
                die!("commit '{}' has malformed author line", b(message));
            };
            name = Some(ident.name.to_vec());
            email = Some(ident.mail.to_vec());
            if let Some((timestamp, tz)) = ident.date {
                date = Some([b"@", timestamp, b" ", tz].concat());
            }
        }

        if let Some(force_author) = &*self.force_author.borrow() {
            let Some(ident) = split_ident_line(force_author) else { die!("malformed --author parameter") };
            name = Some(ident.name.to_vec());
            email = Some(ident.mail.to_vec());
        }

        if let Some(force_date) = &*self.force_date.borrow() {
            date = parse_force_date(force_date);
            if date.is_none() {
                die!("invalid date format: {}", b(force_date));
            }
        }

        let author_ident =
            fmt_ident(name.as_deref(), email.as_deref(), WantIdent::Author, date.as_deref(), IDENT_STRICT);
        let author = our_ident(&author_ident);
        let (timestamp, tz) = author.date.unwrap_or_default();
        setenv("GIT_AUTHOR_NAME", author.name);
        setenv("GIT_AUTHOR_EMAIL", author.mail);
        setenv("GIT_AUTHOR_DATE", &[b"@", timestamp, b" ", tz].concat());
        author_ident
    }

    fn author_date_is_interesting(&self) -> bool {
        self.author_message.is_some() || self.force_date.borrow().is_some()
    }

    /// The message to start with, and the arguments of the prepare-commit-msg
    /// hook. Also returns whether the message may be cleaned up.
    fn initial_message(&self, r: &'static Repository, s: &mut WtStatus) -> (Vec<u8>, Vec<Vec<u8>>, bool) {
        let mut sb = Vec::new();
        let mut clean_message_contents = self.cleanup_mode != CommitMsgCleanupMode::None;
        let lookup = |name: &[u8]| {
            lookup_commit_reference_by_name(name).unwrap_or_else(|| die!("could not lookup commit '{}'", b(name)))
        };
        let context =
            || PrettyPrintContext { output_encoding: Some(get_commit_output_encoding()), ..Default::default() };
        let use_message = self.use_message.borrow();
        let squash_message = self.squash_message.borrow();
        let fixup_message = self.fixup_message.borrow();
        let logfile = self.logfile.borrow();
        let template_file = self.template_file.borrow();
        let have_option_m = self.have_option_m.get();

        if let Some(squash_message) = &*squash_message {
            // Insert the proper subject line before other commit
            // message options add their content.
            if use_message.as_ref() == Some(squash_message) {
                sb.extend_from_slice(b"squash! ");
            } else {
                let c = lookup(squash_message);
                repo_format_commit_message(r, c, b"squash! %s\n\n", &mut sb, &context());
            }
        }

        let mut hook_args: Vec<&[u8]> = Vec::new();
        if have_option_m && fixup_message.is_none() {
            sb.extend_from_slice(&self.message.borrow());
            hook_args.push(b"message");
        } else if logfile.as_deref() == Some(b"-") {
            if isatty(0) {
                eprintf!(_("(reading log message from standard input)\n"));
            }
            if strbuf::read(&mut sb, 0, 0) < 0 {
                die_errno!("could not read log from standard input");
            }
            hook_args.push(b"message");
        } else if let Some(logfile) = &*logfile {
            if strbuf::read_file(&mut sb, logfile) < 0 {
                die_errno!("could not read log file '{}'", b(logfile));
            }
            hook_args.push(b"message");
        } else if let (Some(use_message), Some(buffer)) = (&*use_message, &self.use_message_buffer) {
            if let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") {
                sb.extend_from_slice(skip_blank_lines(&buffer[end + 2..]));
            }
            hook_args.extend([&b"commit"[..], use_message]);
        } else if let Some(fixup_message) = &*fixup_message {
            let commit = lookup(&self.fixup_commit);
            let ctx = context();
            let fmt = format!("{}! %s\n\n", self.fixup_prefix);
            repo_format_commit_message(r, commit, fmt.as_bytes(), &mut sb, &ctx);
            hook_args.push(b"message");

            // Only `-m` commit message option is checked here, as
            // it supports `--fixup` to append the commit message.
            //
            // The other commit message options `-c`/`-C`/`-F` are
            // incompatible with all the forms of `--fixup` and
            // have already errored out while parsing the `git commit`
            // options.
            if have_option_m && self.fixup_prefix == "fixup" {
                sb.extend_from_slice(&self.message.borrow());
            }
            if self.fixup_prefix == "amend" {
                if have_option_m {
                    die!("options '{}' and '{}:{}' cannot be used together", "-m", "--fixup", b(fixup_message));
                }
                prepare_amend_commit(r, commit, &mut sb, &ctx);
            }
        } else if stat(git_path_merge_msg(r)).is_some() {
            // prepend SQUASH_MSG here if it exists and a
            // "merge --squash" was originally performed
            if stat(git_path_squash_msg(r)).is_some() {
                if strbuf::read_file(&mut sb, git_path_squash_msg(r)) < 0 {
                    die_errno!("could not read SQUASH_MSG");
                }
                hook_args.push(b"squash");
            } else {
                hook_args.push(b"merge");
            }

            let merge_msg_start = sb.len();
            if strbuf::read_file(&mut sb, git_path_merge_msg(r)) < 0 {
                die_errno!("could not read MERGE_MSG");
            }
            let merge_msg = &sb[merge_msg_start..];
            if self.cleanup_mode == CommitMsgCleanupMode::Scissors && wt_status_locate_end(merge_msg) < merge_msg.len()
            {
                s.added_cut_line = true;
            }
        } else if stat(git_path_squash_msg(r)).is_some() {
            if strbuf::read_file(&mut sb, git_path_squash_msg(r)) < 0 {
                die_errno!("could not read SQUASH_MSG");
            }
            hook_args.push(b"squash");
        } else if let Some(template_file) = &*template_file {
            if strbuf::read_file(&mut sb, template_file) < 0 {
                die_errno!("could not read '{}'", b(template_file));
            }
            hook_args.push(b"template");
            clean_message_contents = false;
        }
        // The remaining cases don't modify the template message, but
        // just set the argument(s) to the prepare-commit-msg hook.
        else if self.whence == CommitWhence::FromMerge {
            hook_args.push(b"merge");
        } else if self.whence != CommitWhence::FromCommit {
            hook_args.extend([&b"commit"[..], b"CHERRY_PICK_HEAD"]);
        }

        if squash_message.is_some() {
            // If squash_commit was used for the commit subject,
            // then we're possibly hijacking other commit log options.
            // Reset the hook args to tell the real story.
            hook_args = vec![b"message", b""];
        }
        (sb, hook_args.into_iter().map(<[u8]>::to_vec).collect(), clean_message_contents)
    }

    /// The comments for the user below the message. Returns whether there is
    /// something to commit.
    fn add_status_to_template(
        &self,
        r: &'static Repository,
        fp: &DiffFile,
        index_file: &[u8],
        prefix: Option<&[u8]>,
        author_ident: &[u8],
        committer_ident: &[u8],
        s: &mut WtStatus,
    ) -> bool {
        let comment = comment_line_str();
        let normal = GIT_COLOR_NORMAL;
        if self.whence != CommitWhence::FromCommit {
            if self.cleanup_mode == CommitMsgCleanupMode::Scissors {
                s.add_cut_line();
            }
            let hint = if self.whence == CommitWhence::FromMerge {
                tr!("\nIt looks like you may be committing a merge.\n\
                     If this is not correct, please run\n\
                     \tgit update-ref -d MERGE_HEAD\n\
                     and try again.\n")
            } else {
                tr!("\nIt looks like you may be committing a cherry-pick.\n\
                     If this is not correct, please run\n\
                     \tgit update-ref -d CHERRY_PICK_HEAD\n\
                     and try again.\n")
            };
            s.printf_ln(normal, format_args!("{}", hint));
        }

        if let DiffFile::Stream(fp) = fp {
            fp.borrow_mut().write(b"\n");
        }
        match self.cleanup_mode {
            CommitMsgCleanupMode::All => {
                let hint = if self.allow_empty_message.get() {
                    tr!(
                        "Please enter the commit message for your changes. Lines starting\n\
                         with '{}' will be ignored.\n",
                        b(&comment)
                    )
                } else {
                    tr!(
                        "Please enter the commit message for your changes. Lines starting\n\
                         with '{}' will be ignored, and an empty message aborts the commit.\n",
                        b(&comment)
                    )
                };
                s.printf(normal, format_args!("{}", hint));
            }
            CommitMsgCleanupMode::Scissors => {
                if self.whence == CommitWhence::FromCommit {
                    s.add_cut_line();
                }
            }
            // COMMIT_MSG_CLEANUP_SPACE, that is.
            _ => {
                let hint = if self.allow_empty_message.get() {
                    tr!(
                        "Please enter the commit message for your changes. Lines starting\n\
                         with '{}' will be kept; you may remove them yourself if you want to.\n",
                        b(&comment)
                    )
                } else {
                    tr!(
                        "Please enter the commit message for your changes. Lines starting\n\
                         with '{}' will be kept; you may remove them yourself if you want to.\n\
                         An empty message aborts the commit.\n",
                        b(&comment)
                    )
                };
                s.printf(normal, format_args!("{}", hint));
            }
        }

        let ai = our_ident(author_ident);
        let ci = our_ident(committer_ident);
        let mut ident_shown = false;
        let mut separator = || if std::mem::replace(&mut ident_shown, true) { "" } else { "\n" };
        if ident_cmp(&ai, &ci).is_ne() {
            s.printf_ln(normal, fmt!(_("{}Author:    {} <{}>"), separator(), b(ai.name), b(ai.mail)));
        }
        if self.author_date_is_interesting() {
            let date = show_ident_date(&ai, &DateMode::default());
            s.printf_ln(normal, fmt!(_("{}Date:      {}"), separator(), b(&date)));
        }
        if !committer_ident_sufficiently_given() {
            s.printf_ln(normal, fmt!(_("{}Committer: {} <{}>"), separator(), b(ci.name), b(ci.mail)));
        }
        s.printf_ln(normal, format_args!("")); // Add new line for clarity

        let saved_color_setting = std::mem::replace(&mut s.use_color, GitColorbool::Never);
        let committable = self.run_status(r, fp.clone(), index_file, prefix, true, s);
        s.use_color = saved_color_setting;
        s.change = StringList::default();
        committable
    }

    fn is_committable(&self, r: &'static Repository) -> bool {
        let index = r.index();
        if !index.initialized.get() {
            r.read_index();
        }
        let parent: &[u8] = if self.amend.get() { b"HEAD^1" } else { b"HEAD" };
        if repo_get_oid(r, parent).is_none() {
            index.ensure_full_index();
            return index.entries().iter().any(|ce| !ce.intent_to_add());
        }
        // Unless the user did explicitly request a submodule
        // ignore mode by passing a command line option we do
        // not ignore any changed submodule SHA-1s when
        // comparing index and parent, no matter what is
        // configured. Otherwise we won't commit any
        // submodules which were manually staged, which would
        // be really confusing.
        let flags = DiffFlags {
            override_submodule_config: true,
            ignore_submodules: self.ignore_submodule_arg.borrow().as_deref() == Some(b"all"),
            ..DiffFlags::default()
        };
        index_differs_from(r, parent, Some(&flags), true)
    }

    /// Returns the author, or `None` if there will be no commit.
    fn prepare_to_commit(
        &self,
        r: &'static Repository,
        index_file: &[u8],
        prefix: Option<&[u8]>,
        current_head: Option<CommitRef>,
        s: &mut WtStatus,
    ) -> Option<Vec<u8>> {
        let editmsg = git_path_commit_editmsg();
        let invoked_hook = Cell::new(false);
        let no_verify = self.no_verify.get();

        // This checks and barfs if author is badly specified
        let author_ident = self.determine_author_info();

        if !no_verify && run_commit_hook(self.use_editor, index_file, Some(&invoked_hook), "pre-commit", &[]) != 0 {
            return None;
        }

        let (mut sb, hook_args, clean_message_contents) = self.initial_message(r, s);

        let Some(stream) = fopen_for_writing(&editmsg) else { die_errno!("could not open '{}'", b(&editmsg)) };
        let stream = Rc::new(RefCell::new(stream));
        let fp = DiffFile::Stream(stream.clone());
        s.fp = fp.clone();

        // Ignore status.displayCommentPrefix: we do need comments in COMMIT_EDITMSG.
        let old_display_comment_prefix = std::mem::replace(&mut s.display_comment_prefix, true);

        // Most hints are counter-productive when the commit has
        // already started.
        s.hints = false;

        if clean_message_contents {
            stripspace(&mut sb, None);
        }
        if self.signoff.get() {
            let ignored = ignored_log_message_bytes(&sb);
            append_signoff(&mut sb, ignored, 0);
        }

        stream.borrow_mut().write(&sb);
        if stream.borrow().error() {
            die_errno!("could not write commit template");
        }
        // In C, exit() writes the buffered message if the identity is missing.
        stream.borrow_mut().flush();

        if AUTO_COMMENT_LINE_CHAR.get() {
            adjust_comment_line_char(&sb);
        }

        // This checks if committer ident is explicitly given
        let committer_ident = git_committer_info(IDENT_STRICT);
        let committable = if self.use_editor && self.include_status.get() {
            self.add_status_to_template(r, &fp, index_file, prefix, &author_ident, &committer_ident, s)
        } else {
            self.is_committable(r)
        };

        s.fp = DiffFile::Stdout;
        drop(fp);
        stream.borrow_mut().flush();
        drop(stream);

        let trailer_args = self.trailer_args.borrow();
        if !trailer_args.is_empty() && amend_file_with_trailers(&editmsg, &trailer_args) != 0 {
            die!("unable to pass trailers to --trailers");
        }

        // Reject an attempt to record a non-merge empty commit without
        // explicit --allow-empty. In the cherry-pick case, it may be
        // empty due to conflict resolution, which the user should okay.
        let amend = self.amend.get();
        if !committable
            && self.whence != CommitWhence::FromMerge
            && !self.allow_empty.get()
            && !(amend && is_a_merge(current_head))
        {
            s.hints = advice_enabled(Advice::StatusHints);
            s.display_comment_prefix = old_display_comment_prefix;
            self.run_status(r, DiffFile::Stdout, index_file, prefix, false, s);
            if amend {
                eprintf!("{}", translated(EMPTY_AMEND_ADVICE));
            } else if self.whence != CommitWhence::FromCommit {
                eprintf!("{}", translated(EMPTY_CHERRY_PICK_ADVICE));
                eprintf!(
                    "{}",
                    translated(match self.whence {
                        CommitWhence::FromCherryPickSingle => EMPTY_CHERRY_PICK_ADVICE_SINGLE,
                        CommitWhence::FromCherryPickMulti => EMPTY_CHERRY_PICK_ADVICE_MULTI,
                        _ => EMPTY_REBASE_PICK_ADVICE,
                    })
                );
            }
            return None;
        }

        let index = r.index();
        if !no_verify && invoked_hook.get() {
            // Re-read the index as the pre-commit-commit hook was invoked
            // and could have updated it. We must do this before we invoke
            // the editor and after we invoke run_status above.
            index.discard();
        }
        index.read_from(index_file, r.git_dir());

        if !index.cache_tree_update(0) {
            error!("Error building trees");
            return None;
        }

        let mut args: Vec<&[u8]> = vec![&editmsg];
        args.extend(hook_args.iter().map(Vec::as_slice));
        if run_commit_hook(self.use_editor, index_file, None, "prepare-commit-msg", &args) != 0 {
            return None;
        }

        if self.use_editor {
            let env = [[b"GIT_INDEX_FILE=", index_file].concat()];
            if launch_editor(&editmsg, None, &env) != 0 {
                eprintf!(_("Please supply the message using either -m or -F option.\n"));
                exit(1);
            }
        }

        if !no_verify && run_commit_hook(self.use_editor, index_file, None, "commit-msg", &[&editmsg]) != 0 {
            return None;
        }
        Some(author_ident)
    }

    fn handle_ignored_arg(&self, s: &mut WtStatus) {
        s.show_ignored_mode = match self.ignored_arg.borrow().as_deref() {
            None => return, // default already initialized
            Some(b"traditional") => ShowIgnored::Traditional,
            Some(b"no") => ShowIgnored::No,
            Some(b"matching") => ShowIgnored::Matching,
            Some(arg) => die!("Invalid ignored mode '{}'", b(arg)),
        };
    }

    fn handle_untracked_files_arg(&self, s: &mut WtStatus) {
        let arg = self.untracked_files_arg.borrow();
        let Some(arg) = &*arg else { return }; // default already initialized
        s.show_untracked_files =
            parse_untracked_setting_name(arg).unwrap_or_else(|| die!("Invalid untracked files mode '{}'", b(arg)));
    }

    fn finalize_deferred_config(&self, s: &mut WtStatus) {
        let mut format = self.status_format.get();
        let use_deferred_config = format != FORMAT_PORCELAIN && format != FORMAT_PORCELAIN_V2 && !s.null_termination;

        if s.null_termination {
            if format == FORMAT_NONE || format == FORMAT_UNSPECIFIED {
                format = FORMAT_PORCELAIN;
            } else if format == FORMAT_LONG {
                die!("options '{}' and '{}' cannot be used together", "--long", "-z");
            }
        }

        if use_deferred_config && format == FORMAT_UNSPECIFIED {
            format = self.deferred_status_format;
        }
        if format == FORMAT_UNSPECIFIED {
            format = FORMAT_NONE;
        }
        self.status_format.set(format);

        if use_deferred_config && s.show_branch < 0 {
            s.show_branch = self.deferred_show_branch;
        }
        s.show_branch = s.show_branch.max(0);

        // If the user did not give a "--[no]-ahead-behind" command
        // line argument *AND* we will print in a human-readable format
        // (short, long etc.) then we inherit from the status.aheadbehind
        // config setting.  In all other cases (and porcelain V[12] formats
        // in particular), we inherit _FULL for backwards compatibility.
        if use_deferred_config && s.ahead_behind_flags == AheadBehindFlags::Unspecified {
            s.ahead_behind_flags = self.deferred_ahead_behind;
        }
        if s.ahead_behind_flags == AheadBehindFlags::Unspecified {
            s.ahead_behind_flags = AheadBehindFlags::Full;
        }
    }

    fn check_fixup_reword_options(&self, args: &[Vec<u8>]) {
        if self.whence == CommitWhence::FromMerge {
            die!("You are in the middle of a merge -- cannot reword.");
        } else if self.whence.is_from_cherry_pick() {
            die!("You are in the middle of a cherry-pick -- cannot reword.");
        }
        if let Some(path) = args.first() {
            die!("reword option of '{}' and path '{}' cannot be used together", "--fixup", b(path));
        }
        if self.patch_interactive.get()
            || self.interactive.get()
            || self.all.get()
            || self.also.get()
            || self.only.get()
        {
            die!(
                "reword option of '{}' and '{}' cannot be used together",
                "--fixup",
                "--patch/--interactive/--all/--include/--only"
            );
        }
    }

    fn validate_options(
        &mut self,
        r: &'static Repository,
        args: &[Vec<u8>],
        current_head: Option<CommitRef>,
        s: &mut WtStatus,
    ) {
        self.finalize_deferred_config(s);

        if let Some(author) = self.force_author.get_mut()
            && !author.contains(&b'>')
        {
            *author = find_author_by_nickname(r, author);
        }

        let renew_authorship = self.renew_authorship.get();
        if self.force_author.get_mut().is_some() && renew_authorship {
            die!("options '{}' and '{}' cannot be used together", "--reset-author", "--author");
        }

        let have_option_m = self.have_option_m.get();
        let has_logfile = self.logfile.get_mut().is_some();
        let has_edit_message = self.edit_message.get_mut().is_some();
        let has_use_message = self.use_message.get_mut().is_some();
        let has_fixup = self.fixup_message.get_mut().is_some();
        if has_logfile || have_option_m || has_use_message {
            self.use_editor = false;
        }

        // Sanity check options
        let amend = self.amend.get();
        if amend && current_head.is_none() {
            die!("You have nothing to amend.");
        }
        if amend {
            match self.whence {
                CommitWhence::FromCommit => {}
                CommitWhence::FromMerge => die!("You are in the middle of a merge -- cannot amend."),
                CommitWhence::FromCherryPickSingle | CommitWhence::FromCherryPickMulti => {
                    die!("You are in the middle of a cherry-pick -- cannot amend.")
                }
                CommitWhence::FromRebasePick => die!("You are in the middle of a rebase -- cannot amend."),
            }
        }
        if has_fixup && self.squash_message.get_mut().is_some() {
            die!("options '{}' and '{}' cannot be used together", "--squash", "--fixup");
        }
        die_for_incompatible_opts(&[
            (has_use_message, "-C"),
            (has_edit_message, "-c"),
            (has_logfile, "-F"),
            (has_fixup, "--fixup"),
        ]);
        die_for_incompatible_opts(&[
            (have_option_m, "-m"),
            (has_edit_message, "-c"),
            (has_use_message, "-C"),
            (has_logfile, "-F"),
        ]);
        if has_use_message || has_edit_message || has_logfile || has_fixup || have_option_m {
            *self.template_file.get_mut() = None;
        }
        if has_edit_message {
            *self.use_message.get_mut() = self.edit_message.get_mut().clone();
        }
        if amend && self.use_message.get_mut().is_none() && !has_fixup {
            *self.use_message.get_mut() = Some(b"HEAD".to_vec());
        }
        let is_pick = self.whence.is_from_cherry_pick() || self.whence.is_from_rebase();
        if self.use_message.get_mut().is_none() && !is_pick && renew_authorship {
            die!("--reset-author can be used only with -C, -c or --amend.");
        }
        if let Some(use_message) = self.use_message.get_mut() {
            let buffer = read_commit_message(r, use_message);
            if !renew_authorship {
                self.author_message = Some((use_message.clone(), buffer.clone()));
            }
            self.use_message_buffer = Some(buffer);
        }
        if is_pick && !renew_authorship {
            let name = b"CHERRY_PICK_HEAD".to_vec();
            let buffer = read_commit_message(r, &name);
            self.author_message = Some((name, buffer));
        }

        if self.patch_interactive.get() {
            self.interactive.set(true);
        }

        die_for_incompatible_opts(&[
            (self.also.get(), "-i/--include"),
            (self.only.get(), "-o/--only"),
            (self.all.get(), "-a/--all"),
            (self.interactive.get(), "--interactive/-p/--patch"),
        ]);
        let fixup = self.fixup_message.get_mut().clone();
        if let Some(fixup) = fixup {
            // We limit --fixup's suboptions to only alpha characters.
            // If the first character after a run of alpha is colon,
            // then the part before the colon may be a known suboption
            // name like `amend` or `reword`, or a misspelt suboption
            // name. In either case, we treat it as
            // --fixup=<suboption>:<arg>.
            //
            // Otherwise, we are dealing with --fixup=<commit>.
            let end = fixup.iter().position(|c| !c.is_ascii_alphabetic()).unwrap_or(fixup.len());
            if end > 0 && fixup.get(end) == Some(&b':') {
                let (kind, commit) = (&fixup[..end], &fixup[end + 1..]);
                self.fixup_commit = commit.to_vec();
                *self.fixup_message.get_mut() = Some(kind.to_vec());
                if kind != b"amend" && kind != b"reword" {
                    die!("unknown option: --fixup={}:{}", b(kind), b(commit));
                }
                self.fixup_prefix = "amend";
                self.allow_empty.set(true);
                if kind == b"reword" {
                    self.check_fixup_reword_options(args);
                    self.only.set(true);
                }
            } else {
                self.fixup_commit = fixup;
                self.fixup_prefix = "fixup";
                self.use_editor = false;
            }
        }

        if let Some(edit_flag) = self.edit_flag.get() {
            self.use_editor = edit_flag;
        }

        self.handle_untracked_files_arg(s);

        if self.all.get()
            && let Some(path) = args.first()
        {
            die!("paths '{} ...' with -a does not make sense", b(path));
        }

        if self.status_format.get() != FORMAT_NONE {
            self.dry_run.set(true);
        }
    }

    /// The parents of the commit, and what to call it in the reflog.
    fn determine_parents(&self, r: &'static Repository, current_head: Option<CommitRef>) -> (Vec<CommitRef>, &str) {
        let Some(current_head) = current_head else { return (Vec::new(), "commit (initial)") };
        if self.amend.get() {
            let parents = crate::commit::list_iter(list_copy(current_head.parents())).collect();
            return (parents, "commit (amend)");
        }
        if self.whence != CommitWhence::FromMerge {
            let reflog_msg = if self.whence.is_from_cherry_pick() {
                "commit (cherry-pick)"
            } else if self.whence.is_from_rebase() {
                "commit (rebase)"
            } else {
                "commit"
            };
            return (vec![current_head], reflog_msg);
        }

        let mut parents = vec![current_head];
        let mut fp = xfopen_read(git_path_merge_head(r));
        let mut m = Vec::new();
        while getdelim(&mut m, &mut fp, b'\n') {
            let Some(parent) = get_merge_parent(&m) else { die!("Corrupt MERGE_HEAD file ({})", b(&m)) };
            parents.push(parent);
        }
        let mut allow_fast_forward = true;
        if stat(git_path_merge_mode(r)).is_some() {
            let mut sb = Vec::new();
            if strbuf::read_file(&mut sb, git_path_merge_mode(r)) < 0 {
                die_errno!("could not read MERGE_MODE");
            }
            allow_fast_forward = c_str(&sb) != b"no-ff";
        }
        if allow_fast_forward {
            parents = reduce_heads(&parents);
        }
        (parents, "commit (merge)")
    }
}

/// Take a union of paths in the index and the named tree (typically, "HEAD"),
/// and return the paths that match the given pattern in list. The paths of
/// entries with the skip-worktree bit are marked. `None` if a pattern matches
/// nothing.
fn list_paths(r: &'static Repository, with_tree: Option<&[u8]>, pattern: &Pathspec) -> Option<StringList<()>> {
    let mut list = StringList::default();
    if pattern.items.is_empty() {
        return Some(list);
    }

    let mut m = vec![0; pattern.items.len()];
    let index = r.index();
    if let Some(with_tree) = with_tree {
        index.overlay_tree(with_tree, common_prefix(pattern));
    }

    index.ensure_full_index();
    for ce in index.entries().iter() {
        if ce.has(CE_UPDATE) || ce_path_match(&index, ce, pattern, Some(&mut m)) == 0 {
            continue;
        }
        let item = list.insert(ce.name().to_vec());
        if ce.skip_worktree() {
            item.util = Some(());
        }
    }
    (report_path_error(&m, pattern) == 0).then_some(list)
}

fn add_remove_files(r: &'static Repository, list: &StringList<()>) {
    let index = r.index();
    for p in list.iter() {
        // p->util is skip-worktree
        if p.util.is_some() {
            continue;
        }
        match lstat(&p.string) {
            Some(st) => {
                if !index.add_to_index(&p.string, &st, 0) {
                    die!("updating files failed");
                }
            }
            None => index.remove_file(&p.string),
        }
    }
}

fn create_base_index(r: &'static Repository, current_head: Option<CommitRef>) {
    let index = r.index();
    let Some(current_head) = current_head else {
        index.discard();
        return;
    };

    let mut opts = UnpackTreesOptions::new(index.clone());
    opts.head_idx = 1;
    opts.index_only = true;
    opts.merge = true;
    opts.dst_index = Some(index);
    opts.func = Some(Box::new(oneway_merge));
    let Some(tree) = parse_tree_indirect(r, &current_head.object.oid) else {
        die!("failed to unpack HEAD tree object")
    };
    if tree.parse(r) < 0 {
        exit(128);
    }
    let buffer = tree.buffer().unwrap_or_default();
    if unpack_trees(&[TreeDesc::new(tree.object.oid.algo(), &buffer)], &opts) != 0 {
        exit(128); // We've already reported the error, finish dying
    }
}

pub fn cmd_status(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let mut st = State::default();
    let no_renames = Cell::new(None::<bool>);
    let rename_score_arg = RefCell::new(None::<OptString>);
    let options = |st: &State, args: &mut Vec<Vec<u8>>, parse: bool| {
        let options = [
            opt_verbose(&st.verbose, "be verbose"),
            opt_set_int(b's', "short", &st.status_format, "show status concisely", FORMAT_SHORT),
            opt_bool(b'b', "branch", &st.show_branch, "show branch information"),
            opt_bool(0, "show-stash", &st.show_stash, "show stash information"),
            opt_bool(0, "ahead-behind", &st.ahead_behind, "compute full ahead/behind values"),
            opt_callback(0, "porcelain", "version", "machine-readable output", |_, arg, unset| {
                opt_parse_porcelain(&st.status_format, arg, unset)
            })
            .flags(PARSE_OPT_OPTARG),
            opt_set_int(0, "long", &st.status_format, "show status in long format (default)", FORMAT_LONG),
            opt_bool(b'z', "null", &st.null_termination, "terminate entries with NUL"),
            opt_untracked_files(&st.untracked_files_arg),
            opt_string(
                0,
                "ignored",
                &st.ignored_arg,
                "mode",
                "show ignored files, optional modes: traditional, matching, no. (Default: traditional)",
            )
            .flags(PARSE_OPT_OPTARG)
            .defval("traditional"),
            opt_string(
                0,
                "ignore-submodules",
                &st.ignore_submodule_arg,
                "when",
                "ignore changes to submodules, optional when: all, dirty, untracked. (Default: all)",
            )
            .flags(PARSE_OPT_OPTARG)
            .defval("all"),
            opt_column(0, "column", "list untracked files in columns", |_, arg, unset| {
                let mut value = st.colopts.get();
                let ret = parseopt_column_callback(&mut value, arg, unset);
                st.colopts.set(value);
                ret
            }),
            opt_bool(0, "no-renames", &no_renames, "do not detect renames"),
            opt_callback(b'M', "find-renames", "n", "detect renames, optionally set similarity index", |_, arg, _| {
                let arg = arg.map(|arg| arg.strip_prefix(b"=").unwrap_or(arg).to_vec());
                rename_score_arg.replace(Some(arg));
                0
            })
            .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
        ];
        if parse {
            parse_options(args, prefix, &options, STATUS_USAGE, 0);
        } else {
            show_usage_with_options_if_asked(args, STATUS_USAGE, &options);
        }
    };
    options(&st, &mut args, false);

    let r = the_repository();
    r.settings_mut().command_requires_full_index = false;

    let mut s = st.status_init_config(r, git_status_config);
    options(&st, &mut args, true);
    st.take_status_options(&mut s);
    finalize_colopts(&mut s.colopts, -1, pager_in_use);
    st.finalize_deferred_config(&mut s);

    st.handle_untracked_files_arg(&mut s);
    st.handle_ignored_arg(&mut s);

    if s.show_ignored_mode == ShowIgnored::Matching && s.show_untracked_files == ShowUntrackedFiles::No {
        die!("Unsupported combination of ignored and untracked-files arguments");
    }

    s.pathspec = parse_pathspec(0, PATHSPEC_PREFER_FULL, prefix, &args);

    let format = status_format(st.status_format.get());
    let progress_flag = match format {
        WtStatusFormat::Porcelain | WtStatusFormat::PorcelainV2 => 0,
        _ => REFRESH_PROGRESS,
    };
    r.read_index();
    r.index().refresh(REFRESH_QUIET | REFRESH_UNMERGED | progress_flag, Some(&s.pathspec), None, None);

    s.oid_commit = repo_get_oid(r, &s.reference);
    s.is_initial = s.oid_commit.is_none();

    s.ignore_submodule_arg = st.ignore_submodule_arg.take();
    s.status_format = format;
    s.verbose = st.verbose.get();
    if let Some(no_renames) = no_renames.get() {
        s.detect_rename = (!no_renames).into();
    }
    if let Some(arg) = rename_score_arg.take() {
        s.detect_rename = s.detect_rename.max(DIFF_DETECT_RENAME);
        if let Some(arg) = arg {
            s.rename_score = parse_rename_score(&arg).0;
        }
    }

    s.collect();

    // Lock only after collecting (the slow part), so that status
    // does not block other commands while it works.
    if use_optional_locks() {
        r.lock_and_update_index_if_able();
    }

    if s.relative_paths {
        s.prefix = prefix.map(<[u8]>::to_vec);
    }
    s.print();
    0
}

fn commit_options<'a>(st: &'a State, cleanup_arg: &'a RefCell<OptString>) -> Vec<Opt<'a>> {
    vec![
        opt_quiet(&st.quiet, "suppress summary after successful commit"),
        opt_verbose(&st.verbose, "show diff in commit message template"),
        opt_group("Commit message options"),
        opt_filename(b'F', "file", &st.logfile, "read message from file"),
        opt_string(0, "author", &st.force_author, "author", "override author for commit"),
        opt_string(0, "date", &st.force_date, "date", "override date for commit"),
        opt_callback(b'm', "message", "message", "commit message", |_, arg, unset| {
            let mut buf = st.message.borrow_mut();
            st.have_option_m.set(!unset);
            if unset {
                buf.clear();
                return 0;
            }
            if !buf.is_empty() {
                buf.push(b'\n');
            }
            buf.extend_from_slice(arg.unwrap_or_default());
            complete_line(&mut buf);
            0
        }),
        opt_string(b'c', "reedit-message", &st.edit_message, "commit", "reuse and edit message from specified commit"),
        opt_string(b'C', "reuse-message", &st.use_message, "commit", "reuse message from specified commit"),
        opt_string(
            0,
            "fixup",
            &st.fixup_message,
            "[(amend|reword):]commit",
            "use autosquash formatted message to fixup or amend/reword specified commit",
        ),
        opt_string(
            0,
            "squash",
            &st.squash_message,
            "commit",
            "use autosquash formatted message to squash specified commit",
        ),
        opt_bool(0, "reset-author", &st.renew_authorship, "the commit is authored by me now (used with -C/-c/--amend)"),
        opt_strvec(0, "trailer", &st.trailer_args, "trailer", "add custom trailer(s)"),
        opt_bool(b's', "signoff", &st.signoff, "add a Signed-off-by trailer"),
        opt_filename(b't', "template", &st.template_file, "use specified template file"),
        opt_bool(b'e', "edit", &st.edit_flag, "force edit of commit"),
        opt_cleanup(cleanup_arg),
        opt_bool(0, "status", &st.include_status, "include status in commit message template"),
        opt_string(b'S', "gpg-sign", &st.sign_commit, "key-id", "GPG sign commit").flags(PARSE_OPT_OPTARG).defval(""),
        // end commit message options
        opt_group("Commit contents options"),
        opt_bool(b'a', "all", &st.all, "commit all changed files"),
        opt_bool(b'i', "include", &st.also, "add specified files to index for commit"),
        opt_bool(0, "interactive", &st.interactive, "interactively add files"),
        opt_bool(b'p', "patch", &st.patch_interactive, "interactively add changes"),
        opt_diff_unified(&st.context),
        opt_diff_interhunk_context(&st.interhunkcontext),
        opt_bool(b'o', "only", &st.only, "commit only specified files"),
        opt_bool(b'n', "no-verify", &st.no_verify, "bypass pre-commit and commit-msg hooks"),
        opt_bool(0, "dry-run", &st.dry_run, "show what would be committed"),
        opt_set_int(0, "short", &st.status_format, "show status concisely", FORMAT_SHORT),
        opt_bool(0, "branch", &st.show_branch, "show branch information"),
        opt_bool(0, "ahead-behind", &st.ahead_behind, "compute full ahead/behind values"),
        opt_set_int(0, "porcelain", &st.status_format, "machine-readable output", FORMAT_PORCELAIN),
        opt_set_int(0, "long", &st.status_format, "show status in long format (default)", FORMAT_LONG),
        opt_bool(b'z', "null", &st.null_termination, "terminate entries with NUL"),
        opt_bool(0, "amend", &st.amend, "amend previous commit"),
        opt_bool(0, "no-post-rewrite", &st.no_post_rewrite, "bypass post-rewrite hook"),
        opt_untracked_files(&st.untracked_files_arg),
        opt_pathspec_from_file(&st.pathspec_from_file),
        opt_pathspec_file_nul(&st.pathspec_file_nul),
        // end commit contents options
        opt_hidden_bool(0, "allow-empty", &st.allow_empty, "ok to record an empty change"),
        opt_hidden_bool(
            0,
            "allow-empty-message",
            &st.allow_empty_message,
            "ok to record a change with an empty message",
        ),
    ]
}

/// The message after the subject, up to a NUL.
fn amend_body(message: &[u8]) -> &[u8] {
    let message = c_str(message);
    &message[commit_subject_length(message)..]
}

pub fn cmd_commit(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let mut st = State::default();
    let cleanup_arg = RefCell::new(None);
    show_usage_with_options_if_asked(&args, COMMIT_USAGE, &commit_options(&st, &cleanup_arg));

    WARN_ON_AUTO_COMMENT_CHAR.set(true);
    let r = the_repository();
    r.settings_mut().command_requires_full_index = false;

    let mut s = st.status_init_config(r, git_commit_config);
    s.commit_template = true;
    st.status_format.set(FORMAT_NONE); // Ignore status.short
    st.colopts.set(0);

    let current_head = repo_get_oid(r, b"HEAD").map(|oid| {
        let head = lookup_commit_or_die(&oid, b"HEAD");
        if head.parse(r) != 0 {
            die!("could not parse HEAD commit");
        }
        head
    });
    st.verbose.set(-1); // unspecified
    parse_options(&mut args, prefix, &commit_options(&st, &cleanup_arg), COMMIT_USAGE, 0);
    st.take_status_options(&mut s);
    st.validate_options(r, &args, current_head, &mut s);
    if !st.trailer_args.get_mut().is_empty() {
        trailer_config_init();
    }

    if st.verbose.get() == -1 {
        st.verbose.set(st.config_commit_verbose.max(0));
    }

    if let Some(arg) = cleanup_arg.take() {
        st.cleanup_config = Some(arg);
    }
    st.cleanup_mode = get_cleanup_mode(st.cleanup_config.as_deref(), st.use_editor);

    if st.dry_run.get() {
        let index_file = st.prepare_index(r, &args, prefix, current_head, true);
        let committable = st.run_status(r, DiffFile::Stdout, &index_file, prefix, false, &mut s);
        st.rollback_index_files();
        return (!committable).into();
    }
    let index_file = st.prepare_index(r, &args, prefix, current_head, false);

    // Set up everything for writing the commit object.  This includes
    // running hooks, writing the trees, and interacting with the user.
    let Some(author_ident) = st.prepare_to_commit(r, &index_file, prefix, current_head, &mut s) else {
        st.rollback_index_files();
        return 1;
    };

    // Determine parents
    let reflog_action = getenv("GIT_REFLOG_ACTION");
    let (parents, reflog_msg) = st.determine_parents(r, current_head);
    let reflog_msg = reflog_action.unwrap_or_else(|| reflog_msg.as_bytes().to_vec());
    let parents = list_from(parents);

    // Finally, get the commit message
    let mut sb = Vec::new();
    if strbuf::read_file(&mut sb, &git_path_commit_editmsg()) < 0 {
        let saved_errno = errno();
        st.rollback_index_files();
        die!("could not read commit message: {}", strerror(saved_errno));
    }

    cleanup_message(&mut sb, st.cleanup_mode, st.verbose.get() != 0);

    if !st.allow_empty_message.get() {
        let is_amend = st.fixup_message.get_mut().is_some() && sb.starts_with(b"amend! ");
        let problem = if message_is_empty(&sb, st.cleanup_mode) {
            Some(tr!("Aborting commit due to empty commit message.\n"))
        } else if template_untouched(&sb, st.template_file.get_mut().as_deref(), st.cleanup_mode) {
            Some(tr!("Aborting commit; you did not edit the message.\n"))
        } else if is_amend && message_is_empty(amend_body(&sb), st.cleanup_mode) {
            Some(tr!("Aborting commit due to empty commit message body.\n"))
        } else {
            None
        };
        if let Some(problem) = problem {
            st.rollback_index_files();
            eprintf!("{}", problem);
            exit(1);
        }
    }

    let amend = st.amend.get();
    let mut extra = Vec::new();
    match current_head {
        Some(head) if amend => extra = read_commit_extra_headers(r, head, &["gpgsig", "gpgsig-sha256"]),
        _ => append_merge_tag_headers(parents, &mut extra),
    }

    let Some(tree) = r.index().cache_tree.borrow().as_ref().map(|tree| tree.oid) else {
        BUG!("no cache tree after updating it");
    };
    let sign_commit = st.sign_commit.get_mut().clone();
    let Some(oid) =
        commit_tree_extended(&sb, &tree, parents, Some(&author_ident), None, sign_commit.as_deref(), &extra)
    else {
        st.rollback_index_files();
        die!("failed to write commit object");
    };

    let mut err = Vec::new();
    if !update_head_with_reflog(current_head, &oid, Some(&reflog_msg), &sb, &mut err) {
        st.rollback_index_files();
        die!("{}", b(&err));
    }

    sequencer_post_commit_cleanup(r, false);
    unlink(git_path_merge_head(r));
    unlink(git_path_merge_labels(r));
    unlink(git_path_merge_msg(r));
    unlink(git_path_merge_mode(r));
    unlink(git_path_squash_msg(r));

    if !st.commit_index_files() {
        die!(
            "repository has been updated, but unable to write\n\
             new index file. Check that disk is not full and quota is\n\
             not exceeded, and then \"git restore --staged :/\" to recover."
        );
    }

    git_test_write_commit_graph_or_die(r);

    let quiet = st.quiet.get() != 0;
    repo_rerere(r, 0);
    run_auto_maintenance(r, quiet);
    run_commit_hook(st.use_editor, r.index_file(), None, "post-commit", &[]);
    if let Some(head) = current_head
        && amend
        && !st.no_post_rewrite.get()
    {
        commit_post_rewrite(r, head, &oid);
    }
    if !quiet {
        let mut flags = 0;
        if current_head.is_none() {
            flags |= SUMMARY_INITIAL_COMMIT;
        }
        if st.author_date_is_interesting() {
            flags |= SUMMARY_SHOW_AUTHOR_DATE;
        }
        print_commit_summary(r, prefix, &oid, flags);
    }

    apply_autostash_ref(r, b"MERGE_AUTOSTASH", StashLabels::default(), None);
    0
}
