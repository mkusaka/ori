//! Maps from object names on top of hashmap.c. Ported from oidmap.c.

use crate::hash::ObjectId;
use crate::hashmap::HashMap;
use crate::khash::oidhash;

/// `struct oidmap`; see [`KhOidMap`](crate::oidset::KhOidMap) for the maps of
/// khash.h, whose order differs.
#[derive(Clone, Debug)]
pub struct OidMap<V>(HashMap<(ObjectId, V)>);

impl<V> Default for OidMap<V> {
    fn default() -> Self {
        OidMap(HashMap::default())
    }
}

impl<V> OidMap<V> {
    /// `oidmap_init()`
    pub fn new(initial_size: usize) -> OidMap<V> {
        OidMap(HashMap::new(initial_size))
    }

    fn find(&self, oid: &ObjectId) -> Option<u32> {
        self.0.find(oidhash(oid), |_, (o, _)| o == oid)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, oid: &ObjectId) -> Option<&V> {
        self.find(oid).map(|id| &self.0.get(id).1)
    }

    pub fn get_mut(&mut self, oid: &ObjectId) -> Option<&mut V> {
        self.find(oid).map(|id| &mut self.0.get_mut(id).1)
    }

    /// `oidmap_put()`: an old entry is removed before the new one is added, which
    /// makes it the first in its chain.
    pub fn put(&mut self, oid: ObjectId, value: V) -> Option<V> {
        let old = self.remove(&oid);
        self.0.add(oidhash(&oid), (oid, value));
        old
    }

    pub fn remove(&mut self, oid: &ObjectId) -> Option<V> {
        self.find(oid).map(|id| self.0.remove(id).1)
    }

    /// Iterates in the same order as upstream.
    pub fn iter(&self) -> impl Iterator<Item = (&ObjectId, &V)> {
        self.0.iter().map(|(_, (oid, value))| (oid, value))
    }
}
