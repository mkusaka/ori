//! Ordered maps of object names with lookup by prefix. Ported from oidtree.c;
//! upstream's crit-bit tree also iterates in lexicographic order.

use crate::hash::{MAX_RAWSZ, ObjectId};
use std::collections::BTreeMap;
use std::ops::Bound;

pub struct OidTree<V> {
    map: BTreeMap<ObjectId, V>,
}

impl<V> Default for OidTree<V> {
    fn default() -> Self {
        OidTree { map: BTreeMap::new() }
    }
}

/// Whether the first `len` hex digits agree; `match_hash()` in upstream.
pub fn match_hex_prefix(len: usize, a: &[u8], b: &[u8]) -> bool {
    let n = len / 2;
    a[..n] == b[..n] && (len.is_multiple_of(2) || (a[n] ^ b[n]) & 0xf0 == 0)
}

impl<V> OidTree<V> {
    /// Replaces the value if the name is already present.
    pub fn insert(&mut self, oid: ObjectId, value: V) {
        self.map.insert(oid, value);
    }

    pub fn contains(&self, oid: &ObjectId) -> bool {
        self.map.contains_key(oid)
    }

    pub fn get(&self, oid: &ObjectId) -> Option<&V> {
        self.map.get(oid)
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// `oidtree_each()`: the entries whose name starts with the first `hexlen`
    /// digits of `prefix`, for the same hash algorithm.
    pub fn each(&self, prefix: &ObjectId, hexlen: usize) -> impl Iterator<Item = (&ObjectId, &V)> {
        let algo = prefix.algo();
        let hexlen = hexlen.min(algo.hexsz());
        let mut raw = [0; MAX_RAWSZ];
        raw[..hexlen / 2].copy_from_slice(&prefix.raw()[..hexlen / 2]);
        if !hexlen.is_multiple_of(2) {
            raw[hexlen / 2] = prefix.raw()[hexlen / 2] & 0xf0;
        }
        let start = ObjectId::from_raw(&raw, algo);
        // Of two equal hashes the smaller algorithm sorts first, so nothing
        // that matches precedes `start`.
        self.map
            .range((Bound::Included(start), Bound::Unbounded))
            .take_while(move |(oid, _)| match_hex_prefix(hexlen.min(oid.algo().hexsz()), oid.raw(), start.raw()))
            .filter(move |(oid, _)| oid.algo() == algo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HashAlgo;

    #[test]
    fn finds_prefixes() {
        let mut t = OidTree::default();
        for i in 0..=255u8 {
            t.insert(ObjectId::from_raw(&[i; 20], HashAlgo::Sha1), ());
        }
        let p = ObjectId::from_raw(&[0xab; 20], HashAlgo::Sha1);
        let n = |len| t.each(&p, len).map(|(o, _)| o.raw()[0]).collect::<Vec<_>>();
        assert_eq!(n(0).len(), 256);
        assert_eq!(n(1), (0xa0..=0xaf).collect::<Vec<_>>());
        assert_eq!(n(2), [0xab]);
        assert_eq!(n(40), [0xab]);
        assert_eq!(t.each(&HashAlgo::Sha256.null_oid(), 0).count(), 0);
    }
}
