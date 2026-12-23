//! `git merge`. Ported from builtin/merge.c.
//!
//! Copyright (c) 2008 Miklos Vajna <vmiklos@frugalware.org>
//!
//! Based on git-merge.sh by Junio C Hamano.

use crate::abspath::prefix_filename;
use crate::advice::{Advice, advice_enabled, die_ff_impossible, die_resolve_conflict};
use crate::alias::split_cmdline;
use crate::alloc::CommitRef;
use crate::branch::remove_merge_branch_state;
use crate::builtin::commit::cmd_commit;
use crate::builtin::reset::cmd_reset;
use crate::commit::{
    commit_tree, get_merge_parent, ignored_log_message_bytes, list_from, lookup_commit_or_die, merge_remote_util,
    run_commit_hook, verify_merge_signature,
};
use crate::commit_graph::git_test_write_commit_graph_or_die;
use crate::commit_reach::{get_octopus_merge_bases, reduce_heads, repo_get_merge_bases, repo_in_merge_bases};
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_bool, git_config_string, repo_config};
use crate::diff::{
    DIFF_DETECT_RENAME, DIFF_FORMAT_CALLBACK, DIFF_FORMAT_DIFFSTAT, DIFF_FORMAT_SUMMARY, DiffOptions, diff_flush,
    diff_setup_done, diffcore_std, git_diff_ui_config, init_diff_ui_defaults, init_diffstat_widths,
};
use crate::diff_lib::run_diff_files;
use crate::diff_merges::diff_merges_suppress;
use crate::editor::launch_editor;
use crate::environment::{DEFAULT_ABBREV, WARN_ON_AUTO_COMMENT_CHAR, comment_line_str};
use crate::fmt_merge_msg::{DEFAULT_MERGE_LOG_LEN, FmtMergeMsgConfig, FmtMergeMsgOpts, fmt_merge_msg};
use crate::gettext::{Translated, translated};
use crate::hash::ObjectId;
use crate::help::{Cmdnames, help_unknown_ref, load_command_list};
use crate::hex::get_oid_hex;
use crate::hook::run_hooks_l;
use crate::ident::{IDENT_STRICT, git_committer_info};
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::merge::{checkout_fast_forward, try_merge_command};
use crate::merge_ort::MergeOptions;
use crate::merge_ort_wrappers::merge_ort_recursive;
use crate::object::ObjectType;
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::pager::isatty;
use crate::parse::{git_parse_maybe_bool, git_parse_maybe_bool_text};
use crate::parse_options::*;
use crate::parse_options_cb::{opt_autostash, opt_cleanup, opt_strvec, opt_verbosity};
use crate::path::file_exists;
use crate::pretty::{CmitFmt, PrettyPrintContext, pretty_print_commit};
use crate::read_cache::{COMMIT_LOCK, REFRESH_QUIET, SKIP_IF_UNCHANGED};
use crate::refs::{ActionOnErr, REF_NO_DEREF, copy_branchname, get_main_ref_store, repo_dwim_ref};
use crate::remote::branch_get;
use crate::repository::{
    Repository, git_path_fetch_head, git_path_merge_head, git_path_merge_mode, git_path_merge_msg, git_path_squash_msg,
    the_repository,
};
use crate::rerere::{opt_rerere_autoupdate, repo_rerere};
use crate::revision::{RevInfo, UNINTERESTING, setup_revisions};
use crate::run_command::{ChildProcess, capture_command, run_auto_maintenance, run_command};
use crate::sequencer::{
    CommitMsgCleanupMode, StashLabels, append_conflicts_hint, append_signoff, apply_autostash_oid, apply_autostash_ref,
    cleanup_message, create_autostash_ref, get_cleanup_mode,
};
use crate::stdio::{exit, puts};
use crate::strbuf::{commented_addf, read_file, until_nul};
use crate::tree::parse_tree_indirect;
use crate::tree_diff::diff_tree_oid;
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{UnpackTreesOptions, threeway_merge, unpack_trees};
use crate::usage::b;
use crate::wrapper::{fstat, getenv, setenv, write_file_buf, xfopen_write};
use crate::wt_status::wt_status_append_cut_line;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const DEFAULT_TWOHEAD: u32 = 1 << 0;
const DEFAULT_OCTOPUS: u32 = 1 << 1;
const NO_FAST_FORWARD: u32 = 1 << 2;
const NO_TRIVIAL: u32 = 1 << 3;

const MERGE_USAGE: &[&str] = &["git merge [<options>] [<commit>...]", "git merge --abort", "git merge --continue"];

const MERGE_SHOW_DIFFSTAT: i32 = 1;
const MERGE_SHOW_COMPACTSUMMARY: i32 = 2;

// `enum ff_type`
const FF_NO: i32 = 0;
const FF_ALLOW: i32 = 1;
const FF_ONLY: i32 = 2;

const AUTOSTASH_REF: &[u8] = b"MERGE_AUTOSTASH";

struct Strategy {
    name: Vec<u8>,
    attr: u32,
}

const ALL_STRATEGY: [(&str, u32); 6] = [
    ("recursive", NO_TRIVIAL),
    ("octopus", DEFAULT_OCTOPUS),
    ("ort", DEFAULT_TWOHEAD | NO_TRIVIAL),
    ("resolve", 0),
    ("ours", NO_FAST_FORWARD | NO_TRIVIAL),
    ("subtree", NO_FAST_FORWARD | NO_TRIVIAL),
];

/// The static variables of builtin/merge.c.
struct Merge {
    r: &'static Repository,
    show_diffstat: Cell<i32>,
    shortlog_len: Cell<i32>,
    squash: Cell<bool>,
    option_commit: Cell<i32>,
    option_edit: Cell<i32>,
    allow_trivial: Cell<bool>,
    have_message: Cell<bool>,
    verify_signatures: Cell<bool>,
    check_trust_level: Cell<bool>,
    overwrite_ignore: Cell<bool>,
    merge_msg: RefCell<Vec<u8>>,
    all_strategy: Vec<Rc<Strategy>>,
    use_strategies: RefCell<Vec<Rc<Strategy>>>,
    main_cmds: RefCell<Option<(Cmdnames, Cmdnames)>>,
    xopts: RefCell<Vec<Vec<u8>>>,
    branch: Option<Vec<u8>>,
    branch_mergeoptions: RefCell<Option<Vec<u8>>>,
    verbosity: Cell<i32>,
    allow_rerere_auto: Cell<i32>,
    abort_current_merge: Cell<bool>,
    quit_current_merge: Cell<bool>,
    continue_current_merge: Cell<bool>,
    allow_unrelated_histories: Cell<bool>,
    show_progress: Cell<i32>,
    default_to_upstream: Cell<bool>,
    signoff: Cell<bool>,
    sign_commit: RefCell<OptString>,
    autostash: Cell<bool>,
    no_verify: Cell<bool>,
    into_name: RefCell<OptString>,
    pull_twohead: RefCell<Option<Vec<u8>>>,
    pull_octopus: RefCell<Option<Vec<u8>>>,
    fast_forward: Cell<i32>,
    cleanup_arg: RefCell<OptString>,
    cleanup_mode: Cell<CommitMsgCleanupMode>,
    fmt_config: RefCell<FmtMergeMsgConfig>,
}

impl Merge {
    fn new(r: &'static Repository, branch: Option<Vec<u8>>) -> Merge {
        let strategy = |&(name, attr): &(&str, u32)| Rc::new(Strategy { name: name.into(), attr });
        Merge {
            r,
            show_diffstat: Cell::new(MERGE_SHOW_DIFFSTAT),
            shortlog_len: Cell::new(-1),
            squash: Cell::default(),
            option_commit: Cell::new(-1),
            option_edit: Cell::new(-1),
            allow_trivial: Cell::new(true),
            have_message: Cell::default(),
            verify_signatures: Cell::default(),
            check_trust_level: Cell::new(true),
            overwrite_ignore: Cell::new(true),
            merge_msg: RefCell::default(),
            all_strategy: ALL_STRATEGY.iter().map(strategy).collect(),
            use_strategies: RefCell::default(),
            main_cmds: RefCell::default(),
            xopts: RefCell::default(),
            branch,
            branch_mergeoptions: RefCell::default(),
            verbosity: Cell::default(),
            allow_rerere_auto: Cell::default(),
            abort_current_merge: Cell::default(),
            quit_current_merge: Cell::default(),
            continue_current_merge: Cell::default(),
            allow_unrelated_histories: Cell::default(),
            show_progress: Cell::new(-1),
            default_to_upstream: Cell::new(true),
            signoff: Cell::default(),
            sign_commit: RefCell::default(),
            autostash: Cell::default(),
            no_verify: Cell::default(),
            into_name: RefCell::default(),
            pull_twohead: RefCell::default(),
            pull_octopus: RefCell::default(),
            fast_forward: Cell::new(FF_ALLOW),
            cleanup_arg: RefCell::default(),
            cleanup_mode: Cell::new(CommitMsgCleanupMode::Space),
            fmt_config: RefCell::default(),
        }
    }

    /// `option_read_message()`
    fn read_message(&self, ctx: &mut ParseOptCtx<'_>, opt: &Opt<'_>) -> ParseOptResult {
        let arg = if let Some(arg) = ctx.opt.take() {
            arg
        } else if ctx.argc() > 1 {
            ctx.advance(1);
            ctx.args()[0].clone()
        } else {
            error!("option `{}' requires a value", b(opt.long()));
            return ParseOptResult::Error;
        };

        let mut buf = self.merge_msg.borrow_mut();
        if !buf.is_empty() {
            buf.push(b'\n');
        }
        let arg = prefix_filename(ctx.prefix.as_deref(), &arg);
        if read_file(&mut buf, &arg) < 0 {
            error!("could not read file '{}'", b(&arg));
            return ParseOptResult::Error;
        }
        self.have_message.set(true);
        ParseOptResult::Done
    }

    fn get_strategy(&self, name: &[u8]) -> Rc<Strategy> {
        if let Some(strategy) = self.all_strategy.iter().find(|strategy| strategy.name == name) {
            return strategy.clone();
        }

        let mut cmds = self.main_cmds.borrow_mut();
        let (main_cmds, other_cmds) = cmds.get_or_insert_with(|| {
            let (mut main_cmds, other_cmds) = load_command_list(b"git-merge-");
            main_cmds.names.retain(|cmd| self.all_strategy.iter().any(|strategy| strategy.name == cmd.name));
            (main_cmds, other_cmds)
        });
        if !main_cmds.contains(name) && !other_cmds.contains(name) {
            eprintf!(_("Could not find merge strategy '{}'.\n"), b(name));
            eprintf!(_("Available strategies are:"));
            for cmd in &main_cmds.names {
                eprintf!(" {}", b(&cmd.name));
            }
            eprintf!(".\n");
            if !other_cmds.names.is_empty() {
                eprintf!(_("Available custom strategies are:"));
                for cmd in &other_cmds.names {
                    eprintf!(" {}", b(&cmd.name));
                }
                eprintf!(".\n");
            }
            exit(1);
        }
        Rc::new(Strategy { name: name.to_vec(), attr: NO_TRIVIAL })
    }

    fn append_strategy(&self, strategy: Rc<Strategy>) {
        self.use_strategies.borrow_mut().push(strategy);
    }

    fn options(&self) -> Vec<Opt<'_>> {
        let mut options = vec![
            opt_set_int(b'n', "", &self.show_diffstat, "do not show a diffstat at the end of the merge", 0),
            opt_bool(0, "stat", &self.show_diffstat, "show a diffstat at the end of the merge"),
            opt_bool(0, "summary", &self.show_diffstat, "(synonym to --stat)"),
            opt_callback(0, "compact-summary", "", "show a compact-summary at the end of the merge", |_, _, unset| {
                self.show_diffstat.set(if unset { 0 } else { MERGE_SHOW_COMPACTSUMMARY });
                0
            })
            .flags(PARSE_OPT_NOARG),
            opt_integer(
                0,
                "log",
                &self.shortlog_len,
                "add (at most <n>) entries from shortlog to merge commit message",
            )
            .flags(PARSE_OPT_OPTARG)
            .defval(i64::from(DEFAULT_MERGE_LOG_LEN)),
            opt_bool(0, "squash", &self.squash, "create a single commit instead of doing a merge"),
            opt_bool(0, "commit", &self.option_commit, "perform a commit if the merge succeeds (default)"),
            opt_bool(b'e', "edit", &self.option_edit, "edit message before committing"),
            opt_cleanup(&self.cleanup_arg),
            opt_set_int(0, "ff", &self.fast_forward, "allow fast-forward (default)", FF_ALLOW),
            opt_set_int(0, "ff-only", &self.fast_forward, "abort if fast-forward is not possible", FF_ONLY)
                .flags(PARSE_OPT_NONEG),
            opt_rerere_autoupdate(&self.allow_rerere_auto),
            opt_bool(
                0,
                "verify-signatures",
                &self.verify_signatures,
                "verify that the named commit has a valid GPG signature",
            ),
            opt_callback(b's', "strategy", "strategy", "merge strategy to use", |_, name, unset| {
                if !unset {
                    self.append_strategy(self.get_strategy(name.unwrap_or_default()));
                }
                0
            }),
            opt_strvec(b'X', "strategy-option", &self.xopts, "option=value", "option for selected merge strategy"),
            opt_callback(
                b'm',
                "message",
                "message",
                "merge commit message (for a non-fast-forward merge)",
                |_, arg, unset| {
                    let mut buf = self.merge_msg.borrow_mut();
                    if unset {
                        buf.clear();
                    } else if let Some(arg) = arg {
                        if !buf.is_empty() {
                            buf.extend_from_slice(b"\n\n");
                        }
                        buf.extend_from_slice(arg);
                        self.have_message.set(true);
                    } else {
                        return error!("switch `m' requires a value");
                    }
                    0
                },
            ),
            opt_lowlevel_callback(b'F', "file", "path", "read message from file", |ctx, opt, _, _| {
                self.read_message(ctx, opt)
            })
            .flags(PARSE_OPT_NONEG),
            opt_string(0, "into-name", &self.into_name, "name", "use <name> instead of the real target"),
        ];
        options.extend(opt_verbosity(&self.verbosity));
        options.extend([
            opt_bool(0, "abort", &self.abort_current_merge, "abort the current in-progress merge"),
            opt_bool(0, "quit", &self.quit_current_merge, "--abort but leave index and working tree alone"),
            opt_bool(0, "continue", &self.continue_current_merge, "continue the current in-progress merge"),
            opt_bool(
                0,
                "allow-unrelated-histories",
                &self.allow_unrelated_histories,
                "allow merging unrelated histories",
            ),
            opt_set_int(0, "progress", &self.show_progress, "force progress reporting", 1),
            opt_string(b'S', "gpg-sign", &self.sign_commit, "key-id", "GPG sign commit")
                .flags(PARSE_OPT_OPTARG)
                .defval(""),
            opt_autostash(&self.autostash),
            opt_bool(0, "overwrite-ignore", &self.overwrite_ignore, "update ignored files (default)"),
            opt_bool(0, "signoff", &self.signoff, "add a Signed-off-by trailer"),
            opt_bool(0, "no-verify", &self.no_verify, "bypass pre-merge-commit and commit-msg hooks"),
        ]);
        options
    }

    /// `git_merge_config()`
    fn config(&self, k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        if let Some(branch) = &self.branch
            && k.strip_prefix(b"branch.").and_then(|k| k.strip_prefix(&branch[..])) == Some(b".mergeoptions")
        {
            let Some(v) = v else { return config_error_nonbool(k) };
            *self.branch_mergeoptions.borrow_mut() = Some(v.to_vec());
            return 0;
        }

        match k {
            b"merge.diffstat" | b"merge.stat" => {
                self.show_diffstat.set(match git_parse_maybe_bool_text(v) {
                    Some(false) => 0,
                    None if v == Some(b"compact") => MERGE_SHOW_COMPACTSUMMARY,
                    // A setting from a future?  It is not an error grave
                    // enough to fail the command; proceed using the default
                    // one.
                    _ => MERGE_SHOW_DIFFSTAT,
                });
            }
            b"merge.verifysignatures" => self.verify_signatures.set(git_config_bool(k, v)),
            b"pull.twohead" => {
                *self.pull_twohead.borrow_mut() = None;
                return git_config_string(&mut self.pull_twohead.borrow_mut(), k, v);
            }
            b"pull.octopus" => {
                *self.pull_octopus.borrow_mut() = None;
                return git_config_string(&mut self.pull_octopus.borrow_mut(), k, v);
            }
            b"commit.cleanup" => return git_config_string(&mut self.cleanup_arg.borrow_mut(), k, v),
            b"merge.ff" => {
                match git_parse_maybe_bool(v) {
                    Some(allow) => self.fast_forward.set(if allow { FF_ALLOW } else { FF_NO }),
                    None if v == Some(b"only") => self.fast_forward.set(FF_ONLY),
                    None => (), // do not barf on values from future versions of git
                }
                return 0;
            }
            b"merge.defaulttoupstream" => {
                self.default_to_upstream.set(git_config_bool(k, v));
                return 0;
            }
            b"commit.gpgsign" => {
                *self.sign_commit.borrow_mut() = git_config_bool(k, v).then(Vec::new);
                return 0;
            }
            b"gpg.mintrustlevel" => self.check_trust_level.set(false),
            b"merge.autostash" => {
                self.autostash.set(git_config_bool(k, v));
                return 0;
            }
            _ => (),
        }

        let status = self.fmt_config.borrow_mut().config(k, v, kvi);
        if status != 0 {
            return status;
        }
        git_diff_ui_config(k, v, kvi)
    }

    fn parse_branch_merge_options(&self) {
        let Some(bmo) = self.branch_mergeoptions.take() else { return };
        let mut args = split_cmdline(&bmo).unwrap_or_else(|err| {
            die!(
                "Bad branch.{}.mergeoptions string: {}",
                b(self.branch.as_deref().unwrap_or_default()),
                translated(err)
            )
        });
        args.insert(0, b"branch.*.mergeoptions".to_vec());
        parse_options(&mut args, None, &self.options(), MERGE_USAGE, 0);
    }

    fn save_state(&self) -> Option<ObjectId> {
        let r = self.r;
        let mut lock_file = LockFile::new();
        let fd = r.hold_locked_index(&mut lock_file, 0);
        r.index().refresh(REFRESH_QUIET, None, None, None);
        if fd >= 0 {
            r.update_index_if_able(&mut lock_file);
        }
        lock_file.rollback();

        let mut cp = ChildProcess { git_cmd: true, ..ChildProcess::default() };
        cp.args(["stash", "create"]);
        let mut buffer = Vec::new();
        match capture_command(&mut cp, &mut buffer, 1024) {
            0 => (),
            ..0 => die!("could not run stash."),
            _ => die!("stash failed"),
        }
        buffer.pop()?; // nothing at all means no changes
        match repo_get_oid(r, &buffer) {
            None => die!("not a valid object: {}", b(&buffer)),
            stash => stash,
        }
    }

    fn restore_state(&self, head: &ObjectId, stash: Option<&ObjectId>) {
        reset_hard(head);

        if let Some(stash) = stash {
            let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
            cmd.args(["stash", "apply", "--index", "--quiet"]);
            cmd.arg(stash.to_string());
            // It is OK to ignore error here, for example when there was
            // nothing to restore.
            run_command(&mut cmd);
        }

        self.r.index().discard();
        self.r.read_index();
    }

    /// This is called when no merge was necessary.
    fn finish_up_to_date(&self) {
        if self.verbosity.get() >= 0 {
            puts(if self.squash.get() {
                tr!("Already up to date. (nothing to squash)")
            } else {
                tr!("Already up to date.")
            });
        }
        remove_merge_branch_state(self.r);
    }

    fn squash_message(&self, commit: CommitRef, remoteheads: &[CommitRef]) {
        printf!(_("Squash commit -- not updating HEAD\n"));

        let mut rev = RevInfo::new(self.r, None);
        diff_merges_suppress(&mut rev);
        rev.commit_format = CmitFmt::Medium;

        commit.object.set_flags(UNINTERESTING);
        rev.add_pending_object(Some(commit.obj()), b"");
        for head in remoteheads {
            rev.add_pending_object(Some(head.obj()), b"");
        }

        setup_revisions(Vec::new(), &mut rev, None);
        if !rev.prepare_walk() {
            die!("revision walk setup failed");
        }

        let mut ctx = PrettyPrintContext {
            abbrev: rev.abbrev,
            date_mode: rev.date_mode.clone(),
            fmt: rev.commit_format,
            ..PrettyPrintContext::default()
        };

        let mut out = b"Squashed commit of the following:\n".to_vec();
        while let Some(commit) = rev.get_revision() {
            addf!(out, "\ncommit {}\n", commit.object.oid);
            pretty_print_commit(&mut ctx, commit, &mut out);
        }
        write_file_buf(git_path_squash_msg(self.r), &out);
    }

    fn finish(
        &self,
        head_commit: CommitRef,
        remoteheads: &[CommitRef],
        new_head: Option<&ObjectId>,
        msg: Option<&[u8]>,
    ) {
        let r = self.r;
        let head = &head_commit.object.oid;
        let verbosity = self.verbosity.get();

        let mut reflog_message = getenv("GIT_REFLOG_ACTION").unwrap_or_default();
        if let Some(msg) = msg {
            if verbosity >= 0 {
                printf!("{}\n", b(msg));
            }
            reflog_message.extend_from_slice(b": ");
            reflog_message.extend_from_slice(msg);
        }
        if self.squash.get() {
            self.squash_message(head_commit, remoteheads);
        } else if verbosity >= 0 && self.merge_msg.borrow().is_empty() {
            printf!(_("No merge message -- not updating HEAD\n"));
        } else if let Some(new_head) = new_head {
            let refs = get_main_ref_store(r);
            refs.update_ref(Some(&reflog_message), b"HEAD", new_head, Some(head), 0, ActionOnErr::Die);
            // We ignore errors in 'gc --auto', since the
            // user should see them.
            run_auto_maintenance(r, verbosity < 0);
        }
        if let Some(new_head) = new_head
            && self.show_diffstat.get() != 0
        {
            let mut opts = DiffOptions::new(r);
            init_diffstat_widths(&mut opts);

            match self.show_diffstat.get() {
                MERGE_SHOW_DIFFSTAT => opts.output_format |= DIFF_FORMAT_SUMMARY | DIFF_FORMAT_DIFFSTAT,
                MERGE_SHOW_COMPACTSUMMARY => {
                    opts.output_format |= DIFF_FORMAT_DIFFSTAT;
                    opts.flags.stat_with_summary = true;
                }
                _ => (),
            }
            opts.detect_rename = DIFF_DETECT_RENAME;
            diff_setup_done(&mut opts);
            diff_tree_oid(Some(head), Some(new_head), b"", &mut opts);
            diffcore_std(&mut opts);
            diff_flush(&mut opts);
        }

        // Run a post-merge hook
        run_hooks_l(Some(r), "post-merge", &[if self.squash.get() { "1" } else { "0" }]);

        if new_head.is_some() {
            self.apply_autostash();
        }
    }

    fn apply_autostash(&self) {
        apply_autostash_ref(self.r, AUTOSTASH_REF, StashLabels::default(), None);
    }

    fn create_autostash(&self) {
        if self.autostash.get() {
            create_autostash_ref(self.r, AUTOSTASH_REF, None, false);
        }
    }

    /// Get the name for the merge commit's message.
    fn merge_name(&self, remote: &[u8], msg: &mut Vec<u8>) {
        let r = self.r;
        let mut bname = Vec::new();
        copy_branchname(r, &mut bname, remote, 0);
        let remote = &bname[..];

        let Some(remote_head) = get_merge_parent(remote) else {
            die!("'{}' does not point to a commit", b(remote));
        };

        if let (_, Some((branch_head, found_ref))) = repo_dwim_ref(r, remote, false) {
            let kinds = [("refs/heads/", "branch"), ("refs/tags/", "tag"), ("refs/remotes/", "remote-tracking branch")];
            if let Some((_, kind)) = kinds.iter().find(|(prefix, _)| found_ref.starts_with(prefix.as_bytes())) {
                addf!(*msg, "{}\t\t{} '{}' of .\n", branch_head, kind, b(remote));
                return;
            }
        }

        // See if remote matches <name>^^^.. or <name>~<number>
        let mut len = remote.iter().rev().take_while(|&&c| c == b'^').count();
        let mut early = len != 0;
        if len == 0
            && let Some(tilde) = remote.iter().rposition(|&c| c == b'~')
        {
            let number = &remote[tilde + 1..];
            if number.iter().all(u8::is_ascii_digit) {
                len = 1 + number.len();
                // "name~" is "name~1"!
                early = number.is_empty() || number.iter().any(|&c| c != b'0');
            }
        }
        if len != 0 {
            let name = &remote[..remote.len() - len];
            if get_main_ref_store(r).ref_exists(&[b"refs/heads/", name].concat()) {
                let early = if early { " (early part)" } else { "" };
                addf!(*msg, "{}\t\tbranch '{}'{} of .\n", remote_head.object.oid, b(name), early);
                return;
            }
        }

        if let Some(obj) = merge_remote_util(remote_head).and_then(|desc| desc.obj)
            && obj.type_() == ObjectType::Tag
        {
            addf!(*msg, "{}\t\t{} '{}'\n", obj.oid, obj.type_().name(), b(remote));
            return;
        }

        addf!(*msg, "{}\t\tcommit '{}'\n", remote_head.object.oid, b(remote));
    }

    fn read_tree_trivial(&self, common: &ObjectId, head: &ObjectId, one: &ObjectId) -> bool {
        let r = self.r;
        let mut opts = UnpackTreesOptions::new(r.index());
        opts.head_idx = 2;
        opts.dst_index = Some(r.index());
        opts.update = true;
        opts.verbose_update = true;
        opts.trivial_merges_only = true;
        opts.merge = true;
        opts.preserve_ignored = false; // FIXME: !overwrite_ignore
        opts.func = Some(Box::new(threeway_merge));

        let trees = [common, head, one].map(|oid| parse_tree_indirect(r, oid));
        let [Some(_), Some(_), Some(_)] = trees else { return false };
        *r.index().cache_tree.borrow_mut() = None;
        let buffers = trees.map(|tree| {
            tree.and_then(|tree| {
                tree.parse(r);
                tree.buffer()
            })
            .unwrap_or_default()
        });
        let t = buffers.each_ref().map(|buffer| TreeDesc::new(r.hash_algo(), buffer));
        unpack_trees(&t, &opts) == 0
    }

    fn write_tree_trivial(&self) -> ObjectId {
        let r = self.r;
        r.index()
            .write_as_tree(r.index_file(), 0, None)
            .unwrap_or_else(|_| die!("git write-tree failed to write a tree"))
    }

    fn try_merge_strategy(
        &self,
        strategy: &[u8],
        common: &[CommitRef],
        remoteheads: &[CommitRef],
        head: CommitRef,
    ) -> i32 {
        let r = self.r;
        if r.refresh_and_write_index(REFRESH_QUIET, SKIP_IF_UNCHANGED, false, None, None, None) < 0 {
            die!("Unable to write index.");
        }

        let xopts = self.xopts.borrow();
        if !matches!(strategy, b"recursive" | b"subtree" | b"ort") {
            let list = |commits: &[CommitRef]| commits.iter().copied().map(Some).collect::<Vec<_>>();
            return try_merge_command(r, strategy, &xopts, &list(common), b"HEAD", &list(remoteheads));
        }

        let &[remotehead] = remoteheads else {
            error!("Not handling anything other than two heads merge.");
            return 2;
        };

        let mut o = MergeOptions::new_ui(r);
        if strategy == b"subtree" {
            o.subtree_shift = Some(Vec::new());
        }

        o.show_rename_progress = match self.show_progress.get() {
            -1 => isatty(2),
            show_progress => show_progress != 0,
        };

        for xopt in xopts.iter() {
            if !o.parse(xopt) {
                die!("unknown strategy option: -X{}", b(xopt));
            }
        }

        o.branch1 = b"HEAD".to_vec();
        o.branch2 = remote_name(remotehead);

        let reversed: Vec<_> = common.iter().rev().copied().collect();

        let mut lock = LockFile::new();
        r.hold_locked_index(&mut lock, LOCK_DIE_ON_ERROR);
        let clean = merge_ort_recursive(&mut o, head, remotehead, &reversed);
        if clean < 0 {
            lock.rollback();
            return 2;
        }
        if !r.index().write_locked(&mut lock, COMMIT_LOCK | SKIP_IF_UNCHANGED) {
            die!("unable to write {}", b(r.index_file()));
        }
        i32::from(clean == 0)
    }

    fn add_strategies(&self, string: Option<&[u8]>, attr: u32) {
        if let Some(string) = string {
            for name in string.split(|&c| c == b' ') {
                self.append_strategy(self.get_strategy(name));
            }
            return;
        }
        for strategy in self.all_strategy.iter().filter(|strategy| strategy.attr & attr != 0) {
            self.append_strategy(strategy.clone());
        }
    }

    fn abort_commit(&self, remoteheads: &[CommitRef], err_msg: Option<Translated>) -> ! {
        if let Some(err_msg) = err_msg {
            error!("{}", err_msg);
        }
        eprintf!(_("Not committing merge; use 'git commit' to complete the merge.\n"));
        self.write_merge_state(remoteheads);
        exit(1)
    }

    fn prepare_to_commit(&self, remoteheads: &[CommitRef]) {
        let r = self.r;
        let index_file = r.index_file();
        let edit = self.option_edit.get() > 0;
        let scissors = self.cleanup_mode.get() == CommitMsgCleanupMode::Scissors;
        let merge_msg_path = git_path_merge_msg(r);

        if !self.no_verify.get() {
            let invoked_hook = Cell::new(false);
            if run_commit_hook(edit, index_file, Some(&invoked_hook), "pre-merge-commit", &[]) != 0 {
                self.abort_commit(remoteheads, None);
            }
            // Re-read the index as pre-merge-commit hook could have updated it,
            // and write it out as a tree.  We must do this before we invoke
            // the editor and after we invoke run_status above.
            if invoked_hook.get() {
                r.index().discard();
            }
        }
        r.index().read_from(index_file, r.git_dir());
        let mut msg = self.merge_msg.borrow().clone();
        if self.squash.get() {
            BUG!("the control must not reach here under --squash");
        }
        if edit {
            let comment = comment_line_str();
            msg.push(b'\n');
            if scissors {
                wt_status_append_cut_line(&mut msg);
                commented_addf(&mut msg, &comment, format_args!("\n"));
            }
            commented_addf(
                &mut msg,
                &comment,
                format_args!(
                    "{}",
                    tr!("Please enter a commit message to explain why this merge is necessary,\n\
                         especially if it merges an updated upstream into a topic branch.\n\
                         \n")
                ),
            );
            if scissors {
                commented_addf(&mut msg, &comment, format_args!("{}", tr!("An empty message aborts the commit.\n")));
            } else {
                commented_addf(
                    &mut msg,
                    &comment,
                    format_args!(
                        "{}",
                        tr!(
                            "Lines starting with '{}' will be ignored, and an empty message aborts\n\
                             the commit.\n",
                            b(&comment)
                        )
                    ),
                );
            }
        }
        if self.signoff.get() {
            let ignored = ignored_log_message_bytes(&msg);
            append_signoff(&mut msg, ignored, 0);
        }
        self.write_merge_heads(remoteheads);
        write_file_buf(merge_msg_path, &msg);
        if run_commit_hook(edit, index_file, None, "prepare-commit-msg", &[merge_msg_path, b"merge"]) != 0 {
            self.abort_commit(remoteheads, None);
        }
        if edit && launch_editor(merge_msg_path, None, &[]) != 0 {
            self.abort_commit(remoteheads, None);
        }

        if !self.no_verify.get() && run_commit_hook(edit, index_file, None, "commit-msg", &[merge_msg_path]) != 0 {
            self.abort_commit(remoteheads, None);
        }

        msg.clear();
        if read_file(&mut msg, merge_msg_path) < 0 {
            die_errno!("Could not read from '{}'", b(merge_msg_path));
        }
        cleanup_message(&mut msg, self.cleanup_mode.get(), false);
        if msg.is_empty() {
            self.abort_commit(remoteheads, Some(tr!("Empty commit message.")));
        }
        *self.merge_msg.borrow_mut() = msg;
    }

    fn commit(&self, tree: &ObjectId, parents: &[CommitRef]) -> ObjectId {
        let sign_commit = self.sign_commit.borrow();
        commit_tree(&self.merge_msg.borrow(), tree, list_from(parents.iter().copied()), None, sign_commit.as_deref())
            .unwrap_or_else(|| die!("failed to write commit object"))
    }

    fn merge_trivial(&self, head: CommitRef, remoteheads: &[CommitRef]) -> i32 {
        let r = self.r;
        if r.refresh_and_write_index(REFRESH_QUIET, SKIP_IF_UNCHANGED, false, None, None, None) < 0 {
            return error!("Unable to write index.");
        }

        let result_tree = self.write_tree_trivial();
        printf!(_("Wonderful.\n"));
        self.prepare_to_commit(remoteheads);
        let result_commit = self.commit(&result_tree, &[head, remoteheads[0]]);
        self.finish(head, remoteheads, Some(&result_commit), Some(b"In-index merge"));

        remove_merge_branch_state(r);
        0
    }

    fn finish_automerge(
        &self,
        head: CommitRef,
        head_subsumed: bool,
        remoteheads: &[CommitRef],
        wt_strategy: &[u8],
    ) -> i32 {
        let result_tree = self.write_tree_trivial();
        let mut parents = remoteheads.to_vec();
        if !head_subsumed || self.fast_forward.get() == FF_NO {
            parents.insert(0, head);
        }
        self.prepare_to_commit(remoteheads);
        let result_commit = self.commit(&result_tree, &parents);
        let buf = xstrfmt!("Merge made by the '{}' strategy.", b(wt_strategy));
        self.finish(head, remoteheads, Some(&result_commit), Some(&buf));

        remove_merge_branch_state(self.r);
        0
    }

    fn suggest_conflicts(&self) -> i32 {
        let mut fp = xfopen_write(git_path_merge_msg(self.r), true);

        // We can't use cleanup_mode because if we're not using the editor,
        // get_cleanup_mode will return COMMIT_MSG_CLEANUP_SPACE instead, even
        // though the message is meant to be processed later by git-commit.
        // Thus, we will get the cleanup mode which is returned when we _are_
        // using an editor.
        let mut msgbuf = Vec::new();
        let cleanup_mode = get_cleanup_mode(self.cleanup_arg.borrow().as_deref(), true);
        append_conflicts_hint(&self.r.index(), &mut msgbuf, cleanup_mode);
        fp.write(&msgbuf);
        fp.close();
        repo_rerere(self.r, self.allow_rerere_auto.get().cast_unsigned());
        printf!(_("Automatic merge failed; fix conflicts and then commit the result.\n"));
        1
    }

    fn evaluate_result(&self) -> usize {
        // Check how many files differ.
        let cnt = Rc::new(Cell::new(0));
        let mut rev = RevInfo::new(self.r, Some(b""));
        setup_revisions(Vec::new(), &mut rev, None);
        rev.diffopt.output_format |= DIFF_FORMAT_CALLBACK;
        let count = cnt.clone();
        rev.diffopt.format_callback = Some(Rc::new(move |q, _| count.set(count.get() + q.len())));
        run_diff_files(&mut rev, 0);

        // Check how many unmerged entries are
        // there.
        cnt.get() + self.r.index().entries().iter().filter(|ce| ce.stage() != 0).count()
    }

    fn write_merge_heads(&self, remoteheads: &[CommitRef]) {
        let mut buf = Vec::new();
        for commit in remoteheads {
            let obj = merge_remote_util(*commit).and_then(|desc| desc.obj);
            addf!(buf, "{}\n", obj.map_or(commit.object.oid, |obj| obj.oid));
        }
        write_file_buf(git_path_merge_head(self.r), &buf);

        let mode: &[u8] = if self.fast_forward.get() == FF_NO { b"no-ff" } else { b"" };
        write_file_buf(git_path_merge_mode(self.r), mode);
    }

    fn write_merge_state(&self, remoteheads: &[CommitRef]) {
        self.write_merge_heads(remoteheads);
        let mut merge_msg = self.merge_msg.borrow_mut();
        merge_msg.push(b'\n');
        write_file_buf(git_path_merge_msg(self.r), &merge_msg);
    }

    fn default_edit_option(&self) -> bool {
        const NAME: &str = "GIT_MERGE_AUTOEDIT";
        if self.have_message.get() {
            // an explicit -m msg without --[no-]edit
            return false;
        }

        if let Some(e) = getenv(NAME) {
            return git_parse_maybe_bool(Some(&e))
                .unwrap_or_else(|| die!("Bad value '{}' in environment '{}'", b(&e), NAME));
        }

        // Use editor if stdin and stdout are the same and is a tty
        let (Some(st_stdin), Some(st_stdout)) = (fstat(0), fstat(1)) else { return false };
        isatty(0)
            && isatty(1)
            && st_stdin.st_dev == st_stdout.st_dev
            && st_stdin.st_ino == st_stdout.st_ino
            && st_stdin.st_mode == st_stdout.st_mode
    }

    fn prepare_merge_message(&self, merge_names: &[u8]) {
        let opts = FmtMergeMsgOpts {
            add_title: !self.have_message.get(),
            shortlog_len: self.shortlog_len.get(),
            credit_people: self.option_edit.get() > 0,
            into_name: self.into_name.borrow().clone(),
        };
        let mut merge_msg = self.merge_msg.borrow_mut();
        fmt_merge_msg(merge_names, &mut merge_msg, &opts, &self.fmt_config.borrow());
        merge_msg.pop();
    }

    /// Returns the heads to merge without those that others contain, and whether
    /// HEAD is such a one. The message is only prepared if `with_msg`.
    fn collect_parents(
        &self,
        head_commit: Option<CommitRef>,
        args: &[Vec<u8>],
        with_msg: bool,
    ) -> (Vec<CommitRef>, bool) {
        let autogen = with_msg && (!self.have_message.get() || self.shortlog_len.get() != 0);
        let mut merge_names = Vec::new();
        let mut remoteheads = Vec::from_iter(head_commit);
        let head_subsumed;
        if let [arg] = args
            && arg == b"FETCH_HEAD"
        {
            merge_names = handle_fetch_head(self.r, &mut remoteheads);
            (remoteheads, head_subsumed) = reduce_parents(head_commit, &remoteheads);
        } else {
            for arg in args {
                let commit = get_merge_parent(arg)
                    .unwrap_or_else(|| help_unknown_ref(arg, "merge", tr!("not something we can merge")));
                remoteheads.push(commit);
            }
            (remoteheads, head_subsumed) = reduce_parents(head_commit, &remoteheads);
            if autogen {
                for commit in &remoteheads {
                    self.merge_name(&remote_name(*commit), &mut merge_names);
                }
            }
        }

        if autogen {
            self.prepare_merge_message(&merge_names);
        }
        (remoteheads, head_subsumed)
    }

    fn merging_a_throwaway_tag(&self, commit: CommitRef) -> bool {
        // Are we merging a tag?
        let Some(tag) = merge_remote_util(commit).and_then(|desc| desc.obj).and_then(|obj| obj.as_tag()) else {
            return false;
        };

        // Now we know we are merging a tag object.  Are we downstream
        // and following the tags from upstream?  If so, we must have
        // the tag object pointed at by "refs/tags/$T" where $T is the
        // tagname recorded in the tag object.  We want to allow such
        // a "just to catch up" merge to fast-forward.
        //
        // Otherwise, we are playing an integrator's role, making a
        // merge with a throw-away tag from a contributor with
        // something like "git pull $contributor $signed_tag".
        // We want to forbid such a merge from fast-forwarding
        // by default; otherwise we would not keep the signature
        // anywhere.
        let tag_ref = [b"refs/tags/", tag.tag().unwrap_or_default()].concat();
        get_main_ref_store(self.r).read_ref(&tag_ref) != Some(tag.object.oid)
    }

    fn abort_merge(&self, prefix: Option<&'static [u8]>) -> i32 {
        let r = self.r;
        if !file_exists(git_path_merge_head(r)) {
            die!("There is no merge to abort (MERGE_HEAD missing).");
        }

        let refs = get_main_ref_store(r);
        let stash_oid = refs.read_ref(AUTOSTASH_REF);
        if let Some(stash_oid) = &stash_oid {
            refs.delete_ref(Some(b""), AUTOSTASH_REF, Some(stash_oid), REF_NO_DEREF);
        }

        // Invoke 'git reset --merge'
        let ret = cmd_reset(vec![b"reset".to_vec(), b"--merge".to_vec()], prefix, Some(r));

        if let Some(stash_oid) = &stash_oid {
            apply_autostash_oid(stash_oid.to_string().as_bytes());
        }
        ret
    }

    fn run(&self, args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, head_oid: Option<ObjectId>) -> i32 {
        let r = self.r;
        let refs = get_main_ref_store(r);
        let orig_argc = args.len();
        let mut args = args;

        init_diff_ui_defaults();
        repo_config(Some(r), &mut |k, v, kvi| self.config(k, v, kvi));

        let head_commit = head_oid.map(|oid| lookup_commit_or_die(&oid, b"HEAD"));

        self.parse_branch_merge_options();
        let options = self.options();
        parse_options(&mut args, prefix, &options, MERGE_USAGE, 0);
        if self.shortlog_len.get() < 0 {
            self.shortlog_len.set(self.fmt_config.borrow().merge_log.unwrap_or(0).max(0));
        }

        if self.verbosity.get() < 0 && self.show_progress.get() == -1 {
            self.show_progress.set(0);
        }

        let usage = |msg: Translated| -> ! { usage_msg_opt(msg, MERGE_USAGE, &options) };
        if self.abort_current_merge.get() {
            if orig_argc != 2 {
                usage(tr!("--abort expects no arguments"));
            }
            return self.abort_merge(prefix);
        }

        if self.quit_current_merge.get() {
            if orig_argc != 2 {
                usage(tr!("--quit expects no arguments"));
            }
            remove_merge_branch_state(r);
            return 0;
        }

        if self.continue_current_merge.get() {
            if orig_argc != 2 {
                usage(tr!("--continue expects no arguments"));
            }
            if !file_exists(git_path_merge_head(r)) {
                die!("There is no merge in progress (MERGE_HEAD missing).");
            }

            // Invoke 'git commit'
            return cmd_commit(vec![b"commit".to_vec()], prefix, Some(r));
        }

        if r.read_index_unmerged() != 0 {
            die_resolve_conflict("merge");
        }

        let advise = advice_enabled(Advice::ResolveConflict);
        if file_exists(git_path_merge_head(r)) {
            // There is no unmerged entry, don't advise 'git
            // add/rm <file>', just 'git commit'.
            if advise {
                die!(
                    "You have not concluded your merge (MERGE_HEAD exists).\n\
                     Please, commit your changes before you merge."
                );
            }
            die!("You have not concluded your merge (MERGE_HEAD exists).");
        }
        if refs.ref_exists(b"CHERRY_PICK_HEAD") {
            if advise {
                die!(
                    "You have not concluded your cherry-pick (CHERRY_PICK_HEAD exists).\n\
                     Please, commit your changes before you merge."
                );
            }
            die!("You have not concluded your cherry-pick (CHERRY_PICK_HEAD exists).");
        }
        r.index().resolve_undo_clear();

        if self.option_edit.get() < 0 {
            self.option_edit.set(i32::from(self.default_edit_option()));
        }

        let cleanup_arg = self.cleanup_arg.borrow().clone();
        self.cleanup_mode.set(get_cleanup_mode(cleanup_arg.as_deref(), self.option_edit.get() > 0));

        if self.verbosity.get() < 0 {
            self.show_diffstat.set(0);
        }

        if self.squash.get() {
            if self.fast_forward.get() == FF_NO {
                die!("options '{}' and '{}' cannot be used together", "--squash", "--no-ff.");
            }
            if self.option_commit.get() > 0 {
                die!("options '{}' and '{}' cannot be used together", "--squash", "--commit.");
            }
            // squash can now silently disable option_commit - this is not
            // a problem as it is only overriding the default, not a user
            // supplied option.
            self.option_commit.set(0);
        }

        if self.option_commit.get() < 0 {
            self.option_commit.set(1);
        }

        if args.is_empty() {
            if !self.default_to_upstream.get() {
                die!("No commit specified and merge.defaultToUpstream not set.");
            }
            args = setup_with_upstream();
        } else if args == [b"-"] {
            args[0] = b"@{-1}".to_vec();
        }

        if args.is_empty() {
            usage_with_options(MERGE_USAGE, &options);
        }

        let Some(head_commit) = head_commit else {
            // If the merged head is a valid one there is no reason
            // to forbid "git merge" into a branch yet to be born.
            // We do the same for "git pull".
            if self.squash.get() {
                die!("Squash commit into empty head not supported yet");
            }
            if self.fast_forward.get() == FF_NO {
                die!("Non-fast-forward commit does not make sense into an empty head");
            }
            let (remoteheads, _) = self.collect_parents(None, &args, false);
            let remotehead = match remoteheads[..] {
                [] => die!("{} - not something we can merge", b(&args[0])),
                [remotehead] => remotehead,
                _ => die!("Can merge only exactly one commit into empty head"),
            };

            if self.verify_signatures.get() {
                verify_merge_signature(remotehead, self.verbosity.get(), self.check_trust_level.get());
            }

            let remote_head_oid = &remotehead.object.oid;
            read_empty(r, remote_head_oid);
            refs.update_ref(Some(b"initial pull"), b"HEAD", remote_head_oid, None, 0, ActionOnErr::Die);
            return 0;
        };

        // All the rest are the commits being merged; prepare
        // the standard merge summary message to be appended
        // to the given message.
        let (remoteheads, head_subsumed) = self.collect_parents(Some(head_commit), &args, true);

        if self.verify_signatures.get() {
            for commit in &remoteheads {
                verify_merge_signature(*commit, self.verbosity.get(), self.check_trust_level.get());
            }
        }

        if getenv("GIT_REFLOG_ACTION").is_none() {
            let mut action = b"merge".to_vec();
            for commit in &remoteheads {
                addf!(action, " {}", b(&remote_name(*commit)));
            }
            setenv("GIT_REFLOG_ACTION", &action);
        }

        for commit in &remoteheads {
            setenv(&format!("GITHEAD_{}", commit.object.oid), &remote_name(*commit));
            if self.fast_forward.get() != FF_ONLY && self.merging_a_throwaway_tag(*commit) {
                self.fast_forward.set(FF_NO);
            }
        }

        if self.use_strategies.borrow().is_empty() {
            match remoteheads.len() {
                0 => (), // already up-to-date
                1 => self.add_strategies(self.pull_twohead.borrow().as_deref(), DEFAULT_TWOHEAD),
                _ => self.add_strategies(self.pull_octopus.borrow().as_deref(), DEFAULT_OCTOPUS),
            }
        }

        for strategy in self.use_strategies.borrow().iter() {
            if strategy.attr & NO_FAST_FORWARD != 0 {
                self.fast_forward.set(FF_NO);
            }
            if strategy.attr & NO_TRIVIAL != 0 {
                self.allow_trivial.set(false);
            }
        }

        let common = match remoteheads[..] {
            [] => Some(Vec::new()), // already up-to-date
            [remotehead] => repo_get_merge_bases(r, head_commit, remotehead),
            _ => get_octopus_merge_bases(&[&[head_commit], &remoteheads[..]].concat()),
        };
        let Some(common) = common else { return 2 };

        let head = &head_commit.object.oid;
        refs.update_ref(Some(b"updating ORIG_HEAD"), b"ORIG_HEAD", head, None, 0, ActionOnErr::Die);

        let fast_forward = self.fast_forward.get();
        match (&remoteheads[..], &common[..]) {
            ([_, ..], []) => {
                // No common ancestors found.
                if !self.allow_unrelated_histories.get() {
                    die!("refusing to merge unrelated histories");
                }
                // otherwise, we need a real merge.
            }
            ([], _) => {
                self.finish_up_to_date();
                return 0;
            }
            ([remotehead], [base]) if base.object.oid == remotehead.object.oid => {
                // If head can reach all the merge then we are up to date.
                // but first the most common case of merging one remote.
                self.finish_up_to_date();
                return 0;
            }
            ([remotehead], [base]) if fast_forward != FF_NO && base.object.oid == *head => {
                // Again the most common case of merging one remote.
                return self.fast_forward(head_commit, *remotehead);
            }
            ([_], [_, _, ..]) => {
                // We are not doing octopus and not fast-forward.  Need
                // a real merge.
            }
            ([remotehead], [base]) if self.option_commit.get() != 0 => {
                // We are not doing octopus, not fast-forward, and have
                // only one common.
                r.index().refresh(REFRESH_QUIET, None, None, None);
                if self.allow_trivial.get() && fast_forward != FF_ONLY {
                    // Must first ensure that index matches HEAD before
                    // attempting a trivial merge.
                    let mut sb = Vec::new();
                    if r.index_has_changes(head_commit.tree(r), Some(&mut sb)) {
                        error!(
                            "Your local changes to the following files would be overwritten by merge:\n  {}",
                            b(&sb)
                        );
                        return 2;
                    }

                    // See if it is really trivial.
                    git_committer_info(IDENT_STRICT);
                    printf!(_("Trying really trivial in-index merge...\n"));
                    if self.read_tree_trivial(&base.object.oid, head, &remotehead.object.oid) {
                        return self.merge_trivial(head_commit, &remoteheads);
                    }
                    printf!(_("Nope.\n"));
                }
            }
            _ => {
                // An octopus.  If we can reach all the remote we are up
                // to date.
                let up_to_date = remoteheads
                    .iter()
                    .all(|commit| repo_in_merge_bases(r, *commit, head_commit).unwrap_or_else(|| exit(128)));
                if up_to_date {
                    self.finish_up_to_date();
                    return 0;
                }
            }
        }

        if fast_forward == FF_ONLY {
            die_ff_impossible();
        }

        self.create_autostash();

        // We are going to make a new commit.
        git_committer_info(IDENT_STRICT);

        self.real_merge(head_commit, head_subsumed, &common, &remoteheads)
    }

    fn fast_forward(&self, head_commit: CommitRef, commit: CommitRef) -> i32 {
        let r = self.r;
        let (head, remote) = (&head_commit.object.oid, &commit.object.oid);
        if self.verbosity.get() >= 0 {
            printf!(
                _("Updating {}..{}\n"),
                repo_find_unique_abbrev(r, head, DEFAULT_ABBREV.get()),
                repo_find_unique_abbrev(r, remote, DEFAULT_ABBREV.get())
            );
        }

        self.create_autostash();
        if checkout_fast_forward(r, head, remote, self.overwrite_ignore.get()) != 0 {
            self.apply_autostash();
            return 1;
        }

        let msg: &[u8] = if self.have_message.get() {
            b"Fast-forward (no commit created; -m option ignored)"
        } else {
            b"Fast-forward"
        };
        self.finish(head_commit, &[commit], Some(remote), Some(msg));
        remove_merge_branch_state(r);
        0
    }

    fn real_merge(
        &self,
        head_commit: CommitRef,
        head_subsumed: bool,
        common: &[CommitRef],
        remoteheads: &[CommitRef],
    ) -> i32 {
        let head = &head_commit.object.oid;
        let use_strategies = self.use_strategies.borrow();

        // At this point, we need a real merge.  No matter what strategy
        // we use, it would operate on the index, possibly affecting the
        // working tree, and when resolved cleanly, have the desired
        // tree in the index -- this means that the index must be in
        // sync with the head commit.  The strategies are responsible
        // to ensure this.
        //
        // Stash away the local changes so that we can try more than one
        // and/or recover from merge strategies bailing while leaving the
        // index and working tree polluted.
        let stash = self.save_state();

        let mut merge_was_ok = false;
        let mut best_cnt = None;
        let mut best_strategy = None;
        let mut wt_strategy = None;
        for (i, strategy) in use_strategies.iter().enumerate() {
            if i != 0 {
                printf!(_("Rewinding the tree to pristine...\n"));
                self.restore_state(head, stash.as_ref());
            }
            if use_strategies.len() != 1 {
                printf!(_("Trying merge strategy {}...\n"), b(&strategy.name));
            }
            // Remember which strategy left the state in the working
            // tree.
            wt_strategy = Some(strategy);

            // The backend exits with 1 when conflicts are
            // left to be resolved, with 2 when it does not
            // handle the given merge at all.
            match self.try_merge_strategy(&strategy.name, common, remoteheads, head_commit) {
                0 => {
                    // This strategy worked; no point in trying
                    // another.
                    merge_was_ok = true;
                    best_strategy = wt_strategy;
                    break;
                }
                ..2 => {
                    let cnt = if use_strategies.len() > 1 { self.evaluate_result() } else { 0 };
                    if best_cnt.is_none_or(|best_cnt| best_cnt == 0 || cnt <= best_cnt) {
                        best_strategy = wt_strategy;
                        best_cnt = Some(cnt);
                    }
                }
                _ => (),
            }
        }

        // If we have a resulting tree, that means the strategy module
        // auto resolved the merge cleanly.
        if merge_was_ok
            && self.option_commit.get() != 0
            && let Some(strategy) = wt_strategy
        {
            return self.finish_automerge(head_commit, head_subsumed, remoteheads, &strategy.name);
        }

        // Pick the result from the best strategy and have the user fix
        // it up.
        let Some(best_strategy) = best_strategy else {
            self.restore_state(head, stash.as_ref());
            if use_strategies.len() > 1 {
                eprintf!(_("No merge strategy handled the merge.\n"));
            } else {
                eprintf!(_("Merge with strategy {} failed.\n"), b(&use_strategies[0].name));
            }
            self.apply_autostash();
            return 2;
        };
        // Otherwise, we already have its result in the working tree.
        if !wt_strategy.is_some_and(|wt_strategy| Rc::ptr_eq(best_strategy, wt_strategy)) {
            printf!(_("Rewinding the tree to pristine...\n"));
            self.restore_state(head, stash.as_ref());
            printf!(_("Using the {} strategy to prepare resolving by hand.\n"), b(&best_strategy.name));
            self.try_merge_strategy(&best_strategy.name, common, remoteheads, head_commit);
        }

        if self.squash.get() {
            self.finish(head_commit, remoteheads, None, None);
            git_test_write_commit_graph_or_die(self.r);
        } else {
            self.write_merge_state(remoteheads);
        }

        let mut ret = 0;
        if merge_was_ok {
            eprintf!(_("Automatic merge went well; stopped before committing as requested\n"));
        } else {
            ret = self.suggest_conflicts();
        }
        if self.autostash.get() {
            printf!(_("When finished, apply stashed changes with `git stash pop`\n"));
        }
        ret
    }
}

/// `merge_remote_util(commit)->name`
fn remote_name(commit: CommitRef) -> Vec<u8> {
    merge_remote_util(commit).map(|desc| desc.name.clone()).unwrap_or_default()
}

fn read_tree(args: &[&str], oid: &ObjectId) {
    let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    cmd.arg("read-tree");
    cmd.args(args);
    cmd.arg(oid.to_string());
    if run_command(&mut cmd) != 0 {
        die!("read-tree failed");
    }
}

fn read_empty(r: &'static Repository, oid: &ObjectId) {
    read_tree(&["-m", "-u", &r.hash_algo().empty_tree().to_string()], oid);
}

fn reset_hard(oid: &ObjectId) {
    read_tree(&["-v", "--reset", "-u"], oid);
}

/// Pretend as if the user told us to merge with the remote-tracking
/// branch we have for the upstream of the current branch
fn setup_with_upstream() -> Vec<Vec<u8>> {
    let Some(branch) = branch_get(None) else { die!("No current branch.") };
    let remote_name = branch.remote_name.borrow();
    let Some(remote_name) = remote_name.as_deref() else { die!("No remote for the current branch.") };
    let merge = branch.merge.borrow();
    if merge.is_empty() {
        die!("No default upstream defined for the current branch.");
    }

    let tracking_branch = |item: &crate::refspec::RefspecItem| {
        item.dst.clone().unwrap_or_else(|| {
            die!("No remote-tracking branch for {} from {}", b(item.src.as_deref().unwrap_or_default()), b(remote_name))
        })
    };
    merge.iter().map(tracking_branch).collect()
}

fn reduce_parents(head_commit: Option<CommitRef>, remoteheads: &[CommitRef]) -> (Vec<CommitRef>, bool) {
    // Find what parents to record by checking independent ones.
    let mut parents = reduce_heads(remoteheads);

    // Is the current HEAD reachable from another commit being
    // merged?  If so we do not want to record it as a parent of
    // the resulting merge, unless --no-ff is given.
    let count = parents.len();
    parents.retain(|commit| head_commit.is_none_or(|head| head.object.oid != commit.object.oid));
    let head_subsumed = parents.len() == count;
    (parents, head_subsumed)
}

/// Adds the commits of FETCH_HEAD that are to be merged, and returns the file.
fn handle_fetch_head(r: &'static Repository, remotes: &mut Vec<CommitRef>) -> Vec<u8> {
    let filename = git_path_fetch_head(r);
    let mut merge_names = Vec::new();
    if read_file(&mut merge_names, filename) < 0 {
        die_errno!("could not open '{}' for reading", b(filename));
    }

    let hexsz = r.hash_algo().hexsz();
    let mut rest = &merge_names[..];
    while !rest.is_empty() {
        // A NUL hides the end of its line and all that follows.
        let text = until_nul(rest);
        let newline = text.iter().position(|&c| c == b'\n');
        let (line, tail) = rest.split_at(newline.map_or(rest.len(), |at| at + 1));
        let name = &text[..newline.unwrap_or(text.len())];
        rest = tail;
        let mut commit = None;
        if line.len() >= hexsz + 2 && get_oid_hex(line, r.hash_algo()).is_some() {
            if &line[hexsz..hexsz + 2] != b"\t\t" {
                continue; // not-for-merge
            }
            commit = get_merge_parent(&line[..hexsz]);
        }
        let Some(commit) = commit else {
            die!("not something we can merge in {}: {}", b(filename), b(name));
        };
        remotes.push(commit);
    }
    merge_names
}

pub fn cmd_merge(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    show_usage_with_options_if_asked(&args, MERGE_USAGE, &Merge::new(r, None).options());

    WARN_ON_AUTO_COMMENT_CHAR.set(true);
    r.settings_mut().command_requires_full_index = false;

    // Check if we are _not_ on a detached HEAD, i.e. if there is a
    // current branch.
    let head = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0).ok();
    let head_oid = head.as_ref().map(|head| head.oid).filter(|oid| !oid.is_null());
    let branch = head.map(|head| head.name.strip_prefix(b"refs/heads/").unwrap_or(&head.name).to_vec());

    let ret = Merge::new(r, branch).run(args, prefix, head_oid);
    r.index().discard();
    ret
}
