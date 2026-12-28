use std::collections::HashMap;
use std::ops::Range;

use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

use crate::Commit;

/// Dense address within one History. Naming a parent doesn't read its object.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Position(pub(crate) u32);

#[derive(Default)]
pub struct Overrides<H: HashKind> {
    replacements: HashMap<Id<H>, Id<H>>,
    grafts: HashMap<Id<H>, Option<Vec<Id<H>>>>,
    pub keep_true_parents: bool,
}

impl<H: HashKind> Overrides<H> {
    pub fn replace(&mut self, original: Id<H>, replacement: Id<H>) {
        self.replacements.insert(original, replacement);
    }

    pub fn graft(&mut self, id: Id<H>, parents: Vec<Id<H>>) {
        self.grafts.entry(id).or_insert(Some(parents));
    }

    pub fn shallow(&mut self, id: Id<H>) {
        self.grafts.insert(id, None);
    }

    pub fn allows_graph(&self) -> bool {
        self.replacements.is_empty() && self.grafts.is_empty()
    }

    pub(crate) fn resolve(&self, mut id: Id<H>) -> Result<Id<H>> {
        for _ in 0..5 {
            let Some(next) = self.replacements.get(&id) else { return Ok(id) };
            id = *next;
        }
        Err(Error::corrupt("replace depth too high"))
    }
}

#[derive(Clone, Debug)]
struct Row<H: HashKind> {
    tree: Id<H>,
    time: u64,
    author: u64,
    edges: Range<u32>,
}

#[derive(Clone, Copy, Debug)]
pub struct Parsed<'a, H: HashKind> {
    pub id: Id<H>,
    pub tree: Id<H>,
    pub time: u64,
    pub author: u64,
    pub parents: &'a [Position],
}

#[derive(Default)]
struct Names<H: HashKind> {
    ids: Vec<Id<H>>,
    positions: HashMap<Id<H>, Position>,
}

fn narrow(n: usize) -> Result<u32> {
    u32::try_from(n).map_err(|_| Error::unsupported("history table exceeds 32-bit positions"))
}

impl<H: HashKind> Names<H> {
    fn intern(&mut self, id: Id<H>) -> Result<Position> {
        if let Some(&pos) = self.positions.get(&id) {
            return Ok(pos);
        }
        let pos = Position(narrow(self.ids.len())?);
        self.ids.push(id);
        self.positions.insert(id, pos);
        Ok(pos)
    }
}

pub struct History<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    overrides: Overrides<H>,
    names: Names<H>,
    rows: Vec<Option<Row<H>>>,
    edges: Vec<Position>,
    buffer: Vec<u8>,
    reads: usize,
}

impl<'a, H: HashKind> History<'a, H> {
    pub fn new(store: &'a ObjectStore<H>, overrides: Overrides<H>) -> Self {
        Self {
            store,
            overrides,
            names: Names::default(),
            rows: Vec::new(),
            edges: Vec::new(),
            buffer: Vec::new(),
            reads: 0,
        }
    }

    pub fn object_reads(&self) -> usize {
        self.reads
    }

    pub fn position(&mut self, id: Id<H>) -> Result<Position> {
        self.names.intern(id)
    }

    pub fn id(&self, pos: Position) -> Result<Id<H>> {
        self.names.ids.get(pos.0 as usize).copied().ok_or_else(|| Error::invalid("unknown history position"))
    }

    fn read_row(&mut self, id: Id<H>) -> Result<Row<H>> {
        let original = self.overrides.resolve(id)?;
        self.reads = self.reads.saturating_add(1);
        if self.store.read(&original, &mut self.buffer)? != ObjectKind::Commit {
            return Err(Error::invalid("expected commit"));
        }
        let graft = self.overrides.grafts.get(&id);
        let keep = graft.is_none() || (self.overrides.keep_true_parents && matches!(graft, Some(Some(_))));
        let start = narrow(self.edges.len())?;
        let commit = Commit::collect(&self.buffer, |parent| {
            if keep {
                self.edges.push(self.names.intern(parent)?);
            }
            Ok(())
        })?;
        if let Some(Some(parents)) = graft {
            for &parent in parents {
                self.edges.push(self.names.intern(parent)?);
            }
        }
        Ok(Row {
            tree: commit.tree,
            time: commit.time,
            author: commit.author_time(),
            edges: start..narrow(self.edges.len())?,
        })
    }

    pub fn get(&mut self, pos: Position) -> Result<Parsed<'_, H>> {
        let id = self.id(pos)?;
        let index = pos.0 as usize;
        if self.rows.get(index).is_none_or(Option::is_none) {
            let checkpoint = self.edges.len();
            let row = self.read_row(id).inspect_err(|_| self.edges.truncate(checkpoint))?;
            self.rows.resize(self.names.ids.len(), None);
            *self.rows.get_mut(index).ok_or_else(|| Error::invalid("missing history slot"))? = Some(row);
        }
        let row = self.rows.get(index).and_then(Option::as_ref).ok_or_else(|| Error::invalid("missing history row"))?;
        let parents = self
            .edges
            .get(row.edges.start as usize..row.edges.end as usize)
            .ok_or_else(|| Error::invalid("missing history edges"))?;
        Ok(Parsed { id, tree: row.tree, time: row.time, author: row.author, parents })
    }
}
