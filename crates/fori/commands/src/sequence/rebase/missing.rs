//! Compare the editor's normalized commit names against the last valid
//! backup. An explicit drop is an acknowledgement, not an omission.
use crate::{Context, revision};
use fori_core::{HashKind, Id, Result};
use fori_odb::ObjectStore;
use std::collections::HashSet;

// Git rebase-interactive.c: edit_todo_list_advice.
pub(super) const ADVICE: &str = "You can fix this with 'git rebase --edit-todo' and then run 'git rebase --continue'.\nOr you can abort the rebase with 'git rebase --abort'.";

fn entry<H: HashKind>(line: &[u8]) -> Option<(Id<H>, &[u8])> {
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
