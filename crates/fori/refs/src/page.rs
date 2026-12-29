use crate::{Peel, RefName, Target};
use fori_core::{HashKind, Id, Result};
use std::ops::Range;

/// Candidate order is significant (e.g. Git's revision disambiguation rules).
#[derive(Clone, Copy)]
pub enum Query<'a> {
    /// Resolve the entire caller-bounded slice in order; only prefix queries paginate.
    Candidates(&'a [RefName<'a>]),
    /// `refs/` lists ordinary refs. An empty prefix also includes worktree root refs.
    Prefix { prefix: &'a [u8], after: Option<&'a [u8]> },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    More,
    Done,
}

pub struct RefRow<'a, H: HashKind> {
    pub name: &'a [u8],
    /// The immediate target, before following any further symbolic references.
    pub symbolic: Option<&'a [u8]>,
    pub id: Id<H>,
    pub peel: Peel<H>,
}
struct Slot<H: HashKind> {
    name: Range<usize>,
    symbolic: Option<Range<usize>>,
    id: Id<H>,
    peel: Peel<H>,
}
/// Storage is reused by the next batch. Prefix pages resume after the last name.
pub struct RefPage<H: HashKind> {
    bytes: Vec<u8>,
    slots: Vec<Slot<H>>,
    broken: Vec<Range<usize>>,
    limit: usize,
}
impl<H: HashKind> Default for RefPage<H> {
    fn default() -> Self {
        Self { bytes: Vec::new(), slots: Vec::new(), broken: Vec::new(), limit: 0 }
    }
}
impl<H: HashKind> RefPage<H> {
    pub fn rows(&self) -> impl DoubleEndedIterator<Item = RefRow<'_, H>> {
        self.slots.iter().filter_map(|s| {
            Some(RefRow {
                name: self.bytes.get(s.name.clone())?,
                symbolic: s.symbolic.clone().and_then(|r| self.bytes.get(r)),
                id: s.id,
                peel: s.peel,
            })
        })
    }
    /// Diagnostic names only. These are not validated paths or write targets.
    pub fn broken(&self) -> impl Iterator<Item = &[u8]> {
        self.broken.iter().filter_map(|span| self.bytes.get(span.clone()))
    }
    pub(crate) fn report_broken(&mut self, key: &[u8]) {
        let saved = self.save(key);
        self.broken.push(saved);
    }
    pub(crate) fn clear(&mut self, query: Query<'_>) {
        self.limit = match query {
            Query::Candidates(names) => names.len(),
            Query::Prefix { .. } => 512,
        };
        self.broken.clear();
        self.bytes.clear();
        self.slots.clear();
    }
    fn save(&mut self, value: &[u8]) -> Range<usize> {
        let start = self.bytes.len();
        self.bytes.extend_from_slice(value);
        start..self.bytes.len()
    }
    pub(crate) fn push(
        &mut self,
        name: &[u8],
        target: &Target<H>,
        mut read: impl FnMut(RefName<'_>) -> Result<Option<Target<H>>>,
    ) -> Result<Next> {
        let (symbolic, id, peel) = match target {
            Target::Direct(id, peel) => (None, *id, *peel),
            Target::Symbolic(first) => {
                let mut current = read(RefName::new(first)?)?;
                for _ in 0..3 {
                    let Some(Target::Symbolic(next)) = current else { break };
                    current = read(RefName::new(&next)?)?;
                }
                let Some(Target::Direct(id, peel)) = current else { return Ok(Next::Done) };
                (Some(first), id, peel)
            }
        };
        self.resolved(name, symbolic.map(Vec::as_slice), id, peel)
    }
    pub(crate) fn resolved(&mut self, name: &[u8], symbolic: Option<&[u8]>, id: Id<H>, peel: Peel<H>) -> Result<Next> {
        if id.is_null() {
            self.report_broken(name);
            return Ok(Next::Done);
        }
        if self.slots.len() >= self.limit {
            return Ok(Next::More);
        }
        let name = self.save(name);
        let symbolic = symbolic.map(|v| self.save(v));
        self.slots.push(Slot { name, symbolic, id, peel });
        Ok(Next::Done)
    }
    pub(crate) fn candidates(
        &mut self,
        names: &[RefName<'_>],
        mut read: impl FnMut(RefName<'_>) -> Result<Option<Target<H>>>,
    ) -> Result<Next> {
        for &name in names {
            if let Some(raw) = read(name)?
                && self.push(name.as_bytes(), &raw, &mut read)? == Next::More
            {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
}
