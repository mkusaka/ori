//! The menu holds a list of choices, not a lock. Revalidate the original
//! index after the last prompt and before writing any selected content.
use super::{Context, Snapshot, patch::Settings, working};
use crate::{output_error, revision};
use fori_core::{Error, HashKind, Result};
use fori_diff::{Item, text::Workspace};
use fori_work::{Cleaner, Untracked};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Status,
    Update,
    Revert,
    Add,
    Patch,
    Diff,
}
struct Row<H: HashKind> {
    head: Option<Item<H>>,
    staged: Option<String>,
    work: Option<String>,
    choice: Option<Choice>,
}
impl<H: HashKind> Row<H> {
    fn empty() -> Self {
        Self { head: None, staged: None, work: None, choice: None }
    }
    fn columns(&self, out: &mut dyn Write) -> Result<()> {
        write!(
            out,
            "{:>12} {:>12} ",
            self.staged.as_deref().unwrap_or("unchanged"),
            self.work.as_deref().unwrap_or("nothing")
        )
        .map_err(output_error)
    }
    fn eligible(&self, action: Choice) -> bool {
        match action {
            Choice::Revert | Choice::Diff => self.staged.is_some(),
            Choice::Update | Choice::Patch => self.work.is_some(),
            Choice::Status | Choice::Add => false,
        }
    }
}
fn delta(
    ctx: &Context<'_>,
    workspace: &mut Workspace,
    diff: fori_repo::Attribute<'_>,
    old: &[u8],
    new: &[u8],
) -> Result<String> {
    // The menu's diffstat does not load named drivers; the patch command does.
    use fori_repo::Attribute;
    let diff = if matches!(diff, Attribute::Value(_)) { Attribute::Unspecified } else { diff };
    if crate::restore::patch::binary_change(ctx, diff, old, new)? {
        return Ok("binary".into());
    }
    let (mut plus, mut minus) = (0usize, 0usize);
    for edit in workspace.diff(old, new, Default::default()) {
        plus = plus.saturating_add(edit.new.len());
        minus = minus.saturating_add(edit.old.len());
    }
    Ok(format!("+{plus}/-{minus}"))
}
fn prompt(out: &mut dyn Write, message: &[u8]) -> Result<Option<Vec<u8>>> {
    out.write_all(message).and_then(|()| out.flush()).map_err(output_error)?;
    let mut line = Vec::new();
    io::stdin().lock().take(65537).read_until(b'\n', &mut line).map_err(|e| Error::io("read choice", "stdin", e))?;
    if line.len() > 65536 {
        return Err(Error::invalid("choice too long"));
    }
    if line.is_empty() {
        writeln!(out).map_err(output_error)?;
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    Ok(Some(line))
}

fn separator(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b',')
}

fn tokens(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(separator).filter(|arg| !arg.is_empty())
}

fn range(arg: &[u8], count: usize) -> Option<std::ops::Range<usize>> {
    if arg == b"*" {
        return Some(0..count);
    }
    let number = |raw: &[u8]| {
        if !raw.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(raw).ok()?.parse::<usize>().ok()
    };
    let mut pair = arg.splitn(2, |&b| b == b'-');
    let start = number(pair.next()?)?;
    let end = match pair.next() {
        None => start,
        Some(b"") => count,
        Some(text) => number(text)?,
    };
    Some(start.checked_sub(1)?..end)
}

fn huh(palette: &crate::colour::Palette, token: &[u8]) -> Result<()> {
    let mut err = io::stderr().lock();
    for part in [palette.slot("error", b"\x1b[1;31m"), b"Huh (", token, b")?", palette.reset(), b"\n"] {
        err.write_all(part).map_err(output_error)?;
    }
    Ok(())
}

fn help(out: &mut dyn Write, palette: &crate::colour::Palette, lines: &[&str]) -> Result<()> {
    for line in lines {
        for part in [palette.slot("help", b"\x1b[1;31m"), line.as_bytes(), palette.reset(), b"\n"] {
            out.write_all(part).map_err(output_error)?;
        }
    }
    Ok(())
}

const COMMANDS: [&str; 8] = ["status", "update", "revert", "add untracked", "patch", "diff", "quit", "help"];

fn commands(out: &mut dyn Write, palette: &crate::colour::Palette) -> Result<Option<Choice>> {
    let header = palette.slot("header", b"\x1b[1m");
    let key = palette.slot("prompt", b"\x1b[1;34m");
    let reset = palette.reset();
    let mut menu = [header, b"*** Commands ***", reset, b"\n"].concat();
    for (i, name) in COMMANDS.iter().enumerate() {
        write!(menu, "  {}: ", i.saturating_add(1)).map_err(output_error)?;
        let Some((&first, rest)) = name.as_bytes().split_first() else { continue };
        menu.extend_from_slice(if palette.enabled() { key } else { b"[" });
        menu.push(first);
        menu.extend_from_slice(if palette.enabled() { reset } else { b"]" });
        menu.extend_from_slice(rest);
        menu.push(if i % 4 == 3 { b'\n' } else { b'\t' });
    }
    for part in [key, b"What now", reset, b"> "] {
        menu.extend_from_slice(part);
    }
    loop {
        let Some(answer) = prompt(out, &menu)? else {
            writeln!(out, "Bye.").map_err(output_error)?;
            return Ok(None);
        };
        let Some(token) = tokens(&answer).next() else { continue };
        let key = token.strip_prefix(b"-").unwrap_or(token);
        // The command prompt accepts the first item only, and ranges must be singletons.
        let command = if let Some(items) = range(key, COMMANDS.len()) {
            (items.len() == 1).then_some(items.start)
        } else if key.is_empty() {
            None
        } else {
            COMMANDS.iter().position(|cmd| cmd.as_bytes().starts_with(key))
        };
        match command {
            Some(0) => return Ok(Some(Choice::Status)),
            Some(1) => return Ok(Some(Choice::Update)),
            Some(2) => return Ok(Some(Choice::Revert)),
            Some(3) => return Ok(Some(Choice::Add)),
            Some(4) => return Ok(Some(Choice::Patch)),
            Some(5) => return Ok(Some(Choice::Diff)),
            Some(6) => {
                writeln!(out, "Bye.").map_err(output_error)?;
                return Ok(None);
            }
            Some(7) => help(
                out,
                palette,
                &[
                    "status        - show paths with changes",
                    "update        - add working tree state to the staged set of changes",
                    "revert        - revert staged set of changes back to the HEAD version",
                    "patch         - pick hunks and update selectively",
                    "diff          - view diff between HEAD and index",
                    "add untracked - add contents of untracked files to the staged set of changes",
                ],
            )?,
            _ if answer == b"?" => help(
                out,
                palette,
                &[
                    "Prompt help:",
                    "1          - select a numbered item",
                    "foo        - select item based on unique prefix",
                    "           - (empty) select nothing",
                ],
            )?,
            _ => huh(palette, key)?,
        }
    }
}

fn header(out: &mut dyn Write, palette: &crate::colour::Palette) -> Result<()> {
    for part in [palette.slot("header", b"\x1b[1m"), b"           staged     unstaged path", palette.reset(), b"\n"] {
        out.write_all(part).map_err(output_error)?;
    }
    Ok(())
}

// Paths are sorted. Only the two neighbours can require a longer prefix.
fn prefix(paths: &[&[u8]], i: usize, name: &[u8]) -> usize {
    if matches!(name.first(), Some(b'-' | b'0'..=b'9')) {
        return 0;
    }
    for len in 1..=4 {
        let Some(key) = name.get(..len) else { break };
        if !key.is_ascii() || key.iter().any(separator) {
            break;
        }
        if !i.checked_sub(1).and_then(|j| paths.get(j)).is_some_and(|p| p.starts_with(key))
            && !paths.get(i.saturating_add(1)).is_some_and(|p| p.starts_with(key))
        {
            return if matches!(key, b"*" | b"?") { 0 } else { len };
        }
    }
    0
}

fn pick<'a, H: HashKind>(
    out: &mut dyn Write,
    paths: &[&'a [u8]],
    action: Choice,
    rows: &BTreeMap<Vec<u8>, Row<H>>,
    palette: &crate::colour::Palette,
) -> Result<Vec<&'a [u8]>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let label = match action {
        Choice::Revert => "Revert",
        Choice::Update => "Update",
        Choice::Add => "Add untracked",
        Choice::Patch => "Patch update",
        Choice::Diff => "Review diff",
        Choice::Status => return Err(Error::invalid("status has no file prompt")),
    };
    let message = [palette.slot("prompt", b"\x1b[1;34m"), label.as_bytes(), palette.reset(), b">> "].concat();
    let mut picked = vec![false; paths.len()];
    loop {
        header(out, palette)?;
        for (n, (path, yes)) in paths.iter().zip(&picked).enumerate() {
            write!(out, "{}{:2}: ", if *yes { "*" } else { " " }, n.saturating_add(1)).map_err(output_error)?;
            if action != Choice::Add
                && let Some(row) = rows.get(*path)
            {
                row.columns(out)?;
            }
            let length = prefix(paths, n, path);
            let (key, tail) = path.split_at(length);
            if !key.is_empty() {
                let (start, end) = if palette.enabled() {
                    (palette.slot("prompt", b"\x1b[1;34m"), palette.reset())
                } else {
                    (b"[".as_slice(), b"]".as_slice())
                };
                for part in [start, key, end] {
                    out.write_all(part).map_err(output_error)?;
                }
            }
            out.write_all(tail).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
        }
        let Some(answer) = prompt(out, &message)? else { break };
        if answer.is_empty() {
            break;
        }
        if answer == b"?" {
            help(
                out,
                palette,
                &[
                    "Prompt help:",
                    "1          - select a single item",
                    "3-5        - select a range of items",
                    "2-3,6-9    - select multiple ranges",
                    "foo        - select item based on unique prefix",
                    "-...       - unselect specified items",
                    "*          - choose all items",
                    "           - (empty) finish selecting",
                ],
            )?;
            continue;
        }
        for token in tokens(&answer) {
            let arg = token.strip_prefix(b"-").unwrap_or(token);
            let state = arg.len() == token.len();
            if let Some(items) = range(arg, paths.len()) {
                if items.start < paths.len() {
                    if let Some(range) = picked.get_mut(items.start..items.end.min(paths.len())) {
                        range.fill(state);
                    }
                    continue;
                }
            } else {
                let index = paths.partition_point(|p| *p < arg);
                if !arg.is_empty()
                    && let Some(name) = paths.get(index)
                    && name.starts_with(arg)
                    && (*name == arg || !paths.get(index + 1).is_some_and(|p| p.starts_with(arg)))
                    && let Some(flag) = picked.get_mut(index)
                {
                    *flag = state;
                    continue;
                }
            }
            huh(palette, arg)?;
            break;
        }
        // A leading star finishes the list after any following exclusions.
        if action == Choice::Diff || answer.split(separator).next() == Some(b"*") {
            break;
        }
    }
    Ok(paths.iter().copied().zip(picked).filter_map(|(name, yes)| yes.then_some(name)).collect())
}

struct Selection<H: HashKind> {
    checked: Option<working::CheckedIndex<H>>,
    action: Choice,
    count: usize,
    untracked: Vec<Vec<u8>>,
}

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    settings: Settings,
) -> Result<crate::ExitStatus> {
    let mut answer = None;
    loop {
        let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let resumed = answer.is_some();
        if let Some(selection) = round(ctx, base, args, Some(settings), answer).map_err(|err| {
            if resumed && matches!(err.reason(), fori_core::Reason::Unsupported(_)) {
                Error::invalid(format!("interactive session already started: {err}"))
            } else {
                err
            }
        })? {
            if let Some(checked) = selection.checked {
                checked.publish(ctx)?;
            }
            for path in selection.untracked {
                for part in [b"note: ".as_slice(), &path, b" is untracked now.\n"] {
                    ctx.out.write_all(part).map_err(output_error)?;
                }
            }
            let count = selection.count;
            let verb = match selection.action {
                Choice::Update => "updated",
                Choice::Add => "added",
                Choice::Revert => "reverted",
                _ => "",
            };
            if !verb.is_empty() {
                writeln!(ctx.out, "{verb} {count} path{}\n", if count == 1 { "" } else { "s" })
                    .map_err(output_error)?;
            }
        }
        let palette = ctx.colour("interactive")?;
        answer = commands(ctx.out, &palette)?;
        if answer.is_none() {
            break;
        }
    }
    Ok(crate::ExitStatus::Success)
}

pub(crate) fn plan<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    args: &[OsString],
) -> Result<Option<working::CheckedIndex<H>>> {
    // commit --interactive owns the transaction and may still abort.
    Ok(round(ctx, base, args, None, None)?.and_then(|selection| selection.checked))
}

fn round<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    args: &[OsString],
    standalone: Option<Settings>,
    mut first: Option<Choice>,
) -> Result<Option<Selection<H>>> {
    if base.index.extension(b"sdir").is_some() || base.index.conflicts().next().is_some() {
        return Err(Error::unsupported("interactive conflicted or sparse index"));
    }
    crate::effects::index::check_write_config(ctx)?;
    let specs = super::patch::pathspec(ctx, args)?;
    if standalone.is_none() && specs.needs_attributes() {
        return Err(Error::unsupported("commit interactive attribute pathspec"));
    }
    let tracked = first != Some(Choice::Add);
    let listing = if standalone.is_none() || !tracked { Untracked::All } else { Untracked::No };
    let store = ctx.objects::<H>()?;
    let head = revision::head::<H>(&ctx.repo.layout)?;
    let scan = fori_work::scan(&ctx.repo, &base.index, listing)?;
    let mut attrs = crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &base.index, |id, buf| {
        store.read(id, buf).map(|_| ())
    })?;
    let mut rows = BTreeMap::<Vec<u8>, Row<H>>::new();
    let mut workspace = Workspace::default();
    let (mut old, mut new) = (Vec::new(), Vec::new());
    if tracked {
        // The menu compares like diff-index, including the empty staged side of intent entries.
        let trees = crate::show::Trees::new(&store);
        let tree = head.id.map(|id| revision::tree_id(trees.read(&id, &mut old)?, id, &old)).transpose()?;
        fori_diff::staged(&trees, tree, &base.index, fori_diff::Intent::Show, |change| {
            let mode = change.after.or(change.before).map_or(0, |item| item.mode);
            let gitlink = mode == 0o160000;
            if !attrs.matches(&specs, change.path, gitlink)? {
                return Ok(());
            }
            old.clear();
            new.clear();
            if let Some(item) = change.before {
                if item.mode == 0o160000 {
                    writeln!(old, "Subproject commit {}", item.id).map_err(output_error)?;
                } else {
                    store.read(&item.id, &mut old)?;
                }
            }
            if let Some(item) = change.after {
                if item.mode == 0o160000 {
                    writeln!(new, "Subproject commit {}", item.id).map_err(output_error)?;
                } else {
                    store.read(&item.id, &mut new)?;
                }
            }
            let diff = attrs.cleaner.indexed_attributes(change.path)?.get(b"diff");
            let before = change.before.map_or(0, |item| item.mode);
            let diff = super::patch::diff_attribute(before, mode, diff);
            let staged = Some(delta(ctx, &mut workspace, diff, &old, &new)?);
            rows.insert(change.path.to_vec(), Row { head: change.before, staged, ..Row::empty() });
            Ok(())
        })?;
        let policy = working::policy(ctx)?;
        let mut candidates = Vec::new();
        for (slot, actual) in base.index.slots().zip(&scan.tracked) {
            let e = base.index.entry(slot)?;
            if e.flags.skip_worktree || e.flags.assume_valid || !attrs.matches(&specs, e.path, e.mode == 0o160000)? {
                continue;
            }
            if e.mode == 0o160000 && actual.is_none_or(|f| f.mode & 0o170000 == 0o040000) {
                // The menu compares child HEADs, not dirt in the child worktree.
                let delta = if actual.is_none() {
                    Some("+0/-1")
                } else if super::gitlink::<H>(ctx, e.path)?.is_some_and(|tip| tip != e.id) {
                    Some("+1/-1")
                } else {
                    None
                };
                if let Some(delta) = delta {
                    rows.entry(e.path.to_vec()).or_insert_with(Row::empty).work = Some(delta.to_owned());
                }
                continue;
            }
            if e.mode == 0o160000 || actual.is_some_and(|f| !matches!(f.mode & 0o170000, 0o100000 | 0o120000)) {
                return Err(Error::unsupported("interactive special path"));
            }
            if let Some(file) = actual {
                if !e.flags.intent_to_add
                    && e.stat.compare(e.mode, &file.stat, file.mode, policy, false, false)
                        == fori_index::Comparison::Clean
                    && !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)
                {
                    continue;
                }
                if file.mode & 0o170000 == 0o100000 {
                    attrs.cleaner.preflight(e.path)?;
                }
            }
            candidates.push((e, actual));
        }
        for (e, actual) in candidates {
            old.clear();
            new.clear();
            if !e.flags.intent_to_add {
                store.read(&e.id, &mut old)?;
            }
            let mode = if let Some(file) = actual {
                let read = attrs.cleaner.read(e.path, file, &mut new)?;
                working::mode(&read.stat, Some(e.mode), policy)?
            } else {
                0
            };
            let diff =
                super::patch::diff_attribute(e.mode, mode, attrs.cleaner.indexed_attributes(e.path)?.get(b"diff"));
            // Diffstat omits an empty intent entry from the work column unless it is binary.
            if old == new && mode == e.mode && !(e.flags.intent_to_add && diff == fori_repo::Attribute::Unset) {
                continue;
            }
            rows.entry(e.path.to_vec()).or_insert_with(Row::empty).work =
                Some(delta(ctx, &mut workspace, diff, &old, &new)?);
        }
    }
    let mut untracked = Vec::new();
    for path in scan.untracked.iter() {
        if !path.ends_with(b"/")
            && (!specs.needs_attributes() || attrs.reachable(&specs, path)?)
            && attrs.matches(&specs, path, false)?
        {
            untracked.push(path);
        }
    }
    drop(attrs);
    let palette = ctx.colour("interactive")?;
    let mut show = first.is_none();
    let (action, count) = loop {
        if show {
            if !rows.is_empty() {
                header(ctx.out, &palette)?;
            }
            for (n, (name, row)) in rows.iter().enumerate() {
                write!(ctx.out, " {:2}: ", n.saturating_add(1)).map_err(output_error)?;
                row.columns(ctx.out)?;
                ctx.out.write_all(name).and_then(|()| ctx.out.write_all(b"\n")).map_err(output_error)?;
            }
            ctx.out.write_all(b"\n").map_err(output_error)?;
            show = false;
        }
        let action = match first.take() {
            Some(action) => action,
            // Standalone actions must collect fresh paths after the next command prompt.
            None if standalone.is_some() => return Ok(None),
            None => match commands(ctx.out, &palette)? {
                Some(action) => action,
                None => break (Choice::Update, 0),
            },
        };
        if action == Choice::Status {
            show = true;
            continue;
        }
        let mut choices = if action == Choice::Add {
            untracked.clone()
        } else {
            rows.iter().filter(|(_, r)| r.eligible(action)).map(|(n, _)| n.as_slice()).collect()
        };
        if action == Choice::Patch {
            let empty = choices.is_empty();
            choices.retain(|path| {
                rows.get(*path)
                    .is_some_and(|row| row.staged.as_deref() != Some("binary") && row.work.as_deref() != Some("binary"))
            });
            if choices.is_empty() {
                let message = if empty { "No changes." } else { "Only binary files changed." };
                writeln!(std::io::stderr().lock(), "{message}").map_err(output_error)?;
            }
        } else if action == Choice::Add && choices.is_empty() {
            writeln!(ctx.out, "No untracked files.").map_err(output_error)?;
        }
        let picked =
            pick(ctx.out, &choices, action, &rows, &palette)?.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>();
        if picked.is_empty() {
            if action != Choice::Patch {
                writeln!(ctx.out).map_err(output_error)?;
            }
            continue;
        }
        if action == Choice::Diff {
            let mut args = vec![OsString::from("--cached")];
            if let Some(settings) = standalone {
                if let Some(n) = settings.context {
                    args.push(format!("--unified={n}").into());
                }
                if let Some(n) = settings.inter_hunk {
                    args.push(format!("--inter-hunk-context={n}").into());
                }
            }
            args.push("--".into());
            for path in picked {
                args.push(OsStr::from_bytes(&[b":(top,literal)".as_slice(), &path].concat()).to_owned());
            }
            crate::diff_tree::diff(ctx, &args)?;
            writeln!(ctx.out).map_err(output_error)?;
            continue;
        }
        if action == Choice::Patch {
            if rows.values().any(|r| r.choice.is_some()) {
                return Err(Error::invalid("finish the current selection before patching"));
            }
            let mode = super::patch::Mode::Picked(standalone.unwrap_or_default());
            let checked = super::patch::plan(ctx, base, &picked, mode)?;
            return Ok(Some(Selection { checked, action, count: picked.len(), untracked: Vec::new() }));
        }
        let count = picked.len();
        for name in picked {
            rows.entry(name).or_insert_with(Row::empty).choice = Some(action);
        }
        if standalone.is_some() {
            break (action, count);
        }
    };
    let mut paths = Vec::new();
    let mut undo = Vec::new();
    for (name, row) in rows {
        match row.choice {
            Some(Choice::Revert) => undo.push((name, row.head)),
            Some(Choice::Update | Choice::Add) => paths.push(name),
            _ => (),
        }
    }
    if paths.is_empty() && undo.is_empty() {
        return Ok(None);
    }
    let (reservation, mut updates) = if paths.is_empty() {
        let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?;
        working::preflight_racy(&base, &mut cleaner)?;
        (working::LockedIndex::reserve(ctx, &base)?, working::Updates::for_image(&base))
    } else {
        let mut watch = crate::monitor::query(&ctx.repo, &base)?;
        watch.reuse = false;
        let opts = super::Options { picked: true, ..Default::default() };
        let (held, updates, status) = super::plan(ctx, &base, &opts, &paths, Some(scan), watch, None, None, None)?;
        if status != crate::ExitStatus::Success {
            return Err(Error::invalid("interactive update failed"));
        }
        (held, updates)
    };
    let mut notes = Vec::new();
    if !undo.is_empty() && revision::head::<H>(&ctx.repo.layout)? != head {
        return Err(Error::invalid("HEAD changed during interactive revert"));
    }
    for (path, head) in undo {
        updates.push(
            &path,
            match head {
                Some(e) => working::Action::Stage(0, e.id, e.mode, Default::default(), Default::default()),
                None => working::Action::Remove,
            },
        );
        if head.is_none() {
            notes.push(path);
        }
    }
    let checked = reservation.bind(base)?.check(ctx, updates)?;
    Ok(Some(Selection { checked: Some(checked), action, count, untracked: notes }))
}
