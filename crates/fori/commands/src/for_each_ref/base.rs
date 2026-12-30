//! %(is-base) compares first-parent chains, not general reachability.
use super::{Context, Error, HashKind, Id, ObjectKind, Result, Row, ranges, revision};
use fori_history::{History, Position, Tag};
use fori_odb::ObjectStore;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) fn resolve<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8]) -> Result<Id<H>> {
    if arg.starts_with(b":/") {
        return ranges::commit(ctx, store, arg);
    }
    let rev = revision::display_commit(ctx, arg, store)?;
    let (id, kind) = fori_history::peel(store, rev.id, fori_history::Peel::Tags, &mut Vec::new())?;
    if kind != ObjectKind::Commit {
        eprintln!("error: object {} is a {}, not a commit", rev.id, kind.name());
        return Err(Error::invalid("expected commit"));
    }
    Ok(id)
}

fn candidate<H: HashKind>(store: &ObjectStore<H>, mut id: Id<H>, buf: &mut Vec<u8>) -> Result<Option<Id<H>>> {
    let mut declared: Option<ObjectKind> = None;
    for _ in 0..64 {
        let kind = match store.header(&id) {
            Ok((kind, _)) => kind,
            Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        if let Some(expected) = declared
            && expected != kind
        {
            eprintln!("error: object {id} is a {}, not a {}", kind.name(), expected.name());
            eprintln!("error: bad tag pointer to {id}");
            return Ok(None);
        }
        match kind {
            ObjectKind::Commit => return Ok(Some(id)),
            ObjectKind::Tag => {
                store.read(&id, buf)?;
                let tag = Tag::<H>::parse(buf)?;
                id = tag.target;
                declared = Some(tag.kind);
            }
            _ => return Ok(None),
        }
    }
    Err(Error::corrupt("too many nested tags"))
}

fn parent<H: HashKind>(history: &mut History<'_, H>, pos: Position) -> Result<Option<Position>> {
    Ok(history.get(pos)?.parents.first().copied())
}

pub(super) fn select<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    queries: BTreeMap<&[u8], Id<H>>,
    rows: &[Row<'_, H>],
) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let mut selected = BTreeMap::new();
    let mut history = ranges::display_history(ctx, store)?;
    let mut buf = Vec::new();
    let mut tips = Vec::new();
    for row in rows {
        if let Some(id) = candidate(store, row.id, &mut buf)? {
            tips.push((history.position(id)?, row.name));
        }
    }
    let mut distance = HashMap::new();
    let mut seen = HashSet::new();
    for (arg, id) in queries {
        distance.clear();
        seen.clear();
        let mut next = Some(history.position(id)?);
        while let Some(pos) = next {
            if distance.insert(pos, distance.len()).is_some() {
                return Err(Error::corrupt("cycle in first-parent chain"));
            }
            next = parent(&mut history, pos)?;
        }
        // The first row to reach a suffix wins ties. No later candidate
        // can improve by exploring that same suffix again.
        let mut best = usize::MAX;
        let mut winner = None;
        for &(tip, name) in &tips {
            let mut next = Some(tip);
            while let Some(pos) = next {
                if !seen.insert(pos) {
                    break;
                }
                if let Some(&n) = distance.get(&pos) {
                    if n < best {
                        best = n;
                        winner = Some(name);
                    }
                    break;
                }
                next = parent(&mut history, pos)?;
            }
            if best == 0 {
                break;
            }
        }
        if let Some(name) = winner {
            selected.insert(arg.to_vec(), name.to_vec());
        }
    }
    Ok(selected)
}
