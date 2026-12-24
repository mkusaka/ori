//! `git rebase`. Ported from builtin/rebase.c.
//!
//! Copyright (c) 2018 Pratik Karki

use crate::abspath::is_directory;
use crate::alloc::CommitRef;
use crate::branch::{die_if_checked_out, remove_branch_state};
use crate::commit::{
    commit_tree, get_fork_point, list_iter, lookup_commit_object, lookup_commit_or_die, lookup_commit_reference_by_name,
};
use crate::commit_reach::repo_get_merge_bases;
use crate::config::{git_config_bool, git_config_string, repo_config};
use crate::cstdlib::StrCase;
use crate::ctype::isspace;
use crate::diff::{
    DIFF_DETECT_RENAME, DIFF_FORMAT_DIFFSTAT, DIFF_FORMAT_SUMMARY, DiffOptions, diff_flush, diff_setup_done,
    diffcore_std, init_diffstat_widths,
};
use crate::dir::remove_dir_recursively;
use crate::environment::{DEFAULT_ABBREV, WARN_ON_AUTO_COMMENT_CHAR, comment_line_str, git_default_config};
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::hook::run_hooks_l;
use crate::lockfile::LockFile;
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid, repo_get_oid_mb};
use crate::pager::isatty;
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_autostash, opt_passthru_argv, opt_strvec};
use crate::path::{file_exists, repo_git_path, safe_create_dir_in_gitdir};
use crate::read_cache::REFRESH_QUIET;
use crate::rebase_interactive::edit_todo_list;
use crate::refs::{REF_ISSYMREF, REF_NO_DEREF, get_main_ref_store};
use crate::remote::{branch_get, branch_get_upstream};
use crate::repository::{Repository, the_repository};
use crate::rerere::{MergeRr, RERERE_AUTOUPDATE, RERERE_NOAUTOUPDATE, opt_rerere_autoupdate, rerere_clear};
use crate::reset::*;
use crate::run_command::{ChildProcess, run_auto_maintenance, run_command};
use crate::sequencer::*;
use crate::stdio::{exit, puts};
use crate::strbuf::{read_file, stripspace};
use crate::trace2;
use crate::trailer::validate_trailer_args;
use crate::tree_diff::diff_tree_oid;
use crate::usage::b;
use crate::wrapper::{fopen_write, getenv, open, setenv, unlink};
use crate::wt_status::{has_unstaged_changes, require_clean_work_tree};
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &[
    "git rebase [-i] [options] [--exec <cmd>] [--onto <newbase> | --keep-base] [<upstream> [<branch>]]",
    "git rebase [-i] [options] [--exec <cmd>] [--onto <newbase>] --root [<branch>]",
    "git rebase --continue | --abort | --skip | --edit-todo",
];

fn apply_dir() -> Vec<u8> {
    repo_git_path(the_repository(), "rebase-apply")
}

fn merge_dir() -> Vec<u8> {
    repo_git_path(the_repository(), "rebase-merge")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Backend {
    Apply,
    Merge,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Empty {
    Drop,
    Keep,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    None,
    Continue,
    Skip,
    Abort,
    Quit,
    EditTodo,
    ShowCurrentPatch,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::None => "undefined",
            Action::Continue => "continue",
            Action::Skip => "skip",
            Action::Abort => "abort",
            Action::Quit => "quit",
            Action::EditTodo => "edit_todo",
            Action::ShowCurrentPatch => "show_current_patch",
        }
    }
}

const REBASE_NO_QUIET: u32 = 1 << 0;
const REBASE_VERBOSE: u32 = 1 << 1;
const REBASE_DIFFSTAT: u32 = 1 << 2;
const REBASE_FORCE: u32 = 1 << 3;
const REBASE_INTERACTIVE_EXPLICIT: u32 = 1 << 4;

/// `struct rebase_options`
struct RebaseOptions {
    /// `None` if unspecified
    backend: Option<Backend>,
    empty: Option<Empty>,
    state_dir: Vec<u8>,
    upstream: Option<CommitRef>,
    upstream_name: Vec<u8>,
    upstream_arg: Vec<u8>,
    /// The full name of the branch; `None` for a detached HEAD.
    head_name: Option<Vec<u8>>,
    orig_head: Option<CommitRef>,
    onto: Option<CommitRef>,
    onto_name: Option<Vec<u8>>,
    revisions: Vec<u8>,
    switch_to: Option<Vec<u8>>,
    root: bool,
    root_with_onto: bool,
    squash_onto: Option<ObjectId>,
    restrict_revision: Option<CommitRef>,
    dont_finish_rebase: bool,
    flags: u32,
    git_am_opts: Vec<Vec<u8>>,
    action: Action,
    reflog_action: Vec<u8>,
    signoff: bool,
    trailer_args: Vec<Vec<u8>>,
    allow_rerere_autoupdate: u32,
    keep_empty: bool,
    autosquash: bool,
    gpg_sign_opt: Option<Vec<u8>>,
    committer_date_is_author_date: bool,
    ignore_date: bool,
    exec: Vec<Vec<u8>>,
    allow_empty_message: bool,
    rebase_merges: bool,
    rebase_cousins: bool,
    strategy: Option<Vec<u8>>,
    strategy_opts: Vec<Vec<u8>>,
    /// The only option in `git_format_patch_opt`.
    format_patch_progress: bool,
    reschedule_failed_exec: bool,
    reapply_cherry_picks: bool,
    update_refs: bool,
}

impl RebaseOptions {
    fn is_merge(&self) -> bool {
        self.backend == Some(Backend::Merge)
    }

    /// Whether neither progress nor details are wanted.
    fn maintenance_is_quiet(&self) -> bool {
        self.flags & (REBASE_NO_QUIET | REBASE_VERBOSE) == 0
    }

    fn imply_merge(&mut self, option: &str) {
        self.backend = implied_merge(self.backend, option);
    }

    /// `state_dir_path()`
    fn state_path(&self, name: &str) -> Vec<u8> {
        [&self.state_dir[..], b"/", name.as_bytes()].concat()
    }

    fn orig_head(&self) -> ObjectId {
        match self.orig_head {
            Some(commit) => commit.object.oid,
            None => BUG!("the rebase has no original HEAD"),
        }
    }

    fn onto(&self) -> CommitRef {
        self.onto.unwrap_or_else(|| BUG!("the rebase has no new base"))
    }

    fn head_name_or_detached(&self) -> &[u8] {
        self.head_name.as_deref().unwrap_or(b"detached HEAD")
    }

    /// `get_replay_opts()`
    fn replay_opts(&self) -> ReplayOpts {
        let mut replay = ReplayOpts::new(ReplayAction::InteractiveRebase);
        replay.init_config();

        replay.signoff = self.signoff;
        replay.trailer_args.clone_from(&self.trailer_args);
        replay.allow_ff = self.flags & REBASE_FORCE == 0;
        if self.allow_rerere_autoupdate != 0 {
            replay.allow_rerere_auto = self.allow_rerere_autoupdate;
        }
        replay.allow_empty = true;
        replay.allow_empty_message = self.allow_empty_message;
        replay.drop_redundant_commits = self.empty == Some(Empty::Drop);
        replay.keep_redundant_commits = self.empty == Some(Empty::Keep);
        replay.quiet = self.flags & REBASE_NO_QUIET == 0;
        replay.verbose = self.flags & REBASE_VERBOSE != 0;
        replay.reschedule_failed_exec = self.reschedule_failed_exec;
        replay.committer_date_is_author_date = self.committer_date_is_author_date;
        replay.ignore_date = self.ignore_date;
        replay.gpg_sign.clone_from(&self.gpg_sign_opt);
        replay.reflog_action = Some(self.reflog_action.clone());
        if self.strategy.is_some() {
            replay.strategy.clone_from(&self.strategy);
        } else if replay.strategy.is_none() {
            replay.strategy = replay.default_strategy.take();
        }
        replay.xopts.extend(self.strategy_opts.iter().cloned());
        if self.squash_onto.is_some() {
            replay.squash_onto = self.squash_onto;
        }
        replay
    }
}

fn implied_merge(backend: Option<Backend>, option: &str) -> Option<Backend> {
    if backend == Some(Backend::Apply) {
        die!("{} requires the merge backend", option);
    }
    Some(Backend::Merge)
}

fn edit_todo_file(flags: u32, opts: &ReplayOpts) -> i32 {
    let r = the_repository();
    let todo_file = rebase_path_todo();
    let (mut todo_list, mut new_todo) = (TodoList::default(), TodoList::default());

    if read_file(&mut todo_list.buf, &todo_file) < 0 {
        return error_errno!("could not read '{}'.", b(&todo_file));
    }

    stripspace(&mut todo_list.buf, Some(&comment_line_str()));
    let res = edit_todo_list(r, opts, &mut todo_list, &mut new_todo, None, flags);
    if res == 0 && new_todo.write_to_file(r, &todo_file, None, None, None, flags & !TODO_LIST_SHORTEN_IDS) != 0 {
        return error_errno!("could not write '{}'", b(&todo_file));
    }
    res
}

/// Returns the range to rebase, and its short name.
fn get_revision_ranges(upstream: Option<CommitRef>, onto: CommitRef, orig_head: &ObjectId) -> (Vec<u8>, Vec<u8>) {
    let r = the_repository();
    let base_rev = &upstream.unwrap_or(onto).object.oid;
    let revisions = format!("{base_rev}...{orig_head}").into_bytes();

    let shorthead = repo_find_unique_abbrev(r, orig_head, DEFAULT_ABBREV.get());
    let shortrevisions = if upstream.is_some() {
        format!("{}..{}", repo_find_unique_abbrev(r, base_rev, DEFAULT_ABBREV.get()), shorthead)
    } else {
        shorthead
    };
    (revisions, shortrevisions.into_bytes())
}

fn init_basic_state(opts: &ReplayOpts, head_name: &[u8], onto: CommitRef, orig_head: &ObjectId) -> i32 {
    let r = the_repository();
    let dir = merge_dir();
    if !is_directory(&dir) && safe_create_dir_in_gitdir(r, &dir) != 0 {
        return error_errno!("could not create temporary {}", b(&dir));
    }

    get_main_ref_store(r).delete_reflog(b"REBASE_HEAD");

    let Some(interactive) = fopen_write(&repo_git_path(r, "rebase-merge/interactive"), libc::O_TRUNC) else {
        return error_errno!("could not mark as interactive");
    };
    interactive.close();

    opts.write_basic_state(Some(head_name), Some(onto), Some(orig_head))
}

fn do_interactive_rebase(opts: &RebaseOptions, flags: u32) -> i32 {
    let r = the_repository();
    let mut todo_list = TodoList::default();
    let mut replay = opts.replay_opts();
    let onto = opts.onto();
    let orig_head = &opts.orig_head();

    let (revisions, shortrevisions) = get_revision_ranges(opts.upstream, onto, orig_head);

    let mut make_script_args = vec![Vec::new(), revisions];
    if let Some(restrict) = opts.restrict_revision {
        make_script_args.push(format!("^{}", restrict.object.oid).into_bytes());
    }

    let ret = sequencer_make_script(r, &mut todo_list.buf, make_script_args, flags);
    if ret != 0 {
        error!("could not generate todo list");
        return ret;
    }

    if init_basic_state(&replay, opts.head_name_or_detached(), onto, orig_head) != 0 {
        // Upstream still returns the result of making the script.
        return 0;
    }

    if opts.upstream.is_none()
        && let Some(squash_onto) = opts.squash_onto
    {
        write_file(&repo_git_path(r, "rebase-merge/squash-onto"), squash_onto.to_string());
    }

    r.index().discard();
    if todo_list.parse_insn_buffer(r, &replay) != 0 {
        BUG!("unusable todo list");
    }

    let base = RebaseOnto {
        shortrevisions: &shortrevisions,
        onto_name: opts.onto_name.as_deref().unwrap_or_default(),
        onto,
        orig_head: Some(orig_head),
    };
    complete_action(r, &mut replay, flags, &base, &opts.exec, opts.autosquash, opts.update_refs, &mut todo_list)
}

fn run_sequencer_rebase(opts: &RebaseOptions) -> i32 {
    let r = the_repository();
    let abbreviate_commands = r.config_get_bool("rebase.abbreviatecommands").unwrap_or(false);

    let mut flags = 0;
    for (given, flag) in [
        (opts.keep_empty, TODO_LIST_KEEP_EMPTY),
        (abbreviate_commands, TODO_LIST_ABBREVIATE_CMDS),
        (opts.rebase_merges, TODO_LIST_REBASE_MERGES),
        (opts.rebase_cousins, TODO_LIST_REBASE_COUSINS),
        (opts.root_with_onto, TODO_LIST_ROOT_WITH_ONTO),
        (opts.reapply_cherry_picks, TODO_LIST_REAPPLY_CHERRY_PICKS),
        (opts.flags & REBASE_NO_QUIET != 0, TODO_LIST_WARN_SKIPPED_CHERRY_PICKS),
    ] {
        if given {
            flags |= flag;
        }
    }

    match opts.action {
        Action::None => {
            if opts.onto.is_none() && opts.upstream.is_none() {
                die!("a base commit must be provided with --upstream or --onto");
            }
            do_interactive_rebase(opts, flags)
        }
        Action::Skip | Action::Continue => {
            if opts.action == Action::Skip {
                rerere_clear(r, &mut MergeRr::default());
            }
            sequencer_continue(r, &mut opts.replay_opts())
        }
        Action::EditTodo => edit_todo_file(flags, &opts.replay_opts()),
        Action::ShowCurrentPatch => {
            let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
            cmd.args(["show", "REBASE_HEAD", "--"]);
            run_command(&mut cmd)
        }
        action => BUG!("invalid command '{}'", action as i32),
    }
}

/// Initialize the rebase options from the state directory.
fn read_basic_state(opts: &mut RebaseOptions) -> i32 {
    let r = the_repository();
    let read = |name: &str| {
        let mut buf = Vec::new();
        read_oneliner(&mut buf, &opts.state_path(name), READ_ONELINER_WARN_MISSING).then_some(buf)
    };
    let exists = |name: &str| file_exists(&opts.state_path(name));
    let commit = |name: &[u8]| get_oid_hex(name, r.hash_algo()).and_then(|oid| lookup_commit_object(r, &oid));

    let Some(head_name) = read("head-name") else { return -1 };
    let Some(onto_name) = read("onto") else { return -1 };
    let head_name = head_name.starts_with(b"refs/").then_some(head_name);
    let onto = commit(&onto_name);
    if onto.is_none() {
        return error!("invalid onto: '{}'", b(&onto_name));
    }

    // We always write to orig-head, but interactive rebase used to write to
    // head. Fall back to reading from head to cover for the case that the
    // user upgraded git with an ongoing interactive rebase.
    let Some(orig_name) = read(if exists("orig-head") { "orig-head" } else { "head" }) else { return -1 };
    let orig_head = commit(&orig_name);
    if orig_head.is_none() {
        return error!("invalid orig-head: '{}'", b(&orig_name));
    }

    let mut flags = opts.flags | REBASE_NO_QUIET;
    if exists("quiet") {
        flags &= !REBASE_NO_QUIET;
    }
    if exists("verbose") {
        flags |= REBASE_VERBOSE;
    }
    let signoff = exists("signoff");
    if signoff {
        flags |= REBASE_FORCE;
    }

    let mut allow_rerere_autoupdate = opts.allow_rerere_autoupdate;
    if exists("allow_rerere_autoupdate") {
        let Some(buf) = read("allow_rerere_autoupdate") else { return -1 };
        match &buf[..] {
            b"--rerere-autoupdate" => allow_rerere_autoupdate = RERERE_AUTOUPDATE,
            b"--no-rerere-autoupdate" => allow_rerere_autoupdate = RERERE_NOAUTOUPDATE,
            _ => warning!("ignoring invalid allow_rerere_autoupdate: '{}'", b(&buf)),
        }
    }

    let mut gpg_sign_opt = opts.gpg_sign_opt.clone();
    if exists("gpg_sign_opt") {
        gpg_sign_opt = read("gpg_sign_opt");
        if gpg_sign_opt.is_none() {
            return -1;
        }
    }

    opts.head_name = head_name;
    opts.onto = onto;
    opts.orig_head = orig_head;
    opts.flags = flags;
    opts.signoff |= signoff;
    opts.allow_rerere_autoupdate = allow_rerere_autoupdate;
    opts.gpg_sign_opt = gpg_sign_opt;
    0
}

fn rebase_write_basic_state(opts: &RebaseOptions) {
    let write = |name: &str, contents: &[u8]| write_file(&opts.state_path(name), contents);
    let hex =
        |commit: Option<CommitRef>| commit.map_or(Vec::new(), |commit| commit.object.oid.to_string().into_bytes());
    write("head-name", opts.head_name_or_detached());
    write("onto", &hex(opts.onto));
    write("orig-head", &hex(opts.orig_head));
    if opts.flags & REBASE_NO_QUIET == 0 {
        write("quiet", b"");
    }
    if opts.flags & REBASE_VERBOSE != 0 {
        write("verbose", b"");
    }
    match opts.allow_rerere_autoupdate {
        0 => {}
        RERERE_AUTOUPDATE => write("allow_rerere_autoupdate", b"--rerere-autoupdate"),
        _ => write("allow_rerere_autoupdate", b"--no-rerere-autoupdate"),
    }
    if let Some(gpg_sign_opt) = &opts.gpg_sign_opt {
        write("gpg_sign_opt", gpg_sign_opt);
    }
    if opts.signoff {
        write("signoff", b"--signoff");
    }
}

fn cleanup_autostash(opts: &RebaseOptions) {
    let path = opts.state_path("autostash");
    if !file_exists(&path) {
        return;
    }
    apply_autostash(&path);
    if remove_dir_recursively(&opts.state_dir, 0) != 0 {
        error_errno!("could not remove '{}'", b(&opts.state_dir));
    }
}

fn finish_rebase(opts: &RebaseOptions) -> i32 {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    refs.delete_ref(None, b"REBASE_HEAD", None, REF_NO_DEREF);
    refs.delete_ref(None, b"AUTO_MERGE", None, REF_NO_DEREF);
    apply_autostash(&opts.state_path("autostash"));
    // We ignore errors in 'git maintenance run --auto', since the
    // user should see them.
    run_auto_maintenance(r, opts.maintenance_is_quiet());

    if opts.is_merge() {
        sequencer_remove_state(ReplayAction::InteractiveRebase)
    } else if remove_dir_recursively(&opts.state_dir, 0) != 0 {
        error!("could not remove '{}'", b(&opts.state_dir))
    } else {
        0
    }
}

fn move_to_original_branch(opts: &RebaseOptions) -> i32 {
    let Some(head_name) = &opts.head_name else {
        return 0; // nothing to move back to
    };
    let Some(onto) = opts.onto else { BUG!("move_to_original_branch without onto") };

    let action = b(&opts.reflog_action);
    let mut branch_reflog = Vec::new();
    addf!(branch_reflog, "{} (finish): {} onto {}", action, b(head_name), onto.object.oid);
    let mut head_reflog = Vec::new();
    addf!(head_reflog, "{} (finish): returning to {}", action, b(head_name));
    let ropts = ResetWorkingTreeOptions {
        branch: Some(head_name),
        flags: RESET_WORKING_TREE_REFS_ONLY | RESET_WORKING_TREE_UPDATE_HEAD,
        branch_msg: Some(&branch_reflog),
        head_msg: Some(&head_reflog),
        ..ResetWorkingTreeOptions::default()
    };
    reset_working_tree(the_repository(), &ropts)
}

fn run_am(opts: &RebaseOptions) -> i32 {
    let r = the_repository();
    let mut am = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    am.arg("am");
    am.env([b"GIT_REFLOG_ACTION=", &opts.reflog_action[..], b" (pick)"].concat());
    let resolvemsg = format!("--resolvemsg={REBASE_RESOLVEMSG}");
    match opts.action {
        Action::Continue | Action::Skip => {
            let continuing = opts.action == Action::Continue;
            am.arg(if continuing { "--resolved" } else { "--skip" });
            am.arg(resolvemsg);
            if let Some(gpg_sign_opt) = opts.gpg_sign_opt.as_ref().filter(|_| continuing) {
                am.arg(gpg_sign_opt);
            }
            let status = run_command(&mut am);
            return if status != 0 { status } else { move_to_original_branch(opts) };
        }
        Action::ShowCurrentPatch => {
            am.arg("--show-current-patch");
            return run_command(&mut am);
        }
        _ => {}
    }

    let rebased_patches = repo_git_path(r, "rebased-patches");
    let out = open(&rebased_patches, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o666);
    if out < 0 {
        return error_errno!("could not open '{}' for writing", b(&rebased_patches));
    }

    let orig_head = &opts.orig_head();
    let mut format_patch = ChildProcess { git_cmd: true, out, ..ChildProcess::default() };
    format_patch.args([
        "format-patch",
        "-k",
        "--stdout",
        "--full-index",
        "--cherry-pick",
        "--right-only",
        "--default-prefix",
        "--no-renames",
        "--no-cover-letter",
        "--pretty=mboxrd",
        "--topo-order",
        "--no-base",
    ]);
    if opts.format_patch_progress {
        format_patch.arg("--progress");
    }
    // Without an upstream this is a rebase with --root.
    let base = opts.upstream.filter(|_| !opts.root).unwrap_or_else(|| opts.onto());
    format_patch.arg(format!("{}...{}", base.object.oid, orig_head));
    if let Some(restrict) = opts.restrict_revision {
        format_patch.arg(format!("^{}", restrict.object.oid));
    }

    let status = run_command(&mut format_patch);
    if status != 0 {
        unlink(&rebased_patches);
        let ropts = ResetWorkingTreeOptions {
            oid: Some(orig_head),
            branch: opts.head_name.as_deref(),
            default_reflog_action: Some(&opts.reflog_action),
            flags: RESET_WORKING_TREE_UPDATE_HEAD,
            ..ResetWorkingTreeOptions::default()
        };
        reset_working_tree(r, &ropts);
        error!(
            "\ngit encountered an error while preparing the patches to replay\nthese revisions:\n\
             \n    {}\n\nAs a result, git cannot rebase them.",
            b(&opts.revisions)
        );
        return status;
    }

    am.in_ = open(&rebased_patches, libc::O_RDONLY, 0);
    if am.in_ < 0 {
        return error_errno!("could not open '{}' for reading", b(&rebased_patches));
    }

    am.args(&opts.git_am_opts);
    am.arg("--rebasing").arg(resolvemsg).arg("--patch-format=mboxrd");
    match opts.allow_rerere_autoupdate {
        RERERE_AUTOUPDATE => am.arg("--rerere-autoupdate"),
        RERERE_NOAUTOUPDATE => am.arg("--no-rerere-autoupdate"),
        _ => &mut am,
    };
    if let Some(gpg_sign_opt) = &opts.gpg_sign_opt {
        am.arg(gpg_sign_opt);
    }
    let status = run_command(&mut am);
    unlink(&rebased_patches);

    if status == 0 {
        return move_to_original_branch(opts);
    }

    if is_directory(&opts.state_dir) {
        rebase_write_basic_state(opts);
    }
    status
}

/// Returns the exit code.
fn run_specific_rebase(opts: &mut RebaseOptions) -> i32 {
    let merging = opts.is_merge();
    let status = if merging {
        // Run sequencer-based rebase
        if opts.flags & REBASE_INTERACTIVE_EXPLICIT == 0 {
            setenv("GIT_SEQUENCE_EDITOR", b":");
        }
        if let Some(gpg_sign_opt) = &mut opts.gpg_sign_opt {
            // remove the leading "-S"
            gpg_sign_opt.drain(..gpg_sign_opt.len().min(2));
        }
        run_sequencer_rebase(opts)
    } else {
        run_am(opts)
    };

    if opts.dont_finish_rebase {
        // do nothing
    } else if merging {
        // The sequencer cleans up after itself. Its state directory
        // is gone once it is done, and stays while it is stopped.
        if status == 0 && !is_directory(&opts.state_dir) {
            run_auto_maintenance(the_repository(), opts.maintenance_is_quiet());
        }
    } else if status == 0 {
        if !file_exists(&opts.state_path("stopped-sha")) {
            finish_rebase(opts);
        }
    } else if status == 2 {
        apply_autostash(&opts.state_path("autostash"));
        remove_dir_recursively(&opts.state_dir, 0);
        die!("Nothing to do");
    }

    i32::from(status != 0)
}

/// Whether to rebase cousins.
fn parse_rebase_merges_value(value: &[u8]) -> bool {
    match value {
        b"no-rebase-cousins" => false,
        b"rebase-cousins" => true,
        _ => die!("Unknown rebase-merges mode: {}", b(value)),
    }
}

/// What the configuration says about the options.
struct Defaults {
    backend: Option<Vec<u8>>,
    flags: u32,
    autosquash: bool,
    gpg_sign: bool,
    autostash: bool,
    rebase_merges: Option<bool>,
    rebase_cousins: bool,
    update_refs: Option<bool>,
    reschedule_failed_exec: bool,
    fork_point: i32,
}

/// `rebase_config()`
fn read_config() -> Defaults {
    let mut opts = Defaults {
        backend: Some(b"merge".to_vec()),
        flags: REBASE_NO_QUIET,
        autosquash: false,
        gpg_sign: false,
        autostash: false,
        rebase_merges: None,
        rebase_cousins: false,
        update_refs: None,
        reschedule_failed_exec: false,
        fork_point: -1,
    };
    repo_config(Some(the_repository()), &mut |var, value, kvi| {
        match var {
            b"rebase.stat" => {
                if git_config_bool(var, value) {
                    opts.flags |= REBASE_DIFFSTAT;
                } else {
                    opts.flags &= !REBASE_DIFFSTAT;
                }
            }
            b"rebase.autosquash" => opts.autosquash = git_config_bool(var, value),
            b"commit.gpgsign" => opts.gpg_sign = git_config_bool(var, value),
            b"rebase.autostash" => opts.autostash = git_config_bool(var, value),
            b"rebase.rebasemerges" => {
                let parsed = git_parse_maybe_bool(value);
                opts.rebase_merges = Some(parsed.unwrap_or(true));
                opts.rebase_cousins = parsed.is_none() && parse_rebase_merges_value(value.unwrap_or_default());
            }
            b"rebase.updaterefs" => opts.update_refs = Some(git_config_bool(var, value)),
            b"rebase.reschedulefailedexec" => opts.reschedule_failed_exec = git_config_bool(var, value),
            b"rebase.forkpoint" => opts.fork_point = if git_config_bool(var, value) { -1 } else { 0 },
            b"rebase.backend" => return git_config_string(&mut opts.backend, var, value),
            _ => return git_default_config(var, value, kvi),
        }
        0
    });
    opts
}

fn checkout_up_to_date(options: &RebaseOptions, switch_to: &[u8]) -> i32 {
    let msg = [&options.reflog_action[..], b": checkout ", switch_to].concat();
    let detach = if options.head_name.is_none() { RESET_WORKING_TREE_DETACH } else { 0 };
    let ropts = ResetWorkingTreeOptions {
        oid: Some(&options.orig_head()),
        branch: options.head_name.as_deref(),
        flags: RESET_WORKING_TREE_RUN_POST_CHECKOUT_HOOK | RESET_WORKING_TREE_UPDATE_HEAD | detach,
        head_msg: Some(&msg),
        ..ResetWorkingTreeOptions::default()
    };
    if reset_working_tree(the_repository(), &ropts) < 0 {
        return error!("could not switch to {}", b(switch_to));
    }
    0
}

/// Determines whether the commits in from..to are linear, i.e. contain
/// no merge commits. This function *expects* `from` to be an ancestor of
/// `to`.
fn is_linear_history(from: CommitRef, mut to: CommitRef) -> bool {
    while to != from {
        to.parse(the_repository());
        let mut parents = list_iter(to.parents());
        let Some(parent) = parents.next() else { return true };
        if parents.next().is_some() {
            return false;
        }
        to = parent;
    }
    true
}

fn merge_bases(one: CommitRef, two: CommitRef) -> Vec<CommitRef> {
    repo_get_merge_bases(the_repository(), one, two).unwrap_or_else(|| exit(128))
}

/// `branch_base` is `None` if there are several merge bases, or none.
fn can_fast_forward(options: &RebaseOptions, branch_base: Option<&ObjectId>) -> bool {
    let (onto, head) = (options.onto(), options.orig_head);
    let onto_oid = &onto.object.oid;
    let (Some(upstream), Some(head)) = (options.upstream, head) else { return false };
    if branch_base != Some(onto_oid) || options.restrict_revision.is_some_and(|commit| commit.object.oid != *onto_oid) {
        return false;
    }
    matches!(&merge_bases(upstream, head)[..], [base] if base.object.oid == *onto_oid) && is_linear_history(onto, head)
}

fn parse_empty_value(value: &[u8]) -> Empty {
    match value {
        v if v.strcaseeq(b"drop") => Empty::Drop,
        v if v.strcaseeq(b"keep") => Empty::Keep,
        v if v.strcaseeq(b"stop") => Empty::Stop,
        v if v.strcaseeq(b"ask") => {
            warning!("--empty=ask is deprecated; use '--empty=stop' instead.");
            Empty::Stop
        }
        _ => {
            die!("unrecognized empty type '{}'; valid values are \"drop\", \"keep\", and \"stop\".", b(value))
        }
    }
}

fn error_on_missing_default_upstream() -> ! {
    let current_branch = branch_get(None);

    printf!(
        _("{}\n\
         Please specify which branch you want to rebase against.\n\
         See git-rebase(1) for details.\n\n    git rebase '<branch>'\n\n"),
        if current_branch.is_some() {
            tr!("There is no tracking information for the current branch.")
        } else {
            tr!("You are not currently on a branch.")
        }
    );

    if let Some(branch) = current_branch {
        let remote = branch.remote_name.borrow().clone();
        printf!(
            _("If you wish to set tracking information for this branch you can do so with:\n\n    \
             git branch --set-upstream-to={}/<branch> {}\n\n"),
            b(remote.as_deref().unwrap_or(&tr!("<remote>").0)),
            b(branch.name)
        );
    }
    exit(1);
}

fn check_exec_cmd(cmd: &[u8]) -> i32 {
    if cmd.contains(&b'\n') {
        return error!("exec commands cannot contain newlines");
    }

    // Does the command consist purely of whitespace?
    if cmd.iter().all(|&c| isspace(c) || c == b'\x0b' || c == b'\x0c') {
        return error!("empty exec command");
    }
    0
}

/// Checks the options for `git apply`. Returns whether one of them could change
/// the commits.
fn check_am_opts(opts: &[Vec<u8>]) -> bool {
    let mut changes = false;
    for option in opts {
        if matches!(&option[..], b"--whitespace=fix" | b"--whitespace=strip") {
            changes = true;
        } else if let Some(p) = option.strip_prefix(b"-C") {
            if !p.iter().all(u8::is_ascii_digit) {
                die!("switch `C' expects a numerical value");
            }
        } else if let Some(p) = option.strip_prefix(b"--whitespace=")
            && !matches!(p, b"" | b"warn" | b"nowarn" | b"error" | b"error-all")
        {
            die!("Invalid whitespace option: '{}'", b(p));
        }
    }
    changes
}

fn die_in_progress(state_dir: &[u8]) -> ! {
    let state_dir_base = state_dir.rsplit(|&c| c == b'/').next().unwrap_or_default();
    die!(
        "It seems that there is already a {} directory, and\n\
         I wonder if you are in the middle of another rebase.  If that is the\n\
         case, please try\n\t{}\n\
         If that is not the case, please\n\t{}\n\
         and run me again.  I am stopping in case you still have something\n\
         valuable there.\n",
        b(state_dir_base),
        "git rebase (--continue | --abort | --skip)",
        format_args!("rm -fr \"{}\"", b(state_dir))
    );
}

/// Handles the actions on a rebase that has stopped. Returns the exit code if
/// there is nothing else to do.
fn prepare_action(options: &mut RebaseOptions) -> Option<i32> {
    let r = the_repository();
    match options.action {
        Action::Continue => {
            // Sanity check
            if repo_get_oid(r, b"HEAD").is_none() {
                die!("Cannot read HEAD");
            }

            let mut lock_file = LockFile::new();
            let fd = r.hold_locked_index(&mut lock_file, 0);
            r.read_index();
            r.index().refresh(REFRESH_QUIET, None, None, None);
            if fd >= 0 {
                r.update_index_if_able(&mut lock_file);
            }
            lock_file.rollback();

            if has_unstaged_changes(r, true) {
                puts(tr!("You must edit all merge conflicts and then\nmark them as resolved using git add"));
                exit(1);
            }
            if read_basic_state(options) != 0 {
                exit(1);
            }
        }
        Action::Skip => {
            rerere_clear(r, &mut MergeRr::default());
            let ropts = ResetWorkingTreeOptions {
                flags: RESET_WORKING_TREE_HARD | RESET_WORKING_TREE_UPDATE_HEAD,
                ..ResetWorkingTreeOptions::default()
            };
            if reset_working_tree(r, &ropts) < 0 {
                die!("could not discard worktree changes");
            }
            remove_branch_state(r, 0);
            if read_basic_state(options) != 0 {
                exit(1);
            }
        }
        Action::Abort => {
            rerere_clear(r, &mut MergeRr::default());
            if read_basic_state(options) != 0 {
                exit(1);
            }

            let orig_head = &options.orig_head();
            let to = options.head_name.clone().unwrap_or_else(|| orig_head.to_string().into_bytes());
            let head_msg = [&options.reflog_action[..], b" (abort): returning to ", &to].concat();
            let ropts = ResetWorkingTreeOptions {
                oid: Some(orig_head),
                head_msg: Some(&head_msg),
                branch: options.head_name.as_deref(),
                flags: RESET_WORKING_TREE_HARD | RESET_WORKING_TREE_UPDATE_HEAD,
                ..ResetWorkingTreeOptions::default()
            };
            if reset_working_tree(r, &ropts) < 0 {
                die!("could not move back to {}", orig_head);
            }
            remove_branch_state(r, 0);
            return Some(i32::from(finish_rebase(options) != 0));
        }
        Action::Quit => {
            save_autostash(&options.state_path("autostash"));
            let ret = if options.is_merge() {
                sequencer_remove_state(ReplayAction::InteractiveRebase)
            } else {
                let ret = remove_dir_recursively(&options.state_dir, 0);
                if ret != 0 {
                    error!("could not remove '{}'", b(&options.state_dir));
                }
                ret
            };
            return Some(i32::from(ret != 0));
        }
        Action::EditTodo | Action::ShowCurrentPatch => options.dont_finish_rebase = true,
        Action::None => BUG!("no action"),
    }
    None
}

fn show_diffstat(options: &RebaseOptions, branch_base: Option<&ObjectId>) {
    let r = the_repository();
    let onto = options.onto();
    if options.flags & REBASE_VERBOSE != 0 {
        match branch_base {
            None => printf!(_("Changes to {}:\n"), onto.object.oid),
            Some(base) => printf!(_("Changes from {} to {}:\n"), base, onto.object.oid),
        }
    }

    // We want color (if set), but no pager
    let mut opts = DiffOptions::new(r);
    init_diffstat_widths(&mut opts);
    opts.output_format |= DIFF_FORMAT_SUMMARY | DIFF_FORMAT_DIFFSTAT;
    opts.detect_rename = DIFF_DETECT_RENAME;
    diff_setup_done(&mut opts);
    let base = branch_base.unwrap_or(r.hash_algo().empty_tree());
    diff_tree_oid(Some(base), Some(&onto.object.oid), b"", &mut opts);
    diffcore_std(&mut opts);
    diff_flush(&mut opts);
}

/// Finds out what to rebase. Returns the name of the branch.
fn find_branch(options: &mut RebaseOptions, arg: Option<&[u8]>) -> Vec<u8> {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    // If the branch to rebase is given, that is the branch we will rebase
    // branch_name -- branch/commit being rebased, or
    //                HEAD (already detached)
    // orig_head -- commit object name of tip of the branch before rebasing
    // head_name -- refs/heads/<that-branch> or NULL (detached HEAD)
    if let Some(arg) = arg {
        // Is it "rebase other branchname" or "rebase other commit"?
        options.switch_to = Some(arg.to_vec());

        let branch = [b"refs/heads/", arg].concat();
        if let Some(branch_oid) = refs.read_ref(&branch) {
            // Is it a local branch?
            die_if_checked_out(&branch, true);
            options.head_name = Some(branch);
            options.orig_head = lookup_commit_object(r, &branch_oid);
        } else {
            // If not is it a valid ref (branch or commit)?
            options.orig_head = lookup_commit_reference_by_name(arg);
            options.head_name = None;
        }
        if options.orig_head.is_none() {
            die!("no such branch/commit '{}'", b(arg));
        }
        return arg.to_vec();
    }

    // Do not need to switch branches, we are already on it.
    let Ok(head) = refs.resolve_ref_unsafe(b"HEAD", 0) else { die!("No such ref: {}", "HEAD") };
    let branch_name = if head.flags & REF_ISSYMREF != 0 {
        let branch_name = head.name.strip_prefix(b"refs/heads/").unwrap_or(&head.name).to_vec();
        options.head_name = Some(head.name);
        branch_name
    } else {
        options.head_name = None;
        b"HEAD".to_vec()
    };
    options.orig_head = lookup_commit_reference_by_name(b"HEAD");
    if options.orig_head.is_none() {
        die!("Could not resolve HEAD to a commit");
    }
    branch_name
}

pub fn cmd_rebase(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let backend = Cell::new(None::<Backend>);
    let flags = Cell::new(REBASE_NO_QUIET);
    let action = Cell::new(Action::None);
    let empty = Cell::new(None);
    let keep_empty = Cell::new(true);
    let rebase_merges = Cell::new(-1);
    let rebase_cousins = Cell::new(false);
    let [
        keep_base,
        no_verify,
        signoff,
        cdate_is_adate,
        ignore_date,
        ignore_whitespace,
        preserve_merges,
        root,
        autostash,
    ] = [const { Cell::new(0) }; 9];
    let [autosquash, update_refs, fork_point, reschedule_failed_exec, reapply_cherry_picks] =
        [const { Cell::new(-1) }; 5];
    let allow_empty_message = Cell::new(1);
    let rerere_auto = Cell::new(0);
    let onto_name = RefCell::new(None);
    let strategy = RefCell::new(None);
    let gpg_sign: RefCell<Option<Vec<u8>>> = RefCell::new(None);
    let [trailer_args, git_am_opts, exec, strategy_opts] = [const { RefCell::new(Vec::<Vec<u8>>::new()) }; 4];

    let set_backend = |wanted: Backend, unset: bool| {
        if unset {
            BUG!("the option has no negated form");
        }
        if backend.get().is_some_and(|backend| backend != wanted) {
            die!("apply options and merge options cannot be used together");
        }
        backend.set(Some(wanted));
        0
    };
    let table = [
        opt_string(0, "onto", &onto_name, "revision", "rebase onto given branch instead of upstream"),
        opt_bool(0, "keep-base", &keep_base, "use the merge-base of upstream and branch as the current base"),
        opt_bool(0, "no-verify", &no_verify, "allow pre-rebase hook to run"),
        opt_negbit(
            b'q',
            "quiet",
            &flags,
            "be quiet. implies --no-stat",
            REBASE_NO_QUIET | REBASE_VERBOSE | REBASE_DIFFSTAT,
        ),
        opt_bit(
            b'v',
            "verbose",
            &flags,
            "display a diffstat of what changed upstream",
            REBASE_NO_QUIET | REBASE_VERBOSE | REBASE_DIFFSTAT,
        ),
        opt_negbit(b'n', "no-stat", &flags, "do not show diffstat of what changed upstream", REBASE_DIFFSTAT),
        opt_strvec(0, "trailer", &trailer_args, "trailer", "add custom trailer(s)"),
        opt_bool(0, "signoff", &signoff, "add a Signed-off-by trailer to each commit"),
        opt_bool(0, "committer-date-is-author-date", &cdate_is_adate, "make committer date match author date"),
        opt_bool(0, "reset-author-date", &ignore_date, "ignore author date and use current date"),
        opt_hidden_bool(0, "ignore-date", &ignore_date, "synonym of --reset-author-date"),
        opt_passthru_argv(b'C', "", &git_am_opts, "n", "passed to 'git apply'", 0),
        opt_bool(0, "ignore-whitespace", &ignore_whitespace, "ignore changes in whitespace"),
        opt_passthru_argv(0, "whitespace", &git_am_opts, "action", "passed to 'git apply'", 0),
        opt_bit(b'f', "force-rebase", &flags, "cherry-pick all commits, even if unchanged", REBASE_FORCE),
        opt_bit(0, "no-ff", &flags, "cherry-pick all commits, even if unchanged", REBASE_FORCE),
        opt_cmdmode(0, "continue", &action, "continue", Action::Continue),
        opt_cmdmode(0, "skip", &action, "skip current patch and continue", Action::Skip),
        opt_cmdmode(0, "abort", &action, "abort and check out the original branch", Action::Abort),
        opt_cmdmode(0, "quit", &action, "abort but keep HEAD where it is", Action::Quit),
        opt_cmdmode(0, "edit-todo", &action, "edit the todo list during an interactive rebase", Action::EditTodo),
        opt_cmdmode(
            0,
            "show-current-patch",
            &action,
            "show the patch file being applied or merged",
            Action::ShowCurrentPatch,
        ),
        opt_callback(0, "apply", "", "use apply strategies to rebase", |_, _, unset| {
            set_backend(Backend::Apply, unset)
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        // -i followed by -m is still -i
        opt_callback(b'm', "merge", "", "use merging strategies to rebase", |_, _, unset| {
            set_backend(Backend::Merge, unset)
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        // -i followed by -r is still explicitly interactive, but -r alone is not
        opt_callback(b'i', "interactive", "", "let the user edit the list of commits to rebase", |_, _, unset| {
            set_backend(Backend::Merge, unset);
            flags.set(flags.get() | REBASE_INTERACTIVE_EXPLICIT);
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_set_int(
            b'p',
            "preserve-merges",
            &preserve_merges,
            "(REMOVED) was: try to recreate merges instead of ignoring them",
            1,
        )
        .flags(PARSE_OPT_HIDDEN),
        opt_rerere_autoupdate(&rerere_auto),
        opt_callback(0, "empty", "(drop|keep|stop)", "how to handle commits that become empty", |_, arg, _| {
            empty.set(Some(parse_empty_value(arg.unwrap_or_default())));
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'k', "keep-empty", "", "keep commits which start empty", |_, _, unset| {
            backend.set(implied_merge(backend.get(), if unset { "--no-keep-empty" } else { "--keep-empty" }));
            keep_empty.set(!unset);
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_HIDDEN),
        opt_bool(0, "autosquash", &autosquash, "move commits that begin with squash!/fixup! under -i"),
        opt_bool(0, "update-refs", &update_refs, "update branches that point to commits that are being rebased"),
        opt_callback(b'S', "gpg-sign", "key-id", "GPG-sign commits", |_, arg, unset| {
            *gpg_sign.borrow_mut() = (!unset).then(|| arg.unwrap_or_default().to_vec());
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_autostash(&autostash),
        opt_strvec(b'x', "exec", &exec, "exec", "add exec lines after each commit of the editable list"),
        opt_bool(0, "allow-empty-message", &allow_empty_message, "allow rebasing commits with empty messages")
            .flags(PARSE_OPT_NOARG | PARSE_OPT_HIDDEN),
        opt_callback(
            b'r',
            "rebase-merges",
            "mode",
            "try to rebase merges instead of skipping them",
            |_, arg, unset| {
                rebase_merges.set(i32::from(!unset));
                rebase_cousins.set(false);
                match arg {
                    None => {}
                    Some(b"") => warning!(
                        "--rebase-merges with an empty string argument is deprecated and will stop \
                         working in a future version of Git. Use --rebase-merges without an argument \
                         instead, which does the same thing."
                    ),
                    Some(arg) => rebase_cousins.set(parse_rebase_merges_value(arg)),
                }
                0
            },
        )
        .flags(PARSE_OPT_OPTARG),
        opt_bool(0, "fork-point", &fork_point, "use 'merge-base --fork-point' to refine upstream"),
        opt_string(b's', "strategy", &strategy, "strategy", "use the given merge strategy"),
        opt_strvec(
            b'X',
            "strategy-option",
            &strategy_opts,
            "option",
            "pass the argument through to the merge strategy",
        ),
        opt_bool(0, "root", &root, "rebase all reachable commits up to the root(s)"),
        opt_bool(
            0,
            "reschedule-failed-exec",
            &reschedule_failed_exec,
            "automatically re-schedule any `exec` that fails",
        ),
        opt_bool(
            0,
            "reapply-cherry-picks",
            &reapply_cherry_picks,
            "apply all changes, even those already present upstream",
        ),
    ];

    show_usage_with_options_if_asked(&args, USAGE, &table);

    WARN_ON_AUTO_COMMENT_CHAR.set(true);
    r.settings_mut().command_requires_full_index = false;

    let defaults = read_config();
    flags.set(defaults.flags);
    autostash.set(i32::from(defaults.autostash));
    rebase_cousins.set(defaults.rebase_cousins);
    fork_point.set(defaults.fork_point);
    *gpg_sign.borrow_mut() = defaults.gpg_sign.then(Vec::new);

    if file_exists(&[&apply_dir()[..], b"/applying"].concat()) {
        die!("It looks like 'git am' is in progress. Cannot rebase.");
    }

    let mut state_dir = Vec::new();
    if is_directory(&apply_dir()) {
        backend.set(Some(Backend::Apply));
        state_dir = apply_dir();
    } else if is_directory(&merge_dir()) {
        state_dir = merge_dir();
        // The options have not been parsed yet, so that this also refuses
        // --abort, as upstream does.
        if is_directory(&[&state_dir[..], b"/rewritten"].concat()) {
            die!(
                "`rebase --preserve-merges` (-p) is no longer supported.\n\
                 Use `git rebase --abort` to terminate current rebase.\n\
                 Or downgrade to v2.33, or earlier, to complete the rebase."
            );
        }
        backend.set(Some(Backend::Merge));
        if file_exists(&[&state_dir[..], b"/interactive"].concat()) {
            flags.set(flags.get() | REBASE_INTERACTIVE_EXPLICIT);
        }
    }
    let in_progress = backend.get().is_some();

    let total_argc = args.len();
    parse_options(&mut args, prefix, &table, USAGE, 0);

    if !trailer_args.borrow().is_empty() {
        if validate_trailer_args(&trailer_args.borrow()) != 0 {
            exit(128);
        }
        flags.set(flags.get() | REBASE_FORCE);
    }

    if preserve_merges.get() != 0 {
        die!(
            "--preserve-merges was replaced by --rebase-merges\n\
             Note: Your `pull.rebase` configuration may also be set to 'preserve',\n\
             which is no longer supported; use 'merges' instead"
        );
    }

    let action = action.get();
    if (action != Action::None && total_argc != 2) || args.len() > 2 {
        usage_with_options(USAGE, &table);
    }

    let keep_base = keep_base.get() != 0;
    if keep_base {
        if onto_name.borrow().is_some() {
            die!("options '{}' and '{}' cannot be used together", "--keep-base", "--onto");
        }
        if root.get() != 0 {
            die!("options '{}' and '{}' cannot be used together", "--keep-base", "--root");
        }
        // --keep-base defaults to --no-fork-point to keep the
        // base the same.
        if fork_point.get() < 0 {
            fork_point.set(0);
        }
    }
    if root.get() != 0 && fork_point.get() > 0 {
        die!("options '{}' and '{}' cannot be used together", "--root", "--fork-point");
    }

    if action != Action::None && !in_progress {
        die!("no rebase in progress");
    }

    if action == Action::EditTodo && backend.get() != Some(Backend::Merge) {
        die!("The --edit-todo action can only be used during interactive rebase.");
    }

    if trace2::is_enabled() {
        trace2::cmd_mode(if backend.get() == Some(Backend::Merge) {
            "interactive"
        } else if !exec.borrow().is_empty() {
            "interactive-exec"
        } else {
            action.name()
        });
    }

    let mut options = RebaseOptions {
        backend: backend.get(),
        empty: empty.get(),
        state_dir,
        upstream: None,
        upstream_name: Vec::new(),
        upstream_arg: Vec::new(),
        head_name: None,
        orig_head: None,
        onto: None,
        onto_name: onto_name.take().map(|name| name.to_vec()),
        revisions: Vec::new(),
        switch_to: None,
        root: root.get() != 0,
        root_with_onto: false,
        squash_onto: None,
        restrict_revision: None,
        dont_finish_rebase: false,
        flags: flags.get(),
        git_am_opts: git_am_opts.take(),
        action,
        reflog_action: getenv("GIT_REFLOG_ACTION").unwrap_or_else(|| b"rebase".to_vec()),
        signoff: signoff.get() != 0,
        trailer_args: trailer_args.take(),
        allow_rerere_autoupdate: rerere_auto.get().cast_unsigned(),
        keep_empty: keep_empty.get(),
        autosquash: false,
        gpg_sign_opt: None,
        committer_date_is_author_date: cdate_is_adate.get() != 0,
        ignore_date: ignore_date.get() != 0,
        exec: exec.take(),
        allow_empty_message: allow_empty_message.get() != 0,
        rebase_merges: false,
        rebase_cousins: rebase_cousins.get(),
        strategy: strategy.take().map(|strategy| strategy.to_vec()),
        strategy_opts: strategy_opts.take(),
        format_patch_progress: false,
        reschedule_failed_exec: defaults.reschedule_failed_exec,
        reapply_cherry_picks: reapply_cherry_picks.get() != 0,
        update_refs: false,
    };

    if action != Action::None {
        // The options that upstream only resolves for a new rebase are not zero
        // yet then, which counts as given.
        options.rebase_merges = rebase_merges.get() != 0;
        if let Some(ret) = prepare_action(&mut options) {
            return ret;
        }
        return run_specific_rebase(&mut options);
    }

    // Make sure no rebase is in progress
    if in_progress {
        die_in_progress(&options.state_dir);
    }

    let mut allow_preemptive_ff =
        options.flags & REBASE_INTERACTIVE_EXPLICIT == 0 && options.exec.is_empty() && autosquash.get() != 1;
    if options.committer_date_is_author_date || options.ignore_date {
        options.flags |= REBASE_FORCE;
    }

    allow_preemptive_ff &= !check_am_opts(&options.git_am_opts);

    if options.exec.iter().any(|cmd| check_exec_cmd(cmd) != 0) {
        exit(1);
    }

    if options.flags & REBASE_NO_QUIET == 0 {
        options.git_am_opts.push(b"-q".to_vec());
    }

    if options.empty.is_some() {
        options.imply_merge("--empty");
    }

    if reapply_cherry_picks.get() < 0 {
        // We default to --no-reapply-cherry-picks unless
        // --keep-base is given; when --keep-base is given, we want
        // to default to --reapply-cherry-picks.
        options.reapply_cherry_picks = keep_base;
    } else if !keep_base {
        // The apply backend always searches for and drops cherry
        // picks.  This is often not wanted with --keep-base, so
        // --keep-base allows --reapply-cherry-picks to be
        // simulated by altering the upstream such that
        // cherry-picks cannot be detected and thus all commits are
        // reapplied.  Thus, --[no-]reapply-cherry-picks is
        // supported when --keep-base is specified, but not when
        // --keep-base is left out.
        options.imply_merge(if options.reapply_cherry_picks {
            "--reapply-cherry-picks"
        } else {
            "--no-reapply-cherry-picks"
        });
    }

    options.gpg_sign_opt = gpg_sign.take().map(|key| [b"-S", &key[..]].concat());

    if !options.exec.is_empty() {
        options.imply_merge("--exec");
    }

    if options.backend == Some(Backend::Apply) {
        for (given, option) in [
            (ignore_whitespace.get() != 0, "--ignore-whitespace"),
            (options.committer_date_is_author_date, "--committer-date-is-author-date"),
            (options.ignore_date, "--ignore-date"),
        ] {
            if given {
                options.git_am_opts.push(option.into());
            }
        }
    } else if ignore_whitespace.get() != 0 {
        options.strategy_opts.push(b"ignore-space-change".to_vec());
    }

    if options.strategy.is_none() && !options.strategy_opts.is_empty() {
        options.strategy = Some(b"ort".to_vec());
    }
    if options.strategy.is_some() {
        options.imply_merge("--strategy");
    }

    if options.root && options.onto_name.is_none() {
        options.imply_merge("--root without --onto");
    }

    if !options.trailer_args.is_empty() {
        options.imply_merge("--trailer");
    }

    options.format_patch_progress = isatty(2) && options.flags & REBASE_NO_QUIET != 0;

    // all am options except -q are compatible only with --apply
    if options.git_am_opts.iter().any(|opt| opt != b"-q") || options.backend == Some(Backend::Apply) {
        if options.is_merge() {
            die!("apply options and merge options cannot be used together");
        } else if rebase_merges.get() == -1 && defaults.rebase_merges == Some(true) {
            die!("apply options are incompatible with rebase.rebaseMerges.  Consider adding --no-rebase-merges");
        } else if update_refs.get() == -1 && defaults.update_refs == Some(true) {
            die!("apply options are incompatible with rebase.updateRefs.  Consider adding --no-update-refs");
        }
        options.backend = Some(Backend::Apply);
    }

    if update_refs.get() == 1 {
        options.imply_merge("--update-refs");
    }
    options.update_refs =
        if update_refs.get() >= 0 { update_refs.get() != 0 } else { defaults.update_refs.unwrap_or(false) };

    if rebase_merges.get() == 1 {
        options.imply_merge("--rebase-merges");
    }
    options.rebase_merges =
        if rebase_merges.get() >= 0 { rebase_merges.get() != 0 } else { defaults.rebase_merges.unwrap_or(false) };

    match autosquash.get() {
        1 => {
            options.imply_merge("--autosquash");
            options.autosquash = true;
        }
        -1 => options.autosquash = defaults.autosquash && options.flags & REBASE_INTERACTIVE_EXPLICIT != 0,
        _ => {}
    }

    let backend = options.backend.unwrap_or_else(|| match defaults.backend.as_deref().unwrap_or_default() {
        b"merge" => Backend::Merge,
        b"apply" => Backend::Apply,
        backend => die!("Unknown rebase backend: {}", b(backend)),
    });
    options.backend = Some(backend);
    options.state_dir = if backend == Backend::Merge { merge_dir() } else { apply_dir() };

    options.empty = options.empty.or(Some(if options.flags & REBASE_INTERACTIVE_EXPLICIT != 0 {
        Empty::Stop
    } else if !options.exec.is_empty() {
        Empty::Keep
    } else {
        Empty::Drop
    }));
    if reschedule_failed_exec.get() > 0 && !options.is_merge() {
        die!("--reschedule-failed-exec requires --exec or --interactive");
    }
    if reschedule_failed_exec.get() >= 0 {
        options.reschedule_failed_exec = reschedule_failed_exec.get() != 0;
    }

    if options.signoff {
        options.git_am_opts.push(b"--signoff".to_vec());
        options.flags |= REBASE_FORCE;
    }

    let mut args = args.into_iter();
    if !options.root {
        options.upstream_name = if let Some(name) = args.next() {
            if name == b"-" { b"@{-1}".to_vec() } else { name }
        } else {
            let Ok(name) = branch_get_upstream(branch_get(None)) else { error_on_missing_default_upstream() };
            if fork_point.get() < 0 {
                fork_point.set(1);
            }
            name
        };
        options.upstream = lookup_commit_reference_by_name(&options.upstream_name);
        if options.upstream.is_none() {
            die!("invalid upstream '{}'", b(&options.upstream_name));
        }
        options.upstream_arg.clone_from(&options.upstream_name);
    } else {
        if options.onto_name.is_none() {
            let Some(squash_onto) = commit_tree(b"", r.hash_algo().empty_tree(), None, None, None) else {
                die!("Could not create new root commit");
            };
            options.squash_onto = Some(squash_onto);
            options.onto_name = Some(squash_onto.to_string().into_bytes());
        } else {
            options.root_with_onto = true;
        }

        if args.len() > 1 {
            usage_with_options(USAGE, &table);
        }
        options.upstream_arg = b"--root".to_vec();
    }

    let branch_arg = args.next();
    let branch_name = find_branch(&mut options, branch_arg.as_deref());

    // Make sure the branch to rebase onto is valid.
    let onto_name = if keep_base {
        [&options.upstream_name[..], b"...", &branch_name].concat()
    } else {
        options.onto_name.take().unwrap_or_else(|| options.upstream_name.clone())
    };
    // Without a value there are several merge bases, or none.
    let branch_base = if onto_name.windows(3).any(|w| w == b"...") {
        let Some(base) = repo_get_oid_mb(r, &onto_name) else {
            if keep_base {
                die!("'{}': need exactly one merge base with branch", b(&options.upstream_name));
            }
            die!("'{}': need exactly one merge base", b(&onto_name));
        };
        options.onto = Some(lookup_commit_or_die(&base, &onto_name));
        Some(base)
    } else {
        let Some(onto) = lookup_commit_reference_by_name(&onto_name) else {
            die!("Does not point to a valid commit '{}'", b(&onto_name));
        };
        options.onto = Some(onto);
        match (&options.orig_head.map(|head| merge_bases(onto, head)).unwrap_or_default())[..] {
            [base] => Some(base.object.oid),
            _ => None,
        }
    };
    let branch_base = branch_base.as_ref();
    options.onto_name = Some(onto_name);

    if keep_base && options.reapply_cherry_picks {
        options.upstream = options.onto;
    }

    if fork_point.get() > 0 {
        options.restrict_revision = get_fork_point(&options.upstream_name, options.orig_head);
    }

    r.read_index();

    if autostash.get() != 0 {
        create_autostash(r, &options.state_path("autostash"));
    }

    if require_clean_work_tree(r, tr!("rebase"), Some(tr!("Please commit or stash them.")), true, true) {
        cleanup_autostash(&options);
        return 1;
    }

    // Now we are rebasing commits upstream..orig_head (or with --root,
    // everything leading up to orig_head) on top of onto.

    // Check if we are already based on onto with linear history,
    // in which case we could fast-forward without replacing the commits
    // with new commits recreated by replaying their changes.
    if allow_preemptive_ff && can_fast_forward(&options, branch_base) {
        let forced = options.flags & REBASE_FORCE != 0;
        // Lazily switch to the target branch if needed...
        if !forced
            && let Some(switch_to) = &options.switch_to
            && checkout_up_to_date(&options, switch_to) != 0
        {
            cleanup_autostash(&options);
            return 1;
        }

        if options.flags & REBASE_NO_QUIET != 0 {
            if branch_name == b"HEAD" && get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0).is_ok() {
                puts(if forced { tr!("HEAD is up to date, rebase forced.") } else { tr!("HEAD is up to date.") });
            } else {
                let name = b(&branch_name);
                if forced {
                    printf!(_("Current branch {} is up to date, rebase forced.\n"), name);
                } else {
                    printf!(_("Current branch {} is up to date.\n"), name);
                }
            }
        }
        if !forced {
            return i32::from(finish_rebase(&options) != 0);
        }
    }

    // If a hook exists, give it a chance to interrupt
    let hook_args: Vec<&[u8]> = std::iter::once(&options.upstream_arg[..]).chain(branch_arg.as_deref()).collect();
    if no_verify.get() == 0 && run_hooks_l(Some(r), "pre-rebase", &hook_args) != 0 {
        error!("The pre-rebase hook refused to rebase.");
        cleanup_autostash(&options);
        return 1;
    }

    if options.flags & REBASE_DIFFSTAT != 0 {
        show_diffstat(&options, branch_base);
    }

    if options.is_merge() {
        return run_specific_rebase(&mut options);
    }

    // Detach HEAD and reset the tree
    if options.flags & REBASE_NO_QUIET != 0 {
        printf!(_("First, rewinding head to replay your work on top of it...\n"));
    }

    let onto_name = options.onto_name.clone().unwrap_or_default();
    let onto = options.onto();
    let orig_head = &options.orig_head();
    let msg = [&options.reflog_action[..], b" (start): checkout ", &onto_name].concat();
    let ropts = ResetWorkingTreeOptions {
        oid: Some(&onto.object.oid),
        orig_head: Some(orig_head),
        flags: RESET_WORKING_TREE_DETACH
            | RESET_WORKING_TREE_UPDATE_HEAD
            | RESET_WORKING_TREE_UPDATE_ORIG_HEAD
            | RESET_WORKING_TREE_RUN_POST_CHECKOUT_HOOK,
        head_msg: Some(&msg),
        default_reflog_action: Some(&options.reflog_action),
        ..ResetWorkingTreeOptions::default()
    };
    if reset_working_tree(r, &ropts) != 0 {
        error!("Could not detach HEAD");
        cleanup_autostash(&options);
        return 1;
    }

    // If the onto is a proper descendant of the tip of the branch, then
    // we just fast-forwarded.
    if branch_base == Some(orig_head) {
        printf!(_("Fast-forwarded {} to {}.\n"), b(&branch_name), b(&onto_name));
        move_to_original_branch(&options);
        return i32::from(finish_rebase(&options) != 0);
    }

    let base = if options.root { None } else { options.restrict_revision.or(options.upstream) };
    options.revisions = format!("{}..{}", base.unwrap_or(onto).object.oid, orig_head).into_bytes();

    run_specific_rebase(&mut options)
}
