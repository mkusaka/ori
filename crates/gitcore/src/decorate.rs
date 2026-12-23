//! Decorates a Git object with some arbitrary data. Ported from decorate.c.
//!
//! The order of the entries is visible in the marks that `git fast-export`
//! writes, hence this is not a `HashMap`.

use crate::alloc::ObjectRef;

/// `struct decoration`
pub struct Decoration<T> {
    entries: Vec<Option<(ObjectRef, T)>>,
    /// The number of occupied entries.
    nr: usize,
}

impl<T> Default for Decoration<T> {
    fn default() -> Self {
        Decoration { entries: Vec::new(), nr: 0 }
    }
}

impl<T> Decoration<T> {
    /// The entry of the object, or the free one where it would be added.
    fn slot(&self, obj: ObjectRef) -> usize {
        let mut j = obj.oid.bucket_hash() as usize % self.entries.len();
        while self.entries[j].as_ref().is_some_and(|(base, _)| *base != obj) {
            j = (j + 1) % self.entries.len();
        }
        j
    }

    fn insert(&mut self, obj: ObjectRef, decoration: T) -> Option<T> {
        let j = self.slot(obj);
        let old = self.entries[j].replace((obj, decoration));
        self.nr += usize::from(old.is_none());
        old.map(|(_, decoration)| decoration)
    }

    /// `add_decoration()`: returns the previous data.
    pub fn add(&mut self, obj: ObjectRef, decoration: T) -> Option<T> {
        let size = self.entries.len();
        if self.nr + 1 > size * 2 / 3 {
            let new = std::iter::repeat_with(|| None).take((size + 1000) * 3 / 2).collect();
            self.nr = 0;
            for (base, decoration) in std::mem::replace(&mut self.entries, new).into_iter().flatten() {
                self.insert(base, decoration);
            }
        }
        self.insert(obj, decoration)
    }

    /// `lookup_decoration()`
    pub fn lookup(&self, obj: ObjectRef) -> Option<&T> {
        if self.entries.is_empty() {
            return None;
        }
        self.entries[self.slot(obj)].as_ref().map(|(_, decoration)| decoration)
    }

    /// The decorated objects in the order of the table.
    pub fn iter(&self) -> impl Iterator<Item = &(ObjectRef, T)> {
        self.entries.iter().flatten()
    }
}
