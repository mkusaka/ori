//! Sets and maps of object names. Ported from oidset.c and oidmap.c.
//!
//! Unlike upstream's tables, iteration order is unspecified: sort before
//! producing output from it, or use [`khash_order`].

use crate::hash::{HashAlgo, ObjectId};
use crate::usage::b;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

/// Object names are uniformly distributed, so their first bytes are the hash.
#[derive(Default, Clone)]
pub struct OidHasher(u64);

impl Hasher for OidHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        // Called with the raw hash; anything else (the length) is ignored.
        if let Some(first) = bytes.first_chunk::<8>() {
            self.0 = u64::from_ne_bytes(*first);
        }
    }

    fn write_usize(&mut self, _: usize) {}
    fn write_u32(&mut self, _: u32) {}
    fn write_isize(&mut self, _: isize) {}
}

pub type OidMap<V> = HashMap<ObjectId, V, BuildHasherDefault<OidHasher>>;
pub type OidSet = HashSet<ObjectId, BuildHasherDefault<OidHasher>>;

/// The order in which upstream iterates over a set, for output that follows it:
/// that of the slots of khash.h after inserting the names one after another.
/// Names that collide may still be the other way round, because that depends on
/// the order of the insertions.
pub fn khash_order(set: &OidSet) -> Vec<ObjectId> {
    // The table grows when it is 77% full.
    let mut n_buckets = 4;
    while set.len() > (n_buckets as f64 * 0.77 + 0.5) as usize {
        n_buckets *= 2;
    }
    let mut oids: Vec<ObjectId> = set.iter().copied().collect();
    oids.sort();
    let mut slots = vec![None; n_buckets];
    for oid in oids {
        let hash = oid.raw().first_chunk().map_or(0, |bytes| u32::from_ne_bytes(*bytes));
        let mut i = hash as usize & (n_buckets - 1);
        let mut step = 0;
        while slots[i].is_some() {
            step += 1;
            i = (i + step) & (n_buckets - 1);
        }
        slots[i] = Some(oid);
    }
    slots.into_iter().flatten().collect()
}

/// `oidset_parse_file_carefully()`: reads one name per line, with comments.
/// `tweak` may change a name, or skip it by returning `false`.
pub fn parse_file(set: &mut OidSet, path: &[u8], algo: HashAlgo, mut tweak: impl FnMut(&mut ObjectId) -> bool) {
    let Some(mut fp) = crate::wrapper::fopen_read(path) else {
        die!("could not open object name list: {}", b(path));
    };
    let mut sb = Vec::new();
    while crate::strbuf::getline(&mut sb, &mut fp) {
        parse_line(set, &mut sb, algo, &mut tweak);
    }
    if fp.error() {
        die_errno!("Could not read '{}'", b(path));
    }
}

/// `oidset_parse_buffer_carefully()`
pub fn parse_buffer(set: &mut OidSet, buf: &[u8], algo: HashAlgo, mut tweak: impl FnMut(&mut ObjectId) -> bool) {
    let buf = buf.strip_suffix(b"\n").unwrap_or(buf);
    if buf.is_empty() {
        return;
    }
    for line in buf.split(|&c| c == b'\n') {
        parse_line(set, &mut line.to_vec(), algo, &mut tweak);
    }
}

fn parse_line(set: &mut OidSet, line: &mut Vec<u8>, algo: HashAlgo, tweak: &mut dyn FnMut(&mut ObjectId) -> bool) {
    // Allow trailing comments, leading whitespace (including before comments),
    // and empty or whitespace only lines.
    if let Some(i) = line.iter().position(|&c| c == b'#') {
        line.truncate(i);
    }
    crate::strbuf::trim(line);
    if line.is_empty() {
        return;
    }
    let Some((mut oid, b"")) = crate::hex::parse_oid_hex(line, algo) else {
        die!("invalid object name: {}", b(line));
    };
    if tweak(&mut oid) {
        set.insert(oid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lists() {
        let algo = HashAlgo::Sha1;
        let (t, bl) = (algo.empty_tree(), algo.empty_blob());
        let mut set = OidSet::default();
        parse_buffer(&mut set, format!("# x\n\n  {t} # y\n{bl}").as_bytes(), algo, |_| true);
        assert!(set.len() == 2 && set.contains(t) && set.contains(bl));
        let mut map = OidMap::default();
        map.insert(*t, 1);
        assert_eq!((map.get(t), map.get(bl)), (Some(&1), None));
    }
}
