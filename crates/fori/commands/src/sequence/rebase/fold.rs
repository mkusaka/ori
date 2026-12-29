//! Autosquash changes replay order, not the graph being traversed. Keep
//! the destination and all its amendments together in original order.
use super::{Outcome, Pick, message, record};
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
}
impl Mode {
    pub(super) fn edits_fold(self) -> bool {
        matches!(self, Self::Squash | Self::EditFixup)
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
            Mode::Squash => b"squash ",
            Mode::Fixup => b"fixup ",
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
        let subject = message::subject(commit.message());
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
        subjects.entry(subject.to_vec()).or_insert(groups.len());
        targets.insert(id, groups.len());
        groups.push(vec![Step { id, mode: Mode::Pick }]);
    }
    Ok(groups.into_iter().flatten().collect())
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
    } else if matches!(mode, Mode::Replace | Mode::EditFixup)
        && text.starts_with(b"amend! ")
        && let Some(pos) = text.windows(2).position(|w| w == b"\n\n")
    {
        text.drain(..pos.saturating_add(2));
    }
    let parents: Vec<_> = base.parents().collect();
    Ok(record::encode(tree, &parents, author, actor, text))
}
