//! If an excluded base breaks a chain, rebuild just the first included
//! object. Its children still describe valid edits to that same object.
use super::{Output, PackOptions, invalid};
use crate::{
    PackIndex,
    pack::{self, Entry},
};
use fori_core::{HashKind, Id, Result};
use std::{collections::HashMap, io::Write};

#[derive(Clone, Copy)]
struct Parent<H: HashKind> {
    root: Id<H>,
    slot: usize,
    depth: usize,
}
struct Child<H: HashKind> {
    id: Id<H>,
    parent: usize,
    size: usize,
    payload: Vec<u8>,
}
#[derive(Default)]
pub(super) struct Family<H: HashKind> {
    pub(super) height: usize,
    children: Vec<Child<H>>,
}
#[derive(Default)]
pub(super) struct Fallbacks<H: HashKind> {
    pub(super) roots: Vec<Id<H>>,
    pub(super) families: HashMap<Id<H>, Family<H>>,
    parents: HashMap<u64, Parent<H>>,
    bytes: usize,
}
impl<H: HashKind> Fallbacks<H> {
    pub(super) fn next_source(&mut self) {
        self.parents.clear();
    }
    pub(super) fn root(&mut self, id: Id<H>, start: u64) {
        self.roots.push(id);
        self.parents.insert(start, Parent { root: id, slot: 0, depth: 0 });
    }
    pub(super) fn miss(
        &mut self,
        index: &PackIndex<H>,
        id: Id<H>,
        start: u64,
        mut raw: &[u8],
        depth: usize,
    ) -> Result<()> {
        // Both payload and metadata have a hard budget. Beyond it the
        // normal path can still produce a self-contained replacement.
        let cost = raw.len().saturating_add(std::mem::size_of::<Child<H>>());
        let (entry, size) = pack::header(&mut raw, start)?;
        let base = match entry {
            Entry::Ofs(pos) => pos,
            Entry::Ref(id) => index.find(&id)?.ok_or_else(invalid)?,
            Entry::Whole(_) => return Err(invalid()),
        };
        if let Some(&parent) = self.parents.get(&base)
            && parent.depth < depth
            && self.bytes.saturating_add(cost) <= 1 << 20
        {
            let family = self.families.entry(parent.root).or_default();
            family.children.push(Child {
                id,
                parent: parent.slot,
                size: usize::try_from(size).map_err(|_| invalid())?,
                payload: raw.to_vec(),
            });
            self.bytes += cost;
            let child = Parent { root: parent.root, slot: family.children.len(), depth: parent.depth + 1 };
            family.height = family.height.max(child.depth);
            self.parents.insert(start, child);
        } else {
            self.root(id, start);
        }
        Ok(())
    }
}
impl<H: HashKind> Family<H> {
    pub(super) fn emit(
        &self,
        root: Id<H>,
        start: u64,
        options: &PackOptions,
        out: &mut Output<H, impl Write>,
    ) -> Result<()> {
        let mut positions = Vec::with_capacity(self.children.len() + 1);
        positions.push((root, start));
        for child in &self.children {
            let &(base, at) = positions.get(child.parent).ok_or_else(invalid)?;
            let pos = out.pos;
            out.delta_header(base, options.delta_base_offset.then_some(at), child.size)?;
            out.send(&child.payload)?;
            out.encoded_row(child.id, pos, &child.payload);
            positions.push((child.id, pos));
            out.stats.record(true, true);
        }
        Ok(())
    }
}
