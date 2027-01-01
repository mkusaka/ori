use super::Walk;
use fori_core::{HashKind, Id, Result};
use std::ops::Range;

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Need {
    Ids,
    Bodies,
}

/// Storage belongs to the caller and can be reused across walks. Body spans are
/// in walk order, not the order in which the commits were discovered.
#[derive(Default)]
pub struct Page<H: HashKind> {
    ids: Vec<Id<H>>,
    spans: Vec<Range<usize>>,
    bytes: Vec<u8>,
}

impl<H: HashKind> Page<H> {
    /// A single already-read commit, e.g. when showing an explicitly
    /// named object. Reuse its storage without scheduling its parents.
    pub fn single(id: Id<H>, bytes: Vec<u8>) -> Self {
        Self { ids: vec![id], spans: std::iter::once(0..bytes.len()).collect(), bytes }
    }

    pub fn ids(&self) -> &[Id<H>] {
        &self.ids
    }

    pub fn bodies(&self) -> impl Iterator<Item = (Id<H>, &[u8])> {
        self.ids.iter().copied().zip(self.spans.iter().map(|r| self.bytes.get(r.clone()).unwrap_or_default()))
    }
}

impl<H: HashKind> Walk<'_, '_, H> {
    /// Apply message limits in traversal order before reversing. Retain only
    /// matching IDs, so bodies and trees can be streamed together on output.
    pub fn reverse_matching(
        &mut self,
        mut skip: usize,
        mut remaining: usize,
        mut matches: impl FnMut(&[u8]) -> Result<bool>,
    ) -> Result<()> {
        self.options.reverse = false;
        let mut page = Page::default();
        let mut selected = Vec::new();
        while remaining != 0 && self.read_page(Need::Bodies, 1, &mut page)? {
            for (id, raw) in page.bodies() {
                if !matches(raw)? {
                    continue;
                }
                if skip != 0 {
                    skip -= 1;
                } else {
                    selected.push(id);
                    remaining -= 1;
                }
            }
        }
        self.output_selected(selected);
        Ok(())
    }

    /// Stream already selected rows (last ID first) through the usual page
    /// reader, keeping the walk's ancestry, replacement and child tables.
    pub fn output_selected(&mut self, selected: Vec<Id<H>>) {
        self.finished = true;
        self.backwards = selected;
    }

    /// No lookahead beyond `limit`. A failure following a valid prefix belongs
    /// to the next call, so the caller can publish that prefix first.
    pub fn read_page(&mut self, need: Need, limit: usize, page: &mut Page<H>) -> Result<bool> {
        self.read_page_selected(need, limit, page, |_, _| Ok(true))
    }

    /// Select from traversal rows before loading the bodies needed for output.
    pub fn read_page_selected(
        &mut self,
        need: Need,
        limit: usize,
        page: &mut Page<H>,
        mut select: impl FnMut(&mut Self, Id<H>) -> Result<bool>,
    ) -> Result<bool> {
        page.ids.clear();
        page.spans.clear();
        page.bytes.clear();
        self.retain = need == Need::Bodies && !self.options.reverse;
        while page.ids.len() < limit.min(256) && page.bytes.len() < 1024 * 1024 {
            let Some(next) = self.next() else { break };
            let result = next.and_then(|id| {
                if !select(self, id)? {
                    return Ok(());
                }
                if need == Need::Bodies {
                    if self.saved_id.take() != Some(id) {
                        self.history.load_body(id, &mut self.saved)?;
                    }
                    let start = page.bytes.len();
                    page.bytes.extend_from_slice(&self.saved);
                    page.spans.push(start..page.bytes.len());
                }
                page.ids.push(id);
                Ok(())
            });
            if let Err(error) = result {
                self.finished = true;
                self.backwards.clear();
                self.retain = false;
                if page.ids.is_empty() {
                    return Err(error);
                }
                self.deferred = Some(error);
                break;
            }
        }
        self.retain = false;
        Ok(!page.ids.is_empty())
    }
}
