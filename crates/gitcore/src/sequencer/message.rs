//! The messages of the commits that a sequence makes.

use super::*;
use crate::commit::{commit_subject_length, find_commit_subject, skip_blank_lines};
use crate::date::DateModeType;
use crate::environment::get_commit_output_encoding;
use crate::strbuf::add_commented_lines;
use crate::trailer::amend_strbuf_with_trailers;

/// `struct commit_message`
pub(super) struct CommitMessage {
    pub parent_label: Vec<u8>,
    pub label: Vec<u8>,
    pub subject: Vec<u8>,
    /// The whole commit object.
    pub message: Rc<Vec<u8>>,
}

pub(super) fn short_commit_name(r: &'static Repository, commit: CommitRef) -> String {
    repo_find_unique_abbrev(r, &commit.object.oid, DEFAULT_ABBREV.get())
}

/// The commit object in the encoding for commits.
pub(super) fn commit_message_in_output_encoding(r: &'static Repository, commit: CommitRef) -> Rc<Vec<u8>> {
    repo_logmsg_reencode(r, commit, Some(&get_commit_output_encoding())).0
}

/// `get_message()`
pub(super) fn get_message(commit: CommitRef) -> CommitMessage {
    let message = commit_message_in_output_encoding(the_repository(), commit);
    let abbrev = short_commit_name(the_repository(), commit);
    let (rest, len) = find_commit_subject(&message);
    let subject = rest[..len].to_vec();
    let label = [abbrev.as_bytes(), b" (", &subject, b")"].concat();
    let parent_label = [b"parent of ", &label[..]].concat();
    CommitMessage { parent_label, label, subject, message }
}

/// Replaces the file atomically. Returns 0 on success.
pub(super) fn write_message(buf: &[u8], filename: &[u8], append_eol: bool) -> i32 {
    let mut msg_file = LockFile::new();
    let msg_fd = msg_file.hold(the_repository(), filename, 0);
    if msg_fd < 0 {
        return error_errno!("could not lock '{}'", b(filename));
    }
    if !write_in_full(msg_fd, buf) {
        error_errno!("could not write to '{}'", b(filename));
        msg_file.rollback();
        return -1;
    }
    if append_eol && !write_in_full(msg_fd, b"\n") {
        error_errno!("could not write eol to '{}'", b(filename));
        msg_file.rollback();
        return -1;
    }
    if !msg_file.commit() {
        return error!("failed to finalize '{}'", b(filename));
    }
    0
}

/// Append the "This is a combination of N commits." banner that "git rebase
/// -i" writes at the top of a squashed commit's message, commented out with
/// the comment character.
pub fn add_squash_combination_header(buf: &mut Vec<u8>, n: usize) {
    addf!(*buf, "{} ", b(&comment_line_str()));
    addf!(*buf, _("This is a combination of {} commits."), n);
}

fn commit_message_header(n: usize, skip: bool) -> Translated {
    match (n, skip) {
        (1, false) => tr!("This is the 1st commit message:"),
        (1, true) => tr!("The 1st commit message will be skipped:"),
        (n, false) => tr!("This is the commit message #{}:", n),
        (n, true) => tr!("The commit message #{} will be skipped:", n),
    }
}

/// Append the header (1-based N) that "git rebase -i" writes above each message
/// when squashing, commented out with the comment character. With SKIP it reads
/// "The ... commit message will be skipped" for a message that is dropped (a
/// fixup), otherwise "This is the ... commit message".
pub fn add_squash_message_header(buf: &mut Vec<u8>, n: usize, skip: bool) {
    addf!(*buf, "{} {}", b(&comment_line_str()), commit_message_header(n, skip));
}

/// Return the length of the leading subject of BODY when it should be commented
/// out in a squash message, or 0 otherwise. An "amend!" subject always
/// qualifies; "squash!" and "fixup!" subjects only when SQUASHING, since a
/// plain fixup chain keeps them.
pub fn squash_subject_comment_len(body: &[u8], squashing: bool) -> usize {
    if body.starts_with(b"amend!") || (squashing && (body.starts_with(b"squash!") || body.starts_with(b"fixup!"))) {
        commit_subject_length(body)
    } else {
        0
    }
}

fn is_fixup_flag(command: TodoCommand, flag: u32) -> bool {
    command == TodoCommand::Fixup && flag & (TODO_REPLACE_FIXUP_MSG | TODO_EDIT_FIXUP_MSG) != 0
}

/// Wrapper around strbuf::add_commented_lines() which avoids double
/// commenting commit subjects.
fn add_uncommented_lines_commented(buf: &mut Vec<u8>, mut s: &[u8]) {
    let comment = comment_line_str();
    while s.starts_with(&comment) {
        let count = s.iter().position(|&c| c == b'\n').map_or(s.len(), |eol| eol + 1);
        buf.extend_from_slice(&s[..count]);
        s = &s[count..];
    }
    add_commented_lines(buf, s, &comment);
}

/// Whether the current fixup chain contains a command that starts like this.
fn seen_command(ctx: &ReplayCtx, command: &[u8]) -> bool {
    until_nul(&ctx.current_fixups).split(|&c| c == b'\n').any(|line| line.starts_with(command))
}

/// Does the current fixup chain contain a squash command?
pub(super) fn seen_squash(ctx: &ReplayCtx) -> bool {
    seen_command(ctx, b"squash")
}

/// Does the current fixup chain contain a "fixup -c" command?
pub(super) fn seen_fixup_edit_msg(ctx: &ReplayCtx) -> bool {
    seen_command(ctx, b"fixup -c")
}

/// Comment out any un-commented commit messages, updating the message comments
/// to say they will be skipped but do not comment out the empty lines that
/// surround commit messages and their comments.
fn update_squash_message_for_fixup(msg: &mut Vec<u8>) {
    let comment = comment_line_str();
    let headers =
        |i: usize| [false, true].map(|skip| [&comment[..], b" ", &commit_message_header(i, skip).0, b"\n"].concat());
    let mut commented = false;
    let copy_lines = |msg: &mut Vec<u8>, commented: bool, lines: &[u8]| {
        if commented {
            add_uncommented_lines_commented(msg, lines);
        } else {
            msg.extend_from_slice(lines);
        }
    };

    let orig = std::mem::take(msg);
    let mut i = 1;
    let [mut used, mut skipped] = headers(i);
    let mut start = 0;
    let mut pos = Some(0);
    while let Some(s) = pos {
        let blank_line = usize::from(s > start + 1 && orig[s - 2] == b'\n');
        if orig[s..].starts_with(&used) {
            // Copy the last message, preserving the blank line
            // preceding the current line
            copy_lines(msg, commented, &orig[start..s - blank_line]);
            if blank_line != 0 {
                msg.push(b'\n');
            }
            // The next message needs to be commented out but the
            // message header is already commented out so just copy
            // it and the blank line that follows it.
            msg.extend_from_slice(&skipped);
            let mut next = s + used.len();
            if orig.get(next) == Some(&b'\n') {
                msg.push(b'\n');
                next += 1;
            }
            start = next;
            pos = Some(next);
            commented = true;
        } else if orig[s..].starts_with(&skipped) {
            copy_lines(msg, commented, &orig[start..s - blank_line]);
            start = s - blank_line;
            pos = Some(s + skipped.len());
            commented = false;
        } else {
            pos = orig[s..].iter().position(|&c| c == b'\n').map(|eol| s + eol + 1);
            continue;
        }
        i += 1;
        [used, skipped] = headers(i);
    }
    copy_lines(msg, commented, &orig[start..]);
}

fn append_squash_message(
    buf: &mut Vec<u8>,
    body: &[u8],
    command: TodoCommand,
    opts: &mut ReplayOpts,
    flag: u32,
) -> i32 {
    let squashing = seen_squash(&opts.ctx);
    let commented_len = squash_subject_comment_len(body, command == TodoCommand::Squash || squashing);

    buf.push(b'\n');
    opts.ctx.current_fixup_count += 1;
    add_squash_message_header(buf, opts.ctx.current_fixup_count + 1, false);
    buf.extend_from_slice(b"\n\n");
    add_commented_lines(buf, &body[..commented_len], &comment_line_str());
    let fixup_off = buf.len();
    buf.extend_from_slice(&body[commented_len..]);

    // fixup -C after squash behaves like squash
    if is_fixup_flag(command, flag) && !squashing {
        // We're replacing the commit message so we need to
        // append any trailers if the user requested
        // '--signoff' or '--trailer'.
        if opts.signoff {
            append_signoff(buf, 0, 0);
        }

        if !opts.trailer_args.is_empty() {
            amend_strbuf_with_trailers(buf, &opts.trailer_args);
        }

        let path = rebase_path_fixup_msg();
        if flag & TODO_REPLACE_FIXUP_MSG != 0 && (file_exists(&path) || !file_exists(&rebase_path_squash_msg())) {
            if write_message(skip_blank_lines(&buf[fixup_off..]), &path, false) < 0 {
                return error!("cannot write '{}'", b(&path));
            }
            return 0;
        }
    }
    unlink(&rebase_path_fixup_msg());
    0
}

pub(super) fn update_squash_messages(
    r: &'static Repository,
    command: TodoCommand,
    commit: CommitRef,
    opts: &mut ReplayOpts,
    flag: u32,
) -> i32 {
    let comment = comment_line_str();
    let squash_msg = rebase_path_squash_msg();
    let mut buf = Vec::new();

    if !command.is_fixup() {
        BUG!("not a FIXUP or SQUASH {}", command as i32);
    }

    if opts.ctx.current_fixup_count > 0 {
        if read_file(&mut buf, &squash_msg) <= 0 {
            return error!("could not read '{}'", b(&squash_msg));
        }

        let eol = if buf.starts_with(&comment) { buf.iter().position(|&c| c == b'\n').unwrap_or(buf.len()) } else { 0 };
        let mut header = Vec::new();
        add_squash_combination_header(&mut header, opts.ctx.current_fixup_count + 2);
        buf.splice(..eol, header);
        if is_fixup_flag(command, flag) && !seen_squash(&opts.ctx) {
            update_squash_message_for_fixup(&mut buf);
        }
    } else {
        let Some(head) = repo_get_oid(r, b"HEAD") else { return error!("need a HEAD to fixup") };
        let Some(head_commit) = lookup_commit_reference(r, &head) else { return error!("could not read HEAD") };
        let head_message = commit_message_in_output_encoding(r, head_commit);

        let (body, _) = find_commit_subject(&head_message);
        let path = rebase_path_fixup_msg();
        if command == TodoCommand::Fixup && flag == 0 && write_message(body, &path, false) < 0 {
            return error!("cannot write '{}'", b(&path));
        }
        add_squash_combination_header(&mut buf, 2);
        buf.push(b'\n');
        add_squash_message_header(&mut buf, 1, is_fixup_flag(command, flag));
        buf.extend_from_slice(b"\n\n");
        if is_fixup_flag(command, flag) {
            add_commented_lines(&mut buf, body, &comment);
        } else {
            buf.extend_from_slice(body);
        }
    }

    let message = commit_message_in_output_encoding(r, commit);
    let (body, _) = find_commit_subject(&message);

    let mut res = 0;
    if command == TodoCommand::Squash || is_fixup_flag(command, flag) {
        res = append_squash_message(&mut buf, body, command, opts, flag);
    } else {
        buf.push(b'\n');
        opts.ctx.current_fixup_count += 1;
        add_squash_message_header(&mut buf, opts.ctx.current_fixup_count + 1, true);
        buf.extend_from_slice(b"\n\n");
        add_commented_lines(&mut buf, body, &comment);
    }

    if res == 0 {
        res = write_message(&buf, &squash_msg, false);
    }

    if res == 0 {
        let edit = is_fixup_flag(command, flag) && flag & TODO_EDIT_FIXUP_MSG != 0;
        let fixups = &mut opts.ctx.current_fixups;
        if !fixups.is_empty() {
            fixups.push(b'\n');
        }
        addf!(*fixups, "{}{} {}", b(&command.to_bytes()), if edit { " -c" } else { "" }, commit.object.oid);
        res = write_message(fixups, &rebase_path_current_fixups(), false);
    }
    res
}

fn refer_to_commit(r: &'static Repository, msgbuf: &mut Vec<u8>, commit: CommitRef, use_commit_reference: bool) {
    if use_commit_reference {
        let ctx = PrettyPrintContext {
            abbrev: DEFAULT_ABBREV.get(),
            date_mode: DateModeType::Short.into(),
            ..PrettyPrintContext::default()
        };
        repo_format_commit_message(r, commit, b"%h (%s, %ad)", msgbuf, &ctx);
    } else {
        addf!(*msgbuf, "{}", commit.object.oid);
    }
}

/// Format a revert commit message with appropriate 'Revert "<subject>"' or
/// 'Reapply "<subject>"' prefix and 'This reverts commit <ref>.' body.
/// When use_commit_reference is set, <ref> is an abbreviated hash with
/// subject and date; otherwise the full hex hash is used.
pub fn sequencer_format_revert_message(
    r: &'static Repository,
    subject: &[u8],
    commit: CommitRef,
    parent: Option<CommitRef>,
    use_commit_reference: bool,
    message: &mut Vec<u8>,
) {
    if use_commit_reference {
        commented_addf(
            message,
            &comment_line_str(),
            format_args!("*** SAY WHY WE ARE REVERTING ON THE TITLE LINE ***"),
        );
    } else if let Some(orig_subject) = subject.strip_prefix(b"Revert \"")
        // We don't touch pre-existing repeated reverts, because
        // theoretically these can be nested arbitrarily deeply,
        // thus requiring excessive complexity to deal with.
        && !orig_subject.starts_with(b"Revert \"")
    {
        message.extend_from_slice(b"Reapply \"");
        message.extend_from_slice(orig_subject);
        message.push(b'\n');
    } else {
        message.extend_from_slice(b"Revert \"");
        message.extend_from_slice(subject);
        message.extend_from_slice(b"\"\n");
    }
    message.extend_from_slice(b"\nThis reverts commit ");
    refer_to_commit(r, message, commit, use_commit_reference);

    if list_count(commit.parents()) > 1
        && let Some(parent) = parent
    {
        message.extend_from_slice(b", reversing\nchanges made to ");
        refer_to_commit(r, message, parent, use_commit_reference);
    }
    message.extend_from_slice(b".\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixup_comments_out_earlier_messages() {
        let mut msg = b"# This is a combination of 3 commits.\n# This is the 1st commit message:\n\none\n\nbody\n\n\
            # The commit message #2 will be skipped:\n\n# two\n\n# This is the commit message #3:\n\nthree\n"
            .to_vec();
        update_squash_message_for_fixup(&mut msg);
        let expect = "# This is a combination of 3 commits.\n# The 1st commit message will be skipped:\n\n# one\n#\n\
            # body\n\n# The commit message #2 will be skipped:\n\n# two\n\n\
            # The commit message #3 will be skipped:\n\n# three\n";
        assert_eq!(String::from_utf8(msg).unwrap(), expect);
    }

    #[test]
    fn squash_subjects() {
        assert_eq!(squash_subject_comment_len(b"amend! a\n\nb\n", false), 8 + 1);
        assert_eq!(squash_subject_comment_len(b"fixup! a\n\nb\n", false), 0);
        assert_eq!(squash_subject_comment_len(b"fixup! a\n\nb\n", true), 8 + 1);
    }
}
