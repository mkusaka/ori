//! Per-commit data outside of the commit. Ported from commit-slab.h.

use crate::alloc::CommitRef;

/// Elements per slab. Upstream sizes slabs in bytes; this only affects how
/// memory is allocated.
const SLAB_SIZE: usize = 4096;

/// Maps commits to values, using [`crate::commit::Commit::index`] as the key.
pub struct CommitSlab<T> {
    slabs: Vec<Option<Box<[T]>>>,
}

impl<T> Default for CommitSlab<T> {
    fn default() -> Self {
        CommitSlab { slabs: Vec::new() }
    }
}

impl<T: Default> CommitSlab<T> {
    pub const fn new() -> Self {
        CommitSlab { slabs: Vec::new() }
    }

    /// `slabname_at()`: a new element has the default value.
    pub fn at(&mut self, c: CommitRef) -> &mut T {
        let (slab, slot) = (c.index() as usize / SLAB_SIZE, c.index() as usize % SLAB_SIZE);
        if self.slabs.len() <= slab {
            self.slabs.resize_with(slab + 1, || None);
        }
        let data = self.slabs[slab].get_or_insert_with(|| std::iter::repeat_with(T::default).take(SLAB_SIZE).collect());
        &mut data[slot]
    }

    /// `slabname_peek()`: `None` if nothing nearby has been allocated.
    pub fn peek(&self, c: CommitRef) -> Option<&T> {
        let (slab, slot) = (c.index() as usize / SLAB_SIZE, c.index() as usize % SLAB_SIZE);
        self.slabs.get(slab)?.as_ref().map(|s| &s[slot])
    }

    pub fn clear(&mut self) {
        self.slabs.clear();
    }
}
