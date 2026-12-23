//! Sets and maps of object names. Ported from oidset.c and oidmap.c.
//!
//! [`OidSet`] and [`KhashMap`] iterate in the order of upstream's khash.h, which
//! shows in the output of some commands. The order of an [`OidMap`] is
//! unspecified: sort before producing output from it.

use crate::hash::{HashAlgo, ObjectId};
use crate::usage::b;
use std::collections::HashMap;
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

#[derive(Clone)]
enum Slot<V> {
    Empty,
    Deleted,
    Full(ObjectId, V),
}

impl<V> Slot<V> {
    fn take(&mut self) -> Option<(ObjectId, V)> {
        if !matches!(self, Slot::Full(..)) {
            return None;
        }
        match std::mem::replace(self, Slot::Deleted) {
            Slot::Full(oid, value) => Some((oid, value)),
            _ => None,
        }
    }

    fn get(&self) -> Option<(&ObjectId, &V)> {
        if let Slot::Full(oid, value) = self { Some((oid, value)) } else { None }
    }
}

/// `kh_oid_map_t`: the hash table of khash.h with object names as keys.
#[derive(Clone)]
pub struct KhashMap<V> {
    slots: Vec<Slot<V>>,
    size: usize,
    /// Includes deleted entries.
    occupied: usize,
}

impl<V> Default for KhashMap<V> {
    fn default() -> Self {
        KhashMap { slots: Vec::new(), size: 0, occupied: 0 }
    }
}

impl<V> KhashMap<V> {
    /// `kh_resize_*()`: an entry that is still at its old place is kicked out by
    /// the one that gets the slot, and is the next to be moved.
    fn resize(&mut self, len: usize) {
        let len = len.next_power_of_two().max(4);
        if self.size >= Self::upper_bound(len) {
            return;
        }
        let mut old = std::mem::replace(&mut self.slots, std::iter::repeat_with(|| Slot::Empty).take(len).collect());
        for j in 0..old.len() {
            let mut next = old[j].take();
            while let Some((oid, value)) = next {
                let i = self.probe(&oid).find(|&i| matches!(self.slots[i], Slot::Empty)).expect("not full");
                self.slots[i] = Slot::Full(oid, value);
                next = old.get_mut(i).and_then(Slot::take);
            }
        }
        self.occupied = self.size;
    }

    fn upper_bound(len: usize) -> usize {
        (len as f64 * 0.77 + 0.5) as usize
    }

    /// The slots in which an entry may be. There is always an empty one.
    fn probe(&self, oid: &ObjectId) -> impl Iterator<Item = usize> + use<V> {
        let mask = self.slots.len().wrapping_sub(1);
        let mut next = oid.bucket_hash() as usize & mask;
        let mut step = 0;
        std::iter::from_fn(move || {
            let i = next;
            step += 1;
            next = (i + step) & mask;
            Some(i)
        })
    }

    fn find(&self, oid: &ObjectId) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        for i in self.probe(oid) {
            match &self.slots[i] {
                Slot::Empty => break,
                Slot::Full(key, _) if key == oid => return Some(i),
                _ => {}
            }
        }
        None
    }

    /// `kh_put_*()`: false, and nothing changes, if the key is present.
    pub fn insert(&mut self, oid: ObjectId, value: V) -> bool {
        if self.occupied >= Self::upper_bound(self.slots.len()) {
            // Drop the deleted entries or expand the table.
            let len = self.slots.len();
            self.resize(if len > self.size << 1 { len - 1 } else { len + 1 });
        }
        let mut deleted = None;
        for i in self.probe(&oid) {
            match &self.slots[i] {
                Slot::Empty => {
                    if deleted.is_none() {
                        self.occupied += 1;
                    }
                    self.slots[deleted.unwrap_or(i)] = Slot::Full(oid, value);
                    self.size += 1;
                    return true;
                }
                Slot::Deleted => deleted = Some(i),
                Slot::Full(key, _) if *key == oid => break,
                Slot::Full(..) => {}
            }
        }
        false
    }

    pub fn remove(&mut self, oid: &ObjectId) -> bool {
        let found = self.find(oid).and_then(|i| self.slots[i].take()).is_some();
        self.size -= usize::from(found);
        found
    }

    pub fn get(&self, oid: &ObjectId) -> Option<&V> {
        self.slots[self.find(oid)?].get().map(|(_, value)| value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ObjectId, &V)> {
        self.slots.iter().filter_map(Slot::get)
    }
}

/// `struct oidset`
#[derive(Default, Clone)]
pub struct OidSet(KhashMap<()>);

impl OidSet {
    /// `oidset_init()`
    pub fn with_size(initial_size: usize) -> OidSet {
        let mut set = OidSet::default();
        set.0.resize(initial_size);
        set
    }

    /// Returns whether the name is new.
    pub fn insert(&mut self, oid: ObjectId) -> bool {
        self.0.insert(oid, ())
    }

    pub fn remove(&mut self, oid: &ObjectId) -> bool {
        self.0.remove(oid)
    }

    pub fn contains(&self, oid: &ObjectId) -> bool {
        self.0.find(oid).is_some()
    }

    pub fn len(&self) -> usize {
        self.0.size
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &ObjectId> {
        self.0.iter().map(|(oid, _)| oid)
    }

    pub fn clear(&mut self) {
        *self = OidSet::default();
    }
}

impl PartialEq for OidSet {
    fn eq(&self, other: &OidSet) -> bool {
        self.len() == other.len() && self.iter().all(|oid| other.contains(oid))
    }
}

impl Extend<ObjectId> for OidSet {
    fn extend<T: IntoIterator<Item = ObjectId>>(&mut self, oids: T) {
        oids.into_iter().for_each(|oid| _ = self.insert(oid));
    }
}

impl FromIterator<ObjectId> for OidSet {
    fn from_iter<T: IntoIterator<Item = ObjectId>>(oids: T) -> OidSet {
        let mut set = OidSet::default();
        set.extend(oids);
        set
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

    #[test]
    fn deleted_entries_do_not_fill_the_table() {
        let algo = HashAlgo::Sha1;
        let oid = |i: u32| {
            let mut raw = [0; 20];
            // Few distinct hashes, to exercise collisions
            raw[0] = i as u8 & 7;
            raw[4..8].copy_from_slice(&i.to_be_bytes());
            ObjectId::from_raw(&raw, algo)
        };
        let mut set = OidSet::default();
        for i in 0..1000 {
            assert!(set.insert(oid(i)) && !set.insert(oid(i)));
            assert!(i < 10 || set.remove(&oid(i - 10)) && !set.remove(&oid(i - 10)));
        }
        assert_eq!((set.len(), set.0.slots.len()), (10, 32));
        assert!((0..1000).all(|i| set.contains(&oid(i)) == (i >= 990)));
        assert_eq!(set.iter().count(), 10);
        assert!(set.clone() == (990..1000).map(oid).collect());
    }
}
