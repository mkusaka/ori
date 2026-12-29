//! Select changes against the exact bytes used to generate each hunk. Do
//! not hold an index lock while waiting for a user or an external editor.
use super::{Context, ExitStatus, Snapshot, working};
use crate::{output_error, revision};
use fori_core::{Error, HashKind, ObjectKind, Result, hash_object};
use fori_diff::text::{Workspace, is_binary};
use fori_work::{Cleaner, Untracked};
use std::io::{self, BufRead, Write};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Menu,
    Patch,
    Edit,
}

struct Selection<'a> {
    path: &'a [u8],
    mode: u32,
    data: Vec<u8>,
    stat: fori_index::StatData,
}

pub(super) fn select<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    mode: Mode,
) -> Result<ExitStatus> {
    if let Some(checked) = plan(ctx, base, specs, mode)? {
        checked.publish(ctx)?;
    }
    Ok(ExitStatus::Success)
}

pub(crate) fn plan<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    mode: Mode,
) -> Result<Option<working::CheckedIndex<H>>> {
    if base.index.extension(b"sdir").is_some() || base.index.conflicts().next().is_some() {
        return Err(Error::unsupported("patch on sparse or unmerged index"));
    }
    let unified = crate::diff_tree::options::configured_patch(&ctx.repo.config)?;
    crate::effects::index::check_write_config(ctx)?;
    let policy = working::policy(ctx)?;
    let store = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let scan = fori_work::scan(&ctx.repo, &base.index, Untracked::No)?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, out| store.read(id, out).map(|_| ()))?;
    let mut files = Vec::new();
    for (slot, file) in base.index.slots().zip(&scan.tracked) {
        let e = base.index.entry(slot)?;
        if e.flags.assume_valid
            || e.flags.skip_worktree
            || (!specs.is_empty() && !specs.iter().any(|p| super::matches(p, e.path)))
        {
            continue;
        }
        if e.mode & 0o170000 != 0o100000 || file.is_some_and(|f| f.mode & 0o170000 != 0o100000) {
            return Err(Error::unsupported("interactive type change or gitlink"));
        }
        if let Some(f) = file {
            if !e.flags.intent_to_add
                && e.stat.compare(e.mode, &f.stat, f.mode, policy, false, false) == fori_index::Comparison::Clean
                && !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)
            {
                continue;
            }
            cleaner.preflight(e.path)?;
        }
        files.push((e, file));
    }
    if mode == Mode::Edit && files.len() > 1 {
        return Err(Error::unsupported("multi-file patch editor"));
    }
    working::preflight_racy(&base, &mut cleaner)?;
    let mut workspace = Workspace::default();
    let (mut old, mut new, mut patch) = (Vec::new(), Vec::new(), Vec::new());
    let mut selected = Vec::new();
    let mut input = io::stdin().lock();
    let mut shown = false;
    let mut binary = false;
    let mut quit = false;
    for (e, file) in files {
        if quit {
            break;
        }
        old.clear();
        new.clear();
        patch.clear();
        if !e.flags.intent_to_add {
            store.read(&e.id, &mut old)?;
        }
        let (work_mode, stat) = if let Some(f) = file {
            let read = cleaner.read(e.path, f, &mut new)?;
            (working::mode(&read.stat, Some(e.mode), policy)?, read.stat.stat)
        } else {
            (0, Default::default())
        };
        if old == new && work_mode == e.mode && !e.flags.intent_to_add {
            continue;
        }
        if is_binary(&old) || is_binary(&new) {
            binary = true;
            continue;
        }
        let id = hash_object::<H>(ObjectKind::Blob, &new)?;
        let old_hex = e.id.hex();
        let new_hex = id.hex();
        let before = revision::abbreviated(&store, e.id, &old_hex, minimum)?;
        let after = revision::abbreviated(&store, id, &new_hex, minimum)?;
        workspace.unified(&old, &new, unified, &mut patch)?;
        let mut header = Vec::new();
        for part in [b"diff --git a/".as_slice(), e.path, b" b/", e.path, b"\n"] {
            header.extend_from_slice(part);
        }
        if file.is_none() {
            writeln!(header, "deleted file mode {:o}", e.mode).map_err(output_error)?;
        }
        if e.flags.intent_to_add {
            writeln!(header, "new file mode {work_mode:o}").map_err(output_error)?;
        }
        header.extend_from_slice(b"index ");
        if e.flags.intent_to_add {
            header.extend(std::iter::repeat_n(b'0', before.len()));
        } else {
            header.extend_from_slice(before);
        }
        header.extend_from_slice(b"..");
        if file.is_none() {
            header.extend(std::iter::repeat_n(b'0', after.len()));
        } else {
            header.extend_from_slice(after);
        }
        if file.is_some() && !e.flags.intent_to_add && work_mode == e.mode {
            write!(header, " {:o}", e.mode).map_err(output_error)?;
        }
        header.push(b'\n');
        // Empty additions and deletions have no @@ lines, but the file
        // header is still a selectable change. Never infer assent from EOF.
        if patch.is_empty() && (file.is_none() || e.flags.intent_to_add) && mode != Mode::Edit {
            shown = true;
            ctx.out.write_all(&header).map_err(output_error)?;
            let prompt = if file.is_none() {
                b"(1/1) Stage deletion [y,n,q,a,d,p,P,?]? "
            } else {
                b"(1/1) Stage addition [y,n,q,a,d,p,P,?]? "
            };
            let decision = answer(ctx.out, &mut input, prompt)?;
            ctx.out.write_all(b"\n").map_err(output_error)?;
            if decision == b'q' {
                break;
            }
            if matches!(decision, b'y' | b'a') {
                selected.push(Selection { path: e.path, mode: work_mode, data: Vec::new(), stat });
            }
            continue;
        }
        if e.flags.intent_to_add {
            header.extend_from_slice(b"--- /dev/null\n");
        } else {
            header.extend_from_slice(b"--- a/");
            header.extend_from_slice(e.path);
            header.push(b'\n');
        }
        if file.is_none() {
            header.extend_from_slice(b"+++ /dev/null\n");
        } else {
            header.extend_from_slice(b"+++ b/");
            header.extend_from_slice(e.path);
            header.push(b'\n');
        }
        shown = true;
        let mut chosen = Vec::new();
        let mut new_mode = e.mode;
        if mode == Mode::Edit {
            header.extend_from_slice(&patch);
            let edited = crate::config::editor::edit(ctx, "ADD_EDIT.patch", &header)?;
            let start = edited
                .windows(4)
                .position(|s| s == b"\n@@ ")
                .map(|n| n.saturating_add(1))
                .ok_or_else(|| Error::invalid("no patch hunks"))?;
            chosen.extend_from_slice(edited.get(start..).ok_or_else(|| Error::invalid("edited patch"))?);
        } else {
            ctx.out.write_all(&header).map_err(output_error)?;
            if file.is_some() && work_mode != e.mode {
                writeln!(ctx.out, "old mode {:o}\nnew mode {work_mode:o}", e.mode).map_err(output_error)?;
                match answer(ctx.out, &mut input, b"Stage mode change [y,n,q,?]? ")? {
                    b'y' => new_mode = work_mode,
                    b'q' => break,
                    _ => (),
                }
            }
            let mut offsets = Vec::new();
            let mut pos = 0usize;
            for line in patch.split_inclusive(|&c| c == b'\n') {
                if line.starts_with(b"@@ ") {
                    offsets.push(pos);
                }
                pos = pos.saturating_add(line.len());
            }
            let count = offsets.len();
            offsets.push(patch.len());
            'hunks: for (i, bounds) in offsets.windows(2).enumerate() {
                let [start, end] = bounds else { continue };
                let hunk = patch.get(*start..*end).ok_or_else(|| Error::corrupt("hunk offsets"))?;
                let action = if file.is_none() {
                    "deletion [y,n,q,a,d,p,P,?]"
                } else if e.flags.intent_to_add {
                    "addition [y,n,q,a,d,e,p,P,?]"
                } else {
                    "this hunk [y,n,q,a,d,e,p,P,?]"
                };
                let prompt = format!("({}/{count}) Stage {action}? ", i.saturating_add(1));
                loop {
                    ctx.out.write_all(hunk).map_err(output_error)?;
                    match answer(ctx.out, &mut input, prompt.as_bytes())? {
                        b'y' => chosen.extend_from_slice(hunk),
                        b'n' => (),
                        b'a' => {
                            chosen.extend_from_slice(patch.get(*start..).ok_or_else(|| Error::corrupt("hunk offset"))?);
                            break 'hunks;
                        }
                        b'q' => {
                            quit = true;
                            break 'hunks;
                        }
                        b'd' => break 'hunks,
                        b'e' => {
                            let mut draft = hunk.to_vec();
                            let accepted = loop {
                                draft = crate::config::editor::edit(ctx, "addp-hunk-edit.diff", &draft)?;
                                if draft.is_empty() {
                                    break false;
                                }
                                if edit_hunk(&old, &mut chosen, &draft)? {
                                    break true;
                                }
                                if answer(
                                    ctx.out,
                                    &mut input,
                                    b"Your edited hunk does not apply. Edit again (saying \"no\" discards!) [y/n]? ",
                                )? != b'y'
                                {
                                    break false;
                                }
                            };
                            if !accepted {
                                continue;
                            }
                        }
                        b'p' | b'P' => continue,
                        _ => {
                            ctx.out.write_all(b"y - stage this hunk\nn - skip this hunk\nq - stop selecting\na - stage the rest of this file\nd - skip the rest of this file\ne - edit this hunk\n").map_err(output_error)?;
                            continue;
                        }
                    }
                    break;
                }
            }
            ctx.out.write_all(b"\n").map_err(output_error)?;
        }
        if chosen.is_empty() && new_mode == e.mode {
            continue;
        }
        let data = if chosen == patch {
            new.clone()
        } else if chosen.is_empty() {
            old.clone()
        } else {
            crate::apply::selected(&old, &chosen, false, true)?.ok_or_else(|| Error::invalid("patch does not apply"))?
        };
        if file.is_none() && data.is_empty() {
            new_mode = 0;
        }
        // Only the full, unchanged worktree image can vouch for stat data.
        // A partial or edited hunk must remain visible to diff-files.
        let stat = if new_mode == work_mode && data == new { stat } else { Default::default() };
        selected.push(Selection { path: e.path, mode: new_mode, data, stat });
    }
    if !shown {
        ctx.out
            .write_all(if binary { b"Only binary files changed.\n" } else { b"No changes.\n" })
            .map_err(output_error)?;
    }
    if selected.is_empty() {
        return Ok(None);
    }
    let held = working::LockedIndex::reserve(ctx, &base)?;
    let mut tx = store.transaction();
    let mut updates = working::Updates::for_image(&base);
    for file in selected {
        let action = if file.mode == 0 {
            working::Action::Remove
        } else {
            let id = tx.write(ObjectKind::Blob, &file.data)?;
            working::Action::Stage(0, id, file.mode, file.stat, Default::default())
        };
        updates.push(file.path, action);
    }
    tx.commit()?;
    drop(cleaner);
    held.bind(base)?.check(ctx, updates).map(Some)
}

// Validate an edit against the selected prefix, never against a new index
// read. An invalid edit must not discard earlier choices or reach publication.
fn edit_hunk(old: &[u8], chosen: &mut Vec<u8>, draft: &[u8]) -> Result<bool> {
    let start = chosen.len();
    // Like git apply, stop the body at trailing non-diff text. Do not
    // silently drop changes following an invalid line inside a hunk.
    let mut trailing = false;
    let mut malformed = false;
    for line in draft.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"@@ ") || matches!(line.first(), Some(b'+' | b'-' | b' ' | b'\n' | b'\\')) {
            if trailing {
                malformed = true;
                break;
            }
            chosen.extend_from_slice(line);
        } else {
            trailing = true;
        }
    }
    if !malformed && draft.starts_with(b"@@ ") && chosen.len() > start {
        match crate::apply::selected(old, chosen, false, true) {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => (),
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => (),
            Err(e) => return Err(e),
        }
    }
    chosen.truncate(start);
    Ok(false)
}

fn answer(out: &mut dyn Write, input: &mut impl BufRead, prompt: &[u8]) -> Result<u8> {
    use std::io::Read;
    let keys = prompt.rsplit(|&b| b == b'[').next().unwrap_or_default();
    let mut line = Vec::new();
    loop {
        out.write_all(prompt).and_then(|()| out.flush()).map_err(output_error)?;
        line.clear();
        if input.take(4097).read_until(b'\n', &mut line).map_err(|e| Error::io("read answer", "stdin", e))? == 0 {
            return Ok(b'q');
        }
        if line.len() > 4096 {
            return Err(Error::invalid("answer too long"));
        }
        match line.trim_ascii() {
            [one] if b"ynqadepP?".contains(one) && keys.contains(one) => return Ok(*one),
            [one] => writeln!(out, "Unknown command '{}' (use '?' for help)", char::from(*one)),
            [] => continue,
            text => writeln!(out, "Only one letter is expected, got '{}'", String::from_utf8_lossy(text)),
        }
        .map_err(output_error)?;
    }
}
