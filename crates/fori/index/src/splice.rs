//! Logical rows and byte runs are two views of one edit plan.
use crate::{CacheTree, Edit, Entry, Index, decode::bad, merge::Cut};
use fori_core::{Error, HashKind, Result};
use std::ops::Range;

pub(super) enum Source<'a, H: HashKind> {
    Raw(Range<usize>),
    Changed(Entry<'a, H>),
}
pub(super) struct Piece<'a, H: HashKind> {
    pub first: usize,
    pub source: Source<'a, H>,
}
/// Borrowed, validated plan bound to one physical index and its sorted edits.
pub struct Splice<'a, H: HashKind> {
    pub(super) index: &'a Index<H>,
    pub(super) edits: &'a [Edit<'a, H>],
    pub(super) untracked: Option<Option<&'a [u8]>>,
    pub(super) monitor: Option<&'a crate::bitmap::Monitor>,
    pub(super) pieces: Vec<Piece<'a, H>>,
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
        cuts: Vec<Cut<'a, H>>,
        undo: Vec<usize>,
    ) -> Result<Self> {
        let old_blocks = index.blocks()?;
        let mut plan = Self {
            index,
            edits,
            pieces: Vec::new(),
            untracked: None,
            monitor: index.monitor.as_ref(),
            undo: Some(undo),
            consume_undo: false,
            skip_hash,
            changed: !cuts.is_empty(),
            eoie: index.extension(b"EOIE").is_some(),
            blocks: old_blocks.len(),
            old_blocks,
            compressed: index.version == 4,
            plain_version: 2,
            count: 0,
            discard_tree: false,
            has_null: false,
        };
        let mut next = 0;
        for cut in cuts {
            if cut.smudge && cut.range.start < next {
                continue;
            }
            if next < cut.range.start {
                plan.raw(next..cut.range.start)?;
            }
            next = next.max(cut.range.end);
            if let Some(e) = cut.entry {
                if e.flags.skip_worktree || e.flags.intent_to_add {
                    plan.plain_version = 3;
                }
                plan.pieces.push(Piece { first: plan.count, source: Source::Changed(e) });
                plan.count = plan.count.checked_add(1).ok_or_else(bad)?;
            }
        }
        if next < index.len() {
            plan.raw(next..index.len())?;
        }
        if plan.count > u32::MAX as usize {
            return Err(Error::unsupported("index entry count"));
        }
        Ok(plan)
    }
    fn raw(&mut self, range: Range<usize>) -> Result<()> {
        if self.plain_version == 2 {
            let extended = &self.index.layout.extended;
            let i = extended.partition_point(|&n| (n as usize) < range.start);
            if extended.get(i).is_some_and(|&n| (n as usize) < range.end) {
                self.plain_version = 3;
            }
        }
        let first = self.count;
        self.count = first.checked_add(range.len()).ok_or_else(bad)?;
        self.pieces.push(Piece { first, source: Source::Raw(range) });
        Ok(())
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
        let i = self.pieces.partition_point(|p| p.first <= n).checked_sub(1).ok_or_else(bad)?;
        let piece = self.pieces.get(i).ok_or_else(bad)?;
        match &piece.source {
            Source::Raw(range) => self.index.row(range.start + (n - piece.first)),
            Source::Changed(e) => Ok(*e),
        }
    }
    /// Confirm the two boundaries of an untouched cached directory without
    /// walking its children. The caller is at the first row of the directory.
    pub fn covers(&self, first: usize, count: usize, prefix: &[u8]) -> Result<bool> {
        let Some(end) = first.checked_add(count) else { return Ok(false) };
        Ok(count > 0
            && end <= self.count
            && self.entry(end - 1)?.path.starts_with(prefix)
            && (end == self.count || !self.entry(end)?.path.starts_with(prefix)))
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
