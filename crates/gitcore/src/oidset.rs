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

/// The order in which upstream iterates over a set after inserting `oids` one
/// after another: that of the slots of khash.h, for output that follows it.
pub fn khash_order(oids: &[ObjectId]) -> Vec<ObjectId> {
    let mut slots: Vec<Option<ObjectId>> = Vec::new();
    let mut size = 0;
    for &oid in oids {
        // The table grows when it is 77% full.
        if size >= (slots.len() as f64 * 0.77 + 0.5) as usize {
            khash_grow(&mut slots);
        }
        let i = khash_slot(&slots, &oid, |slot| slot.is_none_or(|other| other == oid));
        size += usize::from(slots[i].replace(oid).is_none());
    }
    slots.into_iter().flatten().collect()
}

fn khash_slot<T: Copy>(slots: &[T], oid: &ObjectId, found: impl Fn(T) -> bool) -> usize {
    let hash = oid.raw().first_chunk().map_or(0, |bytes| u32::from_ne_bytes(*bytes));
    let mask = slots.len() - 1;
    let mut i = hash as usize & mask;
    let mut step = 0;
    while !found(slots[i]) {
        step += 1;
        i = (i + step) & mask;
    }
    i
}

/// `kh_resize_*()`: an entry that is still at its old place is kicked out by the
/// one that gets the slot, and is the next to be moved.
fn khash_grow(slots: &mut Vec<Option<ObjectId>>) {
    let len = (slots.len() * 2).max(4);
    let mut old = std::mem::replace(slots, vec![None; len]);
    for j in 0..old.len() {
        let mut next = old[j].take();
        while let Some(oid) = next {
            let i = khash_slot(slots, &oid, |slot| slot.is_none());
            slots[i] = Some(oid);
            next = old.get_mut(i).and_then(Option::take);
        }
    }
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
