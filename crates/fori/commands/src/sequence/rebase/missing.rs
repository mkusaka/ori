//! Compare the editor's normalized commit names against the last valid
//! backup. An explicit drop is an acknowledgement, not an omission.
use crate::{Context, revision};
use fori_core::{HashKind, Id, Result};
use fori_odb::ObjectStore;
use std::collections::HashSet;

// Git rebase-interactive.c: edit_todo_list_advice.
pub(super) const ADVICE: &str = "You can fix this with 'git rebase --edit-todo' and then run 'git rebase --continue'.\nOr you can abort the rebase with 'git rebase --abort'.";

pub(super) fn entry<H: HashKind>(line: &[u8]) -> Option<(Id<H>, &[u8])> {
    let (op, rest) = super::edit::word(line);
    let op = super::edit::command(op)?;
    let (mut name, mut subject) = super::edit::word(rest);
    if matches!(op, b"fixup" | b"merge") && matches!(name, b"-c" | b"-C") {
        (name, subject) = super::edit::word(subject);
    } else if !matches!(op, b"pick" | b"reword" | b"edit" | b"drop" | b"fixup" | b"squash") {
        return None;
    }
    Id::<H>::from_hex(name).map(|id| (id, subject))
}

// The initial backup can use `p` even when Git expands the live program
// to `pick`. Match everything after the verb literally, including subjects.
fn instruction(line: &[u8]) -> Option<(&'static [u8], &[u8])> {
    let mut fields = line.splitn(2, |&b| b == b' ');
    let op = super::edit::command(fields.next()?)?;
    let body = fields.next()?;
    matches!(op, b"pick" | b"exec" | b"update-ref").then_some((op, body))
}

fn strip_program<'a>(mut backup: &'a [u8], program: &[u8]) -> Option<&'a [u8]> {
    for line in program.split_inclusive(|&b| b == b'\n') {
        if line == b"\n" {
            backup = backup.strip_prefix(line)?;
            continue;
        }
        let (op, body) = instruction(line)?;
        let (expected, rest) = instruction(backup)?;
        if op != expected {
            return None;
        }
        backup = rest.strip_prefix(body)?;
    }
    Some(backup)
}

// A failed done append can remove one command from both files. A later
// reader can recompute end from those same incomplete lists. Only use the
// original linear backup as negative evidence, never as a replay program.
pub(super) fn interrupted<H: HashKind>(
    dir: &std::path::Path,
    done: &[u8],
    todo: &[u8],
    command: &[u8],
) -> Result<bool> {
    use crate::sequence::resume::read;
    let Some(backup) = read(dir, "git-rebase-todo.backup")? else { return Ok(false) };
    // An interrupted append can leave just "p" or "pick". Counting this
    // fragment as a completed command would even satisfy the original end.
    let complete = done.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let (history, fragment) = done.split_at(complete);
    let Some(rest) = strip_program(&backup, history) else { return Ok(false) };
    let mut rows = rest.splitn(2, |&b| b == b'\n');
    let (Some(row), Some(remaining)) = (rows.next(), rows.next()) else { return Ok(false) };
    let Some((op, body)) = instruction(row) else { return Ok(false) };
    if !row.starts_with(fragment)
        && !op.starts_with(fragment)
        && !instruction(fragment).is_some_and(|(verb, part)| op == verb && body.starts_with(part))
    {
        return Ok(false);
    }
    let Some(footer) = strip_program(remaining, todo) else { return Ok(false) };
    // Git can use a custom comment string just for the original invocation.
    // The line after the Rebase heading contains that prefix on its own.
    let Some(footer) = footer.strip_prefix(b"\n") else { return Ok(false) };
    let mut lines = footer.split(|&b| b == b'\n');
    let heading = lines.next().unwrap_or_default();
    let custom = lines.next().is_some_and(|prefix| {
        !prefix.is_empty() && heading.strip_prefix(prefix).is_some_and(|text| text.starts_with(b" Rebase "))
    });
    if !(heading.starts_with(b"# Rebase ") || custom) {
        return Ok(false);
    }
    let missing = match op {
        // Explicit skip may consume a pick, but cannot acknowledge a missing exec.
        b"pick" if command != b"--skip" => {
            let Some((id, _)) = entry::<H>(row) else { return Ok(false) };
            format!("pick {id}")
        }
        b"exec" if !body.trim_ascii().is_empty() => "exec".to_owned(),
        _ => return Ok(false),
    };
    // With the original total still intact the normal editor can repair the
    // list. Otherwise replacing the backup would erase the last gap receipt.
    if command == b"--edit-todo" && fragment.is_empty() && (!history.is_empty() || read(dir, "msgnum")?.is_none()) {
        let expected = 1 + [history, todo]
            .into_iter()
            .flat_map(|text| text.split(|&b| b == b'\n'))
            .filter(|line| !line.is_empty())
            .count();
        if read(dir, "end")?.as_deref() == Some(format!("{expected}\n").as_bytes()) {
            return Ok(false);
        }
    }
    eprintln!("error: incomplete rebase todo; {missing} is missing between done and todo");
    eprintln!("hint: Save your edits and inspect git-rebase-todo.backup before running 'git rebase --abort'.");
    Ok(true)
}

pub(super) fn rejected<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    backup: &[u8],
    edited: &[u8],
) -> Result<bool> {
    let error = match ctx.repo.config.all("rebase.missingcommitscheck").last() {
        None => return Ok(false),
        Some(None) => {
            eprintln!("warning: missing value for option rebase.missingCommitsCheck. Ignoring.");
            return Ok(false);
        }
        Some(Some(s)) if s.eq_ignore_ascii_case(b"ignore") => return Ok(false),
        Some(Some(s)) if s.eq_ignore_ascii_case(b"warn") => false,
        Some(Some(s)) if s.eq_ignore_ascii_case(b"error") => true,
        Some(Some(s)) => {
            eprintln!(
                "warning: unrecognized setting {} for option rebase.missingCommitsCheck. Ignoring.",
                String::from_utf8_lossy(s)
            );
            return Ok(false);
        }
    };
    let mut seen: HashSet<_> = edited.split(|&b| b == b'\n').filter_map(entry::<H>).map(|(id, _)| id).collect();
    let mut missing =
        backup.rsplit(|&b| b == b'\n').filter_map(entry::<H>).filter(|(id, _)| seen.insert(*id)).peekable();
    if missing.peek().is_none() {
        return Ok(false);
    }
    let minimum = revision::minimum(&ctx.repo.config, objects)?;
    // Diagnostics from Git rebase-interactive.c:todo_list_check.
    eprintln!("Warning: some commits may have been dropped accidentally.\nDropped commits (newer to older):");
    for (id, subject) in missing {
        let hex = id.hex();
        let short = revision::abbreviated(objects, id, &hex, minimum)?;
        eprintln!(" - {} {}", String::from_utf8_lossy(short), String::from_utf8_lossy(subject));
    }
    eprintln!(
        "To avoid this message, use \"drop\" to explicitly remove a commit.\n\nUse 'git config rebase.missingCommitsCheck' to change the level of warnings.\nThe possible behaviours are: ignore, warn, error.\n\n{ADVICE}"
    );
    Ok(error)
}
