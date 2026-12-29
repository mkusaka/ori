//! Autosquash changes replay order, not the graph being traversed. Keep
//! the destination and all its amendments together in original order.
use super::{Outcome, Pick, record};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Pick,
    Reword,
    Merge,
    Squash,
    Fixup,
    Replace,
    EditFixup,
    PartialSquash,
    CombinedSquash,
    CombinedFixup,
}
impl Mode {
    pub(super) fn edits_fold(self) -> bool {
        matches!(self, Self::Squash | Self::EditFixup | Self::CombinedSquash | Self::CombinedFixup)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Step<H: HashKind> {
    pub id: Id<H>,
    pub mode: Mode,
}
impl<H: HashKind> Step<H> {
    pub(super) fn verb(self) -> &'static [u8] {
        match self.mode {
            Mode::Pick => b"pick ",
            Mode::Reword => b"reword ",
            Mode::Merge => b"merge -C ",
            Mode::Squash | Mode::PartialSquash | Mode::CombinedSquash => b"squash ",
            Mode::Fixup | Mode::CombinedFixup => b"fixup ",
            Mode::Replace => b"fixup -C ",
            Mode::EditFixup => b"fixup -c ",
        }
    }
}

pub(super) fn order<H: HashKind>(objects: &ObjectStore<H>, ids: &[Id<H>], autosquash: bool) -> Result<Vec<Step<H>>> {
    if !autosquash {
        return Ok(ids.iter().map(|&id| Step { id, mode: Mode::Pick }).collect());
    }
    let mut groups: Vec<Vec<Step<H>>> = Vec::new();
    let mut subjects = BTreeMap::<Vec<u8>, usize>::new();
    let mut targets = BTreeMap::<Id<H>, usize>::new();
    let mut raw = Vec::new();
    for &id in ids {
        objects.read(&id, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        let mut title = Vec::new();
        crate::pretty::commit_subject(commit.message(), &mut title);
        let subject = title.as_slice();
        let mut key = subject;
        while let Some(rest) = key
            .strip_prefix(b"fixup! ")
            .or_else(|| key.strip_prefix(b"amend! "))
            .or_else(|| key.strip_prefix(b"squash! "))
        {
            key = rest.trim_ascii_start();
        }
        if key != subject && !key.is_empty() {
            let dest = subjects.get(key).copied().or_else(|| {
                if key.len() >= 4 && key.iter().all(u8::is_ascii_hexdigit) {
                    let mut matching = targets.iter().filter(|(oid, _)| oid.hex().as_bytes().starts_with(key));
                    let (_, idx) = matching.next()?;
                    if matching.next().is_none() {
                        return Some(*idx);
                    }
                }
                subjects.iter().filter_map(|(s, &i)| s.starts_with(key).then_some(i)).min()
            });
            if let Some(idx) = dest {
                let mode = if subject.starts_with(b"amend! ") {
                    Mode::Replace
                } else if subject.starts_with(b"squash! ") {
                    Mode::Squash
                } else {
                    Mode::Fixup
                };
                groups.get_mut(idx).ok_or_else(|| Error::corrupt("invalid fixup group"))?.push(Step { id, mode });
                targets.insert(id, idx);
                continue;
            }
        }
        subjects.entry(title).or_insert(groups.len());
        targets.insert(id, groups.len());
        groups.push(vec![Step { id, mode: Mode::Pick }]);
    }
    Ok(groups.into_iter().flatten().collect())
}

// Git sequencer.c:squash_subject_comment_len keeps the marker visible only to the editor.
fn squash_message(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut subject = text.starts_with(b"squash!") || text.starts_with(b"fixup!") || text.starts_with(b"amend!");
    for line in text.split_inclusive(|&b| b == b'\n') {
        subject &= !line.trim_ascii().is_empty();
        if subject {
            out.extend_from_slice(b"# ");
        }
        out.extend_from_slice(line);
    }
    out
}

/// A failed amendment exposes a combined message even for a plain fixup.
/// The next commit editor consumes it and amends HEAD, not the failed pick.
pub(super) fn stop<H: HashKind>(
    ctx: &crate::Context<'_>,
    objects: &ObjectStore<H>,
    head: Id<H>,
    source: Id<H>,
    mode: Mode,
    pending: &[Id<H>],
    last: bool,
) -> Result<Vec<u8>> {
    use crate::effects::sequence::state;
    use std::io::Write;
    let mut raw = Vec::new();
    objects.read(&head, &mut raw)?;
    let message = Commit::<H>::parse(&raw)?.message();
    // Git sequencer.c:update_squash_messages.
    let mut text = b"# This is a combination of 2 commits.\n# This is the 1st commit message:\n\n".to_vec();
    text.extend_from_slice(message.trim_ascii_end());
    let fixup = mode == Mode::Fixup;
    if fixup {
        state(ctx, "rebase-merge/message-fixup", message)?;
    }
    objects.read(&source, &mut raw)?;
    let incoming = Commit::<H>::parse(&raw)?.message().trim_ascii_end();
    if fixup {
        text.extend_from_slice(b"\n\n# The commit message #2 will be skipped:\n\n");
        for line in incoming.split(|&b| b == b'\n') {
            text.extend_from_slice(if line.is_empty() { b"#" } else { b"# " });
            text.extend_from_slice(line);
            text.push(b'\n');
        }
    } else {
        text.extend_from_slice(b"\n\n# This is the commit message #2:\n\n");
        text.extend_from_slice(&squash_message(incoming));
        text.push(b'\n');
        if last {
            state(ctx, "SQUASH_MSG", &text)?;
        }
    }
    let mut mappings = Vec::new();
    for id in pending {
        writeln!(mappings, "{id}").map_err(crate::output_error)?;
    }
    state(ctx, "rebase-merge/rewritten-pending", &mappings)?;
    let verb = if fixup { "fixup" } else { "squash" };
    state(ctx, "rebase-merge/current-fixups", format!("{verb} {source}").as_bytes())?;
    state(ctx, "rebase-merge/message-squash", &text)?;
    Ok(text)
}

/// Intermediate amendments use the commented combination message verbatim.
/// They have the same parents as the final amendment, so replacing their
/// messages does not change any of the precomputed descendant links.
pub(super) fn combine<H: HashKind>(objects: &ObjectStore<H>, picks: &mut [Pick<H>]) -> Result<()> {
    use std::io::Write;
    let mut raw = Vec::new();
    for group in picks.chunk_by_mut(|_, next| matches!(next.mode, Mode::Squash | Mode::Fixup)) {
        let [base, rest @ ..] = group else { continue };
        if rest.len() < 2 || !matches!(base.mode, Mode::Pick | Mode::Reword) {
            continue;
        }
        let count = rest.iter().filter(|p| matches!(p.commit, Outcome::Commit(..))).count();
        if count < 2 {
            continue;
        }
        // Git sequencer.c: update_squash_messages and add_squash_message_header.
        let mut parts = b"# This is the 1st commit message:\n\n".to_vec();
        parts.extend_from_slice(base.plan.text.trim_ascii_end());
        parts.push(b'\n');
        let mut edit = false;
        let mut number = 1usize;
        for pick in rest {
            let Outcome::Commit(id, body) = &mut pick.commit else { continue };
            number = number.saturating_add(1);
            let last = number > count;
            edit |= pick.mode == Mode::Squash;
            if last && !edit {
                // An all-fixup run ends with the original message, as
                // already encoded by amend(). No editor is invoked.
                break;
            }
            if pick.mode == Mode::Fixup {
                writeln!(parts, "\n# The commit message #{number} will be skipped:\n").map_err(crate::output_error)?;
                objects.read(&pick.source, &mut raw)?;
                let original = Commit::<H>::parse(&raw)?;
                for line in original.message().trim_ascii_end().split(|&b| b == b'\n') {
                    parts.extend_from_slice(if line.is_empty() { b"#" } else { b"# " });
                    parts.extend_from_slice(line);
                    parts.push(b'\n');
                }
            } else {
                writeln!(parts, "\n# This is the commit message #{number}:\n").map_err(crate::output_error)?;
                parts.extend_from_slice(pick.plan.text.trim_ascii_end());
                parts.push(b'\n');
            }
            let text = &mut pick.plan.text;
            text.clear();
            writeln!(text, "# This is a combination of {number} commits.").map_err(crate::output_error)?;
            text.extend_from_slice(&parts);
            if last {
                pick.mode = if pick.mode == Mode::Squash { Mode::CombinedSquash } else { Mode::CombinedFixup };
            } else {
                if pick.mode == Mode::Squash {
                    pick.mode = Mode::PartialSquash;
                }
                let size = Commit::<H>::parse(body)?.message().len();
                body.truncate(body.len().saturating_sub(size));
                body.extend_from_slice(text);
                *id = fori_core::hash_object(fori_core::ObjectKind::Commit, body)?;
            }
        }
    }
    Ok(())
}

pub(super) fn amend<H: HashKind>(
    objects: &ObjectStore<H>,
    prior: Option<&Pick<H>>,
    tip: Id<H>,
    tree: Id<H>,
    mode: Mode,
    text: &mut Vec<u8>,
    actor: &[u8],
) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    let bytes = match prior.map(|p| &p.commit) {
        Some(Outcome::Commit(_, body)) => body.as_slice(),
        _ => {
            objects.read(&tip, &mut raw)?;
            &raw
        }
    };
    let base = Commit::<H>::parse(bytes)?;
    let author =
        base.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing fixup author"))?;
    if mode == Mode::Fixup {
        text.clear();
        text.extend_from_slice(base.message());
    } else if mode == Mode::Squash {
        *text = squash_message(text);
    } else if matches!(mode, Mode::Replace | Mode::EditFixup)
        && text.starts_with(b"amend! ")
        && let Some(pos) = text.windows(2).position(|w| w == b"\n\n")
    {
        text.drain(..pos.saturating_add(2));
    }
    let parents: Vec<_> = base.parents().collect();
    Ok(record::encode(tree, &parents, author, actor, text))
}
