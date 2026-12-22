//! Ordered maps of object names with lookup by prefix. Ported from oidtree.c;
//! upstream's crit-bit tree also iterates in lexicographic order.

use crate::hash::{HashAlgo, MAX_RAWSZ, ObjectId};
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

/// The first `hexlen` digits of object names.
#[derive(Clone, Copy, Debug)]
pub struct OidPrefix {
    /// The remaining digits are zero.
    pub hash: [u8; MAX_RAWSZ],
    pub hexlen: usize,
    /// `None` finds names of any algorithm.
    pub algo: Option<HashAlgo>,
}

impl OidPrefix {
    pub fn new(oid: &ObjectId, hexlen: usize) -> OidPrefix {
        let mut hash = *oid.padded();
        let whole = hexlen.div_ceil(2).min(MAX_RAWSZ);
        hash[whole..].fill(0);
        if !hexlen.is_multiple_of(2) && hexlen < 2 * MAX_RAWSZ {
            hash[whole - 1] &= 0xf0;
        }
        OidPrefix { hash, hexlen: hexlen.min(2 * MAX_RAWSZ), algo: Some(oid.algo()) }
    }

    /// The lowest name that can match.
    fn first(&self) -> ObjectId {
        let algo =
            if self.hash[HashAlgo::Sha1.rawsz()..].iter().all(|&c| c == 0) { HashAlgo::Sha1 } else { HashAlgo::Sha256 };
        ObjectId::from_raw(&self.hash, algo)
    }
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

    /// `oidtree_each()`: the names that start with `prefix`, in order. Names that
    /// are shorter than the prefix are taken to be followed by zeros.
    pub fn each(&self, prefix: OidPrefix) -> impl Iterator<Item = (&ObjectId, &V)> {
        self.map
            .range((Bound::Included(prefix.first()), Bound::Unbounded))
            .take_while(move |(oid, _)| match_hex_prefix(prefix.hexlen, oid.padded(), &prefix.hash))
            .filter(move |(oid, _)| prefix.algo.is_none_or(|algo| oid.algo() == algo))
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
        let n = |len| t.each(OidPrefix::new(&p, len)).map(|(o, _)| o.raw()[0]).collect::<Vec<_>>();
        assert_eq!(n(0).len(), 256);
        assert_eq!(n(1), (0xa0..=0xaf).collect::<Vec<_>>());
        assert_eq!(n(2), [0xab]);
        assert_eq!(n(40), [0xab]);
        assert_eq!(t.each(OidPrefix::new(&HashAlgo::Sha256.null_oid(), 0)).count(), 0);
        assert_eq!(t.each(OidPrefix { algo: None, ..OidPrefix::new(&HashAlgo::Sha256.null_oid(), 0) }).count(), 256);
        assert_eq!(t.each(OidPrefix { hexlen: 42, ..OidPrefix::new(&p, 40) }).count(), 1);
        let long = ObjectId::from_raw(&[0xab; 32], HashAlgo::Sha256);
        assert_eq!(t.each(OidPrefix { algo: None, ..OidPrefix::new(&long, 42) }).count(), 0);
    }
}
