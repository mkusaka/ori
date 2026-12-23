//! `git am`. Ported from builtin/am.c.
//
// Based on git-am.sh by Junio C Hamano.

use crate::abspath::{is_absolute_path, is_directory};
use crate::advice::{Advice, advice_enabled};
use crate::alloc::{CommitRef, TreeRef};
use crate::apply::{ApplyState, VERBOSITY_SILENT, apply_parse_options};
use crate::branch::remove_branch_state;
use crate::cache_tree::WriteTreeError;
use crate::color::GitColorbool;
use crate::commit::{commit_tree_extended, find_commit_header, list_from, lookup_commit, lookup_commit_or_die};
use crate::config::repo_config;
use crate::cstdlib::{c_str, strtol, strtoumax};
use crate::ctype::isspace;
use crate::date::{DateMode, DateModeType, show_date};
use crate::diff::{DIFF_FORMAT_NAME_STATUS, DIFF_FORMAT_PATCH, DiffFile, diff_filter_bit, diff_setup_done};
use crate::diff_lib::{DIFF_INDEX_CACHED, run_diff_index};
use crate::dir::remove_dir_recursively;
use crate::editor::launch_editor;
use crate::environment::{get_commit_output_encoding, git_default_config};
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::hook::{RunHooksOpt, run_hooks, run_hooks_opt};
use crate::ident::{IDENT_STRICT, WantIdent, fmt_ident, git_committer_info, reset_ident_date, split_ident_line};
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::mailinfo::{Mailinfo, QuotedCrAction, mailinfo_parse_quoted_cr_action};
use crate::merge_ort::{MergeDirectoryRenames, MergeOptions};
use crate::merge_ort_wrappers::merge_ort_generic;
use crate::notes_utils::NotesRewriteCfg;
use crate::object_name::{repo_get_oid, repo_get_oid_commit};
use crate::pager::{git_pager, isatty, prepare_pager_args, setup_pager};
use crate::parse_options::*;
use crate::parse_options_cb::opt_passthru_argv;
use crate::path::{dirname, file_exists, repo_git_path};
use crate::pretty::{repo_logmsg_reencode, show_ident_date};
use crate::quote::{sq_dequote_to_vec, sq_quote_argv, sq_quote_buf};
use crate::read_cache::{COMMIT_LOCK, REFRESH_QUIET};
use crate::refs::{ActionOnErr, REF_NO_DEREF, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::rerere::{
    MergeRr, RERERE_AUTOUPDATE, RERERE_NOAUTOUPDATE, opt_rerere_autoupdate, repo_rerere, rerere_clear,
};
use crate::revision::RevInfo;
use crate::run_command::{ChildProcess, capture_command, run_auto_maintenance, run_command};
use crate::sequencer::{AuthorScript, append_signoff, read_author_script};
use crate::stdio::{self, Stream, puts, stdin, stdout};
use crate::strbuf;
use crate::tree::{lookup_tree, parse_tree_indirect};
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{UnpackReset, UnpackTreesOptions, oneway_merge, twoway_merge, unpack_trees};
use crate::usage::{b, errno};
use crate::wrapper::{
    fopen_for_writing, fopen_read, getenv, is_empty_or_missing_file, lstat, mkdir, s_isdir, s_isreg, unlink,
    write_file_buf, write_in_full, xfopen_read, xfopen_write,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const USAGE: &[&str] =
    &["git am [<options>] [(<mbox> | <Maildir>)...]", "git am [<options>] (--continue | --skip | --abort)"];

/// The first line of `msg`, as `%.*s` with `linelen()` prints it.
fn first_line(msg: &[u8]) -> &[u8] {
    &msg[..msg.iter().position(|&c| c == b'\n' || c == 0).unwrap_or(msg.len())]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatchFormat {
    Mbox,
    Stgit,
    StgitSeries,
    Hg,
    Mboxrd,
}

const KEEP_FALSE: i32 = 0;
/// pass -k flag to git-mailinfo
const KEEP_TRUE: i32 = 1;
/// pass -b flag to git-mailinfo
const KEEP_NON_PATCH: i32 = 2;

const SIGNOFF_TRUE: i32 = 1;
/// --signoff was set on the command-line
const SIGNOFF_EXPLICIT: i32 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Resume {
    Apply,
    Resolved,
    Skip,
    Abort,
    Quit,
    ShowPatchRaw,
    ShowPatchDiff,
    AllowEmpty,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyAction {
    /// output errors and stop in the middle of an am session
    Stop,
    /// skip with a notice message, unless "--quiet" has been passed
    Drop,
    /// keep recording as empty commits
    Keep,
}

struct AmState {
    r: &'static Repository,
    /// state directory path
    dir: Vec<u8>,

    /// current and last patch numbers, 1-indexed
    cur: i32,
    last: i32,

    /// commit metadata and message
    author: Option<AuthorScript>,
    msg: Option<Vec<u8>>,

    /// when --rebasing, records the original commit the patch came from
    orig_commit: Option<ObjectId>,

    /// number of digits in patch filename
    prec: usize,

    // various operating modes and command line options
    interactive: Cell<bool>,
    no_verify: Cell<bool>,
    threeway: Cell<bool>,
    quiet: Cell<bool>,
    signoff: Cell<i32>,
    utf8: Cell<bool>,
    keep: Cell<i32>,
    message_id: Cell<bool>,
    scissors: Cell<Option<bool>>,
    quoted_cr: Cell<QuotedCrAction>,
    empty_type: Cell<EmptyAction>,
    git_apply_opts: RefCell<Vec<Vec<u8>>>,
    resolvemsg: RefCell<Option<Vec<u8>>>,
    committer_date_is_author_date: Cell<bool>,
    ignore_date: Cell<bool>,
    allow_rerere_autoupdate: Cell<i32>,
    sign_commit: RefCell<Option<Vec<u8>>>,
    rebasing: Cell<bool>,
}

/// If state->quiet is false, prints the message and a newline.
macro_rules! say {
    ($state:expr, $($a:tt)*) => {
        if !$state.quiet.get() {
            puts(xstrfmt!($($a)*));
        }
    };
}

/// Reads a line and removes its LF. False at the end of the file.
fn getline_lf(sb: &mut Vec<u8>, fp: &mut Stream) -> bool {
    strbuf::getdelim(sb, fp, b'\n')
}

fn hex(oid: &ObjectId) -> Vec<u8> {
    oid.to_string().into_bytes()
}

impl AmState {
    /// An `AmState` with the default values.
    fn new(r: &'static Repository) -> AmState {
        AmState {
            r,
            dir: Vec::new(),
            cur: 0,
            last: 0,
            author: None,
            msg: None,
            orig_commit: None,
            prec: 4,
            interactive: Cell::new(false),
            no_verify: Cell::new(false),
            threeway: Cell::new(false),
            quiet: Cell::new(false),
            signoff: Cell::new(0),
            utf8: Cell::new(true),
            keep: Cell::new(KEEP_FALSE),
            message_id: Cell::new(false),
            scissors: Cell::new(None),
            quoted_cr: Cell::new(QuotedCrAction::Unset),
            empty_type: Cell::new(EmptyAction::Stop),
            git_apply_opts: RefCell::default(),
            resolvemsg: RefCell::default(),
            committer_date_is_author_date: Cell::new(false),
            ignore_date: Cell::new(false),
            allow_rerere_autoupdate: Cell::new(0),
            sign_commit: RefCell::default(),
            rebasing: Cell::new(false),
        }
    }

    /// `am_state_init()`: the part that needs the configuration.
    fn init(&mut self) {
        self.dir = repo_git_path(self.r, "rebase-apply");
        if let Some(v) = self.r.config_get_bool("am.threeway") {
            self.threeway.set(v);
        }
        if let Some(v) = self.r.config_get_bool("am.messageid") {
            self.message_id.set(v);
        }
        if let Some(v) = self.r.config_get_bool("commit.gpgsign") {
            *self.sign_commit.get_mut() = v.then(Vec::new);
        }
    }

    fn head(&self) -> Option<ObjectId> {
        repo_get_oid(self.r, b"HEAD")
    }

    fn empty_tree(&self) -> ObjectId {
        *self.r.hash_algo().empty_tree()
    }

    /// `state->msg`
    fn msg(&self) -> &[u8] {
        self.msg.as_deref().unwrap_or_default()
    }

    fn subject(&self) -> &[u8] {
        first_line(self.msg())
    }

    /// The path relative to the state directory.
    fn path(&self, path: impl AsRef<[u8]>) -> Vec<u8> {
        mkpath!("{}/{}", b(&self.dir), b(path.as_ref()))
    }

    /// Writes like `write_file()`, which completes the line.
    fn write_text(&self, name: &str, text: &[u8]) {
        let mut buf = c_str(text).to_vec();
        strbuf::complete_line(&mut buf);
        write_file_buf(&self.path(name), &buf);
    }

    fn write_count(&self, name: &str, value: i32) {
        self.write_text(name, value.to_string().as_bytes());
    }

    fn write_bool(&self, name: &str, value: bool) {
        self.write_text(name, if value { b"t" } else { b"f" });
    }

    /// Whether there is an am session in progress.
    fn in_progress(&self) -> bool {
        lstat(&self.dir).is_some_and(|st| s_isdir(st.st_mode))
            && lstat(&self.path("last")).is_some_and(|st| s_isreg(st.st_mode))
            && lstat(&self.path("next")).is_some_and(|st| s_isreg(st.st_mode))
    }

    /// Reads the contents of `file` in the state directory. `None` if the file
    /// does not exist.
    fn read_file(&self, file: &str) -> Option<Vec<u8>> {
        let (path, mut sb) = (self.path(file), Vec::new());
        if strbuf::read_file(&mut sb, &path) >= 0 {
            return Some(sb);
        }
        if errno() == libc::ENOENT {
            return None;
        }
        die_errno!("could not read '{}'", b(&path));
    }

    /// Like `read_file()`, without white space around the text, which is empty if
    /// there is no file.
    fn read_text(&self, file: &str) -> Vec<u8> {
        let mut sb = self.read_file(file).unwrap_or_default();
        strbuf::trim(&mut sb);
        sb.truncate(c_str(&sb).len());
        sb
    }

    fn read_bool(&self, file: &str) -> bool {
        self.read_text(file) == b"t"
    }

    /// Saves the author in the state directory's "author-script" file.
    fn write_author_script(&self) {
        let Some(author) = &self.author else { BUG!("no author") };
        let mut sb = Vec::new();
        for (name, value) in [("NAME", &author.name), ("EMAIL", &author.email), ("DATE", &author.date)] {
            addf!(sb, "GIT_AUTHOR_{}=", name);
            sq_quote_buf(&mut sb, value);
            sb.push(b'\n');
        }
        self.write_text("author-script", &sb);
    }

    /// Reads the commit message from the state directory's "final-commit" file.
    fn read_commit_msg(&mut self) {
        self.msg = self.read_file("final-commit");
    }

    /// Saves the message in the state directory's "final-commit" file.
    fn write_commit_msg(&self) {
        write_file_buf(&self.path("final-commit"), self.msg());
    }

    /// Loads state from disk.
    fn load(&mut self) {
        let number = |file: &str| match self.read_file(file) {
            Some(text) => strtol(&text).0 as i32,
            None => BUG!("state file '{}' does not exist", file),
        };
        (self.cur, self.last) = (number("next"), number("last"));

        self.author = read_author_script(&self.path("author-script"), true)
            .unwrap_or_else(|()| die!("could not parse author script"));

        self.read_commit_msg();

        let bad = |file: &str| -> ! { die!("could not parse {}", b(&self.path(file))) };
        let orig_commit = self.read_file("original-commit").map(|_| {
            get_oid_hex(&self.read_text("original-commit"), self.r.hash_algo())
                .unwrap_or_else(|| bad("original-commit"))
        });

        self.threeway.set(self.read_bool("threeway"));
        self.quiet.set(self.read_bool("quiet"));
        self.signoff.set(if self.read_bool("sign") { SIGNOFF_TRUE } else { 0 });
        self.utf8.set(self.read_bool("utf8"));

        self.allow_rerere_autoupdate.set(if !file_exists(&self.path("rerere-autoupdate")) {
            0
        } else if self.read_bool("rerere-autoupdate") {
            RERERE_AUTOUPDATE as i32
        } else {
            RERERE_NOAUTOUPDATE as i32
        });

        self.keep.set(match &self.read_text("keep")[..] {
            b"t" => KEEP_TRUE,
            b"b" => KEEP_NON_PATCH,
            _ => KEEP_FALSE,
        });
        self.message_id.set(self.read_bool("messageid"));
        self.scissors.set(match &self.read_text("scissors")[..] {
            b"t" => Some(true),
            b"f" => Some(false),
            _ => None,
        });
        self.quoted_cr.set(match &self.read_text("quoted-cr")[..] {
            b"" => QuotedCrAction::Unset,
            action => mailinfo_parse_quoted_cr_action(action).unwrap_or_else(|| bad("quoted-cr")),
        });

        let mut opts = Vec::new();
        if !sq_dequote_to_vec(&self.read_text("apply-opt"), &mut opts) {
            bad("apply-opt");
        }
        self.git_apply_opts.replace(opts);

        self.rebasing.set(file_exists(&self.path("rebasing")));
        self.orig_commit = orig_commit;
    }

    /// Removes the state directory, forcefully terminating the current am session.
    fn destroy(&self) {
        remove_dir_recursively(&self.dir, 0);
    }

    /// Runs applypatch-msg hook. Returns its exit code.
    fn run_applypatch_msg_hook(&mut self) -> i32 {
        if !self.no_verify.get() {
            let mut opt = RunHooksOpt::force_serial();
            opt.args.push(self.path("final-commit"));
            let ret = run_hooks_opt(Some(self.r), "applypatch-msg", opt);
            if ret != 0 {
                return ret;
            }
        }
        self.read_commit_msg();
        if self.msg.is_none() {
            die!("'{}' was deleted by the applypatch-msg hook", b(&self.path("final-commit")));
        }
        0
    }

    /// Runs post-rewrite hook. Returns it exit code.
    fn run_post_rewrite_hook(&self) -> i32 {
        let mut opt = RunHooksOpt::default();
        opt.args.push(b"rebase".to_vec());
        opt.path_to_stdin = Some(self.path("rewritten"));
        run_hooks_opt(Some(self.r), "post-rewrite", opt)
    }

    /// Reads the state directory's "rewritten" file, and copies notes from the old
    /// commits listed in the file to their rewritten commits.
    fn copy_notes_for_rebase(&self) {
        let Some(mut c) = NotesRewriteCfg::new(b"rebase") else { return };
        let algo = self.r.hash_algo();
        let mut fp = xfopen_read(&self.path("rewritten"));
        let mut sb = Vec::new();
        while getline_lf(&mut sb, &mut fp) {
            let pair = (sb.len() == algo.hexsz() * 2 + 1).then(|| {
                let (from, rest) = parse_oid_hex(&sb, algo)?;
                Some((from, get_oid_hex(rest.strip_prefix(b" ")?, algo)?))
            });
            let Some(Some((from, to))) = pair else {
                error!("Malformed input line: '{}'.", b(c_str(&sb)));
                break;
            };
            if !c.copy_note(&from, &to) {
                error!("Failed to copy notes from '{}' to '{}'", from, to);
            }
        }
        c.finish(self.r, b"Notes added by 'git rebase'");
    }

    /// Splits out individual email patches from `paths`, where each path is either
    /// a mbox file or a Maildir.
    fn split_mail_mbox(&mut self, paths: &[Vec<u8>], keep_cr: bool, mboxrd: bool) -> bool {
        let mut cp = ChildProcess::new();
        cp.git_cmd = true;
        cp.arg("mailsplit");
        cp.arg(xstrfmt!("-d{}", self.prec));
        cp.arg(xstrfmt!("-o{}", b(&self.dir)));
        cp.arg("-b");
        if keep_cr {
            cp.arg("--keep-cr");
        }
        if mboxrd {
            cp.arg("--mboxrd");
        }
        cp.arg("--");
        cp.args(paths);

        let mut last = Vec::new();
        if capture_command(&mut cp, &mut last, 8) != 0 {
            return false;
        }
        self.cur = 1;
        self.last = strtol(&last).0 as i32;
        true
    }

    /// Calls `convert` for each file in `paths` to convert the foreign patch to the
    /// RFC2822 mail format suitable for parsing with git-mailinfo.
    fn split_mail_conv(&mut self, convert: fn(&mut Stream, &mut Stream) -> bool, paths: &[Vec<u8>]) -> bool {
        let stdin_only = [b"-".to_vec()];
        let paths = if paths.is_empty() { &stdin_only } else { paths };
        for (i, path) in paths.iter().enumerate() {
            let file = if path == b"-" {
                None
            } else {
                let Some(file) = fopen_read(path) else {
                    error_errno!("could not open '{}' for reading", b(path));
                    return false;
                };
                Some(file)
            };
            let mail = self.path(xstrfmt!("{:0w$}", i + 1, w = self.prec));
            let Some(mut out) = fopen_for_writing(&mail) else {
                error_errno!("could not open '{}' for writing", b(&mail));
                return false;
            };
            let ok = match file {
                Some(mut file) => convert(&mut out, &mut file),
                None => convert(&mut out, &mut stdin()),
            };
            if !ok {
                error!("could not parse patch '{}'", b(path));
                return false;
            }
        }
        self.cur = 1;
        self.last = paths.len() as i32;
        true
    }

    /// Given an StGit series file, converts the StGit patches in the series into
    /// RFC2822 messages suitable for parsing with git-mailinfo, and queues them in
    /// the state directory. Only supports a single file in `paths`.
    fn split_mail_stgit_series(&mut self, paths: &[Vec<u8>]) -> bool {
        let [path] = paths else {
            error!("Only one StGIT patch series can be applied at once");
            return false;
        };
        let series_dir = dirname(path);
        let Some(mut fp) = fopen_read(path) else {
            error_errno!("could not open '{}' for reading", b(path));
            return false;
        };
        let (mut patches, mut sb) = (Vec::new(), Vec::new());
        while getline_lf(&mut sb, &mut fp) {
            // skip comment lines
            if !sb.starts_with(b"#") {
                patches.push(mkpath!("{}/{}", b(series_dir), b(c_str(&sb))));
            }
        }
        self.split_mail_conv(stgit_patch_to_mail, &patches)
    }

    /// Splits a list of files/directories into individual email patches. Each path
    /// in `paths` must be a file/directory that is formatted according to
    /// `patch_format`.
    ///
    /// Once split out, the individual email patches will be stored in the state
    /// directory, with each patch's filename being its index, padded to state->prec
    /// digits.
    ///
    /// state->cur will be set to the index of the first mail, and state->last will
    /// be set to the index of the last mail.
    ///
    /// Without `keep_cr` all lines ending with \r\n are converted to end with \n;
    /// `None` uses the configuration.
    fn split_mail(&mut self, patch_format: PatchFormat, paths: &[Vec<u8>], keep_cr: Option<bool>) -> bool {
        let keep_cr = keep_cr.or_else(|| self.r.config_get_bool("am.keepcr")).unwrap_or(false);
        match patch_format {
            PatchFormat::Mbox => self.split_mail_mbox(paths, keep_cr, false),
            PatchFormat::Stgit => self.split_mail_conv(stgit_patch_to_mail, paths),
            PatchFormat::StgitSeries => self.split_mail_stgit_series(paths),
            PatchFormat::Hg => self.split_mail_conv(hg_patch_to_mail, paths),
            PatchFormat::Mboxrd => self.split_mail_mbox(paths, keep_cr, true),
        }
    }

    fn write_abort_safety(&self, head: Option<&ObjectId>) {
        self.write_text("abort-safety", &head.map(hex).unwrap_or_default());
    }

    /// Setup a new am session for applying patches
    fn setup(&mut self, patch_format: Option<PatchFormat>, paths: &[Vec<u8>], keep_cr: Option<bool>) {
        let Some(patch_format) = patch_format.or_else(|| detect_patch_format(paths)) else {
            eprintf!("{}\n", tr!("Patch format detection failed."));
            stdio::exit(128);
        };

        if mkdir(&self.dir, 0o777) < 0 && errno() != libc::EEXIST {
            die_errno!("failed to create directory '{}'", b(&self.dir));
        }
        let refs = get_main_ref_store(self.r);
        refs.delete_ref(None, b"REBASE_HEAD", None, REF_NO_DEREF);

        if !self.split_mail(patch_format, paths, keep_cr) {
            self.destroy();
            die!("Failed to split patches.");
        }

        if self.rebasing.get() {
            self.threeway.set(true);
        }

        self.write_bool("threeway", self.threeway.get());
        self.write_bool("quiet", self.quiet.get());
        self.write_bool("sign", self.signoff.get() != 0);
        self.write_bool("utf8", self.utf8.get());

        let autoupdate = self.allow_rerere_autoupdate.get();
        if autoupdate != 0 {
            self.write_bool("rerere-autoupdate", autoupdate == RERERE_AUTOUPDATE as i32);
        }

        self.write_text(
            "keep",
            match self.keep.get() {
                KEEP_TRUE => b"t",
                KEEP_NON_PATCH => b"b",
                _ => b"f",
            },
        );
        self.write_bool("messageid", self.message_id.get());
        self.write_text(
            "scissors",
            match self.scissors.get() {
                None => b"",
                Some(false) => b"f",
                Some(true) => b"t",
            },
        );
        self.write_text(
            "quoted-cr",
            match self.quoted_cr.get() {
                QuotedCrAction::Unset => b"",
                QuotedCrAction::Nowarn => b"nowarn",
                QuotedCrAction::Warn => b"warn",
                QuotedCrAction::Strip => b"strip",
            },
        );

        let mut sb = Vec::new();
        sq_quote_argv(&mut sb, &self.git_apply_opts.borrow());
        self.write_text("apply-opt", &sb);

        self.write_text(if self.rebasing.get() { "rebasing" } else { "applying" }, b"");

        let curr_head = self.head();
        self.write_abort_safety(curr_head.as_ref());
        if !self.rebasing.get() {
            match &curr_head {
                Some(head) => refs.update_ref(Some(b"am"), b"ORIG_HEAD", head, None, 0, ActionOnErr::Die),
                None => refs.delete_ref(None, b"ORIG_HEAD", None, 0),
            };
        }

        // NOTE: Since the "next" and "last" files determine if an am_state
        // session is in progress, they should be written last.
        self.write_count("next", self.cur);
        self.write_count("last", self.last);
    }

    /// Increments the patch pointer, and cleans the state for the application of
    /// the next patch.
    fn next(&mut self) {
        self.author = None;
        self.msg = None;

        unlink(&self.path("author-script"));
        unlink(&self.path("final-commit"));

        self.orig_commit = None;
        unlink(&self.path("original-commit"));
        get_main_ref_store(self.r).delete_ref(None, b"REBASE_HEAD", None, REF_NO_DEREF);

        self.write_abort_safety(self.head().as_ref());

        self.cur += 1;
        self.write_count("next", self.cur);
    }

    /// Returns the filename of the current patch email.
    fn msgnum(&self) -> Vec<u8> {
        xstrfmt!("{:0w$}", self.cur, w = self.prec)
    }

    /// Whether the index differs from HEAD.
    fn index_has_changes(&self) -> bool {
        self.r.index_has_changes(None, None)
    }

    fn patch_is_empty(&self) -> bool {
        is_empty_or_missing_file(&self.path("patch"))
    }

    /// Dies with a user-friendly message on how to proceed after resolving the
    /// problem. This message can be overridden with state->resolvemsg.
    fn die_user_resolve(&self) -> ! {
        if let Some(msg) = &*self.resolvemsg.borrow() {
            advise_if_enabled!(Advice::MergeConflict, "{}", b(msg));
        } else {
            let cmdline = if self.interactive.get() { "git am -i" } else { "git am" };
            let mut sb = xstrfmt!(_("When you have resolved this problem, run \"{} --continue\".\n"), cmdline);
            addf!(sb, _("If you prefer to skip this patch, run \"{} --skip\" instead.\n"), cmdline);

            if advice_enabled(Advice::AmWorkDir) && self.patch_is_empty() && !self.index_has_changes() {
                addf!(sb, _("To record the empty patch as an empty commit, run \"{} --allow-empty\".\n"), cmdline);
            }

            addf!(sb, _("To restore the original branch and stop patching, run \"{} --abort\"."), cmdline);
            advise_if_enabled!(Advice::MergeConflict, "{}", b(&sb));
        }
        stdio::exit(128);
    }

    /// Appends signoff to the message.
    fn append_signoff(&mut self) {
        append_signoff(self.msg.get_or_insert_default(), 0, 0);
    }

    /// Parses `mail` using git-mailinfo, extracting its patch and authorship info.
    /// The message and the author are set, and the patch body will be written to
    /// the state directory's "patch" file.
    ///
    /// Returns true if the patch should be skipped.
    fn parse_mail(&mut self, mail: &[u8]) -> bool {
        let mut mi = Mailinfo::new(Some(self.r));
        mi.metainfo_charset = self.utf8.get().then(get_commit_output_encoding);
        match self.keep.get() {
            KEEP_TRUE => mi.keep_subject = true,
            KEEP_NON_PATCH => mi.keep_non_patch_brackets_in_subject = true,
            _ => (),
        }
        if self.message_id.get() {
            mi.add_message_id = true;
        }
        if let Some(scissors) = self.scissors.get() {
            mi.use_scissors = scissors;
        }
        if self.quoted_cr.get() != QuotedCrAction::Unset {
            mi.quoted_cr = self.quoted_cr.get();
        }

        let mut input = xfopen_read(mail);
        let mut info_file = xfopen_write(&self.path("info"), false);
        let mut info = Vec::new();
        let status = mi.run(&mut input, &mut info, &self.path("msg"), &self.path("patch"));
        info_file.write(&info);
        drop(info_file);
        if status != 0 {
            die!("could not parse patch");
        }

        if mi.format_flowed {
            warning!("Patch sent with format=flowed; space at the end of lines might be lost.");
        }

        // Extract message and author information
        let mut fp = xfopen_read(&self.path("info"));
        let (mut msg, mut sb) = (Vec::new(), Vec::new());
        let mut author = AuthorScript { name: Vec::new(), email: Vec::new(), date: Vec::new() };
        while getline_lf(&mut sb, &mut fp) {
            let line = c_str(&sb);
            if let Some(x) = line.strip_prefix(b"Subject: ") {
                if !msg.is_empty() {
                    msg.push(b'\n');
                }
                msg.extend_from_slice(x);
            } else if let Some(x) = line.strip_prefix(b"Author: ") {
                author.name.extend_from_slice(x);
            } else if let Some(x) = line.strip_prefix(b"Email: ") {
                author.email.extend_from_slice(x);
            } else if let Some(x) = line.strip_prefix(b"Date: ") {
                author.date.extend_from_slice(x);
            }
        }

        // Skip pine's internal folder data
        if author.name == b"Mail System Internal Data" {
            return true;
        }

        msg.extend_from_slice(b"\n\n");
        msg.extend_from_slice(&mi.log_message);
        strbuf::stripspace(&mut msg, None);

        self.author = Some(author);
        self.msg = Some(msg);
        false
    }

    /// Sets the message and the author to the commit's respective info.
    fn get_commit_info(&mut self, commit: CommitRef) {
        let (buffer, _) = repo_logmsg_reencode(self.r, commit, Some(&get_commit_output_encoding()));

        let Some(ident_line) = find_commit_header(&buffer, "author") else {
            die!("missing author line in commit {}", commit.object.oid);
        };
        let Some(id) = split_ident_line(ident_line) else { die!("invalid ident line: {}", b(ident_line)) };
        self.author = Some(AuthorScript {
            name: id.name.to_vec(),
            email: id.mail.to_vec(),
            date: show_ident_date(&id, &DateMode::default()),
        });

        let text = c_str(&buffer);
        let Some(end) = text.windows(2).position(|w| w == b"\n\n") else {
            die!("unable to parse commit {}", commit.object.oid);
        };
        self.msg = Some(text[end + 2..].to_vec());
    }

    /// The options that both patches written by git-am itself have in common.
    fn patch_rev_info(&self) -> RevInfo {
        let fp = xfopen_write(&self.path("patch"), false);
        let mut rev_info = RevInfo::new(self.r, None);
        rev_info.diff = true;
        rev_info.disable_stdin = true;
        rev_info.no_commit_id = true;
        rev_info.diffopt.output_format = DIFF_FORMAT_PATCH;
        rev_info.diffopt.use_color = GitColorbool::Never;
        rev_info.diffopt.file = DiffFile::Stream(Rc::new(RefCell::new(fp)));
        rev_info.diffopt.close_file = true;
        rev_info
    }

    /// Writes `commit` as a patch to the state directory's "patch" file.
    fn write_commit_patch(&self, commit: CommitRef) {
        let mut rev_info = self.patch_rev_info();
        rev_info.abbrev = 0;
        rev_info.show_root_diff = true;
        rev_info.diffopt.flags.binary = true;
        rev_info.diffopt.flags.full_index = true;
        rev_info.add_pending_object(Some(commit.obj()), b"");
        diff_setup_done(&mut rev_info.diffopt);
        rev_info.log_tree_commit(commit);
    }

    /// Writes the diff of the index against HEAD as a patch to the state
    /// directory's "patch" file.
    fn write_index_patch(&self) {
        let tree = match self.head() {
            Some(head) => lookup_commit_or_die(&head, b"HEAD").tree(self.r),
            None => lookup_tree(self.r, &self.empty_tree()),
        };
        let mut rev_info = self.patch_rev_info();
        rev_info.add_pending_object(tree.map(|tree| tree.obj()), b"");
        diff_setup_done(&mut rev_info.diffopt);
        run_diff_index(&mut rev_info, DIFF_INDEX_CACHED);
    }

    /// Like `parse_mail()`, but parses the mail by looking up its commit ID
    /// directly. This is used in --rebasing mode to bypass git-mailinfo's munging
    /// of patches.
    ///
    /// `orig_commit` will be set to the original commit ID.
    fn parse_mail_rebase(&mut self, mail: &[u8]) {
        let Some(oid) = get_mail_commit_oid(self.r, mail) else { die!("could not parse {}", b(mail)) };
        let commit = lookup_commit_or_die(&oid, mail);

        self.get_commit_info(commit);
        self.write_commit_patch(commit);

        self.orig_commit = Some(oid);
        self.write_text("original-commit", &hex(&oid));
        let refs = get_main_ref_store(self.r);
        refs.update_ref(Some(b"am"), b"REBASE_HEAD", &oid, None, REF_NO_DEREF, ActionOnErr::Die);
    }

    /// Applies current patch with git-apply. Returns 0 on success. If `index_file`
    /// is given, the patch will be applied to that index.
    fn run_apply(&self, index_file: Option<&[u8]>) -> i32 {
        let Some(mut apply_state) = ApplyState::new(self.r, None) else { BUG!("init_apply_state() failed") };
        let (force_apply, options) = (Cell::new(false), Cell::new(0));

        let mut apply_opts = vec![b"apply".to_vec()];
        apply_opts.extend_from_slice(&self.git_apply_opts.borrow());
        apply_parse_options(&mut apply_opts, &mut apply_state, &force_apply, &options, &[]);
        if !apply_opts.is_empty() {
            die!("unknown option passed through to git apply");
        }

        if index_file.is_some() {
            apply_state.index_file = index_file.map(<[u8]>::to_vec);
            apply_state.cached = true;
        } else {
            apply_state.check_index = true;
        }

        // If we are allowed to fall back on 3-way merge, don't give false
        // errors during the initial attempt.
        if self.threeway.get() && index_file.is_none() {
            apply_state.apply_verbosity = VERBOSITY_SILENT;
        }

        if !apply_state.check_options(force_apply.get()) {
            BUG!("check_apply_state() failed");
        }

        let res = apply_state.apply_all_patches(&[self.path("patch")], options.get());
        drop(apply_state);
        if res != 0 {
            return res;
        }

        if let Some(index_file) = index_file {
            // Reload index as apply_all_patches() will have modified it.
            let index = self.r.index();
            index.discard();
            index.read_from(index_file, self.r.git_dir());
        }
        0
    }

    /// Builds an index that contains just the blobs needed for a 3way merge.
    fn build_fake_ancestor(&self, index_file: &[u8]) -> bool {
        let mut cp = ChildProcess::new();
        cp.git_cmd = true;
        cp.arg("apply");
        cp.args(&*self.git_apply_opts.borrow());
        cp.arg(xstrfmt!("--build-fake-ancestor={}", b(index_file)));
        cp.arg(self.path("patch"));
        run_command(&mut cp) == 0
    }

    /// Attempt a threeway merge, using index_path as the temporary index.
    fn fall_back_threeway(&self, index_path: &[u8]) -> i32 {
        let our_tree = self.head().unwrap_or_else(|| self.empty_tree());

        if !self.build_fake_ancestor(index_path) {
            return error!("could not build fake ancestor");
        }

        let index = self.r.index();
        index.discard();
        index.read_from(index_path, self.r.git_dir());

        let Ok(base) = index.write_as_tree(index_path, 0, None) else {
            return error!("Repository lacks necessary blobs to fall back on 3-way merge.");
        };

        say!(self, _("Using index info to reconstruct a base tree..."));

        if !self.quiet.get() {
            // List paths that needed 3-way fallback, so that the user can
            // review them with extra care to spot mismerges.
            let mut rev_info = RevInfo::new(self.r, None);
            rev_info.diffopt.output_format = DIFF_FORMAT_NAME_STATUS;
            rev_info.diffopt.filter |= diff_filter_bit(b'A') | diff_filter_bit(b'M');
            rev_info.add_pending_oid(b"HEAD", &our_tree, 0);
            diff_setup_done(&mut rev_info.diffopt);
            run_diff_index(&mut rev_info, DIFF_INDEX_CACHED);
        }

        if self.run_apply(Some(index_path)) != 0 {
            return error!("Did you hand edit your patch?\nIt does not apply to blobs recorded in its index.");
        }

        let Ok(their_tree) = index.write_as_tree(index_path, 0, None) else {
            return error!("could not write tree");
        };

        say!(self, _("Falling back to patching base and 3-way merge..."));

        index.discard();
        self.r.read_index();

        // This is not so wrong. Depending on which base we picked, orig_tree
        // may be wildly different from ours, but their_tree has the same set of
        // wildly different changes in parts the patch did not touch, so
        // recursive ends up canceling them, saying that we reverted all those
        // changes.
        if !self.merge_ort_generic(&our_tree, &their_tree, &base) {
            repo_rerere(self.r, self.allow_rerere_autoupdate.get() as u32);
            return error!("Failed to merge in the changes.");
        }
        0
    }

    /// Merges with the branches "HEAD" and the subject of the patch, the ancestor
    /// "constructed fake ancestor", no detection of renamed directories, and
    /// verbosity 0 if quiet. Returns whether the merge was clean.
    fn merge_ort_generic(&self, ours: &ObjectId, theirs: &ObjectId, base: &ObjectId) -> bool {
        let mut o = MergeOptions::new_ui(self.r);
        o.ancestor = Some(b"constructed fake ancestor".to_vec());
        o.branch1 = b"HEAD".to_vec();
        o.branch2 = first_line(self.msg()).to_vec();
        o.detect_directory_renames = MergeDirectoryRenames::None;
        if self.quiet.get() {
            o.verbosity = 0;
        }
        merge_ort_generic(&mut o, ours, theirs, &[*base]) == 0
    }

    /// Writes the index as a tree.
    fn write_index_as_tree(&self) -> Result<ObjectId, WriteTreeError> {
        self.r.index().write_as_tree(self.r.index_file(), 0, None)
    }

    /// Appends the original commit and `new` to the list for the post-rewrite hook.
    fn append_rewritten(&self, new: &ObjectId) {
        let Some(orig_commit) = &self.orig_commit else { BUG!("no original commit") };
        let mut fp = xfopen_write(&self.path("rewritten"), true);
        fp.printf(format_args!("{} {}\n", orig_commit, new));
    }

    /// Commits the current index with the message and the author of the state.
    fn do_commit(&self) {
        if !self.no_verify.get() && run_hooks(Some(self.r), "pre-applypatch") != 0 {
            stdio::exit(1);
        }

        let Ok(tree) = self.write_index_as_tree() else { die!("git write-tree failed to write a tree") };

        let parent = repo_get_oid_commit(self.r, b"HEAD");
        if parent.is_none() && !self.quiet.get() {
            eprintf!("{}\n", tr!("applying to an empty history"));
        }
        let parents = list_from(parent.as_ref().and_then(|oid| lookup_commit(self.r, oid)));

        let Some(author) = &self.author else { BUG!("no author") };
        let date = (!self.ignore_date.get()).then_some(&author.date[..]);
        let ident = fmt_ident(Some(&author.name), Some(&author.email), WantIdent::Author, date, IDENT_STRICT);
        let committer = self.committer_date_is_author_date.get().then(|| {
            let (name, email) = (getenv("GIT_COMMITTER_NAME"), getenv("GIT_COMMITTER_EMAIL"));
            fmt_ident(name.as_deref(), email.as_deref(), WantIdent::Committer, date, IDENT_STRICT)
        });

        let sign_commit = self.sign_commit.borrow();
        let Some(commit) = commit_tree_extended(
            self.msg(),
            &tree,
            parents,
            Some(&ident),
            committer.as_deref(),
            sign_commit.as_deref(),
            &[],
        ) else {
            die!("failed to write commit object");
        };

        let reflog_msg = getenv("GIT_REFLOG_ACTION").unwrap_or_else(|| b"am".to_vec());
        let msg = xstrfmt!("{}: {}", b(&reflog_msg), b(self.subject()));
        get_main_ref_store(self.r).update_ref(Some(&msg), b"HEAD", &commit, parent.as_ref(), 0, ActionOnErr::Die);

        if self.rebasing.get() {
            self.append_rewritten(&commit);
        }

        run_hooks(Some(self.r), "post-applypatch");
    }

    /// Validates the state for resuming -- the "msg" and authorship fields must
    /// be filled up.
    fn validate_resume_state(&self) {
        if self.msg.is_none() {
            die!("cannot resume: {} does not exist.", b(&self.path("final-commit")));
        }
        if self.author.is_none() {
            die!("cannot resume: {} does not exist.", b(&self.path("author-script")));
        }
    }

    /// Interactively prompt the user on whether the current patch should be
    /// applied.
    ///
    /// Returns true if the user chooses to skip it.
    fn do_interactive(&mut self) -> bool {
        loop {
            puts(tr!("Commit Body is:"));
            puts("--------------------------");
            printf!("{}", b(c_str(self.msg())));
            puts("--------------------------");

            printf!(_("Apply? [y]es/[n]o/[e]dit/[v]iew patch/[a]ccept all: "));
            let Some(reply) = read_reply() else { die!("unable to read from stdin; aborting") };

            match reply {
                b'y' | b'Y' => return false,
                b'a' | b'A' => {
                    self.interactive.set(false);
                    return false;
                }
                b'n' | b'N' => return true,
                b'e' | b'E' => {
                    let mut msg = Vec::new();
                    if launch_editor(&self.path("final-commit"), Some(&mut msg), &[]) == 0 {
                        self.msg = Some(msg);
                    }
                }
                b'v' | b'V' => {
                    let pager = git_pager(self.r, true).unwrap_or_else(|| b"cat".to_vec());
                    let mut cp = ChildProcess::new();
                    prepare_pager_args(&mut cp, &pager);
                    cp.arg(self.path("patch"));
                    run_command(&mut cp);
                }
                _ => (),
            }
        }
    }

    /// Applies and commits the current patch, unless it is to be skipped.
    fn apply_current(&mut self, resume: bool) {
        let mail = self.path(self.msgnum());

        reset_ident_date();

        if !file_exists(&mail) {
            return;
        }

        if resume {
            self.validate_resume_state();
        } else {
            if self.rebasing.get() {
                self.parse_mail_rebase(&mail);
            } else if self.parse_mail(&mail) {
                return; // mail should be skipped
            }

            if self.signoff.get() != 0 {
                self.append_signoff();
            }

            self.write_author_script();
            self.write_commit_msg();
        }

        if self.interactive.get() && self.do_interactive() {
            return;
        }

        let mut to_keep = false;
        if self.patch_is_empty() {
            match self.empty_type.get() {
                EmptyAction::Drop => {
                    say!(self, _("Skipping: {}"), b(self.subject()));
                    return;
                }
                EmptyAction::Keep => {
                    to_keep = true;
                    say!(self, _("Creating an empty commit: {}"), b(self.subject()));
                }
                EmptyAction::Stop => {
                    puts(tr!("Patch is empty."));
                    self.die_user_resolve();
                }
            }
        }

        if self.run_applypatch_msg_hook() != 0 {
            stdio::exit(1);
        }
        if to_keep {
            return self.do_commit();
        }

        say!(self, _("Applying: {}"), b(self.subject()));

        let mut apply_status = self.run_apply(None);

        if apply_status != 0 && self.threeway.get() {
            apply_status = self.fall_back_threeway(&self.path("patch-merge-index"));

            // Applying the patch to an earlier tree and merging
            // the result may have produced the same tree as ours.
            if apply_status == 0 && !self.index_has_changes() {
                say!(self, _("No changes -- Patch already applied."));
                return;
            }
        }

        if apply_status != 0 {
            puts(xstrfmt!(_("Patch failed at {} {}"), b(&self.msgnum()), b(self.subject())));

            if advice_enabled(Advice::AmWorkDir) {
                advise!("Use 'git am --show-current-patch=diff' to see the failed patch");
            }

            self.die_user_resolve();
        }

        self.do_commit();
    }

    /// Applies all queued mail.
    ///
    /// If `resume` is true, we are "resuming". The "msg" and authorship fields, as
    /// well as the state directory's "patch" file is used as-is for applying the
    /// patch and committing it.
    fn run(&mut self, mut resume: bool) {
        unlink(&self.path("dirtyindex"));

        if self.r.refresh_and_write_index(REFRESH_QUIET, 0, false, None, None, None) < 0 {
            die!("unable to write index file");
        }

        let mut sb = Vec::new();
        if self.r.index_has_changes(None, Some(&mut sb)) {
            self.write_bool("dirtyindex", true);
            die!("Dirty index: cannot apply patches (dirty: {})", b(&sb));
        }

        while self.cur <= self.last {
            self.apply_current(resume);
            self.next();
            if resume {
                self.load();
            }
            resume = false;
        }

        if !is_empty_or_missing_file(&self.path("rewritten")) {
            self.copy_notes_for_rebase();
            self.run_post_rewrite_hook();
        }

        // In rebasing mode, it's up to the caller to take care of
        // housekeeping.
        if !self.rebasing.get() {
            self.destroy();
            run_auto_maintenance(self.r, self.quiet.get());
        }
    }

    /// Resume the current am session after patch application failure. The user did
    /// all the hard work, and we do not have to do any patch application. Just
    /// trust and commit what the user has in the index and working tree. If
    /// `allow_empty` is true, commit as an empty commit when index has not changed
    /// and lacking a patch.
    fn resolve(&mut self, allow_empty: bool) {
        self.validate_resume_state();

        say!(self, _("Applying: {}"), b(self.subject()));

        if !self.index_has_changes() {
            if allow_empty && self.patch_is_empty() {
                puts(tr!("No changes - recorded it as an empty commit."));
            } else {
                puts(tr!("No changes - did you forget to use 'git add'?\n\
                     If there is nothing left to stage, chances are that something else\n\
                     already introduced the same changes; you might want to skip this patch."));
                self.die_user_resolve();
            }
        }

        if self.r.index().is_unmerged() {
            puts(tr!("You still have unmerged paths in your index.\n\
                 You should 'git add' each file with resolved conflicts to mark them as such.\n\
                 You might run `git rm` on a file to accept \"deleted by them\" for it."));
            self.die_user_resolve();
        }

        let skip = self.interactive.get() && {
            self.write_index_patch();
            self.do_interactive()
        };
        if !skip {
            repo_rerere(self.r, 0);
            self.do_commit();
        }

        self.next();
        self.load();
        self.run(false);
    }

    /// Clean the index without touching entries that are not modified between
    /// `head` and `remote`.
    fn clean_index(&self, head: &ObjectId, remote: &ObjectId) -> bool {
        let parse = |oid: &ObjectId| {
            let tree = parse_tree_indirect(self.r, oid);
            if tree.is_none() {
                error!("Could not parse object '{}'.", oid);
            }
            tree
        };
        let Some(head_tree) = parse(head) else { return false };
        let Some(remote_tree) = parse(remote) else { return false };

        self.r.read_index_unmerged();

        if !fast_forward_to(self.r, head_tree, head_tree, true) {
            return false;
        }

        let Ok(index) = self.write_index_as_tree() else { return false };
        let Some(index_tree) = parse(&index) else { return false };

        if !fast_forward_to(self.r, index_tree, remote_tree, false) || !merge_tree(self.r, remote_tree) {
            return false;
        }

        remove_branch_state(self.r, 0);
        true
    }

    /// Resets rerere's merge resolution metadata.
    fn rerere_clear(&self) {
        rerere_clear(self.r, &mut MergeRr::default());
    }

    /// Resume the current am session by skipping the current patch.
    fn skip(&mut self) {
        self.rerere_clear();

        let head = self.head().unwrap_or_else(|| self.empty_tree());

        if !self.clean_index(&head, &head) {
            die!("failed to clean index");
        }

        if self.rebasing.get() {
            self.append_rewritten(&head);
        }

        self.next();
        self.load();
        self.run(false);
    }

    /// Returns true if it is safe to reset HEAD to the ORIG_HEAD, false otherwise.
    ///
    /// It is not safe to reset HEAD when:
    /// 1. git-am previously failed because the index was dirty.
    /// 2. HEAD has moved since git-am previously failed.
    fn safe_to_abort(&self) -> bool {
        if file_exists(&self.path("dirtyindex")) {
            return false;
        }

        let text = self.read_text("abort-safety");
        let abort_safety = (!text.is_empty()).then(|| {
            get_oid_hex(&text, self.r.hash_algo())
                .unwrap_or_else(|| die!("could not parse {}", b(&self.path("abort-safety"))))
        });
        if self.head() == abort_safety {
            return true;
        }

        warning!("You seem to have moved HEAD since the last 'am' failure.\nNot rewinding to ORIG_HEAD");
        false
    }

    /// Aborts the current am session if it is safe to do so.
    fn abort(&mut self) {
        if !self.safe_to_abort() {
            return self.destroy();
        }

        self.rerere_clear();

        let refs = get_main_ref_store(self.r);
        let curr_branch = refs.resolve_ref_unsafe(b"HEAD", 0).ok();
        let curr_head = curr_branch.as_ref().map(|head| head.oid).filter(|oid| !oid.is_null());
        let orig_head = repo_get_oid(self.r, b"ORIG_HEAD");

        let empty_tree = self.empty_tree();
        if !self.clean_index(curr_head.as_ref().unwrap_or(&empty_tree), orig_head.as_ref().unwrap_or(&empty_tree)) {
            die!("failed to clean index");
        }

        if let Some(orig_head) = &orig_head {
            refs.update_ref(Some(b"am --abort"), b"HEAD", orig_head, curr_head.as_ref(), 0, ActionOnErr::Die);
        } else if let Some(curr_branch) = &curr_branch {
            refs.delete_ref(None, &curr_branch.name, None, REF_NO_DEREF);
        }

        self.destroy();
    }

    fn show_patch(&self, diff: bool) -> i32 {
        if let Some(orig_commit) = &self.orig_commit {
            let mut cmd = ChildProcess::new();
            cmd.arg("show");
            cmd.arg(hex(orig_commit));
            cmd.arg("--");
            cmd.git_cmd = true;
            return run_command(&mut cmd);
        }

        let patch_path = if diff { self.path("patch") } else { self.path(self.msgnum()) };
        let mut sb = Vec::new();
        if strbuf::read_file(&mut sb, &patch_path) < 0 {
            die_errno!("failed to read '{}'", b(&patch_path));
        }

        setup_pager(self.r);
        let _ = write_in_full(1, &sb);
        0
    }
}

/// `fgets()` of up to 63 bytes from the standard input; the first of them.
fn read_reply() -> Option<u8> {
    let mut stdin = stdin();
    // As the C library does by itself. Otherwise the prompt stays in the buffer.
    if stdin.is_line_buffered() && stdout().is_line_buffered() {
        stdout().flush();
    }
    let first = stdin.getc()?;
    let (mut c, mut n) = (Some(first), 1);
    while n < 63 && c.is_some_and(|c| c != b'\n') {
        c = stdin.getc();
        n += 1;
    }
    Some(first)
}

/// Determines if the file looks like a piece of RFC2822 mail by grabbing all
/// non-indented lines and checking if they look like they begin with valid
/// header field names.
fn is_mail(fp: &mut Stream) -> bool {
    if !fp.rewind() {
        die_errno!("fseek failed");
    }
    let mut sb = Vec::new();
    while strbuf::getline(&mut sb, fp) {
        match sb.first() {
            None => break, // End of header
            // Ignore indented folded lines
            Some(b'\t' | b' ') => continue,
            Some(_) => (),
        }
        // It's a header if it matches ^[!-9;-~]+:
        let name = sb.iter().take_while(|c| matches!(c, b'!'..=b'9' | b';'..=b'~')).count();
        if name == 0 || sb.get(name) != Some(&b':') {
            return false;
        }
    }
    true
}

/// Attempts to detect the patch_format of the patches contained in `paths`.
/// `None` if detection fails.
fn detect_patch_format(paths: &[Vec<u8>]) -> Option<PatchFormat> {
    // We default to mbox format if input is from stdin and for directories
    let path = match paths.first() {
        Some(path) if path != b"-" && !is_directory(path) => path,
        _ => return Some(PatchFormat::Mbox),
    };

    // Otherwise, check the first few lines of the first patch, starting
    // from the first non-blank line, to try to detect its format.
    let mut fp = xfopen_read(path);
    let (mut l1, mut l2, mut l3) = (Vec::new(), Vec::new(), Vec::new());
    while strbuf::getline(&mut l1, &mut fp) && l1.is_empty() {}

    if l1.starts_with(b"From ") || l1.starts_with(b"From: ") {
        return Some(PatchFormat::Mbox);
    }
    if l1.starts_with(b"# This series applies on GIT commit") {
        return Some(PatchFormat::StgitSeries);
    }
    if c_str(&l1) == b"# HG changeset patch" {
        return Some(PatchFormat::Hg);
    }

    strbuf::getline(&mut l2, &mut fp);
    strbuf::getline(&mut l3, &mut fp);

    // If the second line is empty and the third is a From, Author or Date
    // entry, this is likely an StGit patch.
    if l1.is_empty() {
        return None;
    }
    if l2.is_empty() && [&b"From:"[..], b"Author:", b"Date:"].iter().any(|prefix| l3.starts_with(prefix)) {
        return Some(PatchFormat::Stgit);
    }
    is_mail(&mut fp).then_some(PatchFormat::Mbox)
}

/// Copies the rest of `input`.
fn copy_rest(out: &mut Stream, input: &mut Stream) {
    let mut buf = [0; 8192];
    loop {
        match input.read(&mut buf) {
            0 => break,
            n => out.write(&buf[..n]),
        }
    }
}

/// A `split_mail_conv()` callback that converts an StGit patch to an RFC2822
/// message suitable for parsing with git-mailinfo.
fn stgit_patch_to_mail(out: &mut Stream, input: &mut Stream) -> bool {
    let (mut sb, mut subject_printed) = (Vec::new(), false);
    while getline_lf(&mut sb, input) {
        let line = c_str(&sb);
        if line.iter().all(|&c| isspace(c)) {
            continue;
        } else if let Some(author) = line.strip_prefix(b"Author:") {
            out.printf(format_args!("From:{}\n", b(author)));
        } else if line.starts_with(b"From") || line.starts_with(b"Date") {
            out.printf(format_args!("{}\n", b(line)));
        } else if !subject_printed {
            out.printf(format_args!("Subject: {}\n", b(line)));
            subject_printed = true;
        } else {
            out.printf(format_args!("\n{}\n", b(line)));
            break;
        }
    }
    copy_rest(out, input);
    true
}

/// Converts the date of a mercurial patch.
fn hg_date(text: &[u8]) -> Result<Vec<u8>, Translated> {
    // Without digits there is either an error or nothing before the space;
    // like strtol() of the C library, which sets errno in the same cases.
    let (timestamp, used) = strtoumax(text);
    if out_of_range(text, used, u64::MAX) {
        return Err(tr!("invalid timestamp"));
    }
    let Some(text) = text[used..].strip_prefix(b" ") else { return Err(tr!("invalid Date line")) };
    let (tz, used) = strtol(text);
    if out_of_range(text, used, if tz < 0 { 1 << 63 } else { i64::MAX as u64 }) {
        return Err(tr!("invalid timezone offset"));
    }
    if used != text.len() {
        return Err(tr!("invalid Date line"));
    }

    // mercurial's timezone is in seconds west of UTC,
    // however git's timezone is in hours + minutes east of
    // UTC. Convert it.
    let abs = tz.wrapping_abs();
    let tz2 = abs / 3600 * 100 + abs % 3600 / 60;
    let tz2 = if tz > 0 { -tz2 } else { tz2 };
    Ok(show_date(timestamp, tz2 as i32, &DateMode::from(DateModeType::Rfc2822)))
}

/// Whether `strtol()` and its relatives set `errno` for the number in the first
/// `used` bytes of `text`: it is larger than `max`, or, with the C library of
/// macOS, there is none.
fn out_of_range(text: &[u8], used: usize, max: u64) -> bool {
    if used == 0 {
        return cfg!(target_os = "macos");
    }
    let mut digits = text[..used].iter().filter(|c| c.is_ascii_digit());
    digits.try_fold(0u64, |n, c| n.checked_mul(10)?.checked_add(u64::from(c - b'0'))).is_none_or(|n| n > max)
}

/// A `split_mail_conv()` callback that converts a mercurial patch to a RFC2822
/// message suitable for parsing with git-mailinfo.
fn hg_patch_to_mail(out: &mut Stream, input: &mut Stream) -> bool {
    let mut sb = Vec::new();
    while getline_lf(&mut sb, input) {
        let line = c_str(&sb);
        if let Some(user) = line.strip_prefix(b"# User ") {
            out.printf(format_args!("From: {}\n", b(user)));
        } else if let Some(date) = line.strip_prefix(b"# Date ") {
            // show_date() may die, and exit() of the C library writes what is
            // in the buffers.
            out.flush();
            match hg_date(date) {
                Ok(date) => out.printf(format_args!("Date: {}\n", b(&date))),
                Err(message) => {
                    error!("{}", message);
                    return false;
                }
            }
        } else if line.starts_with(b"# ") {
            continue;
        } else {
            out.printf(format_args!("\n{}\n", b(line)));
            break;
        }
    }
    copy_rest(out, input);
    true
}

/// The commit where the mail was generated from.
fn get_mail_commit_oid(r: &'static Repository, mail: &[u8]) -> Option<ObjectId> {
    let (mut fp, mut sb) = (xfopen_read(mail), Vec::new());
    if !getline_lf(&mut sb, &mut fp) {
        return None;
    }
    Some(parse_oid_hex(sb.strip_prefix(b"From ")?, r.hash_algo())?.0)
}

/// Performs a checkout fast-forward from `head` to `remote`. If `reset` is
/// true, any unmerged entries will be discarded.
fn fast_forward_to(r: &'static Repository, head: TreeRef, remote: TreeRef, reset: bool) -> bool {
    if head.parse(r) != 0 || remote.parse(r) != 0 {
        return false;
    }

    let mut lock_file = LockFile::new();
    r.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);

    let index = r.index();
    index.refresh(REFRESH_QUIET, None, None, None);

    let mut opts = UnpackTreesOptions::new(index.clone());
    opts.head_idx = 1;
    opts.dst_index = Some(index);
    opts.update = true;
    opts.merge = true;
    opts.reset = if reset { UnpackReset::ProtectUntracked } else { UnpackReset::None };
    opts.preserve_ignored = false; // FIXME: !overwrite_ignore
    opts.func = Some(Box::new(twoway_merge));
    finish_unpack(r, &[head, remote], opts, lock_file)
}

/// Merges a tree into the index. The index's stat info will take precedence
/// over the merged tree's.
fn merge_tree(r: &'static Repository, tree: TreeRef) -> bool {
    if tree.parse(r) != 0 {
        return false;
    }

    let mut lock_file = LockFile::new();
    r.hold_locked_index(&mut lock_file, LOCK_DIE_ON_ERROR);

    let index = r.index();
    let mut opts = UnpackTreesOptions::new(index.clone());
    opts.head_idx = 1;
    opts.dst_index = Some(index);
    opts.merge = true;
    opts.func = Some(Box::new(oneway_merge));
    finish_unpack(r, &[tree], opts, lock_file)
}

/// Unpacks the trees and writes the index.
fn finish_unpack(
    r: &'static Repository,
    trees: &[TreeRef],
    opts: UnpackTreesOptions<'_>,
    mut lock_file: LockFile,
) -> bool {
    let buffers: Vec<_> = trees.iter().map(|tree| tree.buffer().unwrap_or_default()).collect();
    let descs: Vec<_> = buffers.iter().map(|buffer| TreeDesc::new(r.hash_algo(), buffer)).collect();
    if unpack_trees(&descs, &opts) != 0 {
        lock_file.rollback();
        return false;
    }
    if !r.index().write_locked(&mut lock_file, COMMIT_LOCK) {
        die!("unable to write new index file");
    }
    true
}

/// The variables of `cmd_am()` that options set, besides the state.
#[derive(Default)]
struct Arguments {
    binary: Cell<Option<bool>>,
    keep_cr: Cell<Option<bool>>,
    patch_format: Cell<Option<PatchFormat>>,
    resume_mode: Cell<Option<Resume>>,
}

fn am_options<'a>(state: &'a AmState, args: &'a Arguments) -> Vec<Opt<'a>> {
    const PASS_APPLY: &str = "pass it through git-apply";
    let pass = |s, l, a, flags| opt_passthru_argv(s, l, &state.git_apply_opts, a, PASS_APPLY, flags);
    let mode = |s, l, help, mode| opt_cmdmode(s, l, &args.resume_mode, help, Some(mode));
    vec![
        opt_bool(b'i', "interactive", &state.interactive, "run interactively"),
        opt_bool(b'n', "no-verify", &state.no_verify, "bypass pre-applypatch and applypatch-msg hooks"),
        opt_hidden_bool(b'b', "binary", &args.binary, "historical option -- no-op"),
        opt_bool(b'3', "3way", &state.threeway, "allow fall back on 3way merging if needed"),
        opt_quiet(&state.quiet, "be quiet"),
        opt_set_int(
            b's',
            "signoff",
            &state.signoff,
            "add a Signed-off-by trailer to the commit message",
            SIGNOFF_EXPLICIT,
        ),
        opt_bool(b'u', "utf8", &state.utf8, "recode into utf8 (default)"),
        opt_set_int(b'k', "keep", &state.keep, "pass -k flag to git-mailinfo", KEEP_TRUE),
        opt_set_int(0, "keep-non-patch", &state.keep, "pass -b flag to git-mailinfo", KEEP_NON_PATCH),
        opt_bool(b'm', "message-id", &state.message_id, "pass -m flag to git-mailinfo"),
        opt_bool(0, "keep-cr", &args.keep_cr, "pass --keep-cr flag to git-mailsplit for mbox format"),
        opt_bool(b'c', "scissors", &state.scissors, "strip everything before a scissors line"),
        opt_callback(0, "quoted-cr", "action", "pass it through git-mailinfo", |_, arg, _| {
            let arg = arg.unwrap_or_default();
            let Some(action) = mailinfo_parse_quoted_cr_action(arg) else {
                return error!("bad action '{}' for '{}'", b(arg), "--quoted-cr");
            };
            state.quoted_cr.set(action);
            0
        })
        .flags(PARSE_OPT_NONEG),
        pass(0, "whitespace", "action", 0),
        pass(0, "ignore-space-change", "", PARSE_OPT_NOARG),
        pass(0, "ignore-whitespace", "", PARSE_OPT_NOARG),
        pass(0, "directory", "root", 0),
        pass(0, "exclude", "path", 0),
        pass(0, "include", "path", 0),
        pass(b'C', "", "n", 0),
        pass(b'p', "", "num", 0),
        opt_callback(0, "patch-format", "format", "format the patch(es) are in", |_, arg, unset| {
            args.patch_format.set(match arg {
                _ if unset => None,
                Some(b"mbox") => Some(PatchFormat::Mbox),
                Some(b"stgit") => Some(PatchFormat::Stgit),
                Some(b"stgit-series") => Some(PatchFormat::StgitSeries),
                Some(b"hg") => Some(PatchFormat::Hg),
                Some(b"mboxrd") => Some(PatchFormat::Mboxrd),
                _ => return error!("invalid value for '{}': '{}'", "--patch-format", b(arg.unwrap_or_default())),
            });
            0
        }),
        pass(0, "reject", "", PARSE_OPT_NOARG),
        opt_string(0, "resolvemsg", &state.resolvemsg, "", "override error message when patch failure occurs"),
        mode(0, "continue", "continue applying patches after resolving a conflict", Resume::Resolved),
        mode(b'r', "resolved", "synonyms for --continue", Resume::Resolved),
        mode(0, "skip", "skip the current patch", Resume::Skip),
        mode(0, "abort", "restore the original branch and abort the patching operation", Resume::Abort),
        mode(0, "quit", "abort the patching operation but keep HEAD where it is", Resume::Quit),
        opt_callback(0, "show-current-patch", "(diff|raw)", "show the patch being applied", |_, arg, _| {
            args.resume_mode.set(Some(match arg {
                None | Some(b"raw") => Resume::ShowPatchRaw,
                Some(b"diff") => Resume::ShowPatchDiff,
                Some(arg) => return error!("invalid value for '{}': '{}'", "--show-current-patch", b(arg)),
            }));
            0
        })
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG | PARSE_OPT_LITERAL_ARGHELP)
        .cmdmode(&args.resume_mode),
        mode(0, "retry", "try to apply current patch again", Resume::Apply),
        mode(0, "allow-empty", "record the empty patch as an empty commit", Resume::AllowEmpty),
        opt_bool(0, "committer-date-is-author-date", &state.committer_date_is_author_date, "lie about committer date"),
        opt_bool(0, "ignore-date", &state.ignore_date, "use current timestamp for author date"),
        opt_rerere_autoupdate(&state.allow_rerere_autoupdate),
        opt_string(b'S', "gpg-sign", &state.sign_commit, "key-id", "GPG-sign commits")
            .flags(PARSE_OPT_OPTARG)
            .defval(""),
        opt_callback(0, "empty", "(stop|drop|keep)", "how to handle empty patches", |_, arg, _| {
            state.empty_type.set(match arg.unwrap_or_default() {
                b"stop" => EmptyAction::Stop,
                b"drop" => EmptyAction::Drop,
                b"keep" => EmptyAction::Keep,
                arg => return error!("invalid value for '{}': '{}'", "--empty", b(arg)),
            });
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_hidden_bool(0, "rebasing", &state.rebasing, "(internal use for git-rebase)"),
    ]
}

pub fn cmd_am(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let mut state = AmState::new(r);
    let arguments = Arguments::default();

    show_usage_with_options_if_asked(&args, USAGE, &am_options(&state, &arguments));

    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));

    state.init();

    let in_progress = state.in_progress();
    if in_progress {
        state.load();
    }

    parse_options(&mut args, prefix, &am_options(&state, &arguments), USAGE, 0);

    if arguments.binary.get().is_some() {
        eprintf!(
            "{}\n",
            tr!("The -b/--binary option has been a no-op for long time, and\n\
             it will be removed. Please do not use it anymore.")
        );
    }

    // Ensure a valid committer ident can be constructed
    git_committer_info(IDENT_STRICT);

    r.read_index_preload(None, 0);

    let mut resume_mode = arguments.resume_mode.get();
    if in_progress {
        // Catch user error to feed us patches when there is a session
        // in progress:
        //
        // 1. mbox path(s) are provided on the command-line.
        // 2. stdin is not a tty: the user is trying to feed us a patch
        //    from standard input. This is somewhat unreliable -- stdin
        //    could be /dev/null for example and the caller did not
        //    intend to feed us a patch but wanted to continue
        //    unattended.
        if !args.is_empty() || (resume_mode.is_none() && !isatty(0)) {
            die!("previous rebase directory {} still exists but mbox given.", b(&state.dir));
        }

        if resume_mode.is_none() {
            resume_mode = Some(Resume::Apply);
        }

        if state.signoff.get() == SIGNOFF_EXPLICIT {
            state.append_signoff();
        }
    } else {
        // Handle stray state directory in the independent-run case. In
        // the --rebasing case, it is up to the caller to take care of
        // stray directories.
        if file_exists(&state.dir) && !state.rebasing.get() {
            if matches!(resume_mode, Some(Resume::Abort | Resume::Quit)) {
                state.destroy();
                return 0;
            }

            die!("Stray {} directory found.\nUse \"git am --abort\" to remove it.", b(&state.dir));
        }

        if resume_mode.is_some() {
            die!("Resolve operation not in progress, we are not resuming.");
        }

        let paths: Vec<_> = args
            .into_iter()
            .map(|arg| match prefix {
                Some(prefix) if !is_absolute_path(&arg) => mkpath!("{}/{}", b(prefix), b(&arg)),
                _ => arg,
            })
            .collect();

        if state.interactive.get() && paths.is_empty() {
            die!("interactive mode requires patches on the command line");
        }

        state.setup(arguments.patch_format.get(), &paths, arguments.keep_cr.get());
    }

    match resume_mode {
        None => state.run(false),
        Some(Resume::Apply) => state.run(true),
        Some(Resume::Resolved) => state.resolve(false),
        Some(Resume::AllowEmpty) => state.resolve(true),
        Some(Resume::Skip) => state.skip(),
        Some(Resume::Abort) => state.abort(),
        Some(Resume::Quit) => {
            state.rerere_clear();
            state.destroy();
        }
        Some(Resume::ShowPatchRaw) => return state.show_patch(false),
        Some(Resume::ShowPatchDiff) => return state.show_patch(true),
    }
    0
}
