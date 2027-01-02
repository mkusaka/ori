//! Convert between the editor's short object names and the durable todo.
use super::journal::HELP;
use crate::{Context, ExitStatus, effects::sequence as state, ranges, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_odb::ObjectStore;
use std::ops::ControlFlow;
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

pub(super) fn observe<H: HashKind>(
    ctx: &Context<'_>,
    machine: &super::Replay<'_, H>,
    head: fori_core::Id<H>,
    command: Option<&[u8]>,
    quiet: bool,
) -> Result<ControlFlow<ExitStatus, Id<H>>> {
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
        return Ok(ControlFlow::Break(ExitStatus::Success));
    };
    let text = String::from_utf8_lossy(command);
    if !quiet {
        eprintln!("Executing: {text}");
    }
    let program = OsStr::from_bytes(command);
    let mut cmd = fori_core::child::shell(program, false);
    ctx.repo.child_env(&mut cmd);
    let success = match fori_core::child::status(cmd.current_dir(ctx.root()?), "exec") {
        Ok(status) => {
            fori_core::child::report_signal(program, status);
            status.success()
        }
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) => {
            let message = e.to_string();
            let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
            if command.contains(&b'/') {
                eprintln!("fatal: cannot exec '{text}': {reason}");
            } else {
                eprintln!("error: cannot run {text}: {reason}");
            }
            false
        }
        Err(e) => return Err(Error::io("exec", cmd.get_program(), e)),
    };
    let current = machine
        .refs
        .resolve(fori_refs::RefName::new(b"HEAD")?)?
        .id
        .ok_or_else(|| Error::invalid("missing HEAD after rebase exec"))?;
    let dirty = revision::tree(machine.objects, current, &mut Vec::new())
        .and_then(|tree| changed(ctx, machine, tree))
        .map_err(|err| match err.reason() {
            fori_core::Reason::Unsupported(reason) => {
                Error::invalid(format!("cannot verify worktree after rebase exec: {reason}"))
            }
            _ => err,
        })?;
    // Git sequencer.c:do_exec. A successful command can still stop replay.
    if !success {
        let detail = if dirty { "and made changes to the index and/or the working tree.\n" } else { "" };
        eprintln!(
            "warning: execution failed: {text}\n{detail}You can fix the problem, and then run\n\n  git rebase --continue\n\n"
        );
        return Ok(ControlFlow::Break(ExitStatus::Failure));
    }
    if dirty {
        eprintln!(
            "warning: execution succeeded: {text}\nbut left changes to the index and/or the working tree.\nCommit or stash your changes, and then run\n\n  git rebase --continue\n\n"
        );
        return Ok(ControlFlow::Break(ExitStatus::Failure));
    }
    Ok(ControlFlow::Continue(current))
}

pub(super) struct Replacement<H: HashKind> {
    pub journal: super::Journal,
    pub chain: super::Chain<H>,
}

/// An exec can amend HEAD, add a commit, or rewrite the remaining todo.
/// Never overwrite those edits with the precomputed tail.
pub(super) fn reload<H: HashKind>(
    ctx: &Context<'_>,
    machine: &super::Replay<'_, H>,
    request: &super::Request<'_>,
    program: (&super::Journal, Option<Id<H>>),
    completed: usize,
    old: Id<H>,
    head: Id<H>,
) -> Result<Option<Replacement<H>>> {
    let dir = ctx.repo.layout.git_dir.join("rebase-merge");
    let (journal, sentinel) = program;
    let (done, expected) = journal.split(completed)?;
    let todo = crate::sequence::resume::read(&dir, "git-rebase-todo")?
        .ok_or_else(|| Error::invalid("missing todo after rebase exec"))?;
    if old == head && todo == expected {
        return Ok(None);
    }
    let (journal, steps, completed) = super::Journal::resume(done.to_vec(), &todo)?;
    let tree = revision::tree(machine.objects, head, &mut Vec::new())?;
    let mut chain = super::prepare(
        ctx,
        machine,
        request,
        super::Ready { tip: head, tree },
        Default::default(),
        (&steps, &journal, sentinel),
        super::Ready { tip: head, tree },
    )?;
    // The edited HEAD, not a pick in the remaining todo, starts this fold group.
    if steps.first().is_some_and(|s| s.mode.edits_fold()) && super::starts_fold(&journal, completed.saturating_add(1))?
    {
        let sign = super::fold::signature(machine, ctx)?;
        super::fold::resume(machine.objects, head, b"", &mut chain.picks, crate::config::editor::comment(ctx)?, &sign)?;
    }
    super::merge::preflight::target(ctx, machine.objects, tree, chain.end.tree, Some(&chain.pending))?;
    Ok(Some(Replacement { journal, chain }))
}

pub(super) fn changed<H: HashKind>(
    ctx: &Context<'_>,
    machine: &super::Replay<'_, H>,
    tree: fori_core::Id<H>,
) -> Result<bool> {
    let path = &ctx.repo.layout.index_file;
    let image = crate::stage::Snapshot::<H>::read(path)?;
    let staged = image.index.conflicts().next().is_some()
        || !fori_diff::merge::staged_paths(&crate::stage::Store(machine.objects), tree, &image.index)?.is_empty();
    let dirty = unstaged(ctx, machine.objects, &image)?;
    if !image.unchanged(path) {
        return Err(Error::invalid("index changed while checking rebase worktree"));
    }
    if dirty {
        eprintln!("error: cannot rebase: You have unstaged changes.");
    }
    if staged {
        eprintln!("error: cannot rebase: Your index contains uncommitted changes.");
    }
    Ok(staged || dirty)
}

/// Git's check after the hook of the start checkout: a staged change, or an edit
/// of a path which that checkout did not rewrite (Git takes those it wrote as up to date).
pub(super) fn dirtied<H: HashKind>(
    ctx: &Context<'_>,
    machine: &super::Replay<'_, H>,
    before: fori_core::Id<H>,
    tree: fori_core::Id<H>,
) -> Result<bool> {
    let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let store = crate::stage::Store(machine.objects);
    let staged = !fori_diff::merge::staged_paths(&store, tree, &image.index)?.is_empty();
    let written = fori_diff::merge::staged_paths(&store, before, &image.index)?;
    let written = written.iter().map(Vec::as_slice).collect::<std::collections::HashSet<_>>();
    let scan = fori_work::scan(&ctx.repo, &image.index, fori_work::Untracked::No)?;
    let mut dirty = false;
    let changed = |slot, _, _, _| dirty |= image.index.path(slot).map_or(true, |path| !written.contains(path));
    crate::status::refresh_after(ctx, &image, machine.objects, &scan, None, changed, || Ok(()))?;
    if dirty {
        eprintln!("error: cannot rebase: You have unstaged changes.");
    }
    if staged {
        eprintln!("error: cannot rebase: Your index contains uncommitted changes.");
    }
    Ok(staged || dirty)
}

pub(super) fn unstaged<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    image: &crate::stage::Snapshot<H>,
) -> Result<bool> {
    let scan = fori_work::scan(&ctx.repo, &image.index, fori_work::Untracked::No)?;
    let mut dirty = false;
    crate::status::refresh_after(ctx, image, objects, &scan, None, |_, _, _, _| dirty = true, || Ok(()))?;
    Ok(dirty)
}

pub(super) fn word(line: &[u8]) -> (&[u8], &[u8]) {
    let mut fields = line.trim_ascii_start().splitn(2, u8::is_ascii_whitespace);
    (fields.next().unwrap_or_default(), fields.next().unwrap_or_default().trim_ascii_start())
}

pub(super) fn modifier<'a>(action: &[u8], arg: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    if action == b"fixup" && matches!(arg, [b'-', b'c' | b'C', ..]) {
        let (flag, rest) = arg.split_at_checked(2)?;
        return Some((flag, rest.trim_ascii_start()));
    }
    let (flag, rest) = word(arg);
    (action == b"merge" && matches!(flag, b"-c" | b"-C")).then_some((flag, rest))
}

pub(super) fn command(op: &[u8]) -> Option<&'static [u8]> {
    Some(match op {
        b"" => b"",
        s if s.starts_with(b"#") => b"",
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
        _ => return None,
    })
}

pub(super) fn render<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    raw: &[u8],
    short: Option<usize>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for line in raw.split_inclusive(|b| *b == b'\n') {
        if short.is_some()
            && let Some(comment) = line.strip_prefix(b"#")
            && (comment.starts_with(b" Ref ") || comment.starts_with(b" Branch "))
        {
            out.extend_from_slice(crate::config::editor::comment(ctx)?);
            out.extend_from_slice(comment);
            continue;
        }
        if line == b"\n" {
            if short.is_none() && (out.is_empty() || out.ends_with(b"\n\n")) {
                continue;
            }
            out.extend_from_slice(line);
            continue;
        }
        let (op, mut arg) = word(line.strip_suffix(b"\n").unwrap_or(line));
        let action = command(op).ok_or_else(|| Error::invalid("invalid rebase command"))?;
        if action.is_empty() {
            continue;
        }
        out.extend_from_slice(action);
        let modifier = modifier(action, arg);
        if let Some((flag, rest)) = modifier {
            out.push(b' ');
            out.extend_from_slice(flag);
            arg = rest;
        }
        if modifier.is_some() || matches!(action, b"pick" | b"edit" | b"reword" | b"fixup" | b"squash" | b"drop") {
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
    while out.ends_with(b"\n\n") || out == b"\n" {
        out.pop();
    }
    Ok(out)
}

// Only the editor and its backup get short verbs. The sequencer expands
// them when writing the executable list, including the done journal.
pub(super) fn editor_verbs(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for line in text.split_inclusive(|&b| b == b'\n') {
        let (op, _) = word(line);
        let short = match op {
            b"exec" => b"x".as_slice(),
            b"reset" => b"t",
            b"noop" => op,
            _ => op.get(..1).unwrap_or_default(),
        };
        out.extend_from_slice(short);
        out.extend_from_slice(line.strip_prefix(op).unwrap_or(line));
    }
    out
}

pub(super) fn help<'a>(ctx: &Context<'_>, text: &'a [u8], commands: usize) -> Result<std::borrow::Cow<'a, [u8]>> {
    // Git rebase-interactive.c:append_todo_help switches the warning
    // only in error mode. Do not substitute in commit subjects.
    let strict = ctx.repo.config.get("rebase.missingcommitscheck").is_some_and(|s| s.eq_ignore_ascii_case(b"error"));
    let prefix = crate::config::editor::comment(ctx)?;
    if !strict && prefix == b"#" {
        return Ok(text.into());
    }
    let (lines, footer) = text.split_at_checked(commands).ok_or_else(|| Error::corrupt("invalid todo"))?;
    let mut out = Vec::with_capacity(text.len());
    for line in lines.split_inclusive(|&b| b == b'\n') {
        if let Some(comment) = line.strip_prefix(b"#") {
            out.extend_from_slice(prefix);
            out.extend_from_slice(comment);
        } else {
            out.extend_from_slice(line);
        }
    }
    for line in footer.split_inclusive(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(b"#") {
            out.extend_from_slice(prefix);
            if strict && rest == b" If you remove a line here THAT COMMIT WILL BE LOST.\n" {
                out.extend_from_slice(b" Do not remove any line. Use 'drop' explicitly to remove a commit.\n");
            } else {
                out.extend_from_slice(rest);
            }
        } else {
            out.extend_from_slice(line);
        }
    }
    Ok(out.into())
}

pub(super) fn ongoing<H: HashKind>(ctx: &Context<'_>, todo: &[u8]) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let min = revision::minimum(&ctx.repo.config, &objects)?;
    let dir = ctx.repo.layout.git_dir.join("rebase-merge");
    let invalid = super::validate::invalid(ctx, &objects, todo)?;
    let repair = invalid || crate::sequence::resume::read(&dir, "dropped")?.is_some();
    let mut template = if invalid {
        let mut lines = Vec::new();
        for line in todo.split(|&b| b == b'\n') {
            let (op, _) = word(line);
            if !op.is_empty() && !op.starts_with(b"#") {
                lines.extend_from_slice(line);
                lines.push(b'\n');
            }
        }
        lines
    } else {
        render(ctx, &objects, todo, Some(min))?
    };
    let mut backup = if repair { Vec::new() } else { render(ctx, &objects, todo, None)? };
    // Git sequencer.c append_todo_help, ongoing-rebase ending.
    let common = HELP
        .strip_suffix(b"# However, if you remove everything, the rebase will be aborted.\n#\n")
        .ok_or_else(|| Error::corrupt("invalid todo help"))?;
    let ending = b"# You are editing the todo file of an ongoing interactive rebase.\n# To continue rebase after editing, run:\n#     git rebase --continue\n#\n";
    let footer = [common, ending].concat();
    let common = help(ctx, &footer, 0)?;
    for buf in [&mut template, &mut backup] {
        buf.extend_from_slice(&common);
    }
    let baseline = if repair {
        crate::sequence::resume::read(&dir, "git-rebase-todo.backup")?
            .ok_or_else(|| Error::corrupt("missing rebase todo backup"))?
    } else {
        state::state(ctx, "rebase-merge/git-rebase-todo.backup", &backup)?;
        backup
    };
    use crate::{prune_packed::Stamp, sequence::resume::read};
    let end = dir.join("end");
    let prior = Stamp::get(&end)?;
    let done = read(&dir, "done")?;
    let updates = super::updates::Updates::<H>::load(ctx)?;
    let Edited::Ready(full) = checked(ctx, &objects, &baseline, &template)? else { return Ok(ExitStatus::Failure) };
    let (edited, _, _) = super::Journal::resume::<H>(done.clone().unwrap_or_default(), &full)?;
    if repair {
        state::discard(ctx, "rebase-merge/dropped")?;
    }
    updates.edit(ctx, todo, &full)?;
    state::state(ctx, "rebase-merge/git-rebase-todo", &full)?;
    state::edit_rebase_total(ctx, format!("{}\n", edited.count()).as_bytes(), || {
        if Stamp::get(&end)? != prior
            || read(&dir, "done")? != done
            || read(&dir, "git-rebase-todo")?.as_deref() != Some(full.as_slice())
        {
            return Err(Error::invalid("rebase journal changed while editing todo"));
        }
        Ok(())
    })?;
    Ok(ExitStatus::Success)
}

pub(super) fn initial<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    backup: &[u8],
    commands: usize,
    minimum: usize,
) -> Result<Edited<Vec<u8>>> {
    let (lines, footer) = backup.split_at_checked(commands).ok_or_else(|| Error::corrupt("invalid todo"))?;
    let mut template = render(ctx, objects, lines, Some(minimum))?;
    // A generated update-ref item includes its own separator before the footer.
    if lines.ends_with(b"\n\n") {
        template.push(b'\n');
    }
    let abbreviated;
    let lines = if ctx.repo.config.boolean("rebase.abbreviatecommands", false)? {
        template = editor_verbs(&template);
        abbreviated = editor_verbs(lines);
        abbreviated.as_slice()
    } else {
        lines
    };
    template.extend_from_slice(&help(ctx, footer, 0)?);
    let full = [lines, footer].concat();
    state::state(ctx, "rebase-merge/git-rebase-todo.backup", &help(ctx, &full, lines.len())?)?;
    checked(ctx, objects, backup, &template)
}

pub(super) enum Edited<T> {
    Ready(T),
    Cancelled,
    Repair,
}

fn checked<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    backup: &[u8],
    template: &[u8],
) -> Result<Edited<Vec<u8>>> {
    let editor = std::env::var_os("GIT_SEQUENCE_EDITOR")
        .or_else(|| ctx.repo.config.get("sequence.editor").map(|v| OsString::from_vec(v.to_vec())))
        .or_else(|| crate::var::editor(&ctx.repo.config).map(OsString::from_vec))
        .ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))?;
    let Some(edited) = state::edit_todo(ctx, editor, template)? else { return Ok(Edited::Cancelled) };
    let prefix = crate::config::editor::comment(ctx)?;
    let filtered;
    let edited = if prefix == b"#" {
        edited.as_slice()
    } else {
        filtered = edited
            .split_inclusive(|&b| b == b'\n')
            .filter(|line| !line.trim_ascii_start().starts_with(prefix))
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        filtered.as_slice()
    };
    if super::validate::invalid(ctx, objects, edited)? {
        eprintln!("{}", super::missing::ADVICE);
        return Ok(Edited::Repair);
    }
    let full = render(ctx, objects, edited, None)?;
    if !full.is_empty() && super::missing::rejected(ctx, objects, backup, &full)? {
        state::state(ctx, "rebase-merge/dropped", b"")?;
        return Ok(Edited::Repair);
    }
    Ok(Edited::Ready(full))
}
