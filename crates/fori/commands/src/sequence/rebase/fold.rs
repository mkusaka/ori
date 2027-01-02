//! Autosquash changes replay order, not the graph being traversed. Keep
//! the destination and all its amendments together in original order.
use super::{Outcome, Pick};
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
    // Git sequencer.c:todo_list_rearrange_squash. One chain per target: each
    // fixup goes behind the one moved there before it, or right behind the
    // target, and the target may be a fixup that was moved itself.
    let mut steps = Vec::<Step<H>>::with_capacity(ids.len());
    let mut titles = Vec::<Vec<u8>>::with_capacity(ids.len());
    let mut heads = BTreeMap::<Vec<u8>, usize>::new();
    let mut targets = BTreeMap::<Id<H>, usize>::new();
    let mut next = vec![None::<usize>; ids.len()];
    let mut tail = vec![None::<usize>; ids.len()];
    let broken = || Error::corrupt("invalid fixup chain");
    let mut raw = Vec::new();
    for (i, &id) in ids.iter().enumerate() {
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
        let mut mode = Mode::Pick;
        if key != subject && !key.is_empty() {
            let dest = heads.get(key).copied().or_else(|| {
                if key.len() >= 4 && key.iter().all(u8::is_ascii_hexdigit) {
                    let mut matching = targets.iter().filter(|(oid, _)| oid.hex().as_bytes().starts_with(key));
                    let (_, idx) = matching.next()?;
                    if matching.next().is_none() {
                        return Some(*idx);
                    }
                }
                titles.iter().position(|s| s.starts_with(key))
            });
            if let Some(to) = dest {
                mode = if subject.starts_with(b"amend! ") {
                    Mode::Replace
                } else if subject.starts_with(b"squash! ") {
                    Mode::Squash
                } else {
                    Mode::Fixup
                };
                let moved = tail.get_mut(to).ok_or_else(broken)?;
                let after = moved.replace(i).unwrap_or(to);
                let following = next.get_mut(after).ok_or_else(broken)?.replace(i);
                *next.get_mut(i).ok_or_else(broken)? = following;
            }
        }
        if matches!(mode, Mode::Pick) {
            heads.entry(title.clone()).or_insert(i);
        }
        targets.insert(id, i);
        titles.push(title);
        steps.push(Step { id, mode });
    }
    let mut ordered = Vec::with_capacity(steps.len());
    for (head, _) in steps.iter().enumerate().filter(|(_, step)| matches!(step.mode, Mode::Pick)) {
        let mut at = Some(head);
        while let Some(i) = at {
            let step = steps.get(i).ok_or_else(broken)?;
            ordered.push(Step { id: step.id, mode: step.mode });
            at = *next.get(i).ok_or_else(broken)?;
        }
    }
    Ok(ordered)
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

/// Git sequencer.c:update_squash_messages. Keep the individual messages
/// until a later -C can no longer turn earlier sections into comments.
pub(super) struct Messages {
    parts: Vec<(Mode, Vec<u8>)>,
    commands: Vec<u8>,
    replace: usize,
    squash: bool,
    edit: bool,
    /// The `--signoff` line, or empty.
    sign: Vec<u8>,
}

impl Messages {
    fn new(base: &[u8], sign: &[u8]) -> Self {
        Self {
            parts: vec![(Mode::Pick, base.to_vec())],
            commands: Vec::new(),
            replace: 0,
            squash: false,
            edit: false,
            sign: sign.to_vec(),
        }
    }

    fn push<H: HashKind>(&mut self, mode: Mode, id: Id<H>, msg: &[u8]) {
        self.squash |= mode == Mode::Squash;
        self.edit |= self.squash || mode == Mode::EditFixup;
        if !self.squash && matches!(mode, Mode::Replace | Mode::EditFixup) {
            self.replace = self.parts.len();
        }
        if !self.commands.is_empty() {
            self.commands.push(b'\n');
        }
        self.commands.extend_from_slice(match mode {
            Mode::Squash => b"squash ",
            Mode::EditFixup => b"fixup -c ",
            _ => b"fixup ",
        });
        self.commands.extend_from_slice(id.hex().as_bytes());
        let mut msg = msg.to_vec();
        // Git sequencer.c:append_squash_message signs a replacement message.
        if !self.sign.is_empty() && !self.squash && matches!(mode, Mode::Replace | Mode::EditFixup) {
            crate::commit::trailer(&mut msg, &self.sign, &Default::default());
        }
        self.parts.push((mode, msg));
    }

    pub(super) fn render(&self, prefix: &[u8]) -> Vec<u8> {
        let mut text = prefix.to_vec();
        text.extend_from_slice(format!(" This is a combination of {} commits.\n", self.parts.len()).as_bytes());
        for (i, (mode, message)) in self.parts.iter().enumerate() {
            let skip = i < self.replace || *mode == Mode::Fixup;
            if i != 0 {
                text.push(b'\n');
            }
            text.extend_from_slice(prefix);
            let n = i.saturating_add(1);
            let header = match (i, skip) {
                (0, true) => " The 1st commit message will be skipped:".to_owned(),
                (0, false) => " This is the 1st commit message:".to_owned(),
                (_, true) => format!(" The commit message #{n} will be skipped:"),
                (_, false) => format!(" This is the commit message #{n}:"),
            };
            text.extend_from_slice(header.as_bytes());
            text.extend_from_slice(b"\n\n");
            let mut subject = i != 0
                && (message.starts_with(b"amend! ")
                    || self.squash && (message.starts_with(b"fixup! ") || message.starts_with(b"squash! ")));
            for line in message.split_inclusive(|&b| b == b'\n') {
                subject &= !line.trim_ascii().is_empty();
                if skip || subject {
                    text.extend_from_slice(prefix);
                    if line != b"\n" && !line.starts_with(b"\t") {
                        text.push(b' ');
                    }
                }
                text.extend_from_slice(line);
            }
        }
        text
    }

    pub(super) fn stop<H: HashKind>(&self, ctx: &crate::Context<'_>, pending: &[Id<H>], last: bool) -> Result<Vec<u8>> {
        use crate::effects::sequence::{discard, state};
        use std::io::Write;
        let text = self.render(crate::config::editor::comment(ctx)?);
        if self.edit {
            discard(ctx, "rebase-merge/message-fixup")?;
            if last {
                state(ctx, "SQUASH_MSG", &text)?;
            }
        } else if let Some((mode, msg)) = self.parts.get(self.replace) {
            let msg = if *mode == Mode::Replace { replacement(msg) } else { msg };
            state(ctx, "rebase-merge/message-fixup", msg)?;
        }
        let mut mappings = Vec::new();
        for id in pending {
            writeln!(mappings, "{id}").map_err(crate::output_error)?;
        }
        state(ctx, "rebase-merge/rewritten-pending", &mappings)?;
        state(ctx, "rebase-merge/current-fixups", &self.commands)?;
        state(ctx, "rebase-merge/message-squash", &text)?;
        Ok(text)
    }
}

pub(super) fn resume<H: HashKind>(
    objects: &ObjectStore<H>,
    base: Id<H>,
    prior: &[u8],
    picks: &mut [Pick<H>],
    prefix: &[u8],
    sign: &[u8],
) -> Result<()> {
    let messages = previous(objects, base, prior, sign)?;
    let count = picks
        .iter()
        .take_while(|p| matches!(p.mode, Mode::Squash | Mode::Fixup | Mode::Replace | Mode::EditFixup))
        .count();
    combine_group(objects, messages, picks.split_at_mut(count).0, prefix)
}

fn previous<H: HashKind>(objects: &ObjectStore<H>, base: Id<H>, prior: &[u8], sign: &[u8]) -> Result<Messages> {
    let mut raw = Vec::new();
    objects.read(&base, &mut raw)?;
    let mut messages = Messages::new(Commit::<H>::parse(&raw)?.message(), sign);
    for row in prior.split(|&b| b == b'\n').filter(|_| !prior.is_empty()) {
        let (mode, hex) = if let Some(hex) = row.strip_prefix(b"fixup -c ") {
            (Mode::EditFixup, hex)
        } else if let Some(hex) = row.strip_prefix(b"fixup ") {
            (Mode::Fixup, hex)
        } else if let Some(hex) = row.strip_prefix(b"squash ") {
            (Mode::Squash, hex)
        } else {
            return Err(Error::invalid("invalid current-fixups"));
        };
        let id = Id::<H>::parse(hex)?;
        objects.read(&id, &mut raw)?;
        messages.push(mode, id, Commit::<H>::parse(&raw)?.message());
    }
    Ok(messages)
}

pub(super) fn retry_squash<H: HashKind>(
    objects: &ObjectStore<H>,
    head: Id<H>,
    prior: &[u8],
    source: Id<H>,
    sign: &[u8],
) -> Result<Messages> {
    let mut messages = previous(objects, head, prior, sign)?;
    let mut raw = Vec::new();
    objects.read(&source, &mut raw)?;
    messages.push(Mode::Squash, source, Commit::<H>::parse(&raw)?.message());
    Ok(messages)
}

fn replacement(msg: &[u8]) -> &[u8] {
    if msg.starts_with(b"amend! ")
        && let Some(pos) = msg.windows(2).position(|w| w == b"\n\n")
    {
        return msg.get(pos.saturating_add(2)..).unwrap_or_default();
    }
    msg
}

pub(super) fn stop<H: HashKind>(
    ctx: &crate::Context<'_>,
    objects: &ObjectStore<H>,
    head: Id<H>,
    (source, mode): (Id<H>, Mode),
    pending: &[Id<H>],
    last: bool,
    sign: &[u8],
) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    objects.read(&head, &mut raw)?;
    let mut messages = Messages::new(Commit::<H>::parse(&raw)?.message(), sign);
    objects.read(&source, &mut raw)?;
    messages.push(mode, source, Commit::<H>::parse(&raw)?.message());
    messages.stop(ctx, pending, last)
}

/// Intermediate amendments use the commented combination message verbatim.
/// They have the same parents as the final amendment, so replacing their
/// messages does not change any of the precomputed descendant links.
pub(super) fn combine<H: HashKind>(
    objects: &ObjectStore<H>,
    picks: &mut [Pick<H>],
    prefix: &[u8],
    sign: &[u8],
) -> Result<()> {
    for group in
        picks.chunk_by_mut(|_, next| matches!(next.mode, Mode::Squash | Mode::Fixup | Mode::Replace | Mode::EditFixup))
    {
        let [base, rest @ ..] = group else { continue };
        if rest.is_empty() || !matches!(base.mode, Mode::Pick | Mode::Reword) {
            continue;
        }
        let text = match &base.commit {
            Outcome::Commit(_, body) => Commit::<H>::parse(body)?.message(),
            _ => &base.plan.text,
        };
        combine_group(objects, Messages::new(text, sign), rest, prefix)?;
    }
    Ok(())
}

fn combine_group<H: HashKind>(
    objects: &ObjectStore<H>,
    mut messages: Messages,
    rest: &mut [Pick<H>],
    prefix: &[u8],
) -> Result<()> {
    let mut raw = Vec::new();
    let mut remaining = rest.iter().filter(|p| !matches!(p.commit, Outcome::Drop)).count();
    for pick in rest {
        if matches!(pick.commit, Outcome::Drop) {
            continue;
        }
        remaining = remaining.saturating_sub(1);
        objects.read(&pick.source, &mut raw)?;
        messages.push(pick.mode, pick.source, Commit::<H>::parse(&raw)?.message());
        if let Outcome::Conflict(_, saved) = &mut pick.commit {
            *saved = Some(Box::new(messages));
            break;
        }
        let Outcome::Commit(id, body) = &mut pick.commit else { continue };
        if remaining == 0 && !messages.edit {
            break;
        }
        pick.plan.text = messages.render(prefix);
        if remaining == 0 {
            pick.mode = if pick.mode == Mode::Squash { Mode::CombinedSquash } else { Mode::CombinedFixup };
        } else {
            pick.mode = if pick.mode == Mode::Squash { Mode::PartialSquash } else { Mode::Fixup };
            let size = Commit::<H>::parse(body)?.message().len();
            body.truncate(body.len().saturating_sub(size));
            body.extend_from_slice(&pick.plan.text);
            *id = fori_core::hash_object(fori_core::ObjectKind::Commit, body)?;
        }
    }
    Ok(())
}

pub(super) fn signature<H: HashKind>(machine: &super::Replay<'_, H>, ctx: &crate::Context<'_>) -> Result<Vec<u8>> {
    if !machine.opts.signoff {
        return Ok(Vec::new());
    }
    super::message::signoff_line(&ctx.repo.config)
}

pub(super) fn amend<H: HashKind>(
    ctx: &crate::Context<'_>,
    machine: &super::Replay<'_, H>,
    prior: Option<&Pick<H>>,
    super::Ready { tip, tree }: super::Ready<H>,
    mode: Mode,
    text: &mut Vec<u8>,
    actor: &[u8],
) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    let bytes = match prior.map(|p| &p.commit) {
        Some(Outcome::Commit(_, body)) => body.as_slice(),
        _ => {
            machine.objects.read(&tip, &mut raw)?;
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
    let body = super::direct_text(ctx, &machine.opts, text)?;
    super::encode_commit(&machine.opts, tree, &parents, author, actor, &body, None)
}
