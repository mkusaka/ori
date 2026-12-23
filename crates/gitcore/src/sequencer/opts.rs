//! The options of a sequence, and the files that keep them while it is stopped.

use super::*;
use crate::alias::{quote_cmdline, split_cmdline};
use crate::config::{
    KeyValueInfo, ValuePattern, config_error_nonbool, git_config_bool, git_config_bool_or_int, git_config_from_file,
    git_config_int, git_config_string, repo_config, repo_config_set_in_file_gently,
    repo_config_set_multivar_in_file_gently,
};
use crate::diff::git_diff_basic_config;
use crate::object_name::repo_get_oid_committish;
use crate::rerere::{RERERE_AUTOUPDATE, RERERE_NOAUTOUPDATE};
use crate::trailer::trailer_config_init;
use crate::wrapper::write_file_buf;

/// `struct replay_ctx`: the private state of the sequencer.
#[derive(Default)]
pub(super) struct ReplayCtx {
    /// The commit message that will be used except at the end of a
    /// chain of fixup and squash commands.
    pub message: Vec<u8>,
    /// The list of completed fixup and squash commands in the
    /// current chain.
    pub current_fixups: Vec<u8>,
    /// The number of completed fixup and squash commands in the
    /// current chain.
    pub current_fixup_count: usize,
    /// Whether message contains a commit message.
    pub have_message: bool,
    /// `GIT_CONFIG_PARAMETERS` for the commands we spawn, with auto
    /// maintenance turned off. Built on first use.
    pub config_parameters: Option<Vec<u8>>,
}

/// `struct replay_opts`
pub struct ReplayOpts {
    pub action: ReplayAction,

    /// `None` if unspecified
    pub edit: Option<bool>,

    pub record_origin: bool,
    pub no_commit: bool,
    pub signoff: bool,
    pub allow_ff: bool,
    /// `RERERE_AUTOUPDATE`, `RERERE_NOAUTOUPDATE` or 0
    pub allow_rerere_auto: u32,
    pub allow_empty: bool,
    pub allow_empty_message: bool,
    pub drop_redundant_commits: bool,
    pub keep_redundant_commits: bool,
    pub verbose: bool,
    pub quiet: bool,
    pub reschedule_failed_exec: bool,
    pub committer_date_is_author_date: bool,
    pub ignore_date: bool,
    pub commit_use_reference: bool,

    pub trailer_args: Vec<Vec<u8>>,

    pub mainline: i32,

    pub gpg_sign: Option<Vec<u8>>,
    pub default_msg_cleanup: CommitMsgCleanupMode,
    pub explicit_cleanup: bool,

    // Merge strategy
    /// from config options
    pub default_strategy: Option<Vec<u8>>,
    pub strategy: Option<Vec<u8>>,
    pub xopts: Vec<Vec<u8>>,

    pub reflog_action: Option<Vec<u8>>,

    /// placeholder commit for -i --root
    pub squash_onto: Option<ObjectId>,

    /// Not used by rebases.
    pub revs: Option<RevInfo>,

    pub(super) ctx: ReplayCtx,
}

impl ReplayAction {
    /// `action_name()`
    pub fn name(self) -> &'static str {
        match self {
            ReplayAction::Revert => "revert",
            ReplayAction::Pick => "cherry-pick",
            ReplayAction::InteractiveRebase => "rebase",
        }
    }
}

impl ReplayOpts {
    pub fn new(action: ReplayAction) -> ReplayOpts {
        ReplayOpts {
            action,
            edit: None,
            record_origin: false,
            no_commit: false,
            signoff: false,
            allow_ff: false,
            allow_rerere_auto: 0,
            allow_empty: false,
            allow_empty_message: false,
            drop_redundant_commits: false,
            keep_redundant_commits: false,
            verbose: false,
            quiet: false,
            reschedule_failed_exec: false,
            committer_date_is_author_date: false,
            ignore_date: false,
            commit_use_reference: false,
            trailer_args: Vec::new(),
            mainline: 0,
            gpg_sign: None,
            default_msg_cleanup: CommitMsgCleanupMode::default(),
            explicit_cleanup: false,
            default_strategy: None,
            strategy: None,
            xopts: Vec::new(),
            reflog_action: None,
            squash_onto: None,
            revs: None,
            ctx: ReplayCtx::default(),
        }
    }

    pub(super) fn is_rebase_i(&self) -> bool {
        self.action == ReplayAction::InteractiveRebase
    }

    pub(super) fn todo_path(&self) -> Vec<u8> {
        if self.is_rebase_i() { rebase_path_todo() } else { git_path_todo_file() }
    }

    /// `gpg_sign_opt_quoted()`
    pub(super) fn gpg_sign_opt_quoted(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(key) = &self.gpg_sign {
            sq_quote_buf(&mut buf, &[b"-S", &key[..]].concat());
        }
        buf
    }

    pub(super) fn should_edit(&self) -> bool {
        // Note that we only handle the case of non-conflicted
        // commits; continue_single_pick() handles the conflicted
        // commits itself instead of calling this function.
        self.edit.unwrap_or_else(|| self.action == ReplayAction::Revert && isatty(0))
    }

    pub(super) fn sequencer_reflog_action(&mut self) -> Vec<u8> {
        self.reflog_action
            .get_or_insert_with(|| getenv("GIT_REFLOG_ACTION").unwrap_or_else(|| self.action.name().into()))
            .clone()
    }

    pub(super) fn reflog_message(&mut self, sub_action: Option<&str>, message: Option<&[u8]>) -> Vec<u8> {
        let mut buf = self.sequencer_reflog_action();
        if let Some(sub_action) = sub_action {
            buf.extend_from_slice(format!(" ({sub_action})").as_bytes());
        }
        if let Some(message) = message {
            buf.extend_from_slice(b": ");
            buf.extend_from_slice(message);
        }
        buf
    }

    fn sequencer_config(&mut self, k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        if k == b"commit.cleanup" {
            let Some(v) = v else { return config_error_nonbool(k) };
            self.default_msg_cleanup = match v {
                b"verbatim" => CommitMsgCleanupMode::None,
                b"whitespace" => CommitMsgCleanupMode::Space,
                b"strip" => CommitMsgCleanupMode::All,
                b"scissors" => CommitMsgCleanupMode::Scissors,
                _ => {
                    warning!("invalid commit message cleanup mode '{}'", b(v));
                    return 0;
                }
            };
            self.explicit_cleanup = true;
            return 0;
        }

        if k == b"commit.gpgsign" {
            self.gpg_sign = git_config_bool(k, v).then(Vec::new);
            return 0;
        }

        if self.default_strategy.is_none() && k == b"pull.twohead" {
            let ret = git_config_string(&mut self.default_strategy, k, v);
            // pull.twohead is allowed to be multi-valued; we only
            // care about the first value.
            if let Some(strategy) = &mut self.default_strategy
                && let Some(end) = strategy.iter().position(|&c| c == b' ')
            {
                strategy.truncate(end);
            }
            return ret;
        }

        if self.action == ReplayAction::Revert && k == b"revert.reference" {
            self.commit_use_reference = git_config_bool(k, v);
        }

        git_diff_basic_config(k, v, kvi)
    }

    /// `sequencer_init_config()`: call this to setup defaults before parsing
    /// command line options.
    pub fn init_config(&mut self) {
        self.default_msg_cleanup = CommitMsgCleanupMode::None;
        repo_config(Some(the_repository()), &mut |k, v, kvi| self.sequencer_config(k, v, kvi));
    }

    fn populate_cb(&mut self, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        let Some(v) = value else {
            return error!("invalid value for '{}': '{}'", b(key), "(null)");
        };
        let as_int = || git_config_bool_or_int(key, value, kvi).as_int();
        let flag = || as_int() != 0;
        match key {
            b"options.no-commit" => self.no_commit = flag(),
            b"options.edit" => {
                let edit = as_int();
                self.edit = (edit >= 0).then_some(edit != 0);
            }
            b"options.allow-empty" => self.allow_empty = flag(),
            b"options.allow-empty-message" => self.allow_empty_message = flag(),
            b"options.drop-redundant-commits" => self.drop_redundant_commits = flag(),
            b"options.keep-redundant-commits" => self.keep_redundant_commits = flag(),
            b"options.signoff" => self.signoff = flag(),
            b"options.record-origin" => self.record_origin = flag(),
            b"options.allow-ff" => self.allow_ff = flag(),
            b"options.mainline" => self.mainline = git_config_int(key, value, kvi),
            b"options.strategy" => self.strategy = Some(v.to_vec()),
            b"options.gpg-sign" => self.gpg_sign = Some(v.to_vec()),
            b"options.strategy-option" => self.xopts.push(v.to_vec()),
            b"options.allow-rerere-auto" => {
                self.allow_rerere_auto = if flag() { RERERE_AUTOUPDATE } else { RERERE_NOAUTOUPDATE };
            }
            b"options.default-msg-cleanup" => {
                self.explicit_cleanup = true;
                self.default_msg_cleanup = get_cleanup_mode(value, true);
            }
            _ => return error!("invalid key: {}", b(key)),
        }
        0
    }

    fn read_strategy_opts(&mut self) {
        let mut strategy = Vec::new();
        if !read_oneliner(&mut strategy, &rebase_path_strategy(), 0) {
            return;
        }
        self.strategy = Some(strategy);
        let mut raw = Vec::new();
        if !read_oneliner(&mut raw, &rebase_path_strategy_opts(), 0) {
            return;
        }
        let raw = until_nul(&raw);
        let raw = raw.strip_prefix(b" ").unwrap_or(raw);
        match split_cmdline(raw) {
            Ok(args) => {
                self.xopts.extend(args.iter().map(|arg| arg.strip_prefix(b"--").unwrap_or(arg).to_vec()));
            }
            Err(err) => BUG!("could not split '{}': {}", b(raw), err),
        }
    }

    fn read_trailers(&mut self) -> i32 {
        let mut buf = Vec::new();
        let len = read_file(&mut buf, &rebase_path_trailer());
        if len > 0 {
            trailer_config_init();
            let mut lines: Vec<_> = until_nul(&buf).split(|&c| c == b'\n').collect();
            lines.pop(); // what is not terminated
            for line in lines {
                if line.is_empty() {
                    return error!("trailers file contains empty line");
                }
                self.trailer_args.push(line.to_vec());
            }
        } else if len == 0 {
            return error!("trailers file is empty");
        } else if errno() != libc::ENOENT {
            return error!("cannot read trailers files");
        }
        0
    }

    fn read_populate_rebase_opts(&mut self) -> i32 {
        let read = |path: Vec<u8>| {
            let mut buf = Vec::new();
            read_oneliner(&mut buf, &path, READ_ONELINER_SKIP_IF_EMPTY).then_some(buf)
        };
        if let Some(key) = read(rebase_path_gpg_sign_opt()).as_deref().and_then(|buf| buf.strip_prefix(b"-S")) {
            self.gpg_sign = Some(key.to_vec());
        }
        match read(rebase_path_allow_rerere_autoupdate()).as_deref() {
            Some(b"--rerere-autoupdate") => self.allow_rerere_auto = RERERE_AUTOUPDATE,
            Some(b"--no-rerere-autoupdate") => self.allow_rerere_auto = RERERE_NOAUTOUPDATE,
            _ => {}
        }

        self.verbose |= file_exists(&rebase_path_verbose());
        self.quiet |= file_exists(&rebase_path_quiet());
        if file_exists(&rebase_path_signoff()) {
            self.allow_ff = false;
            self.signoff = true;
        }
        if file_exists(&rebase_path_cdate_is_adate()) {
            self.allow_ff = false;
            self.committer_date_is_author_date = true;
        }
        if file_exists(&rebase_path_ignore_date()) {
            self.allow_ff = false;
            self.ignore_date = true;
        }

        if file_exists(&rebase_path_reschedule_failed_exec()) {
            self.reschedule_failed_exec = true;
        } else if file_exists(&rebase_path_no_reschedule_failed_exec()) {
            self.reschedule_failed_exec = false;
        }

        self.drop_redundant_commits |= file_exists(&rebase_path_drop_redundant_commits());
        self.keep_redundant_commits |= file_exists(&rebase_path_keep_redundant_commits());

        self.read_strategy_opts();
        if self.read_trailers() != 0 {
            return -1;
        }

        let ctx = &mut self.ctx;
        if read_oneliner(&mut ctx.current_fixups, &rebase_path_current_fixups(), READ_ONELINER_SKIP_IF_EMPTY) {
            // Older versions of git accidentally
            // inserted blank lines when a fixup
            // was skipped.
            ctx.current_fixup_count = 1 + ctx
                .current_fixups
                .windows(2)
                .filter(|pair| pair[0] == b'\n' && !matches!(pair[1], 0 | b'\n'))
                .count();
        }

        let mut buf = Vec::new();
        if read_oneliner(&mut buf, &rebase_path_squash_onto(), 0) {
            self.squash_onto = repo_get_oid_committish(the_repository(), &buf);
            if self.squash_onto.is_none() {
                return error!("unusable squash-onto");
            }
        }
        0
    }

    /// `read_populate_opts()`
    pub(super) fn read_populate(&mut self) -> i32 {
        if self.is_rebase_i() {
            return self.read_populate_rebase_opts();
        }
        let path = git_path_opts_file();
        if !file_exists(&path) {
            return 0;
        }
        // The function git_parse_source(), called from git_config_from_file(),
        // may die() in case of a syntactically incorrect file. We do not care
        // about this case, though, because we wrote that file ourselves, so we
        // are pretty certain that it is syntactically correct.
        if git_config_from_file(&mut |k, v, kvi| self.populate_cb(k, v, kvi), &path) < 0 {
            return error!("malformed options sheet: '{}'", b(&path));
        }
        0
    }

    /// `write_basic_state()`
    pub fn write_basic_state(
        &self,
        head_name: Option<&[u8]>,
        onto: Option<CommitRef>,
        orig_head: Option<&ObjectId>,
    ) -> i32 {
        if let Some(head_name) = head_name {
            write_file(&rebase_path_head_name(), head_name);
        }
        if let Some(onto) = onto {
            write_file(&rebase_path_onto(), onto.object.oid.to_string());
        }
        if let Some(orig_head) = orig_head {
            write_file(&rebase_path_orig_head(), orig_head.to_string());
        }

        let mark = |set: bool, path: Vec<u8>, contents: &str| {
            if set {
                write_file(&path, contents);
            }
        };
        mark(self.quiet, rebase_path_quiet(), "");
        mark(self.verbose, rebase_path_verbose(), "");
        if let Some(strategy) = &self.strategy {
            write_file_buf(&rebase_path_strategy(), &[&strategy[..], b"\n"].concat());
        }
        if !self.xopts.is_empty() {
            // Quote strategy options so that they can be read correctly
            // by split_cmdline().
            let mut buf = Vec::new();
            quote_cmdline(&mut buf, &self.xopts);
            write_file(&rebase_path_strategy_opts(), buf);
        }

        let autoupdate = |flag| self.allow_rerere_auto == flag;
        if autoupdate(RERERE_AUTOUPDATE) {
            write_file(&rebase_path_allow_rerere_autoupdate(), "--rerere-autoupdate");
        } else if autoupdate(RERERE_NOAUTOUPDATE) {
            write_file(&rebase_path_allow_rerere_autoupdate(), "--no-rerere-autoupdate");
        }

        if let Some(key) = &self.gpg_sign {
            write_file(&rebase_path_gpg_sign_opt(), [b"-S", &key[..]].concat());
        }
        mark(self.signoff, rebase_path_signoff(), "--signoff");
        mark(self.drop_redundant_commits, rebase_path_drop_redundant_commits(), "");
        mark(self.keep_redundant_commits, rebase_path_keep_redundant_commits(), "");
        mark(self.committer_date_is_author_date, rebase_path_cdate_is_adate(), "");
        mark(self.ignore_date, rebase_path_ignore_date(), "");
        mark(self.reschedule_failed_exec, rebase_path_reschedule_failed_exec(), "");
        mark(!self.reschedule_failed_exec, rebase_path_no_reschedule_failed_exec(), "");
        if !self.trailer_args.is_empty() {
            let lines: Vec<_> = self.trailer_args.iter().map(|arg| [&arg[..], b"\n"].concat()).collect();
            write_file(&rebase_path_trailer(), lines.concat());
        }
        0
    }

    /// `save_opts()`
    pub(super) fn save(&self) -> i32 {
        let r = the_repository();
        let path = git_path_opts_file();
        let mut res = 0;
        let mut set = |key: &str, value: &[u8]| {
            res |=
                repo_config_set_in_file_gently(r, Some(&path), format!("options.{key}").as_bytes(), None, Some(value));
        };
        let truth = |v: bool| if v { &b"true"[..] } else { b"false" };

        if self.no_commit {
            set("no-commit", b"true");
        }
        if let Some(edit) = self.edit {
            set("edit", truth(edit));
        }
        for (on, key) in [
            (self.allow_empty, "allow-empty"),
            (self.allow_empty_message, "allow-empty-message"),
            (self.drop_redundant_commits, "drop-redundant-commits"),
            (self.keep_redundant_commits, "keep-redundant-commits"),
            (self.signoff, "signoff"),
            (self.record_origin, "record-origin"),
            (self.allow_ff, "allow-ff"),
        ] {
            if on {
                set(key, b"true");
            }
        }
        if self.mainline != 0 {
            set("mainline", self.mainline.to_string().as_bytes());
        }
        if let Some(strategy) = &self.strategy {
            set("strategy", strategy);
        }
        if let Some(key) = &self.gpg_sign {
            set("gpg-sign", key);
        }
        for xopt in &self.xopts {
            res |= repo_config_set_multivar_in_file_gently(
                r,
                Some(&path),
                b"options.strategy-option",
                Some(xopt),
                ValuePattern::Regex(b"^$"),
                None,
                false,
            );
        }
        let mut set = |key: &str, value: &[u8]| {
            res |=
                repo_config_set_in_file_gently(r, Some(&path), format!("options.{key}").as_bytes(), None, Some(value));
        };
        if self.allow_rerere_auto != 0 {
            set("allow-rerere-auto", truth(self.allow_rerere_auto == RERERE_AUTOUPDATE));
        }
        if self.explicit_cleanup {
            set(
                "default-msg-cleanup",
                match self.default_msg_cleanup {
                    CommitMsgCleanupMode::Space => b"whitespace",
                    CommitMsgCleanupMode::None => b"verbatim",
                    CommitMsgCleanupMode::Scissors => b"scissors",
                    CommitMsgCleanupMode::All => b"strip",
                },
            );
        }
        res
    }
}

/// `write_file()`: completes the last line unless the contents are empty.
pub(crate) fn write_file(path: &[u8], contents: impl AsRef<[u8]>) {
    let mut contents = contents.as_ref().to_vec();
    if !contents.is_empty() {
        complete_line(&mut contents);
    }
    write_file_buf(path, &contents);
}

macro_rules! paths {
    ($($(#[$doc:meta])* $vis:vis $name:ident = $path:literal;)*) => {
        $($(#[$doc])* $vis fn $name() -> Vec<u8> {
            repo_git_path(the_repository(), $path)
        })*
    };
}

paths! {
    pub(super) git_path_opts_file = "sequencer/opts";
    pub(super) git_path_head_file = "sequencer/head";
    pub(super) git_path_abort_safety_file = "sequencer/abort-safety";

    /// The file containing rebase commands, comments, and empty lines.
    /// This file is created by "git rebase -i" then edited by the user. As
    /// the lines are processed, they are removed from the front of this
    /// file and written to the tail of 'done'.
    pub rebase_path_todo = "rebase-merge/git-rebase-todo";
    pub rebase_path_todo_backup = "rebase-merge/git-rebase-todo.backup";
    pub rebase_path_dropped = "rebase-merge/dropped";
    /// The rebase command lines that have already been processed. A line
    /// is moved here when it is first handled, before any associated user
    /// actions.
    pub(super) rebase_path_done = "rebase-merge/done";
    /// The file to keep track of how many commands were already processed (e.g.
    /// for the prompt).
    pub(super) rebase_path_msgnum = "rebase-merge/msgnum";
    /// The file to keep track of how many commands are to be processed in total
    /// (e.g. for the prompt).
    pub(super) rebase_path_msgtotal = "rebase-merge/end";
    /// The commit message that is planned to be used for any changes that
    /// need to be committed following a user interaction.
    pub(super) rebase_path_message = "rebase-merge/message";
    /// The file into which is accumulated the suggested commit message for
    /// squash/fixup commands. When the first of a series of squash/fixups
    /// is seen, the file is created and the commit message from the
    /// previous commit and from the first squash/fixup commit are written
    /// to it. The commit message for each subsequent squash/fixup commit
    /// is appended to the file as it is processed.
    pub(super) rebase_path_squash_msg = "rebase-merge/message-squash";
    /// If the current series of squash/fixups has not yet included a squash
    /// command, then this file exists and holds the commit message of the
    /// original "pick" commit.  (If the series ends without a "squash"
    /// command, then this can be used as the commit message of the combined
    /// commit without opening the editor.)
    pub(super) rebase_path_fixup_msg = "rebase-merge/message-fixup";
    /// This file contains the list fixup/squash commands that have been
    /// accumulated into message-fixup or message-squash so far.
    pub(super) rebase_path_current_fixups = "rebase-merge/current-fixups";
    /// A script to set the GIT_AUTHOR_NAME, GIT_AUTHOR_EMAIL, and
    /// GIT_AUTHOR_DATE that will be used for the commit that is currently
    /// being rebased.
    pub(super) rebase_path_author_script = "rebase-merge/author-script";
    /// When an "edit" rebase command is being processed, the SHA1 of the
    /// commit to be edited is recorded in this file.  When "git rebase
    /// --continue" is executed, if there are any staged changes then they
    /// will be amended to the HEAD commit, but only provided the HEAD
    /// commit is still the commit to be edited.  When any other rebase
    /// command is processed, this file is deleted.
    pub(super) rebase_path_amend = "rebase-merge/amend";
    /// When we stop at a given patch via the "edit" command, this file contains
    /// the commit object name of the corresponding patch.
    pub(super) rebase_path_stopped_sha = "rebase-merge/stopped-sha";
    /// When we stop for the user to resolve conflicts this file contains
    /// the patch of the commit that is being picked.
    pub(super) rebase_path_patch = "rebase-merge/patch";
    /// For the post-rewrite hook, we make a list of rewritten commits and
    /// their new sha1s.  The rewritten-pending list keeps the sha1s of
    /// commits that have been processed, but not committed yet,
    /// e.g. because they are waiting for a 'squash' command.
    pub(super) rebase_path_rewritten_list = "rebase-merge/rewritten-list";
    pub(super) rebase_path_rewritten_pending = "rebase-merge/rewritten-pending";
    /// The path of the file containing the OID of the "squash onto" commit, i.e.
    /// the dummy commit used for `reset [new root]`.
    pub(super) rebase_path_squash_onto = "rebase-merge/squash-onto";

    // The following files are written by git-rebase just after parsing the
    // command-line.
    rebase_path_gpg_sign_opt = "rebase-merge/gpg_sign_opt";
    rebase_path_cdate_is_adate = "rebase-merge/cdate_is_adate";
    rebase_path_ignore_date = "rebase-merge/ignore_date";
    pub(super) rebase_path_orig_head = "rebase-merge/orig-head";
    rebase_path_verbose = "rebase-merge/verbose";
    rebase_path_quiet = "rebase-merge/quiet";
    rebase_path_signoff = "rebase-merge/signoff";
    pub(super) rebase_path_head_name = "rebase-merge/head-name";
    pub(super) rebase_path_onto = "rebase-merge/onto";
    pub(super) rebase_path_autostash = "rebase-merge/autostash";
    rebase_path_strategy = "rebase-merge/strategy";
    rebase_path_strategy_opts = "rebase-merge/strategy_opts";
    rebase_path_allow_rerere_autoupdate = "rebase-merge/allow_rerere_autoupdate";
    rebase_path_reschedule_failed_exec = "rebase-merge/reschedule-failed-exec";
    rebase_path_no_reschedule_failed_exec = "rebase-merge/no-reschedule-failed-exec";
    rebase_path_drop_redundant_commits = "rebase-merge/drop_redundant_commits";
    rebase_path_keep_redundant_commits = "rebase-merge/keep_redundant_commits";
    rebase_path_trailer = "rebase-merge/trailer";
}
