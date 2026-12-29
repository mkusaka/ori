//! The walk visits children first; output needs the opposite order. Keep a
//! bounded prefix of checked bodies instead of opening each commit twice.
use super::{HashKind, Id, Result, Trees, invalid};
use fori_diff::ReadTrees;
use fori_history::{Need, Page, Walk};
use std::cell::{Cell, RefCell};

#[derive(Default)]
pub(super) struct Bodies {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl Bodies {
    pub(super) fn collect<H: HashKind>(&mut self, walk: &mut Walk<'_, '_, H>, ids: &mut Vec<Id<H>>) -> Result<()> {
        let mut page = Page::default();
        const LIMIT: usize = 24 << 20;
        while self.bytes.len() < LIMIT && self.ends.len() < 1 << 17 && walk.read_page(Need::Bodies, 256, &mut page)? {
            ids.extend_from_slice(page.ids());
            for (_, raw) in page.bodies() {
                if raw.len() > LIMIT.saturating_sub(self.bytes.len()) {
                    return Ok(());
                }
                self.bytes.extend_from_slice(raw);
                self.ends.push(self.bytes.len());
            }
        }
        Ok(())
    }

    pub(super) fn at(&self, index: usize) -> Option<&[u8]> {
        let end = *self.ends.get(index)?;
        let start = index.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or_default();
        self.bytes.get(start..end)
    }
}

// The new root of one comparison is usually the old root of the next.
// Never evict that root for a subtree encountered during descent.
pub(super) struct Roots<'a, H: HashKind> {
    trees: Trees<'a, H>,
    replacements: &'a fori_history::Overrides<H>,
    target: Cell<Option<Id<H>>>,
    last: Cell<Option<Id<H>>>,
    bytes: RefCell<Vec<u8>>,
}

impl<'a, H: HashKind> Roots<'a, H> {
    pub(super) fn new(trees: Trees<'a, H>, replacements: &'a fori_history::Overrides<H>) -> Self {
        Self { trees, replacements, target: Cell::new(None), last: Cell::new(None), bytes: RefCell::default() }
    }
    pub(super) fn retain(&self, id: Id<H>) {
        self.target.set(Some(id));
    }
}

impl<H: HashKind> ReadTrees<H> for Roots<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if self.last.get() == Some(id) {
            out.clear();
            out.extend_from_slice(&self.bytes.try_borrow().map_err(|_| invalid())?);
            return Ok(());
        }
        self.trees.read_tree(self.replacements.resolve(id)?, out)?;
        if self.target.get() == Some(id) && out.len() <= 1 << 20 {
            self.bytes.try_borrow_mut().map_err(|_| invalid())?.clone_from(out);
            self.last.set(Some(id));
        }
        Ok(())
    }
}
