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
    /// Immediate target for `rows`, terminal referent for `display_rows`.
    pub symbolic: Option<&'a [u8]>,
    pub id: Id<H>,
    pub peel: Peel<H>,
    /// The resolved ID came from packed-refs, possibly through a symbolic ref.
    pub packed: bool,
}
struct Slot<H: HashKind> {
    name: Range<usize>,
    symbolic: Option<(Range<usize>, Range<usize>)>,
    id: Id<H>,
    peel: Peel<H>,
    packed: bool,
}
/// Storage is reused by the next batch. Prefix pages resume after the last name.
pub struct RefPage<H: HashKind> {
    bytes: Vec<u8>,
    slots: Vec<Slot<H>>,
    broken: Vec<Range<usize>>,
    dangling: Vec<Range<usize>>,
    limit: usize,
}
impl<H: HashKind> Default for RefPage<H> {
    fn default() -> Self {
        Self { bytes: Vec::new(), slots: Vec::new(), broken: Vec::new(), dangling: Vec::new(), limit: 0 }
    }
}
impl<H: HashKind> RefPage<H> {
    pub fn rows(&self) -> impl DoubleEndedIterator<Item = RefRow<'_, H>> {
        self.iter(false)
    }
    /// Ref-filter shows the final name that supplied the ID, not the first symbolic hop.
    pub fn display_rows(&self) -> impl DoubleEndedIterator<Item = RefRow<'_, H>> {
        self.iter(true)
    }
    fn iter(&self, display: bool) -> impl DoubleEndedIterator<Item = RefRow<'_, H>> {
        self.slots.iter().filter_map(move |s| {
            let symbolic = s.symbolic.as_ref().map(|(first, last)| if display { last } else { first });
            Some(RefRow {
                name: self.bytes.get(s.name.clone())?,
                symbolic: symbolic.and_then(|r| self.bytes.get(r.clone())),
                id: s.id,
                peel: s.peel,
                packed: s.packed,
            })
        })
    }
    /// Diagnostic names only. These are not validated paths or write targets.
    pub fn broken(&self) -> impl Iterator<Item = &[u8]> {
        self.broken.iter().filter_map(|span| self.bytes.get(span.clone()))
    }
    /// Unresolved symbolic names are silent during enumeration but matter to DWIM diagnostics.
    pub fn dangling(&self) -> impl Iterator<Item = &[u8]> {
        self.dangling.iter().filter_map(|span| self.bytes.get(span.clone()))
    }
    pub(crate) fn report_dangling(&mut self, key: &[u8]) {
        let saved = self.save(key);
        self.dangling.push(saved);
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
        self.dangling.clear();
        self.bytes.clear();
        self.slots.clear();
    }
    pub(crate) fn listing(
        prefix: &[u8],
        consume: &mut dyn FnMut(&mut Self) -> Result<()>,
        scan: impl FnOnce(&mut Self, &mut dyn FnMut(&mut Self) -> Result<()>) -> Result<Next>,
    ) -> Result<()> {
        let query = Query::Prefix { prefix, after: None };
        let mut page = Self::default();
        page.clear(query);
        // Continue the same merge even if the consumer takes ownership of each page.
        let mut cursor = Vec::new();
        let next = scan(&mut page, &mut |page| {
            let last = page.rows().next_back().ok_or_else(|| fori_core::Error::corrupt("empty reference page"))?;
            if last.name <= cursor.as_slice() {
                return Err(fori_core::Error::corrupt("unordered reference pages"));
            }
            cursor.clear();
            cursor.extend_from_slice(last.name);
            consume(page)?;
            page.clear(query);
            Ok(())
        })?;
        if next != Next::Done {
            return Err(fori_core::Error::corrupt("incomplete reference listing"));
        }
        consume(&mut page)
    }
    pub(crate) fn full(&self) -> bool {
        self.slots.len() >= self.limit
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
        match target {
            Target::Direct(id, peel) => self.resolved(name, None, *id, *peel, false),
            Target::Symbolic(first) => {
                let mut terminal: Option<Vec<u8>> = None;
                for _ in 0..4 {
                    let current = terminal.as_deref().unwrap_or(first);
                    match read(RefName::new(current)?)? {
                        Some(Target::Direct(id, peel)) => {
                            return self.resolved(name, Some((first, current)), id, peel, false);
                        }
                        Some(Target::Symbolic(next)) => terminal = Some(next),
                        None => break,
                    }
                }
                self.report_dangling(name);
                Ok(Next::Done)
            }
        }
    }
    pub(crate) fn resolved(
        &mut self,
        name: &[u8],
        symbolic: Option<(&[u8], &[u8])>,
        id: Id<H>,
        peel: Peel<H>,
        packed: bool,
    ) -> Result<Next> {
        if id.is_null() {
            self.report_broken(name);
            return Ok(Next::Done);
        }
        if self.full() {
            return Ok(Next::More);
        }
        let name = self.save(name);
        let symbolic = symbolic.map(|(first, last)| {
            let span = self.save(first);
            let terminal = if last == first { span.clone() } else { self.save(last) };
            (span, terminal)
        });
        self.slots.push(Slot { name, symbolic, id, peel, packed });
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
