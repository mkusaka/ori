//! Sequences of commits to pick, revert or rebase. Ported from sequencer.c.

use crate::abspath::is_directory;
use crate::advice::{Advice, advice_enabled, error_resolve_conflict};
use crate::alloc::{CommitRef, TreeRef};
use crate::branch::branch_checked_out;
use crate::commit::{list_count, list_from, list_iter, lookup_commit, lookup_commit_reference, run_commit_hook};
use crate::copy::copy_file;
use crate::ctype::isspace;
use crate::diff::{DIFF_DETECT_RENAME, DIFF_FORMAT_SHORTSTAT, DIFF_FORMAT_SUMMARY, diff_setup_done};
use crate::diff_lib::index_differs_from;
use crate::dir::remove_dir_recursively;
use crate::environment::{DEFAULT_ABBREV, comment_line_str, get_log_output_encoding};
use crate::gettext::{Translated, translated};
use crate::hash::ObjectId;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::hook::{FeedPipe, RunHooksOpt, run_hooks_opt};
use crate::ident::{WantIdent, committer_ident_sufficiently_given, fmt_name};
use crate::lockfile::{LOCK_REPORT_ON_ERROR, LockFile};
use crate::notes_utils::NotesRewriteCfg;
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::pager::isatty;
use crate::path::{file_exists, interpolate_path, repo_git_path, safe_create_leading_directories, xdg_config_home};
use crate::pretty::{PrettyPrintContext, get_commit_format, repo_format_commit_message, repo_logmsg_reencode};
use crate::quote::{sq_dequote, sq_quote_buf};
use crate::read_cache::{COMMIT_LOCK, IndexState, REFRESH_QUIET, REFRESH_UNMERGED, SKIP_IF_UNCHANGED};
use crate::refs::{
    ActionOnErr, REF_ISSYMREF, REF_NO_DEREF, RESOLVE_REF_NO_RECURSE, RESOLVE_REF_READING, RefValue, get_main_ref_store,
};
use crate::repository::{
    Repository, git_path_merge_head, git_path_merge_labels, git_path_merge_mode, git_path_merge_msg,
    git_path_squash_msg, the_repository,
};
use crate::rerere::repo_rerere;
use crate::revision::{RevInfo, setup_revisions};
use crate::run_command::{ChildProcess, run_command};
use crate::strbuf::{
    addbuf_percentquote, commented_addf, complete_line, getdelim, getline, read_file, stripspace, trim, until_nul,
};
use crate::string_list::StringList;
use crate::trailer::TrailerIterator;
use crate::tree::{lookup_tree, parse_tree_indirect};
use crate::usage::{b, errno, strerror};
use crate::wrapper::{close, fopen_read, fopen_write, fopen_write_or_warn, getenv, open, unlink, write_in_full};
use crate::wt_status::{
    CommitWhence, has_uncommitted_changes, has_unstaged_changes, require_clean_work_tree, wt_status_append_cut_line,
    wt_status_locate_end,
};
use std::rc::Rc;

mod commit;
mod message;
mod opts;
mod pick;
mod run;
mod script;
mod todo;

use commit::*;
use message::*;
use pick::*;
use todo::*;

pub use commit::{AuthorScript, read_author_script};
pub use message::{
    add_squash_combination_header, add_squash_message_header, sequencer_format_revert_message,
    squash_subject_comment_len,
};
pub use opts::*;
pub use pick::REBASE_RESOLVEMSG;
pub use run::{
    RebaseOnto, complete_action, create_autostash, create_autostash_ref, sequencer_continue, sequencer_pick_revisions,
    sequencer_rollback, sequencer_skip,
};
pub use script::sequencer_make_script;
pub(crate) use todo::TODO_REPLACE_FIXUP_MSG;
pub use todo::{
    TODO_LIST_ABBREVIATE_CMDS, TODO_LIST_APPEND_TODO_HELP, TODO_LIST_KEEP_EMPTY, TODO_LIST_REAPPLY_CHERRY_PICKS,
    TODO_LIST_REBASE_COUSINS, TODO_LIST_REBASE_MERGES, TODO_LIST_ROOT_WITH_ONTO, TODO_LIST_SHORTEN_IDS,
    TODO_LIST_WARN_SKIPPED_CHERRY_PICKS, TodoItem, TodoList, write_update_refs_state,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReplayAction {
    Revert,
    Pick,
    InteractiveRebase,
}

/// Note that ordering matters in this enum. It is divided into several
/// sections that matter.  When adding new commands, make sure you add it in the
/// right section.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum TodoCommand {
    // commands that handle commits
    Pick,
    Revert,
    Edit,
    Reword,
    Fixup,
    Squash,
    // commands that do something else than handling a single commit
    Exec,
    Break,
    Label,
    Reset,
    Merge,
    UpdateRef,
    // commands that do nothing but are counted for reporting progress
    Noop,
    Drop,
    /// comments (not counted for reporting progress)
    Comment,
    /// a line that is not valid
    Invalid,
}

/// `todo_command_info`, without the comment.
const TODO_COMMANDS: [(TodoCommand, Option<u8>, &str); 14] = [
    (TodoCommand::Pick, Some(b'p'), "pick"),
    (TodoCommand::Revert, None, "revert"),
    (TodoCommand::Edit, Some(b'e'), "edit"),
    (TodoCommand::Reword, Some(b'r'), "reword"),
    (TodoCommand::Fixup, Some(b'f'), "fixup"),
    (TodoCommand::Squash, Some(b's'), "squash"),
    (TodoCommand::Exec, Some(b'x'), "exec"),
    (TodoCommand::Break, Some(b'b'), "break"),
    (TodoCommand::Label, Some(b'l'), "label"),
    (TodoCommand::Reset, Some(b't'), "reset"),
    (TodoCommand::Merge, Some(b'm'), "merge"),
    (TodoCommand::UpdateRef, Some(b'u'), "update-ref"),
    (TodoCommand::Noop, None, "noop"),
    (TodoCommand::Drop, Some(b'd'), "drop"),
];

/// Returns the length of the command if `bol` starts with it.
fn is_command(command: TodoCommand, bol: &[u8]) -> Option<usize> {
    let (_, nick, name) = TODO_COMMANDS[command as usize];
    let len = if bol.starts_with(name.as_bytes()) {
        name.len()
    } else if nick.is_some() && bol.first() == nick.as_ref() {
        1
    } else {
        return None;
    };
    matches!(bol.get(len), None | Some(b' ' | b'\t' | b'\n' | b'\r')).then_some(len)
}

/// The command at the start of `s` and its length.
pub fn sequencer_parse_todo_command(s: &[u8]) -> Option<(TodoCommand, usize)> {
    for (command, ..) in TODO_COMMANDS {
        if let Some(len) = is_command(command, s) {
            return Some((command, len));
        }
    }
    let comment = s.starts_with(&comment_line_str()) || matches!(s, [] | [b'\n', ..] | [b'\r', b'\n', ..]);
    comment.then_some((TodoCommand::Comment, 0))
}

fn git_path_todo_file() -> Vec<u8> {
    repo_git_path(the_repository(), "sequencer/todo")
}

/// Whether a cherry-pick or a revert of several commits is in progress.
pub fn sequencer_get_last_command(_r: &'static Repository) -> Option<ReplayAction> {
    let todo_file = git_path_todo_file();
    let mut buf = Vec::new();
    if read_file(&mut buf, &todo_file) < 0 {
        if !matches!(errno(), libc::ENOENT | libc::ENOTDIR) {
            error_errno!(raw "unable to open '{}'", b(&todo_file));
        }
        return None;
    }
    let start = buf.iter().position(|c| !b" \t\r\n".contains(c)).unwrap_or(buf.len());
    let bol = &buf[start..];
    let given = |command| is_command(command, bol).is_some_and(|len| matches!(bol.get(len), Some(b' ' | b'\t')));
    if given(TodoCommand::Pick) {
        Some(ReplayAction::Pick)
    } else if given(TodoCommand::Revert) {
        Some(ReplayAction::Revert)
    } else {
        None
    }
}

/// `struct update_ref_record`
#[derive(Clone, Copy, Debug)]
pub struct UpdateRefRecord {
    pub before: ObjectId,
    pub after: ObjectId,
}

/// The refs that the rebase in the worktree of `wt_dir` will update. If the file
/// is invalid, returns what was read of it as the error.
pub fn sequencer_get_update_refs_state(
    wt_dir: &[u8],
) -> Result<StringList<UpdateRefRecord>, StringList<UpdateRefRecord>> {
    let path = [wt_dir, b"/rebase-merge/update-refs"].concat();
    let mut refs = StringList::default();
    let Some(mut fp) = fopen_read(&path) else { return Ok(refs) };
    let (mut name, mut hash) = (Vec::new(), Vec::new());
    let algo = the_repository().hash_algo();
    while getline(&mut name, &mut fp) {
        let mut oid = || if getline(&mut hash, &mut fp) { get_oid_hex(&hash, algo) } else { None };
        let (Some(before), Some(after)) = (oid(), oid()) else {
            warning!("update-refs file at '{}' is invalid", b(&path));
            return Err(refs);
        };
        refs.insert(until_nul(&name).to_vec()).util = Some(UpdateRefRecord { before, after });
    }
    Ok(refs)
}

pub const SIGN_OFF_HEADER: &[u8] = b"Signed-off-by: ";

/// Do not add a sign-off that is already in the footer.
pub const APPEND_SIGNOFF_DEDUP: u32 = 1 << 0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Footer {
    None,
    Conforming,
    /// Conforming, and it has the sign-off.
    HasSob,
    /// Conforming, and it ends with the sign-off.
    EndsWithSob,
}

/// `has_conforming_footer()`: `msg` does not include the ignored part.
fn has_conforming_footer(msg: &[u8], sob: Option<&[u8]>) -> Footer {
    let mut iter = TrailerIterator::new(msg);
    let mut footer = Footer::None;
    while iter.advance() {
        footer = match footer {
            _ if sob.is_some_and(|sob| iter.raw.starts_with(sob)) => Footer::EndsWithSob,
            Footer::HasSob | Footer::EndsWithSob => Footer::HasSob,
            Footer::None | Footer::Conforming => Footer::Conforming,
        };
    }
    footer
}

/// `append_signoff()`: adds a sign-off of the committer before the last
/// `ignore_footer` bytes.
pub fn append_signoff(msgbuf: &mut Vec<u8>, ignore_footer: usize, flag: u32) {
    let no_dup_sob = flag & APPEND_SIGNOFF_DEDUP != 0;
    let mut sob = [SIGN_OFF_HEADER, &fmt_name(WantIdent::Committer)].concat();
    sob.push(b'\n');

    if ignore_footer == 0 {
        complete_line(msgbuf);
    }

    let len = msgbuf.len() - ignore_footer;
    // If the whole message buffer is equal to the sob, pretend that we
    // found a conforming footer with a matching sob
    let has_footer =
        if msgbuf[..len] == sob[..] { Footer::EndsWithSob } else { has_conforming_footer(&msgbuf[..len], Some(&sob)) };

    let mut added = Vec::new();
    if has_footer == Footer::None {
        if len == 0 {
            // The buffer is completely empty.  Leave foom for
            // the title and body to be filled in by the user.
            added.extend_from_slice(b"\n\n");
        } else if len == 1 || msgbuf[len - 2] != b'\n' {
            // Buffer contains a single newline.  Add another
            // so that we leave room for the title and body.
            // Or it ends with a single newline.  Add another
            // so that there is an empty line between the message
            // body and the sob.
            added.push(b'\n');
        }
        // else, the buffer already ends with two newlines.
    }

    if has_footer != Footer::EndsWithSob && (!no_dup_sob || has_footer != Footer::HasSob) {
        added.extend_from_slice(&sob);
    }
    msgbuf.splice(len..len, added);
}

fn rebase_path() -> Vec<u8> {
    repo_git_path(the_repository(), "rebase-merge")
}

fn git_path_seq_dir() -> Vec<u8> {
    repo_git_path(the_repository(), "sequencer")
}

/// A newline separated list of references to be deleted when the rebase ends.
fn rebase_path_refs_to_delete() -> Vec<u8> {
    repo_git_path(the_repository(), "rebase-merge/refs-to-delete")
}

pub fn git_path_commit_editmsg() -> Vec<u8> {
    repo_git_path(the_repository(), "COMMIT_EDITMSG")
}

fn get_dir(action: ReplayAction) -> Vec<u8> {
    if action == ReplayAction::InteractiveRebase { rebase_path() } else { git_path_seq_dir() }
}

/// Removes the state directory of `action`. Returns 0 on success.
pub fn sequencer_remove_state(action: ReplayAction) -> i32 {
    let mut ret = 0;
    let mut buf = Vec::new();
    if action == ReplayAction::InteractiveRebase && read_file(&mut buf, &rebase_path_refs_to_delete()) > 0 {
        let names = until_nul(&buf);
        for name in names.strip_suffix(b"\n").unwrap_or(names).split(|&c| c == b'\n') {
            if get_main_ref_store(the_repository()).delete_ref(Some(b"(rebase) cleanup"), name, None, 0) < 0 {
                warning!("could not delete '{}'", b(name));
                ret = -1;
            }
        }
    }

    let dir = get_dir(action);
    if remove_dir_recursively(&dir, 0) != 0 {
        ret = error!("could not remove '{}'", b(&dir));
    }
    ret
}

pub const READ_ONELINER_SKIP_IF_EMPTY: u32 = 1 << 0;
pub const READ_ONELINER_WARN_MISSING: u32 = 1 << 1;

/// Reads a file that contains a single line, without the end of the line, and
/// appends it to `buf`. Returns whether it was read. The callers take the
/// text for a string of C, so that a NUL ends it.
pub fn read_oneliner(buf: &mut Vec<u8>, path: &[u8], flags: u32) -> bool {
    let orig_len = buf.len();
    if read_file(buf, path) < 0 {
        if flags & READ_ONELINER_WARN_MISSING != 0 || !matches!(errno(), libc::ENOENT | libc::ENOTDIR) {
            warning_errno!("could not read '{}'", b(path));
        }
        return false;
    }
    if buf.len() > orig_len && buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.len() > orig_len && buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    let found = flags & READ_ONELINER_SKIP_IF_EMPTY == 0 || buf.len() != orig_len;
    buf.truncate(until_nul(buf).len());
    found
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CommitMsgCleanupMode {
    #[default]
    Space,
    None,
    Scissors,
    All,
}

pub fn get_cleanup_mode(cleanup_arg: Option<&[u8]>, use_editor: bool) -> CommitMsgCleanupMode {
    match cleanup_arg {
        None | Some(b"default") => {
            if use_editor {
                CommitMsgCleanupMode::All
            } else {
                CommitMsgCleanupMode::Space
            }
        }
        Some(b"verbatim") => CommitMsgCleanupMode::None,
        Some(b"whitespace") => CommitMsgCleanupMode::Space,
        Some(b"strip") => CommitMsgCleanupMode::All,
        Some(b"scissors") => {
            if use_editor {
                CommitMsgCleanupMode::Scissors
            } else {
                CommitMsgCleanupMode::Space
            }
        }
        Some(arg) => die!("Invalid cleanup mode {}", b(arg)),
    }
}

/// Adds the conflicting paths of the index to a commit message as a comment.
pub fn append_conflicts_hint(istate: &IndexState, msgbuf: &mut Vec<u8>, cleanup_mode: CommitMsgCleanupMode) {
    let comment = comment_line_str();
    if cleanup_mode == CommitMsgCleanupMode::Scissors {
        msgbuf.push(b'\n');
        wt_status_append_cut_line(msgbuf);
        msgbuf.extend_from_slice(&comment);
    }

    msgbuf.push(b'\n');
    commented_addf(msgbuf, &comment, format_args!("Conflicts:\n"));
    let entries = istate.entries();
    let mut last: Option<&[u8]> = None;
    for ce in entries.iter().filter(|ce| ce.stage() != 0) {
        if last != Some(ce.name()) {
            commented_addf(msgbuf, &comment, format_args!("\t{}\n", b(ce.name())));
            last = Some(ce.name());
        }
    }
}

/// Check if the rest is just whitespace and Signed-off-by's.
fn rest_is_empty(rest: &[u8]) -> bool {
    rest.split(|&c| c == b'\n').all(|line| line.starts_with(SIGN_OFF_HEADER) || line.iter().all(|&c| isspace(c)))
}

pub fn cleanup_message(msgbuf: &mut Vec<u8>, cleanup_mode: CommitMsgCleanupMode, verbose: bool) {
    // Truncate the message just before the diff, if any.
    if verbose || cleanup_mode == CommitMsgCleanupMode::Scissors {
        msgbuf.truncate(wt_status_locate_end(msgbuf));
    }
    if cleanup_mode != CommitMsgCleanupMode::None {
        stripspace_for(msgbuf, cleanup_mode);
    }
}

fn stripspace_for(msgbuf: &mut Vec<u8>, cleanup_mode: CommitMsgCleanupMode) {
    let comment = comment_line_str();
    stripspace(msgbuf, (cleanup_mode == CommitMsgCleanupMode::All).then_some(&comment));
}

/// Find out if the message contains only whitespace and
/// Signed-off-by lines.
pub fn message_is_empty(msg: &[u8], cleanup_mode: CommitMsgCleanupMode) -> bool {
    if cleanup_mode == CommitMsgCleanupMode::None && !msg.is_empty() {
        return false;
    }
    rest_is_empty(msg)
}

/// See if the user edited the message in the editor or left what
/// was in the template intact
pub fn template_untouched(msg: &[u8], template_file: Option<&[u8]>, cleanup_mode: CommitMsgCleanupMode) -> bool {
    if cleanup_mode == CommitMsgCleanupMode::None && !msg.is_empty() {
        return false;
    }
    let Some(template_file) = template_file else { return false };
    let mut tmpl = Vec::new();
    if read_file(&mut tmpl, template_file) <= 0 {
        return false;
    }
    stripspace_for(&mut tmpl, cleanup_mode);
    rest_is_empty(msg.strip_prefix(until_nul(&tmpl)).unwrap_or(msg))
}

/// Moves HEAD from `old_head` to `new_head`. The reflog gets the first line of
/// `msg` after `action`.
pub fn update_head_with_reflog(
    old_head: Option<CommitRef>,
    new_head: &ObjectId,
    action: Option<&[u8]>,
    msg: &[u8],
    err: &mut Vec<u8>,
) -> bool {
    let mut sb = Vec::new();
    if let Some(action) = action {
        sb.extend_from_slice(action);
        sb.extend_from_slice(b": ");
    }
    sb.extend_from_slice(msg.split(|&c| c == b'\n').next().unwrap_or_default());
    sb.push(b'\n');

    let r = the_repository();
    let null = r.hash_algo().null_oid();
    let old = old_head.map_or(null, |head| head.object.oid);
    let mut transaction = get_main_ref_store(r).transaction_begin(0);
    transaction
        .update(b"HEAD", Some(RefValue::Oid(new_head)), Some(RefValue::Oid(&old)), 0, Some(&sb), err)
        .and_then(|()| transaction.commit(err))
        .is_ok()
}

fn run_rewrite_hook(oldoid: &ObjectId, newoid: &ObjectId) -> i32 {
    let line = Rc::new(format!("{oldoid} {newoid}\n"));
    let feed_pipe = move || -> FeedPipe<'static> {
        let line = line.clone();
        Box::new(move |fd| {
            if !write_in_full(fd, line.as_bytes()) && errno() != libc::EPIPE {
                return -1;
            }
            1 // done writing
        })
    };
    let mut opt = RunHooksOpt { feed_pipe: Some(Box::new(feed_pipe)), ..RunHooksOpt::default() };
    opt.args.push(b"amend".to_vec());
    run_hooks_opt(Some(the_repository()), "post-rewrite", opt)
}

/// Copies the notes and runs the hook after `git commit --amend`.
pub fn commit_post_rewrite(r: &'static Repository, old_head: CommitRef, new_head: &ObjectId) {
    if let Some(mut cfg) = NotesRewriteCfg::new(b"amend") {
        cfg.copy_note(&old_head.object.oid, new_head);
        cfg.finish(r, b"Notes added by 'git commit --amend'");
    }
    run_rewrite_hook(&old_head.object.oid, new_head);
}

/// `refs_delete_ref()` of a ref like `CHERRY_PICK_HEAD`. Returns 0 on success.
fn remove_pseudoref(r: &'static Repository, name: &[u8]) -> i32 {
    get_main_ref_store(r).delete_ref(Some(b""), name, None, REF_NO_DEREF)
}

const IMPLICIT_IDENT_ADVICE_NOCONFIG: &str = "Your name and email address were configured automatically based
on your username and hostname. Please check that they are accurate.
You can suppress this message by setting them explicitly. Run the
following command and follow the instructions in your editor to edit
your configuration file:

    git config --global --edit

After doing this, you may fix the identity used for this commit with:

    git commit --amend --reset-author
";

const IMPLICIT_IDENT_ADVICE_CONFIG: &str = "Your name and email address were configured automatically based
on your username and hostname. Please check that they are accurate.
You can suppress this message by setting them explicitly:

    git config --global user.name \"Your Name\"
    git config --global user.email you@example.com

After doing this, you may fix the identity used for this commit with:

    git commit --amend --reset-author
";

fn implicit_ident_advice() -> Translated {
    let exists = |path: Option<Vec<u8>>| path.is_some_and(|path| file_exists(&path));
    if exists(interpolate_path(b"~/.gitconfig", false)) || exists(xdg_config_home("config")) {
        translated(IMPLICIT_IDENT_ADVICE_CONFIG)
    } else {
        translated(IMPLICIT_IDENT_ADVICE_NOCONFIG)
    }
}

pub const SUMMARY_INITIAL_COMMIT: u32 = 1 << 0;
pub const SUMMARY_SHOW_AUTHOR_DATE: u32 = 1 << 1;

/// Shows what `git commit` has just committed.
pub fn print_commit_summary(r: &'static Repository, prefix: Option<&[u8]>, oid: &ObjectId, flags: u32) {
    let Some(commit) = lookup_commit(r, oid) else { die!("couldn't look up newly created commit") };
    if commit.parse(r) != 0 {
        die!("could not parse newly created commit");
    }

    let pctx = PrettyPrintContext::default();
    let expand = |fmt: &[u8]| {
        let mut sb = Vec::new();
        repo_format_commit_message(r, commit, fmt, &mut sb, &pctx);
        sb
    };
    let mut format = b"format:%h] %s".to_vec();
    let author_ident = expand(b"%an <%ae>");
    let committer_ident = expand(b"%cn <%ce>");
    if author_ident != committer_ident {
        format.extend_from_slice(b"\n Author: ");
        addbuf_percentquote(&mut format, &author_ident);
    }
    if flags & SUMMARY_SHOW_AUTHOR_DATE != 0 {
        format.extend_from_slice(b"\n Date: ");
        addbuf_percentquote(&mut format, &expand(b"%ad"));
    }
    if !committer_ident_sufficiently_given() {
        format.extend_from_slice(b"\n Committer: ");
        addbuf_percentquote(&mut format, &committer_ident);
        if advice_enabled(Advice::ImplicitIdentity) {
            format.push(b'\n');
            format.extend_from_slice(&implicit_ident_advice().0);
        }
    }

    let mut rev = RevInfo::new(r, prefix);
    setup_revisions(Vec::new(), &mut rev, None);

    rev.diff = true;
    rev.diffopt.output_format = DIFF_FORMAT_SHORTSTAT | DIFF_FORMAT_SUMMARY;

    rev.verbose_header = true;
    rev.show_root_diff = true;
    get_commit_format(Some(&format), &mut rev);
    rev.always_show_header = false;
    rev.diffopt.detect_rename = DIFF_DETECT_RENAME;
    diff_setup_done(&mut rev.diffopt);

    let Ok(head) = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", 0) else {
        die!("unable to resolve HEAD after creating commit");
    };
    let head = match head.name.as_slice() {
        b"HEAD" => tr!("detached HEAD"),
        name => Translated(name.strip_prefix(b"refs/heads/").unwrap_or(name).to_vec()),
    };
    printf!("[{}{} ", head, if flags & SUMMARY_INITIAL_COMMIT != 0 { tr!(" (root-commit)") } else { tr!("") });

    if !rev.log_tree_commit(commit) {
        rev.always_show_header = true;
        rev.use_terminator = true;
        rev.log_tree_commit(commit);
    }
}

fn have_finished_the_last_pick() -> bool {
    let todo_path = git_path_todo_file();
    let mut buf = Vec::new();
    if read_file(&mut buf, &todo_path) < 0 {
        if errno() != libc::ENOENT {
            error_errno!(raw "unable to open '{}'", b(&todo_path));
        }
        return false;
    }
    // If there is only one line then we are done
    let buf = until_nul(&buf);
    buf.iter().position(|&c| c == b'\n').is_none_or(|eol| eol + 1 == buf.len())
}

/// Forgets the cherry-pick or revert that a commit has concluded.
pub fn sequencer_post_commit_cleanup(r: &'static Repository, verbose: bool) {
    let refs = get_main_ref_store(r);
    let mut action = None;

    if refs.ref_exists(b"CHERRY_PICK_HEAD") {
        if refs.delete_ref(Some(b""), b"CHERRY_PICK_HEAD", None, REF_NO_DEREF) == 0 && verbose {
            warning!("cancelling a cherry picking in progress");
        }
        action = Some(ReplayAction::Pick);
    }

    if refs.ref_exists(b"REVERT_HEAD") {
        if refs.delete_ref(Some(b""), b"REVERT_HEAD", None, REF_NO_DEREF) == 0 && verbose {
            warning!("cancelling a revert in progress");
        }
        action = Some(ReplayAction::Revert);
    }

    refs.delete_ref(Some(b""), b"AUTO_MERGE", None, REF_NO_DEREF);

    if let Some(action) = action
        && have_finished_the_last_pick()
    {
        sequencer_remove_state(action);
    }
}

/// `enum stash_apply_result`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StashApplyResult {
    Error = -1,
    Clean = 0,
    Conflict = 1,
}

/// How the sides of a conflict are called when an autostash is applied.
#[derive(Clone, Copy, Default)]
pub struct StashLabels<'a> {
    pub ours: Option<&'a [u8]>,
    pub theirs: Option<&'a [u8]>,
    pub base: Option<&'a [u8]>,
}

fn do_stash_apply(stash_oid: &[u8], labels: StashLabels<'_>) -> StashApplyResult {
    let mut child = ChildProcess { git_cmd: true, no_stdout: true, no_stderr: true, ..ChildProcess::default() };
    child.args(["stash", "apply"]);
    for (name, label) in
        [("--label-ours=", labels.ours), ("--label-theirs=", labels.theirs), ("--label-base=", labels.base)]
    {
        if let Some(label) = label {
            child.arg([name.as_bytes(), label].concat());
        }
    }
    child.arg(stash_oid);
    match run_command(&mut child) {
        0 => StashApplyResult::Clean,
        1 => StashApplyResult::Conflict,
        _ => StashApplyResult::Error,
    }
}

fn apply_save_autostash_oid(
    stash_oid: &[u8],
    attempt_apply: bool,
    labels: StashLabels<'_>,
    stash_msg: Option<&[u8]>,
) -> StashApplyResult {
    let mut ret = StashApplyResult::Clean;
    if attempt_apply {
        ret = do_stash_apply(stash_oid, labels);
        if ret == StashApplyResult::Clean {
            eprintf!(_("Applied autostash.\n"));
            return ret;
        }
    }

    let mut store = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    store.args(["stash", "store", "-m"]).arg(stash_msg.unwrap_or(b"autostash")).arg("-q").arg(stash_oid);
    if run_command(&mut store) != 0 {
        error!("cannot store {}", b(stash_oid));
        ret = StashApplyResult::Error;
    } else if attempt_apply && ret == StashApplyResult::Conflict {
        eprintf!(_("Your local changes are stashed, however applying them\n\
             resulted in conflicts.  You can either resolve the conflicts\n\
             and then discard the stash with \"git stash drop\", or, if you\n\
             do not want to resolve them now, run \"git reset --hard\" and\n\
             apply the local changes later by running \"git stash pop\".\n"));
    } else if attempt_apply {
        error!("could not apply autostash; your changes are safe in the stash");
        ret = StashApplyResult::Error;
    } else {
        eprintf!(_("Autostash exists; creating a new stash entry.\n\
             Your changes are safe in the stash.\n\
             You can run \"git stash pop\" or \"git stash drop\" at any time.\n"));
    }
    ret
}

fn apply_save_autostash(path: &[u8], attempt_apply: bool) -> StashApplyResult {
    let mut stash_oid = Vec::new();
    if !read_oneliner(&mut stash_oid, path, READ_ONELINER_SKIP_IF_EMPTY) {
        return StashApplyResult::Clean;
    }
    trim(&mut stash_oid);
    let ret = apply_save_autostash_oid(&stash_oid, attempt_apply, StashLabels::default(), None);
    unlink(path);
    ret
}

pub fn save_autostash(path: &[u8]) -> StashApplyResult {
    apply_save_autostash(path, false)
}

pub fn apply_autostash(path: &[u8]) -> StashApplyResult {
    apply_save_autostash(path, true)
}

pub fn apply_autostash_oid(stash_oid: &[u8]) -> StashApplyResult {
    apply_save_autostash_oid(stash_oid, true, StashLabels::default(), None)
}

fn apply_save_autostash_ref(
    r: &'static Repository,
    refname: &[u8],
    attempt_apply: bool,
    labels: StashLabels<'_>,
    stash_msg: Option<&[u8]>,
) -> StashApplyResult {
    let refs = get_main_ref_store(r);
    if !refs.ref_exists(refname) {
        return StashApplyResult::Clean;
    }
    let Ok(stash) = refs.resolve_ref_unsafe(refname, RESOLVE_REF_READING) else { return StashApplyResult::Error };
    if stash.flags & REF_ISSYMREF != 0 {
        error!("autostash reference is a symref");
        return StashApplyResult::Error;
    }

    let ret = apply_save_autostash_oid(stash.oid.to_string().as_bytes(), attempt_apply, labels, stash_msg);
    refs.delete_ref(Some(b""), refname, Some(&stash.oid), REF_NO_DEREF);
    ret
}

pub fn save_autostash_ref(r: &'static Repository, refname: &[u8]) -> StashApplyResult {
    apply_save_autostash_ref(r, refname, false, StashLabels::default(), None)
}

pub fn apply_autostash_ref(
    r: &'static Repository,
    refname: &[u8],
    labels: StashLabels<'_>,
    stash_msg: Option<&[u8]>,
) -> StashApplyResult {
    apply_save_autostash_ref(r, refname, true, labels, stash_msg)
}

/// Whether a commit would conclude a cherry-pick, and of what kind.
pub fn sequencer_determine_whence(r: &'static Repository) -> Option<CommitWhence> {
    if !get_main_ref_store(r).ref_exists(b"CHERRY_PICK_HEAD") {
        return None;
    }
    // Upstream also looks for the directory of the sequencer to set
    // FROM_CHERRY_PICK_MULTI, but then always overwrites that value.
    if file_exists(&rebase_path())
        && let Some(rebase_head) = repo_get_oid(r, b"REBASE_HEAD")
        && repo_get_oid(r, b"CHERRY_PICK_HEAD") == Some(rebase_head)
    {
        return Some(CommitWhence::FromRebasePick);
    }
    Some(CommitWhence::FromCherryPickSingle)
}
