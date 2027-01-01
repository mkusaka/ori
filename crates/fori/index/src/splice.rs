//! Logical rows and byte runs are two views of one edit plan.
use crate::{CacheTree, Edit, Entry, Index, decode::bad};
use fori_core::{Error, HashKind, Result};

mod cuts;
mod plan;
mod visit;
pub(super) use cuts::Cut;
use plan::Piece;
pub(super) use plan::Source;
pub(super) use visit::visit;

/// Borrowed, validated plan bound to one physical index and its sorted edits.
pub struct Splice<'a, H: HashKind> {
    pub(super) index: &'a Index<H>,
    pub(super) edits: &'a [Edit<'a, H>],
    pub(super) untracked: Option<Option<&'a [u8]>>,
    pub(super) monitor: Option<&'a crate::bitmap::Monitor>,
    pub(super) pieces: Vec<Piece<Entry<'a, H>>>,
    pub(super) undo: Option<Vec<usize>>,
    pub(super) consume_undo: bool,
    pub(super) skip_hash: bool,
    pub(super) changed: bool,
    pub(super) eoie: bool,
    pub(super) blocks: usize,
    pub(super) old_blocks: Vec<usize>,
    pub(super) compressed: bool,
    pub(super) plain_version: u32,
    count: usize,
    discard_tree: bool,
    pub(super) has_null: bool,
}
impl<'a, H: HashKind> Splice<'a, H> {
    pub(super) fn compile(
        index: &'a Index<H>,
        edits: &'a [Edit<'a, H>],
        skip_hash: bool,
        cuts: Vec<Cut<Entry<'a, H>>>,
        undo: Vec<usize>,
    ) -> Result<Self> {
        let rows = cuts::build(&cuts, index.len(), |source| match source {
            Source::Changed(e) => e.flags.skip_worktree || e.flags.intent_to_add,
            Source::Raw(range) => {
                let extended = &index.layout.extended;
                let i = extended.partition_point(|&n| (n as usize) < range.start);
                extended.get(i).is_some_and(|&n| (n as usize) < range.end)
            }
        })
        .ok_or_else(bad)?;
        Self::assemble(index, edits, skip_hash, rows, undo, !cuts.is_empty())
    }

    pub(super) fn replacement(index: &'a Index<H>, edits: &'a [Edit<'a, H>], skip_hash: bool) -> Result<Self> {
        let mut pieces = Vec::with_capacity(edits.len());
        let mut extended = false;
        for (first, edit) in edits.iter().enumerate() {
            let Edit::Put(entry) = *edit else { return Err(Error::invalid("replacement requires index entries")) };
            extended |= entry.flags.skip_worktree || entry.flags.intent_to_add;
            pieces.push(Piece { first, source: Source::Changed(entry) });
        }
        let changed = !edits.is_empty() || !index.is_empty();
        Self::assemble(index, edits, skip_hash, (pieces, edits.len(), extended), Vec::new(), changed)
    }

    fn assemble(
        index: &'a Index<H>,
        edits: &'a [Edit<'a, H>],
        skip_hash: bool,
        (pieces, count, extended): (Vec<Piece<Entry<'a, H>>>, usize, bool),
        undo: Vec<usize>,
        changed: bool,
    ) -> Result<Self> {
        let old_blocks = index.blocks()?;
        if count > u32::MAX as usize {
            return Err(Error::unsupported("index entry count"));
        }
        Ok(Self {
            index,
            edits,
            pieces,
            untracked: None,
            monitor: index.monitor.as_ref(),
            undo: Some(undo),
            consume_undo: false,
            skip_hash,
            changed,
            eoie: index.extension(b"EOIE").is_some(),
            blocks: old_blocks.len(),
            old_blocks,
            compressed: index.version == 4,
            plain_version: if extended { 3 } else { 2 },
            count,
            discard_tree: false,
            has_null: false,
        })
    }
    /// Git chooses between 2 and 3 from the flags present in the result;
    /// only version 4 requests a different encoding of the names.
    pub fn with_version(mut self, version: u32) -> Result<Self> {
        if !(2..=4).contains(&version) {
            return Err(Error::unsupported("index write version"));
        }
        self.compressed = version == 4;
        self.changed |= version != self.index.version;
        Ok(self)
    }
    /// Override the existing index's thread hints. Zero or one block
    /// suppresses IEOT; EOIE is independently configurable.
    #[must_use]
    pub fn with_acceleration(mut self, eoie: bool, blocks: usize) -> Self {
        self.changed |= (self.eoie, self.blocks) != (eoie, blocks);
        self.eoie = eoie;
        self.blocks = blocks;
        self
    }
    /// Replace the listing snapshot, or remove it explicitly. Edits in this
    /// same plan still invalidate paths in the supplied snapshot.
    pub fn with_untracked(mut self, payload: Option<&'a [u8]>) -> Result<Self> {
        if let Some(data) = payload {
            crate::UntrackedCache::<H>::parse(data)?;
        }
        self.untracked = Some(payload);
        self.changed |= self.index.extension(b"UNTR") != payload;
        Ok(self)
    }
    /// `update-index --unresolve` consumes only the saved names whose
    /// conflict stages this plan restores. Ordinary stage puts do not.
    #[must_use]
    pub fn consume_undo(mut self) -> Self {
        self.consume_undo = true;
        self
    }
    /// `read-tree` starts new conflict history. Drop both existing REUC
    /// records and stages displaced by this operation.
    #[must_use]
    pub fn discard_undo(mut self) -> Self {
        self.undo = None;
        self.changed |= self.index.extension(b"REUC").is_some();
        self
    }
    /// An unmerged read-tree result has no inherited cache tree.
    #[must_use]
    pub fn discard_tree(mut self) -> Self {
        self.discard_tree = true;
        self.changed |= self.index.extension(b"TREE").is_some();
        self
    }
    pub fn len(&self) -> usize {
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    /// Entries borrow the source bytes or an edit, never an encoded candidate.
    pub fn entry(&self, n: usize) -> Result<Entry<'a, H>> {
        if n >= self.count {
            return Err(Error::invalid("splice ordinal"));
        }
        let split = self.pieces.partition_point(|p| plan::before(p.first, n));
        let piece = plan::select(&self.pieces, split).ok_or_else(bad)?;
        plan::entry(piece, n, |i| self.index.row(i))
    }
    /// Confirm the two boundaries of an untouched cached directory without
    /// walking its children. The caller is at the first row of the directory.
    pub fn covers(&self, first: usize, count: usize, prefix: &[u8]) -> Result<bool> {
        super::cache::decision::covers(first, count, self.count, |i| Ok(self.entry(i)?.path.starts_with(prefix)))
    }
    /// Stat-only edits and smudges do not invalidate object names.
    pub fn cache_tree(&self) -> Result<Option<CacheTree<'a, H>>> {
        if self.discard_tree {
            return Ok(None);
        }
        let mut cache = self.index.cache_tree()?;
        if let Some(root) = &mut cache {
            for edit in self.edits {
                if !matches!(edit, Edit::Stat(..)) {
                    root.invalidate(edit.path());
                }
            }
        }
        Ok(cache)
    }
}
