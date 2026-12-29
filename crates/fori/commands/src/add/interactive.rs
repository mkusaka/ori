//! The menu holds a list of choices, not a lock. Revalidate the original
//! index after the last prompt and before writing any selected content.
use super::{Context, Snapshot, working};
use crate::{output_error, revision, stage};
use fori_core::{Error, HashKind, Result};
use fori_diff::{
    Item,
    text::{Workspace, is_binary},
};
use fori_work::{Cleaner, Untracked};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, PartialEq)]
enum Choice {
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
    fn eligible(&self, action: Choice) -> bool {
        match action {
            Choice::Revert | Choice::Diff => self.staged.is_some(),
            Choice::Update | Choice::Patch => self.work.is_some(),
            Choice::Add => false,
        }
    }
}
fn delta(workspace: &mut Workspace, old: &[u8], new: &[u8]) -> String {
    if is_binary(old) || is_binary(new) {
        return "binary".into();
    }
    let (mut plus, mut minus) = (0usize, 0usize);
    for edit in workspace.diff(old, new, Default::default()) {
        plus = plus.saturating_add(edit.new.len());
        minus = minus.saturating_add(edit.old.len());
    }
    format!("+{plus}/-{minus}")
}
fn prompt(out: &mut dyn Write, message: &[u8]) -> Result<Vec<u8>> {
    out.write_all(message).and_then(|()| out.flush()).map_err(output_error)?;
    let mut line = Vec::new();
    io::stdin().lock().take(65537).read_until(b'\n', &mut line).map_err(|e| Error::io("read choice", "stdin", e))?;
    if line.len() > 65536 {
        return Err(Error::invalid("choice too long"));
    }
    Ok(line)
}
fn commands(out: &mut dyn Write, palette: &crate::colour::Palette) -> Result<Vec<u8>> {
    let header = palette.slot("header", b"\x1b[1m");
    let key = palette.slot("prompt", b"\x1b[1;34m");
    let reset = palette.reset();
    let mut menu = [header, b"*** Commands ***", reset, b"\n"].concat();
    for (i, name) in ["status", "update", "revert", "add untracked", "patch", "diff", "quit", "help"].iter().enumerate()
    {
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
    prompt(out, &menu)
}

fn number(raw: &[u8]) -> Option<usize> {
    std::str::from_utf8(raw).ok()?.parse().ok()
}
fn pick<'a>(out: &mut dyn Write, paths: &[&'a [u8]], action: Choice) -> Result<Vec<&'a [u8]>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut picked = vec![false; paths.len()];
    loop {
        for (n, (path, yes)) in paths.iter().zip(&picked).enumerate() {
            write!(out, "{}{:3}: ", if *yes { "*" } else { " " }, n.saturating_add(1)).map_err(output_error)?;
            out.write_all(path).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
        }
        let answer = prompt(
            out,
            match action {
                Choice::Revert => b"Revert>> ",
                Choice::Update => b"Update>> ",
                Choice::Add => b"Add untracked>> ",
                Choice::Patch => b"Patch update>> ",
                Choice::Diff => b"Review diff> ",
            },
        )?;
        if answer.trim_ascii().is_empty() {
            break;
        }
        for token in answer.split(|&b| b == b',' || b.is_ascii_whitespace()).filter(|s| !s.is_empty()) {
            let arg = token.strip_prefix(b"-").unwrap_or(token);
            let state = arg.len() == token.len();
            if arg == b"*" {
                picked.fill(state);
                continue;
            }
            let mut pair = arg.splitn(2, |&b| b == b'-');
            if let Some(start) = pair.next().and_then(number) {
                let end = match pair.next() {
                    None => start,
                    Some(b"") => paths.len(),
                    Some(text) => number(text).unwrap_or_default(),
                };
                if let Some(begin) = start.checked_sub(1)
                    && let Some(range) = picked.get_mut(begin..end)
                {
                    range.fill(state);
                    continue;
                }
            } else {
                let mut matches = paths.iter().zip(&mut picked).filter(|(p, _)| p.starts_with(arg));
                if let Some((_, flag)) = matches.next()
                    && matches.next().is_none()
                {
                    *flag = state;
                    continue;
                }
            }
            writeln!(out, "Huh ({})?", String::from_utf8_lossy(token)).map_err(output_error)?;
        }
        if action == Choice::Diff {
            break;
        }
    }
    Ok(paths.iter().copied().zip(picked).filter_map(|(name, yes)| yes.then_some(name)).collect())
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<crate::ExitStatus> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if let Some(checked) = plan(ctx, base, args)? {
        checked.publish(ctx)?;
    }
    Ok(crate::ExitStatus::Success)
}

pub(crate) fn plan<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    args: &[OsString],
) -> Result<Option<working::CheckedIndex<H>>> {
    if base.index.extension(b"sdir").is_some() || base.index.conflicts().next().is_some() {
        return Err(Error::unsupported("interactive conflicted or sparse index"));
    }
    crate::effects::index::check_write_config(ctx)?;
    let specs = fori_repo::Pathspec::parse(&ctx.repo.layout.prefix, args)?;
    if specs.needs_attributes() {
        return Err(Error::unsupported("interactive attribute pathspec"));
    }
    let store = ctx.objects::<H>()?;
    let head = revision::head::<H>(&ctx.repo.layout)?;
    let scan = fori_work::scan(&ctx.repo, &base.index, Untracked::All)?;
    let mut rows = BTreeMap::<Vec<u8>, Row<H>>::new();
    let mut workspace = Workspace::default();
    let (mut old, mut new) = (Vec::new(), Vec::new());
    stage::changes(&store, head.id, &base.index, false, |change| {
        if !specs.matches(change.path, None)? {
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
        rows.insert(
            change.path.to_vec(),
            Row { head: change.before, staged: Some(delta(&mut workspace, &old, &new)), ..Row::empty() },
        );
        Ok(())
    })?;
    let policy = working::policy(ctx)?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?;
    let mut candidates = Vec::new();
    for (slot, actual) in base.index.slots().zip(&scan.tracked) {
        let e = base.index.entry(slot)?;
        if e.flags.skip_worktree || e.flags.assume_valid || !specs.matches(e.path, None)? {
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
                && e.stat.compare(e.mode, &file.stat, file.mode, policy, false, false) == fori_index::Comparison::Clean
                && !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)
            {
                continue;
            }
            cleaner.preflight(e.path)?;
        }
        candidates.push((e, actual));
    }
    let mut untracked = Vec::new();
    for path in scan.untracked.iter() {
        if !path.ends_with(b"/") && specs.matches(path, None)? {
            untracked.push(path);
        }
    }
    for (e, actual) in candidates {
        old.clear();
        new.clear();
        if !e.flags.intent_to_add {
            store.read(&e.id, &mut old)?;
        }
        if let Some(file) = actual {
            let read = cleaner.read(e.path, file, &mut new)?;
            if !e.flags.intent_to_add && old == new && working::mode(&read.stat, Some(e.mode), policy)? == e.mode {
                continue;
            }
        }
        rows.entry(e.path.to_vec()).or_insert_with(Row::empty).work = Some(delta(&mut workspace, &old, &new));
    }
    drop(cleaner);
    let palette = ctx.colour("interactive")?;
    let mut show = true;
    loop {
        if show {
            if !rows.is_empty() {
                for part in
                    [palette.slot("header", b"\x1b[1m"), b"           staged     unstaged path", palette.reset(), b"\n"]
                {
                    ctx.out.write_all(part).map_err(output_error)?;
                }
            }
            for (n, (name, row)) in rows.iter().enumerate() {
                write!(
                    ctx.out,
                    "{:3}: {:>12} {:>12} ",
                    n.saturating_add(1),
                    row.staged.as_deref().unwrap_or("unchanged"),
                    row.work.as_deref().unwrap_or("nothing")
                )
                .map_err(output_error)?;
                ctx.out.write_all(name).and_then(|()| ctx.out.write_all(b"\n")).map_err(output_error)?;
            }
            ctx.out.write_all(b"\n").map_err(output_error)?;
            show = false;
        }
        let answer = commands(ctx.out, &palette)?;
        if answer.is_empty() {
            ctx.out.write_all(b"\n").map_err(output_error)?;
        }
        let action = match answer.trim_ascii() {
            b"" | b"7" | b"q" | b"quit" => {
                ctx.out.write_all(b"Bye.\n").map_err(output_error)?;
                break;
            }
            b"1" | b"s" | b"status" => {
                show = true;
                continue;
            }
            b"2" | b"u" | b"update" => Choice::Update,
            b"3" | b"r" | b"revert" => Choice::Revert,
            b"4" | b"a" | b"add" => Choice::Add,
            b"5" | b"p" | b"patch" => Choice::Patch,
            b"6" | b"d" | b"diff" => Choice::Diff,
            b"8" | b"h" | b"help" => {
                for line in [
                    "status        - show paths with changes",
                    "update        - add working tree state to the staged set of changes",
                    "revert        - revert staged set of changes back to the HEAD version",
                    "patch         - pick hunks and update selectively",
                    "diff          - view diff between HEAD and index",
                    "add untracked - add contents of untracked files to the staged set of changes",
                ] {
                    for part in [palette.slot("help", b"\x1b[1;31m"), line.as_bytes(), palette.reset(), b"\n"] {
                        ctx.out.write_all(part).map_err(output_error)?;
                    }
                }
                continue;
            }
            unknown => {
                let token = unknown.split(u8::is_ascii_whitespace).next().unwrap_or_default();
                let mut err = io::stderr().lock();
                for part in [palette.slot("error", b"\x1b[1;31m"), b"Huh (", token, b")?", palette.reset(), b"\n"] {
                    err.write_all(part).map_err(output_error)?;
                }
                continue;
            }
        };
        let choices = if action == Choice::Add {
            untracked.clone()
        } else {
            rows.iter().filter(|(_, r)| r.eligible(action)).map(|(n, _)| n.as_slice()).collect()
        };
        let picked = pick(ctx.out, &choices, action)?.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>();
        if picked.is_empty() {
            continue;
        }
        if action == Choice::Diff {
            let mut args = vec![OsString::from("--cached"), OsString::from("--")];
            for path in picked {
                args.push(OsStr::from_bytes(&[b":(top,literal)".as_slice(), &path].concat()).to_owned());
            }
            crate::diff_tree::diff(ctx, &args)?;
            continue;
        }
        if action == Choice::Patch {
            if rows.values().any(|r| r.choice.is_some()) {
                return Err(Error::invalid("finish the current selection before patching"));
            }
            return super::patch::plan(ctx, base, &picked, super::patch::Mode::Patch);
        }
        for name in picked {
            rows.entry(name).or_insert_with(Row::empty).choice = Some(action);
        }
    }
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
        let (held, updates, status) =
            super::plan(ctx, &base, &super::Options::default(), &paths, Some(scan), watch, None)?;
        if status != crate::ExitStatus::Success {
            return Err(Error::invalid("interactive update failed"));
        }
        (held, updates)
    };
    for (path, head) in undo {
        updates.push(
            &path,
            match head {
                Some(e) => working::Action::Stage(0, e.id, e.mode, Default::default(), Default::default()),
                None => working::Action::Remove,
            },
        );
    }
    reservation.bind(base)?.check(ctx, updates).map(Some)
}
