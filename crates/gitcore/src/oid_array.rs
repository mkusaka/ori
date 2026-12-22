//! Arrays of object names that are sorted on demand. Ported from oid-array.c.

use crate::hash::ObjectId;

#[derive(Default, Clone, Debug)]
pub struct OidArray {
    pub oid: Vec<ObjectId>,
    sorted: bool,
}

impl OidArray {
    pub fn append(&mut self, oid: ObjectId) {
        self.oid.push(oid);
        self.sorted = false;
    }

    pub fn len(&self) -> usize {
        self.oid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.oid.is_empty()
    }

    pub fn sort(&mut self) {
        if !self.sorted {
            self.oid.sort_unstable();
            self.sorted = true;
        }
    }

    /// `oid_array_lookup()`
    pub fn lookup(&mut self, oid: &ObjectId) -> Option<usize> {
        self.sort();
        self.oid.binary_search(oid).ok()
    }

    pub fn clear(&mut self) {
        *self = OidArray::default();
    }

    /// `oid_array_for_each()`: in insertion order unless sorted already.
    pub fn for_each(&self, mut f: impl FnMut(&ObjectId) -> i32) -> i32 {
        // No sorting: some callers want the original order.
        self.oid.iter().map(&mut f).find(|&r| r != 0).unwrap_or(0)
    }

    /// `oid_array_for_each_unique()`: in sorted order.
    pub fn for_each_unique(&mut self, mut f: impl FnMut(&ObjectId) -> i32) -> i32 {
        self.unique().map(&mut f).find(|&r| r != 0).unwrap_or(0)
    }

    /// The distinct names in sorted order.
    pub fn unique(&mut self) -> impl Iterator<Item = &ObjectId> {
        self.sort();
        self.oid.chunk_by(|a, b| a == b).map(|c| &c[0])
    }

    /// `oid_array_filter()`: keeps the order, and whether it is sorted.
    pub fn filter(&mut self, want: impl FnMut(&ObjectId) -> bool) {
        self.oid.retain(want);
    }
}
