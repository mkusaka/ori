//! Commits the result of a pick, with or without running `git commit`.

use super::*;
use crate::commit::{commit_tree_extended, find_commit_header, find_commit_subject, read_commit_extra_headers};
use crate::config::git_config_append_parameter;
use crate::hook::hook_exists;
use crate::ident::{IDENT_STRICT, fmt_ident, reset_ident_date, split_ident_line};
use crate::run_command::pipe_command;

const CONFIG_DATA_ENVIRONMENT: &str = "GIT_CONFIG_PARAMETERS";

pub(super) const ALLOW_EMPTY: u32 = 1 << 0;
pub(super) const EDIT_MSG: u32 = 1 << 1;
pub(super) const AMEND_MSG: u32 = 1 << 2;
pub(super) const CLEANUP_MSG: u32 = 1 << 3;
pub(super) const VERIFY_MSG: u32 = 1 << 4;
pub(super) const CREATE_ROOT_COMMIT: u32 = 1 << 5;

/// Adds a part of a line to a quoted string, up to the end of the line or
/// `end`, and returns the rest.
fn quote_until<'a>(buf: &mut Vec<u8>, mut message: &'a [u8], end: &[u8]) -> &'a [u8] {
    while let Some((&c, rest)) = message.split_first() {
        if matches!(c, b'\n' | b'\r') {
            break;
        }
        if !end.is_empty()
            && let Some(rest) = message.strip_prefix(end)
        {
            return rest;
        }
        if c == b'\'' {
            buf.extend_from_slice(b"'\\''");
        } else {
            buf.push(c);
        }
        message = rest;
    }
    message
}

pub(super) fn write_author_script(message: &[u8]) -> i32 {
    let mut rest = until_nul(message);
    let author = loop {
        if let Some(author) = rest.strip_prefix(b"author ") {
            break author;
        }
        let eol = rest.iter().position(|&c| c == b'\n');
        match eol {
            Some(eol) if eol > 0 => rest = &rest[eol + 1..],
            _ => {
                // Missing 'author' line?
                unlink(&rebase_path_author_script());
                return 0;
            }
        }
    };

    let mut buf = b"GIT_AUTHOR_NAME='".to_vec();
    let rest = quote_until(&mut buf, author, b" <");
    buf.extend_from_slice(b"'\nGIT_AUTHOR_EMAIL='");
    let rest = quote_until(&mut buf, rest, b"> ");
    buf.extend_from_slice(b"'\nGIT_AUTHOR_DATE='@");
    quote_until(&mut buf, rest, b"");
    buf.push(b'\'');
    write_message(&buf, &rebase_path_author_script(), true)
}

/// Take a series of KEY='VALUE' lines where VALUE part is
/// sq-quoted.
fn parse_key_value_squoted(mut buf: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut list = Vec::new();
    while !buf.is_empty() {
        let Some(eq) = buf.iter().position(|&c| c == b'=') else {
            error!("no key present in '{}'", b(buf.split(|&c| c == b'\n').next().unwrap_or_default()));
            return None;
        };
        let key = &buf[..eq];
        let value = &buf[eq + 1..];
        let eol = value.iter().position(|&c| c == b'\n');
        buf = eol.map_or(&[][..], |eol| &value[eol + 1..]);
        let Some(value) = sq_dequote(&value[..eol.unwrap_or(value.len())]) else {
            error!("unable to dequote value of '{}'", b(key));
            return None;
        };
        list.push((key.to_vec(), value));
    }
    Some(list)
}

/// The identity of an author as in an "author-script" file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorScript {
    pub name: Vec<u8>,
    pub email: Vec<u8>,
    pub date: Vec<u8>,
}

/// Reads and parses the state directory's "author-script" file.
/// Returns an error if the file could not be parsed, and `None` if it is
/// missing and that is allowed.
///
/// The author script is of the format:
///
/// ```text
/// GIT_AUTHOR_NAME='$author_name'
/// GIT_AUTHOR_EMAIL='$author_email'
/// GIT_AUTHOR_DATE='$author_date'
/// ```
///
/// where $author_name, $author_email and $author_date are quoted. We are strict
/// with our parsing, as the file was meant to be eval'd in the now-removed
/// git-am.sh/git-rebase--interactive.sh scripts, and thus if the file differs
/// from what this function expects, it is better to bail out than to do
/// something that the user does not expect.
#[allow(clippy::result_unit_err, reason = "errors have already been printed")]
pub fn read_author_script(path: &[u8], allow_missing: bool) -> Result<Option<AuthorScript>, ()> {
    let mut buf = Vec::new();
    if read_file(&mut buf, path) <= 0 {
        if errno() == libc::ENOENT && allow_missing {
            return Ok(None);
        }
        error_errno!("could not open '{}' for reading", b(path));
        return Err(());
    }

    const NAMES: [&str; 3] = ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_AUTHOR_DATE"];
    let mut values = [None, None, None];
    let mut failed = false;
    for (key, value) in parse_key_value_squoted(until_nul(&buf)).ok_or(())? {
        match NAMES.iter().position(|name| name.as_bytes() == key) {
            Some(i) if values[i].is_some() => {
                match i {
                    0 => error!("'GIT_AUTHOR_NAME' already given"),
                    1 => error!("'GIT_AUTHOR_EMAIL' already given"),
                    _ => error!("'GIT_AUTHOR_DATE' already given"),
                };
                failed = true;
            }
            Some(i) => values[i] = Some(value),
            None => {
                error!("unknown variable '{}'", b(&key));
                failed = true;
            }
        }
    }
    if values[0].is_none() {
        error!("missing 'GIT_AUTHOR_NAME'");
    }
    if values[1].is_none() {
        error!("missing 'GIT_AUTHOR_EMAIL'");
    }
    if values[2].is_none() {
        error!("missing 'GIT_AUTHOR_DATE'");
    }
    match values {
        [Some(name), Some(email), Some(date)] if !failed => Ok(Some(AuthorScript { name, email, date })),
        _ => Err(()),
    }
}

/// Read a GIT_AUTHOR_NAME, GIT_AUTHOR_EMAIL AND GIT_AUTHOR_DATE from a
/// file with shell quoting into the environment of a command. Returns the date,
/// or `None` on error.
pub(super) fn read_env_script(env: &mut Vec<Vec<u8>>) -> Option<Vec<u8>> {
    let author = read_author_script(&rebase_path_author_script(), false).ok()??;
    env.push([b"GIT_AUTHOR_NAME=", &author.name[..]].concat());
    env.push([b"GIT_AUTHOR_EMAIL=", &author.email[..]].concat());
    env.push([b"GIT_AUTHOR_DATE=", &author.date[..]].concat());
    Some(author.date)
}

/// Sets the dates that the options ask for. `author_date` is that of the author
/// script, which has been read if it is needed.
pub(super) fn push_date_env(env: &mut Vec<Vec<u8>>, opts: &ReplayOpts, author_date: Option<&[u8]>) {
    if opts.committer_date_is_author_date {
        let date = if opts.ignore_date {
            b""
        } else {
            // If GIT_AUTHOR_DATE is missing we should have already errored out when
            // reading the script
            author_date.unwrap_or_else(|| BUG!("GIT_AUTHOR_DATE missing from author script"))
        };
        env.push([b"GIT_COMMITTER_DATE=", date].concat());
    }
    if opts.ignore_date {
        env.push(b"GIT_AUTHOR_DATE=".to_vec());
    }
}

pub(super) fn get_author(message: &[u8]) -> Option<Vec<u8>> {
    find_commit_header(message, "author").map(<[u8]>::to_vec)
}

pub(super) fn error_staged_changes(opts: &ReplayOpts) -> i32 {
    let gpg_opt = opts.gpg_sign_opt_quoted();
    error!(
        "you have staged changes in your working tree\n\
         If these changes are meant to be squashed into the previous commit, run:\n\
         \n  git commit --amend {}\n\n\
         If they are meant to go into a new commit, run:\n\
         \n  git commit {}\n\n\
         In both cases, once you're done, continue with:\n\
         \n  git rebase --continue\n",
        b(&gpg_opt),
        b(&gpg_opt)
    )
}

fn run_command_silent_on_success(cmd: &mut ChildProcess) -> i32 {
    let mut buf = Vec::new();
    cmd.stdout_to_stderr = true;
    let rc = pipe_command(cmd, None, None, Some((&mut buf, 0)));
    if rc != 0 {
        eprintf!("{}", b(until_nul(&buf)));
    }
    rc
}

/// Don't let the commands we spawn run auto maintenance. It would race
/// us for MERGE_RR.lock or delete packs we still have open. Our caller
/// runs it once the sequence is done.
pub(super) fn disable_auto_maintenance(opts: &mut ReplayOpts, cmd: &mut ChildProcess) {
    let parameters = opts.ctx.config_parameters.get_or_insert_with(|| {
        let mut buf = getenv(CONFIG_DATA_ENVIRONMENT).unwrap_or_default();
        git_config_append_parameter(&mut buf, b"maintenance.auto", Some(b"false"));
        buf
    });
    cmd.env([CONFIG_DATA_ENVIRONMENT.as_bytes(), b"=", parameters].concat());
}

/// If we are cherry-pick, and if the merge did not result in
/// hand-editing, we will hit this commit and inherit the original
/// author date and name.
///
/// If we are revert, or if our cherry-pick results in a hand merge,
/// we had better say that the current user is responsible for that.
///
/// An exception is when run_git_commit() is called during an
/// interactive rebase: in that case, we will want to retain the
/// author metadata.
pub(super) fn run_git_commit(defmsg: Option<&[u8]>, reflog_action: &[u8], opts: &mut ReplayOpts, flags: u32) -> i32 {
    let mut cmd = ChildProcess { git_cmd: true, close_odb: Some(the_repository()), ..ChildProcess::default() };
    let mut author_date = None;

    if opts.is_rebase_i()
        && ((opts.committer_date_is_author_date && !opts.ignore_date) || !(defmsg.is_none() && flags & AMEND_MSG != 0))
    {
        author_date = read_env_script(&mut cmd.env);
        if author_date.is_none() {
            return error_staged_changes(opts);
        }
    }

    cmd.env([b"GIT_REFLOG_ACTION=", reflog_action].concat());
    push_date_env(&mut cmd.env, opts, author_date.as_deref());
    disable_auto_maintenance(opts, &mut cmd);

    cmd.arg("commit");

    if flags & VERIFY_MSG == 0 {
        cmd.arg("-n");
    }
    if flags & AMEND_MSG != 0 {
        cmd.arg("--amend");
    }
    match &opts.gpg_sign {
        Some(key) => cmd.arg([b"-S", &key[..]].concat()),
        None => cmd.arg("--no-gpg-sign"),
    };
    if let Some(defmsg) = defmsg {
        cmd.arg("-F").arg(defmsg);
    } else if flags & EDIT_MSG == 0 {
        cmd.args(["-C", "HEAD"]);
    }
    if flags & CLEANUP_MSG != 0 {
        cmd.arg("--cleanup=strip");
    }
    if flags & EDIT_MSG != 0 {
        cmd.arg("-e");
    } else if flags & CLEANUP_MSG == 0 && !opts.signoff && !opts.record_origin && !opts.explicit_cleanup {
        cmd.arg("--cleanup=verbatim");
    }

    if flags & ALLOW_EMPTY != 0 {
        cmd.arg("--allow-empty");
    }

    if flags & EDIT_MSG == 0 {
        cmd.arg("--allow-empty-message");
    }

    if opts.is_rebase_i() && flags & EDIT_MSG == 0 {
        run_command_silent_on_success(&mut cmd)
    } else {
        run_command(&mut cmd)
    }
}

fn run_prepare_commit_msg_hook(r: &'static Repository, msg: &[u8], commit: Option<&[u8]>) -> i32 {
    let name = git_path_commit_editmsg();
    if write_message(msg, &name, false) != 0 {
        return -1;
    }

    let mut args = vec![&name[..]];
    match commit {
        Some(commit) => args.extend([b"commit", commit]),
        None => args.push(b"message"),
    }
    if run_commit_hook(false, r.index_file(), None, "prepare-commit-msg", &args) != 0 {
        return error!("'prepare-commit-msg' hook failed");
    }
    0
}

/// `None` in the result is for an unborn branch.
pub(super) fn parse_head(r: &'static Repository) -> Result<Option<CommitRef>, ()> {
    let Some(oid) = repo_get_oid(r, b"HEAD") else { return Ok(None) };
    let Some(head) = lookup_commit_reference(r, &oid) else {
        error!("could not parse HEAD");
        return Err(());
    };
    if oid != head.object.oid {
        warning!("HEAD {} is not a commit!", oid);
    }
    if head.parse(r) != 0 {
        error!("could not parse HEAD commit");
        return Err(());
    }
    Ok(Some(head))
}

/// Try to commit without forking 'git commit'. In some cases we need
/// to run 'git commit' to display an error message
///
/// The error is
///  -1 - error unable to commit
///   1 - run 'git commit'
fn try_to_commit(
    r: &'static Repository,
    msg: Option<Vec<u8>>,
    author: Option<&[u8]>,
    reflog_action: &[u8],
    opts: &ReplayOpts,
    flags: u32,
) -> Result<ObjectId, i32> {
    let current_head = parse_head(r).map_err(|()| -1)?;
    let mut author = author.map(<[u8]>::to_vec);
    let mut parents = Vec::new();
    let mut extra = Vec::new();
    let mut hook_commit = None;
    let amended = current_head.filter(|_| flags & AMEND_MSG != 0);
    if flags & AMEND_MSG != 0 && amended.is_none() {
        return Err(error!("could not parse HEAD"));
    }
    let mut msg = msg;

    if let Some(head) = amended {
        let message = commit_message_in_output_encoding(r, head);
        if msg.is_none() {
            msg = Some(find_commit_subject(&message).0.to_vec());
            hook_commit = Some(&b"HEAD"[..]);
        }
        author = get_author(&message);
        if author.is_none() {
            return Err(error!("unable to parse commit author"));
        }
        parents.extend(list_iter(head.parents()));
        extra = read_commit_extra_headers(r, head, &["gpgsig", "gpgsig-sha256"]);
    } else if flags & CREATE_ROOT_COMMIT == 0 {
        parents.extend(current_head);
    }
    let Some(mut msg) = msg else { return Err(error!("could not parse HEAD")) };

    let Ok(tree) = r.index().write_as_tree(r.index_file(), 0, None) else {
        return Err(error!("git write-tree failed to write a tree"));
    };

    if flags & ALLOW_EMPTY == 0 {
        let mut first_parent = current_head;

        if let Some(head) = amended {
            first_parent = list_iter(head.parents()).next();
            if first_parent.is_some_and(|parent| parent.parse(r) != 0) {
                return Err(error!("could not parse HEAD commit"));
            }
        }
        let parent_tree = match first_parent {
            Some(parent) => parent.tree_oid(r),
            None => Some(*r.hash_algo().empty_tree()),
        };
        if parent_tree == Some(tree) {
            return Err(1); // run 'git commit' to display error message
        }
    }

    if hook_exists(Some(r), "prepare-commit-msg") {
        let res = run_prepare_commit_msg_hook(r, &msg, hook_commit);
        if res != 0 {
            return Err(res);
        }
        let path = git_path_commit_editmsg();
        // As in C, the message of an amended commit is still in the buffer.
        if hook_commit.is_none() {
            msg.clear();
        }
        if read_file(&mut msg, &path) < 0 {
            return Err(error_errno!("unable to read commit message from '{}'", b(&path)));
        }
    }

    let cleanup = if flags & CLEANUP_MSG != 0 {
        CommitMsgCleanupMode::All
    } else if (opts.signoff || opts.record_origin) && !opts.explicit_cleanup {
        CommitMsgCleanupMode::Space
    } else {
        opts.default_msg_cleanup
    };

    if cleanup != CommitMsgCleanupMode::None {
        stripspace_for(&mut msg, cleanup);
    }
    if flags & EDIT_MSG != 0 && message_is_empty(&msg, cleanup) {
        return Err(1); // run 'git commit' to display error message
    }

    let ident = author.as_deref().unwrap_or_default();
    let mut committer = None;
    reset_ident_date_unless_kept(opts);
    if opts.committer_date_is_author_date {
        let mut date = None;
        if !opts.ignore_date {
            let Some(id) = split_ident_line(ident) else {
                return Err(error!("invalid author identity '{}'", b(ident)));
            };
            let Some((time, tz)) = id.date else {
                return Err(error!("corrupt author: missing date information"));
            };
            date = Some([b"@", time, b" ", tz].concat());
        }
        committer = Some(fmt_ident(
            getenv("GIT_COMMITTER_NAME").as_deref(),
            getenv("GIT_COMMITTER_EMAIL").as_deref(),
            WantIdent::Committer,
            date.as_deref(),
            IDENT_STRICT,
        ));
    }

    if opts.ignore_date {
        let Some(id) = split_ident_line(ident) else {
            error!("invalid author identity '{}'", b(ident));
            // Upstream goes on as if there was a commit; it has no name for it.
            return Err(-1);
        };
        author = Some(fmt_ident(Some(id.name), Some(id.mail), WantIdent::Author, None, IDENT_STRICT));
    }

    let Some(oid) = commit_tree_extended(
        &msg,
        &tree,
        list_from(parents),
        author.as_deref(),
        committer.as_deref(),
        opts.gpg_sign.as_deref(),
        &extra,
    ) else {
        return Err(error!("failed to write commit object"));
    };

    let mut err = Vec::new();
    if !update_head_with_reflog(current_head, &oid, Some(reflog_action), &msg, &mut err) {
        return Err(error!("{}", b(&err)));
    }

    run_commit_hook(false, r.index_file(), None, "post-commit", &[]);
    if let Some(head) = amended {
        commit_post_rewrite(r, head, &oid);
    }
    Ok(oid)
}

/// A new date is used unless the committer date is that of the author.
fn reset_ident_date_unless_kept(opts: &ReplayOpts) {
    if !opts.committer_date_is_author_date || opts.ignore_date {
        reset_ident_date();
    }
}

pub(super) fn write_rebase_head(oid: &ObjectId) -> i32 {
    let refs = get_main_ref_store(the_repository());
    if refs.update_ref(Some(b"rebase"), b"REBASE_HEAD", oid, None, REF_NO_DEREF, ActionOnErr::Msg) != 0 {
        return error!("could not update {}", "REBASE_HEAD");
    }
    0
}

pub(super) fn do_commit(
    r: &'static Repository,
    msg_file: Option<&[u8]>,
    author: Option<&[u8]>,
    reflog_action: &[u8],
    opts: &mut ReplayOpts,
    flags: u32,
    oid: &ObjectId,
) -> i32 {
    if flags & (EDIT_MSG | VERIFY_MSG) == 0 {
        let mut msg = None;
        if let Some(msg_file) = msg_file
            && read_file(msg.insert(Vec::new()), msg_file) < 0
        {
            return error_errno!("unable to read commit message from '{}'", b(msg_file));
        }

        match try_to_commit(r, msg, author, reflog_action, opts, flags) {
            Ok(oid) => {
                remove_pseudoref(r, b"CHERRY_PICK_HEAD");
                unlink(git_path_merge_msg(r));
                if !opts.is_rebase_i() {
                    print_commit_summary(r, None, &oid, SUMMARY_SHOW_AUTHOR_DATE);
                }
                return 0;
            }
            Err(1) => {}
            Err(res) => return res,
        }
    }

    if opts.is_rebase_i() && write_rebase_head(oid) != 0 {
        return -1;
    }
    let res = run_git_commit(msg_file, reflog_action, opts, flags);
    if res == 0 && opts.is_rebase_i() {
        remove_pseudoref(r, b"REBASE_HEAD");
    }
    res
}

/// Whether the commit has the same tree as its first parent; -1 on error.
pub(super) fn is_original_commit_empty(commit: CommitRef) -> i32 {
    let r = the_repository();
    if commit.parse(r) != 0 {
        return error!("could not parse commit {}", commit.object.oid);
    }
    let ptree_oid = match list_iter(commit.parents()).next() {
        Some(parent) => {
            if parent.parse(r) != 0 {
                return error!("could not parse parent commit {}", parent.object.oid);
            }
            parent.tree_oid(r)
        }
        None => Some(*r.hash_algo().empty_tree()), // commit is root
    };
    i32::from(ptree_oid == commit.tree_oid(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn author_scripts() {
        let parse = |s: &str| parse_key_value_squoted(s.as_bytes());
        let mut buf = Vec::new();
        assert_eq!(quote_until(&mut buf, b"O'Brien <o@b> 1 +0000\n", b" <"), b"o@b> 1 +0000\n");
        assert_eq!(buf, b"O'\\''Brien");
        assert_eq!(parse("A='x'\\''y'\nB=''\n"), Some(vec![(b"A".to_vec(), b"x'y".to_vec()), (b"B".to_vec(), vec![])]));
        assert_eq!(parse("A=x\n"), None);
        assert_eq!(parse("A\n"), None);
    }
}
