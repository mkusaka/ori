//! Protocol v2 is stateless between rounds: repeat common IDs, not every
//! unsuccessful offer. The history queue is local to this transfer.
use super::transport_error;
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{History, Position};
use fori_net::session::{Pack, Progress, Session};
use fori_odb::ObjectStore;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, hash_map::Entry},
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Algorithm {
    Consecutive,
    Skipping,
    Noop,
}

impl Algorithm {
    pub(super) fn parse(config: &fori_repo::Config) -> Result<Self> {
        match config.raw("fetch.negotiationalgorithm") {
            None if config.boolean("feature.experimental", false)? => Ok(Self::Skipping),
            None | Some(Some(b"default" | b"consecutive")) => Ok(Self::Consecutive),
            Some(Some(b"skipping")) => Ok(Self::Skipping),
            Some(Some(b"noop")) => Ok(Self::Noop),
            _ => Err(Error::invalid("unknown fetch negotiation algorithm")),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct State {
    interval: u32,
    remaining: u32,
    sent: bool,
    common: bool,
}

impl State {
    fn parent(self, algorithm: Algorithm) -> Self {
        // Git negotiator/skipping.c increases the interval by half plus one.
        let (interval, remaining) = if algorithm != Algorithm::Skipping {
            (0, 0)
        } else if self.remaining != 0 {
            (self.interval, self.remaining - 1)
        } else {
            let next = self.interval.saturating_add(self.interval / 2).saturating_add(1);
            (next, next)
        };
        Self { interval, remaining, ..Self::default() }
    }
}

#[derive(Default)]
struct Queue {
    order: BinaryHeap<(u64, Reverse<Position>)>,
    seen: HashMap<Position, State>,
    parents: Vec<Position>,
}

impl Queue {
    fn enqueue<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, state: State) -> Result<bool> {
        match self.seen.entry(pos) {
            Entry::Vacant(slot) => {
                let time = history.get(pos)?.time;
                self.order.push((time, Reverse(pos)));
                slot.insert(state);
            }
            Entry::Occupied(mut slot) => {
                if slot.get().sent || slot.get().common {
                    return Ok(false);
                }
                if state.interval > slot.get().interval {
                    slot.insert(state);
                }
            }
        }
        Ok(true)
    }
    fn next<H: HashKind>(&mut self, history: &mut History<'_, H>, algorithm: Algorithm) -> Result<Option<Id<H>>> {
        while let Some((_, Reverse(pos))) = self.order.pop() {
            let state = self.seen.get_mut(&pos).ok_or_else(|| Error::invalid("unknown negotiation position"))?;
            if state.common {
                continue;
            }
            state.sent = true;
            let send = state.remaining == 0;
            let next = state.parent(algorithm);
            let commit = history.get(pos)?;
            let id = commit.id;
            self.parents.extend_from_slice(commit.parents);
            let mut queued = false;
            while let Some(parent) = self.parents.pop() {
                queued |= self.enqueue(history, parent, next)?;
            }
            if send || !queued {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
    fn acknowledge<H: HashKind>(&mut self, history: &mut History<'_, H>, id: Id<H>) -> Result<()> {
        self.parents.push(history.position(id)?);
        while let Some(pos) = self.parents.pop() {
            let Some(state) = self.seen.get_mut(&pos) else { continue };
            if state.common {
                continue;
            }
            state.common = true;
            if state.sent {
                self.parents.extend_from_slice(history.get(pos)?.parents);
            }
        }
        Ok(())
    }
}

pub(super) fn start_with<H: HashKind>(
    mut session: Session<H>,
    store: &ObjectStore<H>,
    algorithm: Algorithm,
    wants: &[Id<H>],
    tips: &[Id<H>],
    mut change: impl FnMut(Id<H>, bool) -> std::io::Result<()>,
) -> Result<Pack> {
    let finish = |session: Session<H>, haves: &[Id<H>], change| {
        session.fetch_with(wants, haves, &[], None, None, change).map_err(transport_error)
    };
    let tips = if algorithm == Algorithm::Noop { &[][..] } else { tips };
    if !session.supports_rounds() {
        return finish(session, tips, change);
    }
    let mut history = History::new(store, Default::default());
    let mut queue = Queue::default();
    for &tip in tips {
        let pos = history.position(tip)?;
        queue.enqueue(&mut history, pos, State::default())?;
    }
    let mut haves = Vec::new();
    let mut common = Vec::new();
    let mut batch = 16usize;
    let mut unanswered = 0usize;
    let mut rounds = 0usize;
    let negotiation = fori_core::trace::region("fetch-pack", "negotiation_v2");
    let pack = loop {
        rounds = rounds.saturating_add(1);
        let _round =
            fori_core::trace::region_detail("negotiation_v2", "round", Some(fori_core::trace::Detail::Number(rounds)));
        haves.clear();
        haves.extend_from_slice(&common);
        for _ in 0..batch {
            let Some(id) = queue.next(&mut history, algorithm)? else { break };
            // Parents may have been read from a still-private repack.
            if store.stored(&id)? {
                haves.push(id);
            }
        }
        // Even a short last batch needs acknowledgments. Sending done with
        // it would skip the server's ready/delimiter transition entirely.
        let added = haves.len() - common.len();
        unanswered = unanswered.saturating_add(added);
        fori_core::trace::number("negotiation_v2", "haves_added", added);
        fori_core::trace::number("negotiation_v2", "in_vain", unanswered);
        if added == 0 || !common.is_empty() && unanswered >= 256 {
            break finish(session, &haves, change)?;
        }
        let previous = common.len();
        session = match session.negotiate_with(wants, &haves, &mut common, &mut change).map_err(transport_error)? {
            Progress::Ready(pack) => break pack,
            Progress::Continue(next) => next,
        };
        for &id in &common {
            queue.acknowledge(&mut history, id)?;
        }
        if common.len() > previous {
            unanswered = 0;
        }
        batch = if batch < 16384 { batch * 2 } else { batch.saturating_add(batch / 10) };
    };
    drop(negotiation);
    fori_core::trace::number("negotiation_v2", "total_rounds", rounds);
    Ok(pack)
}
