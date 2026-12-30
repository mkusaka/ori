use super::{Action, Replay};
use crate::{Context, commit::Cleanup, config::editor};
use fori_core::{HashKind, Id, Result};
use fori_history::Commit;

// Git find_commit_subject skips blank lines, not indentation on the first nonblank line.
pub(super) fn body(mut message: &[u8]) -> &[u8] {
    while let Some(line) = message.split_inclusive(|&b| b == b'\n').next() {
        if !line.trim_ascii().is_empty() {
            break;
        }
        message = &message[line.len()..];
    }
    message
}

// Git update_head_with_reflog takes the first physical line, even when blank.
pub(super) fn reflog_title(message: &[u8]) -> &[u8] {
    message.split(|&b| b == b'\n').next().unwrap_or_default()
}

pub(super) fn subject(message: &[u8]) -> &[u8] {
    message.trim_ascii_start().split(|b| *b == b'\n').next().unwrap_or_default().trim_ascii_end()
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    id: Id<H>,
    commit: &Commit<'_, H>,
    parent: Option<Id<H>>,
) -> Result<Vec<u8>> {
    match machine.action {
        Action::Pick => Ok(body(commit.message()).to_vec()),
        Action::Revert => {
            let title = subject(commit.message());
            // Only unwrap a single revert, not a pre-existing nested title.
            let mut text = if machine.opts.reference {
                [crate::config::editor::comment(ctx)?, b" *** SAY WHY WE ARE REVERTING ON THE TITLE LINE ***"].concat()
            } else {
                match title.strip_prefix(b"Revert \"") {
                    Some(original) if !original.starts_with(b"Revert \"") => {
                        [b"Reapply \"".as_slice(), original].concat()
                    }
                    _ => [b"Revert \"".as_slice(), title, b"\""].concat(),
                }
            };
            text.extend_from_slice(b"\n\nThis reverts commit ");
            let refer = |out: &mut Vec<u8>, id: Id<H>| -> Result<()> {
                let hex = id.hex();
                if !machine.opts.reference {
                    out.extend_from_slice(hex.as_bytes());
                    return Ok(());
                }
                let mut raw = Vec::new();
                machine.objects.read(&id, &mut raw)?;
                out.extend_from_slice(crate::revision::abbreviated(machine.objects, id, &hex, machine.minimum)?);
                out.extend_from_slice(b" (");
                crate::pretty::commit_subject(Commit::<H>::parse(&raw)?.message(), out);
                out.extend_from_slice(b", ");
                let author = crate::pretty::Person::parse(&raw, b"author ");
                crate::for_each_ref::object::date_value(author.date, b"short", out)?;
                out.push(b')');
                Ok(())
            };
            refer(&mut text, id)?;
            if commit.parents().count() > 1
                && let Some(parent) = parent
            {
                text.extend_from_slice(b", reversing\nchanges made to ");
                refer(&mut text, parent)?;
            }
            text.extend_from_slice(b".\n");
            Ok(text)
        }
    }
}

// Git builtin/commit.c: prepare the editor input without stripping user comments.
pub(super) fn draft(raw: &[u8]) -> Vec<u8> {
    let mut text = Vec::new();
    editor::strip(raw, None, &mut text);
    text
}

pub(super) fn instructions(text: &mut Vec<u8>, cleanup: Cleanup) {
    text.push(b'\n');
    if cleanup != Cleanup::Scissors {
        text.extend_from_slice(
            b"# Please enter the commit message for your changes. Lines starting\n# with '#' will be ",
        );
        text.extend_from_slice(if cleanup == Cleanup::Strip {
            b"ignored, and an empty message aborts the commit.\n"
        } else {
            b"kept; you may remove them yourself if you want to.\n# An empty message aborts the commit.\n"
        });
    }
}

pub(super) fn clean(text: &mut Vec<u8>, cleanup: Cleanup, prefix: &[u8], edited: bool) {
    if edited && cleanup == Cleanup::Scissors {
        text.truncate(crate::commit::cut_at(text, prefix));
    }
    if cleanup != Cleanup::Verbatim {
        let comment = (cleanup == Cleanup::Strip).then_some(prefix);
        editor::strip(&std::mem::take(text), comment, text);
    }
}

pub(super) fn empty(text: &[u8], cleanup: Cleanup) -> bool {
    text.is_empty() || (cleanup != Cleanup::Verbatim && crate::commit::message_is_empty(text))
}

pub(super) fn comment_instructions(text: &mut Vec<u8>, start: usize, prefix: &[u8]) {
    if prefix != b"#" {
        let instructions = text.split_off(start);
        for line in instructions.split_inclusive(|&b| b == b'\n') {
            if let Some(rest) = line.strip_prefix(b"#") {
                text.extend_from_slice(prefix);
                if let Some(tail) = rest.strip_prefix(b" with '#'") {
                    text.extend_from_slice(b" with '");
                    text.extend_from_slice(prefix);
                    text.push(b'\'');
                    text.extend_from_slice(tail);
                } else {
                    text.extend_from_slice(rest);
                }
            } else {
                text.extend_from_slice(line);
            }
        }
    }
}

pub(super) const ORIGIN: &[u8] = b"(cherry picked from commit ";

pub(super) fn trailers<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    id: Id<H>,
    text: &mut Vec<u8>,
) -> Result<()> {
    if !machine.opts.signoff && !machine.opts.origin {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    let config = &ctx.repo.config;
    if machine.opts.origin {
        let line = [ORIGIN, id.hex().as_bytes(), b")\n"].concat();
        crate::commit::trailer(text, &line, config);
    }
    if machine.opts.signoff {
        let identity = config.committer()?;
        let who = crate::pretty::Person::parse(&identity, b"");
        let line = [b"Signed-off-by: ".as_slice(), who.name, b" <", who.email, b">\n"].concat();
        crate::commit::trailer(text, &line, config);
    }
    Ok(())
}

// Advice wording from Git sequencer.c:print_advice.
pub(super) fn advice<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    short: &[u8],
    title: &[u8],
) -> Result<()> {
    let verb = if machine.action == Action::Pick { "apply" } else { "revert" };
    eprintln!("error: could not {verb} {}... {}", String::from_utf8_lossy(short), String::from_utf8_lossy(title));
    let key = "advice.mergeconflict";
    if let Some(custom) = std::env::var_os("GIT_CHERRY_PICK_HELP") {
        if ctx.repo.config.boolean(key, true)? {
            for line in custom.to_string_lossy().lines() {
                eprintln!("hint: {line}");
            }
            if ctx.repo.config.get(key).is_none() {
                eprintln!("hint: Disable this message with \"git config set --global advice.mergeConflict false\"");
            }
        }
        // The invoking porcelain takes over the commit, not a revert.
        return crate::effects::sequence::operation_head(ctx, machine.refs, b"CHERRY_PICK_HEAD", None);
    }
    if ctx.repo.config.boolean(key, true)? {
        let cmd = machine.action.command();
        if machine.opts.no_commit {
            eprintln!(
                "hint: after resolving the conflicts, mark the corrected paths\nhint: with 'git add <paths>' or 'git rm <paths>'"
            );
        } else {
            eprintln!(
                "hint: After resolving the conflicts, mark them with\nhint: \"git add/rm <pathspec>\", then run\nhint: \"git {cmd} --continue\".\nhint: You can instead skip this commit with \"git {cmd} --skip\".\nhint: To abort and get back to the state before \"git {cmd}\",\nhint: run \"git {cmd} --abort\"."
            );
        }
        if ctx.repo.config.get(key).is_none() {
            eprintln!("hint: Disable this message with \"git config set --global advice.mergeConflict false\"");
        }
    }
    Ok(())
}
