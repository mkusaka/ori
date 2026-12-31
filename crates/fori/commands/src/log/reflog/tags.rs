//! Annotated tags stay on the pending revision list, not in the reflog heap.
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_history::{History, Options, Position};
use fori_odb::ObjectStore;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashSet},
};

#[derive(Default)]
pub(super) struct Tips<H: HashKind> {
    pub(super) parsed: Option<HashSet<Id<H>>>,
    pub(super) no_walk: bool,
    tagged: Vec<(Id<H>, bool)>,
    missing: Option<Error>,
    buf: Vec<u8>,
}

impl<H: HashKind> Tips<H> {
    pub(super) fn tracking(enabled: bool) -> Self {
        Self { parsed: enabled.then(HashSet::new), ..Self::default() }
    }

    // revision.c:add_pending_object_with_path only hands direct commits to
    // the reflog walker. A missing tag target is tolerated only for exclusions.
    pub(super) fn check(&mut self, store: &ObjectStore<H>, name: &[u8], id: Id<H>, negative: bool) -> Result<bool> {
        if negative {
            self.no_walk = false;
        }
        match store.header(&id) {
            Ok((ObjectKind::Tag, _)) => {
                match crate::ranges::peel(store, id, &mut self.buf) {
                    Ok(Some(commit)) if self.parsed.is_some() => self.tagged.push((commit, negative)),
                    Ok(_) => (),
                    Err(ref err) if let Reason::Missing(target) = err.reason() => {
                        // Git validates all named arguments before handling a dangling tag.
                        if !negative && self.missing.is_none() {
                            self.missing = Some(Error::invalid(format!("bad object {target}")));
                        }
                    }
                    Err(err) => return Err(err),
                }
                Ok(false)
            }
            Ok((ObjectKind::Commit, _)) if negative => {
                Err(Error::invalid(format!("cannot walk reflogs for {}", String::from_utf8_lossy(name))))
            }
            Ok((ObjectKind::Commit, _)) => {
                if let Some(set) = &mut self.parsed {
                    set.insert(id);
                }
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(err) if matches!(err.reason(), Reason::Missing(_)) => {
                Err(Error::invalid(format!("bad object {}", String::from_utf8_lossy(name))))
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn pending(&mut self) -> Result<bool> {
        if let Some(err) = self.missing.take() {
            return Err(err);
        }
        if self.tagged.iter().any(|&(_, negative)| negative) {
            return Ok(true);
        }
        if let Some(parsed) = &mut self.parsed {
            parsed.extend(self.tagged.iter().map(|&(id, _)| id));
        }
        Ok(false)
    }
}

// Git revision.c:handle_commit, limit_list and still_interesting. The extra
// five dequeues are observable: older reflog entries can remain visible.
const SLOP: usize = 5;

#[derive(Default)]
struct Pending<H: HashKind> {
    queue: BinaryHeap<(u64, Reverse<usize>, Position)>,
    parsed: HashSet<Id<H>>,
    seen: HashSet<Position>,
    expanded: HashSet<Position>,
    live: HashSet<Position>,
    hidden: HashSet<Id<H>>,
}

impl<H: HashKind> Pending<H> {
    fn enqueue(&mut self, history: &mut History<'_, H>, pos: Position, first: bool) -> Result<()> {
        if !self.seen.insert(pos) {
            return Ok(());
        }
        let hidden = self.hidden.contains(&history.id(pos)?);
        let time = match history.get(pos) {
            Ok(row) => row.time,
            Err(err) if hidden && matches!(err.reason(), Reason::Missing(_)) => {
                self.expanded.insert(pos);
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        self.queue.push((time, Reverse(self.seen.len()), pos));
        if hidden {
            self.mark(history, pos, first)?;
        } else {
            self.live.insert(pos);
        }
        Ok(())
    }

    // Mark one generation beyond the parsed frontier, never read a grandparent
    // just to decide whether its id should be suppressed in a log.
    fn mark(&mut self, history: &mut History<'_, H>, pos: Position, first: bool) -> Result<()> {
        let mut stack = vec![pos];
        while let Some(next) = stack.pop() {
            let id = history.id(next)?;
            self.hidden.insert(id);
            self.live.remove(&next);
            if (self.seen.contains(&next) || self.parsed.contains(&id)) && self.expanded.insert(next) {
                stack.extend(history.get(next)?.parents.iter().take(if first { 1 } else { usize::MAX }));
            }
        }
        Ok(())
    }
}

pub(super) fn exclusions<H: HashKind>(
    history: &mut History<'_, H>,
    tips: &mut Tips<H>,
    limits: &Options,
) -> Result<HashSet<Id<H>>> {
    let mut pending = Pending { parsed: tips.parsed.take().unwrap_or_default(), ..Pending::default() };
    for (id, negative) in tips.tagged.drain(..) {
        let pos = history.position(id)?;
        pending.enqueue(history, pos, limits.exclude_first_parent)?;
        if negative {
            pending.mark(history, pos, limits.exclude_first_parent)?;
        }
    }
    let mut parents = Vec::new();
    let mut slop = SLOP;
    let mut date = u64::MAX;
    while !tips.no_walk
        && let Some((time, _, pos)) = pending.queue.pop()
    {
        pending.live.remove(&pos);
        if limits.since.is_some_and(|min| time < min) {
            pending.mark(history, pos, limits.exclude_first_parent)?;
        }
        let hidden = pending.hidden.contains(&history.id(pos)?);
        let first = if hidden { limits.exclude_first_parent } else { limits.first_parent };
        parents.extend(history.get(pos)?.parents.iter().copied().take(if first { 1 } else { usize::MAX }));
        for parent in parents.drain(..) {
            pending.enqueue(history, parent, limits.exclude_first_parent)?;
        }
        if hidden {
            if !pending.live.is_empty() || pending.queue.peek().is_some_and(|next| next.0 >= date) {
                slop = SLOP;
            } else {
                slop -= 1;
                if slop == 0 {
                    break;
                }
            }
        } else if limits.until.is_none_or(|max| time <= max) && limits.since_as_filter.is_none_or(|min| time >= min) {
            date = time;
        }
    }
    tips.parsed = Some(pending.parsed);
    Ok(pending.hidden)
}
