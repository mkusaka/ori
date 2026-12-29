//! Convert between the editor's short object names and the durable todo.
use super::journal::HELP;
use crate::{Context, ExitStatus, effects::sequence as state, ranges, revision};
use fori_core::{Error, HashKind, Result};
use fori_odb::ObjectStore;
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

pub(super) fn observe<H: HashKind>(
    ctx: &Context<'_>,
    machine: &super::Replay<'_, H>,
    head: fori_core::Id<H>,
    command: Option<&[u8]>,
) -> Result<Option<ExitStatus>> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let Some(command) = command else {
        let mut raw = Vec::new();
        machine.objects.read(&head, &mut raw)?;
        let commit = fori_history::Commit::<H>::parse(&raw)?;
        let hex = head.hex();
        let short = revision::abbreviated(machine.objects, head, &hex, machine.minimum)?;
        eprintln!(
            "Stopped at {} ({})",
            String::from_utf8_lossy(short),
            String::from_utf8_lossy(super::message::subject(commit.message()))
        );
        return Ok(Some(ExitStatus::Success));
    };
    let text = String::from_utf8_lossy(command);
    eprintln!("Executing: {text}");
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg(OsStr::from_bytes(command)).current_dir(ctx.root()?);
    ctx.repo.child_env(&mut cmd);
    if !cmd.status().map_err(|e| Error::io("exec", "/bin/sh", e))?.success() {
        eprintln!(
            "warning: execution failed: {text}\nYou can fix the problem, and then run\n\n  git rebase --continue\n\n"
        );
        return Ok(Some(ExitStatus::Failure));
    }
    if machine.refs.resolve(fori_refs::RefName::new(b"HEAD")?)?.id != Some(head) {
        return Err(Error::invalid("HEAD changed by rebase exec"));
    }
    Ok(None)
}

fn word(line: &[u8]) -> (&[u8], &[u8]) {
    let mut fields = line.trim_ascii_start().splitn(2, u8::is_ascii_whitespace);
    (fields.next().unwrap_or_default(), fields.next().unwrap_or_default().trim_ascii_start())
}

fn render<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    raw: &[u8],
    short: Option<usize>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for line in raw.split(|b| *b == b'\n') {
        let (op, mut arg) = word(line);
        let action: &[u8] = match op {
            b"" => continue,
            s if s.starts_with(b"#") => continue,
            b"p" | b"pick" => b"pick",
            b"r" | b"reword" => b"reword",
            b"e" | b"edit" => b"edit",
            b"s" | b"squash" => b"squash",
            b"f" | b"fixup" => b"fixup",
            b"d" | b"drop" => b"drop",
            b"b" | b"break" => b"break",
            b"x" | b"exec" => b"exec",
            b"l" | b"label" => b"label",
            b"t" | b"reset" => b"reset",
            b"u" | b"update-ref" => b"update-ref",
            b"m" | b"merge" => b"merge",
            b"noop" => b"noop",
            _ => return Err(Error::invalid("invalid rebase command")),
        };
        out.extend_from_slice(action);
        let (flag, rest) = word(arg);
        let modifier = matches!(action, b"fixup" | b"merge") && matches!(flag, b"-c" | b"-C");
        if modifier {
            out.push(b' ');
            out.extend_from_slice(flag);
            arg = rest;
        }
        if modifier || matches!(action, b"pick" | b"edit" | b"reword" | b"fixup" | b"squash" | b"drop") {
            let (name, text) = word(arg);
            if name.is_empty() {
                return Err(Error::invalid("missing todo commit"));
            }
            let id = ranges::commit(ctx, objects, name).map_err(|_| Error::invalid("invalid todo commit"))?;
            let hex = id.hex();
            out.push(b' ');
            out.extend_from_slice(if let Some(min) = short {
                revision::abbreviated(objects, id, &hex, min)?
            } else {
                hex.as_bytes()
            });
            arg = text;
        }
        if !arg.is_empty() {
            out.push(b' ');
            out.extend_from_slice(arg);
        }
        out.push(b'\n');
    }
    Ok(out)
}

pub(super) fn ongoing<H: HashKind>(ctx: &Context<'_>, todo: &[u8]) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let min = revision::minimum(&ctx.repo.config, &objects)?;
    let mut template = render(ctx, &objects, todo, Some(min))?;
    let mut backup = render(ctx, &objects, todo, None)?;
    // Git sequencer.c append_todo_help, ongoing-rebase ending.
    let common = HELP
        .strip_suffix(b"# However, if you remove everything, the rebase will be aborted.\n#\n")
        .ok_or_else(|| Error::corrupt("invalid todo help"))?;
    for buf in [&mut template, &mut backup] {
        buf.extend_from_slice(common);
        buf.extend_from_slice(b"# You are editing the todo file of an ongoing interactive rebase.\n# To continue rebase after editing, run:\n#     git rebase --continue\n#\n");
    }
    let Some(full) = edit(ctx, &objects, &backup, &template)? else { return Ok(ExitStatus::Failure) };
    state::state(ctx, "rebase-merge/git-rebase-todo", &full)?;
    Ok(ExitStatus::Success)
}

pub(super) fn initial<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    backup: &[u8],
    commands: usize,
    minimum: usize,
) -> Result<Option<Vec<u8>>> {
    let mut template =
        render(ctx, objects, backup.get(..commands).ok_or_else(|| Error::corrupt("invalid todo"))?, Some(minimum))?;
    template.extend_from_slice(backup.get(commands..).ok_or_else(|| Error::corrupt("invalid todo"))?);
    edit(ctx, objects, backup, &template)
}

fn edit<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    backup: &[u8],
    template: &[u8],
) -> Result<Option<Vec<u8>>> {
    let editor = std::env::var_os("GIT_SEQUENCE_EDITOR")
        .or_else(|| ctx.repo.config.get("sequence.editor").map(|v| OsString::from_vec(v.to_vec())))
        .or_else(|| crate::var::editor(&ctx.repo.config).map(OsString::from_vec))
        .ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))?;
    state::state(ctx, "rebase-merge/git-rebase-todo.backup", backup)?;
    state::edit_todo(ctx, editor, template)?.map(|edited| render(ctx, objects, &edited, None)).transpose()
}
