//! Let the selector make all pairing decisions. In large searches, stop
//! after its cheap phases to discover the actual remaining matrix. Score
//! bounded windows in parallel, replaying them in selector request order.
use super::{Objects, Renames, parallel};
use crate::text::{
    is_binary,
    rename::{File, MAX_SCORE, Matches, Signature, select},
};
use fori_core::{HashKind, Id, Result};
use std::collections::BTreeMap;

type Files<'a, H> = [File<'a, Id<H>>];
#[derive(Default)]
pub(super) struct Scores<H: HashKind> {
    signatures: BTreeMap<Id<H>, Signature>,
    buffer: Vec<u8>,
}
impl<H: HashKind> Scores<H> {
    fn load(&mut self, store: &impl Objects<H>, id: Id<H>) -> Result<()> {
        if let std::collections::btree_map::Entry::Vacant(slot) = self.signatures.entry(id) {
            self.buffer.clear();
            store.read_blob(id, &mut self.buffer)?;
            slot.insert(Signature::new(&self.buffer, is_binary(&self.buffer)));
        }
        Ok(())
    }

    pub(super) fn choose(
        &mut self,
        store: &impl Objects<H>,
        sources: &Files<'_, H>,
        targets: &Files<'_, H>,
        config: Renames,
        workers: usize,
    ) -> Result<Matches> {
        let area = sources.len().saturating_mul(targets.len());
        let threads = parallel::workers(area / 512, workers);
        let limit = if config.limit == 0 { Renames::default().limit } else { config.limit };
        let first_limit = if threads > 1 { 1 } else { limit };
        let minimum = if config.minimum == 0 { MAX_SCORE / 2 } else { config.minimum };
        let mut failure = None;
        let mut preliminary = BTreeMap::new();
        let first = select(sources, targets, config.minimum, first_limit, |i, j| {
            if failure.is_some() {
                return 0;
            }
            let mut score = || -> Result<u16> {
                let a = sources.get(i).ok_or_else(crate::bad)?.id;
                let b = targets.get(j).ok_or_else(crate::bad)?.id;
                self.load(store, a)?;
                self.load(store, b)?;
                let value = self
                    .signatures
                    .get(&a)
                    .ok_or_else(crate::bad)?
                    .score_at(self.signatures.get(&b).ok_or_else(crate::bad)?, minimum);
                if threads > 1 {
                    preliminary.insert((i, j), value);
                }
                Ok(value)
            };
            score().unwrap_or_else(|e| {
                failure = Some(e);
                0
            })
        });
        if let Some(e) = failure {
            return Err(e);
        }
        if threads == 1 || first.needed_limit == 0 {
            return Ok(first);
        }
        let n = sources.len().saturating_sub(first.pairs.len());
        let m = targets.len().saturating_sub(first.pairs.len());
        if (n as u128) * (m as u128) > (limit as u128).pow(2) {
            return Ok(first);
        }
        let mut left = Columns::new(sources);
        let mut right = Columns::new(targets);
        let first_pairs = first.pairs;
        for pair in &first_pairs {
            left.exclude(pair.source)?;
            right.exclude(pair.destination)?;
        }
        left.number();
        right.number();
        if left.ids.is_empty() || right.ids.is_empty() {
            return Ok(Matches { pairs: first_pairs, ..Matches::default() });
        }
        for &id in left
            .ids
            .iter()
            .take(1)
            .chain(right.ids.iter().take(1))
            .chain(left.ids.iter().skip(1))
            .chain(right.ids.iter().skip(1))
        {
            self.load(store, id)?;
        }
        let src = left.refs(&self.signatures)?;
        let dst = right.refs(&self.signatures)?;
        let mut window = Window::default();
        let result = select(sources, targets, config.minimum, limit, |i, j| {
            if failure.is_some() {
                return 0;
            }
            if let Some(&value) = preliminary.get(&(i, j)) {
                return value;
            }
            let mut score = || -> Result<u16> {
                let offset = right
                    .index(j)?
                    .checked_mul(src.len())
                    .and_then(|v| v.checked_add(left.index(i).ok()?))
                    .ok_or_else(crate::bad)?;
                window.get(offset, &src, &dst, threads, minimum)
            };
            score().unwrap_or_else(|e| {
                failure = Some(e);
                0
            })
        });
        failure.map_or(Ok(result), Err)
    }
}

struct Columns<H: HashKind> {
    positions: Vec<Option<usize>>,
    ids: Vec<Id<H>>,
}
impl<H: HashKind> Columns<H> {
    fn new(files: &Files<'_, H>) -> Self {
        Self {
            positions: files.iter().map(|f| (f.mode & 0o170000 == 0o100000).then_some(0)).collect(),
            ids: files.iter().map(|f| f.id).collect(),
        }
    }
    fn exclude(&mut self, i: usize) -> Result<()> {
        *self.positions.get_mut(i).ok_or_else(crate::bad)? = None;
        Ok(())
    }
    fn number(&mut self) {
        let mut slots = self.positions.iter_mut();
        let mut next = 0usize;
        self.ids.retain(|_| {
            if let Some(Some(slot)) = slots.next() {
                *slot = next;
                next = next.saturating_add(1);
                true
            } else {
                false
            }
        });
    }
    fn index(&self, i: usize) -> Result<usize> {
        self.positions.get(i).copied().flatten().ok_or_else(crate::bad)
    }
    fn refs<'a>(&self, cache: &'a BTreeMap<Id<H>, Signature>) -> Result<Vec<&'a Signature>> {
        self.ids.iter().map(|id| cache.get(id).ok_or_else(crate::bad)).collect()
    }
}

#[derive(Default)]
struct Window {
    start: usize,
    scores: Vec<u16>,
}
impl Window {
    fn get(
        &mut self,
        offset: usize,
        src: &[&Signature],
        dst: &[&Signature],
        threads: usize,
        minimum: u16,
    ) -> Result<u16> {
        if let Some(&score) = offset.checked_sub(self.start).and_then(|i| self.scores.get(i)) {
            return Ok(score);
        }
        let remaining = src.len().checked_mul(dst.len()).and_then(|v| v.checked_sub(offset)).ok_or_else(crate::bad)?;
        if src.is_empty() || remaining == 0 {
            return Err(crate::bad());
        }
        self.start = offset;
        self.scores.resize(remaining.min(262144), 0);
        parallel::run(&mut self.scores, threads, |start, slice| {
            for (i, slot) in slice.iter_mut().enumerate() {
                let pos = offset.saturating_add(start).saturating_add(i);
                if let (Some(a), Some(b)) = (src.get(pos % src.len()), dst.get(pos / src.len())) {
                    *slot = a.score_at(b, minimum);
                }
            }
        })?;
        self.scores.first().copied().ok_or_else(crate::bad)
    }
}
