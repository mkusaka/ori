//! Diagnose the complete edited list before any instruction runs. A bad
//! line is a repairable stop, not a reason to discard the editor's file.
use super::edit::{command, word};
use crate::{Context, ranges};
use fori_core::{HashKind, Reason, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::RefName;

pub(super) fn invalid<H: HashKind>(ctx: &Context<'_>, objects: &ObjectStore<H>, todo: &[u8]) -> Result<bool> {
    let mut previous = ctx.repo.layout.git_dir.join("rebase-merge/done").is_file();
    let mut invalid = false;
    let mut raw = Vec::new();
    for (i, line) in todo.split(|&b| b == b'\n').enumerate() {
        let (op, arg) = word(line);
        let action = command(op);
        if action == Some(b"") {
            continue;
        }
        let bad = match action {
            None => {
                eprintln!("error: invalid command '{}'", String::from_utf8_lossy(op));
                true
            }
            Some(b"label" | b"update-ref") => invalid_name(action == Some(b"label"), arg.trim_ascii_end()),
            Some(verb @ (b"pick" | b"reword" | b"edit" | b"fixup" | b"squash" | b"drop")) => {
                let (name, rest) = word(arg);
                let name = if verb == b"fixup" && matches!(name, b"-c" | b"-C") { word(rest).0 } else { name };
                match ranges::commit(ctx, objects, name) {
                    Ok(id) => {
                        objects.read(&id, &mut raw)?;
                        if verb != b"drop" && Commit::<H>::parse(&raw)?.parents().nth(1).is_some() {
                            merge_advice(ctx, verb)?;
                            true
                        } else if !previous && matches!(verb, b"fixup" | b"squash") {
                            eprintln!("error: cannot '{}' without a previous commit", String::from_utf8_lossy(verb));
                            invalid = true;
                            false
                        } else {
                            false
                        }
                    }
                    Err(e) if matches!(e.reason(), Reason::Invalid(_) | Reason::Missing(_)) => {
                        eprintln!("error: could not parse '{}'", String::from_utf8_lossy(name));
                        true
                    }
                    Err(e) => return Err(e),
                }
            }
            _ => false,
        };
        if bad {
            eprintln!("error: invalid line {}: {}", i.saturating_add(1), String::from_utf8_lossy(line));
            invalid = true;
        }
        previous = true;
    }
    Ok(invalid)
}

fn invalid_name(label: bool, arg: &[u8]) -> bool {
    let text = String::from_utf8_lossy(arg);
    if RefName::new(arg).is_err() || label && arg == b"#" {
        let kind = if label { "label" } else { "refname" };
        eprintln!("error: '{text}' is not a valid {kind}");
    } else if !label && !arg.contains(&b'/') {
        eprintln!("error: update-ref requires a fully qualified refname e.g. refs/heads/{text}");
    } else {
        return false;
    }
    true
}

fn merge_advice(ctx: &Context<'_>, verb: &[u8]) -> Result<()> {
    // Git sequencer.c: error_merge_commit.
    let hint = match verb {
        b"pick" => "hint: replay the merge, use 'merge -C' on the commit.",
        b"reword" => "hint: replay the merge and reword the commit message, use\nhint: 'merge -c' on the commit",
        b"edit" => {
            "hint: replay the merge, use 'merge -C' on the commit, and then\nhint: 'break' to give the control back to you so that you can\nhint: do 'git commit --amend && git rebase --continue'."
        }
        _ => {
            eprintln!("error: cannot squash merge commit into another commit");
            return Ok(());
        }
    };
    let verb = String::from_utf8_lossy(verb);
    eprintln!("error: '{verb}' does not accept merge commits");
    if ctx.repo.config.boolean("advice.rebasetodoerror", true)? {
        eprintln!("hint: '{verb}' does not take a merge commit. If you wanted to\n{hint}");
        if ctx.repo.config.get("advice.rebasetodoerror").is_none() {
            eprintln!("hint: Disable this message with \"git config set --global advice.rebaseTodoError false\"");
        }
    }
    Ok(())
}
