//! The open addressing hash table of khash.h, with its order of iteration.
//!
//! Output, files and requests follow the slots of these tables in many places,
//! so the hash functions, the growth, the probing and the reuse of deleted slots
//! are those of upstream, and the standard library's tables cannot be used.
//!
//! Copyright (c) 2008, 2009, 2011 by Attractive Chaos

use crate::hash::ObjectId;
use std::borrow::Borrow;

const HASH_UPPER: f64 = 0.77;

/// `__hash_func`
pub trait KhKey: Eq {
    fn kh_hash(&self) -> u32;
}

/// `oidhash()`: object names are uniformly distributed, so their first bytes are
/// the hash.
pub fn oidhash(oid: &ObjectId) -> u32 {
    oid.raw().first_chunk().map_or(0, |bytes| u32::from_ne_bytes(*bytes))
}

impl KhKey for ObjectId {
    fn kh_hash(&self) -> u32 {
        oidhash(self)
    }
}

/// `kh_str_hash_func()`; whether `char` is signed depends on the platform.
impl KhKey for [u8] {
    fn kh_hash(&self) -> u32 {
        self.iter().fold(0, |h: u32, &c| (h << 5).wrapping_sub(h).wrapping_add(c as std::ffi::c_char as u32))
    }
}

impl KhKey for Vec<u8> {
    fn kh_hash(&self) -> u32 {
        self[..].kh_hash()
    }
}

#[derive(Clone, Debug)]
enum Slot<K, V> {
    Empty,
    Deleted,
    Used(K, V),
}

/// `kh_##name##_t`: a map. Sets have the values `()`.
#[derive(Clone, Debug)]
pub struct Khash<K, V> {
    slots: Vec<Slot<K, V>>,
    size: usize,
    /// The slots that are not empty, with the deleted ones
    n_occupied: usize,
    upper_bound: usize,
}

impl<K, V> Default for Khash<K, V> {
    fn default() -> Self {
        Khash { slots: Vec::new(), size: 0, n_occupied: 0, upper_bound: 0 }
    }
}

fn upper_bound(n_buckets: usize) -> usize {
    (n_buckets as f64 * HASH_UPPER + 0.5) as usize
}

impl<K: KhKey, V> Khash<K, V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// `kh_get_*()`
    fn find<Q: KhKey + ?Sized>(&self, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        let mask = self.slots.len().checked_sub(1)?;
        let mut i = key.kh_hash() as usize & mask;
        let last = i;
        let mut step = 0;
        loop {
            match &self.slots[i] {
                Slot::Empty => return None,
                Slot::Used(k, _) if k.borrow() == key => return Some(i),
                _ => {}
            }
            step += 1;
            i = (i + step) & mask;
            if i == last {
                return None;
            }
        }
    }

    /// `kh_resize_*()`: an entry that is still at its old place is kicked out by
    /// the one that gets the slot, and is the next to be moved.
    pub fn resize(&mut self, new_n_buckets: usize) {
        let n = new_n_buckets.next_power_of_two().max(4);
        if self.size >= upper_bound(n) {
            return; // requested size is too small
        }
        let new: Vec<_> = std::iter::repeat_with(|| Slot::Empty).take(n).collect();
        let mut old = std::mem::replace(&mut self.slots, new);
        for j in 0..old.len() {
            let mut next = std::mem::replace(&mut old[j], Slot::Empty);
            while let Slot::Used(key, value) = next {
                let mut i = key.kh_hash() as usize & (n - 1);
                let mut step = 0;
                while !matches!(self.slots[i], Slot::Empty) {
                    step += 1;
                    i = (i + step) & (n - 1);
                }
                self.slots[i] = Slot::Used(key, value);
                next = old.get_mut(i).map_or(Slot::Empty, |slot| std::mem::replace(slot, Slot::Empty));
            }
        }
        self.n_occupied = self.size;
        self.upper_bound = upper_bound(n);
    }

    /// `kh_put_*()`: the slot with the key, or the one where it belongs.
    fn slot_for(&mut self, key: &K) -> usize {
        if self.n_occupied >= self.upper_bound {
            let n_buckets = self.slots.len();
            // clear "deleted" elements, or expand the hash table
            self.resize(if n_buckets > self.size << 1 { n_buckets - 1 } else { n_buckets + 1 });
        }
        let mask = self.slots.len() - 1;
        let mut i = key.kh_hash() as usize & mask;
        let last = i;
        let (mut step, mut site) = (0, None);
        loop {
            match &self.slots[i] {
                Slot::Empty => return site.unwrap_or(i),
                Slot::Used(k, _) if k == key => return i,
                Slot::Used(..) => {}
                Slot::Deleted => site = Some(i),
            }
            step += 1;
            i = (i + step) & mask;
            if i == last {
                return site.unwrap_or_else(|| BUG!("hash table is full"));
            }
        }
    }

    /// Returns the old value, whose key stays.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        let i = self.slot_for(&key);
        match &mut self.slots[i] {
            Slot::Used(_, old) => return Some(std::mem::replace(old, value)),
            Slot::Empty => self.n_occupied += 1,
            Slot::Deleted => {}
        }
        self.slots[i] = Slot::Used(key, value);
        self.size += 1;
        None
    }

    pub fn get_or_insert_with(&mut self, key: K, value: impl FnOnce() -> V) -> &mut V {
        let i = self.slot_for(&key);
        if !matches!(self.slots[i], Slot::Used(..)) {
            self.n_occupied += usize::from(matches!(self.slots[i], Slot::Empty));
            self.slots[i] = Slot::Used(key, value());
            self.size += 1;
        }
        match &mut self.slots[i] {
            Slot::Used(_, value) => value,
            _ => BUG!("entry vanished"),
        }
    }

    /// `kh_del_*()`
    pub fn remove<Q: KhKey + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let i = self.find(key)?;
        self.size -= 1;
        match std::mem::replace(&mut self.slots[i], Slot::Deleted) {
            Slot::Used(_, value) => Some(value),
            _ => None,
        }
    }

    pub fn contains_key<Q: KhKey + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.find(key).is_some()
    }

    pub fn get<Q: KhKey + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        match &self.slots[self.find(key)?] {
            Slot::Used(_, value) => Some(value),
            _ => None,
        }
    }

    pub fn get_mut<Q: KhKey + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let i = self.find(key)?;
        match &mut self.slots[i] {
            Slot::Used(_, value) => Some(value),
            _ => None,
        }
    }

    /// The entries in the order of the slots, as `kh_foreach()` visits them.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.slots.iter().filter_map(|slot| match slot {
            Slot::Used(key, value) => Some((key, value)),
            _ => None,
        })
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }

    pub fn into_values(self) -> impl Iterator<Item = V> {
        self.slots.into_iter().filter_map(|slot| match slot {
            Slot::Used(_, value) => Some(value),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl KhKey for u32 {
        fn kh_hash(&self) -> u32 {
            *self
        }
    }

    fn keys(map: &Khash<u32, ()>) -> Vec<u32> {
        map.keys().copied().collect()
    }

    #[test]
    fn grows_and_probes_like_upstream() {
        let mut map = Khash::new();
        // 1, 5 and 9 share the slot 1 of 4: 5 goes to 2, 9 to 2 + 2 = 0.
        for key in [1, 5, 9] {
            assert_eq!(map.insert(key, ()), None);
        }
        assert_eq!((keys(&map), map.slots.len()), (vec![9, 1, 5], 4));
        // Growing moves 9 first; then 1 is behind it.
        map.insert(1, ());
        assert_eq!((keys(&map), map.slots.len(), map.len()), (vec![9, 1, 5], 8, 3));
    }

    #[test]
    fn reuses_the_last_deleted_slot() {
        let mut map = Khash::new();
        map.resize(16);
        for key in [1, 17, 33, 49] {
            map.insert(key, ());
        }
        // slots 1, 2, 4, 7
        assert_eq!(keys(&map), [1, 17, 33, 49]);
        assert!(map.remove(&17).is_some() && map.remove(&33).is_some() && map.remove(&33).is_none());
        map.insert(65, ());
        assert_eq!((map.n_occupied, map.size, keys(&map)), (4, 3, vec![1, 65, 49]));
        assert!(map.contains_key(&49) && !map.contains_key(&17));
        assert!(matches!(map.slots[4], Slot::Used(65, ())) && matches!(map.slots[2], Slot::Deleted));
        // With few entries left, a full table is only cleaned.
        for key in 100..108 {
            map.insert(key, ());
            map.remove(&key);
        }
        assert_eq!(map.slots.len(), 16);
    }

    #[test]
    fn string_hash() {
        assert_eq!(b"ab"[..].kh_hash(), 97 * 31 + 98);
        assert_eq!(b""[..].kh_hash(), 0);
    }
    /// The order after many insertions and deletions, compared with a program
    /// that does the same with upstream's khash.h.
    #[test]
    fn order_of_upstream() {
        #[derive(Clone, Copy, PartialEq, Eq)]
        struct Key(u32);
        impl KhKey for Key {
            fn kh_hash(&self) -> u32 {
                self.0.wrapping_mul(2654435761) >> 7
            }
        }
        let fold = |f: u32, k: u32| (f ^ k).wrapping_mul(16777619);
        let mut random = crate::hashmap::tests::random();
        let mut map = Khash::new();
        let mut print = 0;
        for i in 0..20000 {
            let (key, op) = (Key((random() >> 8) % 3000), (random() >> 16) % 100);
            if op < if i / 2500 % 2 == 1 { 70 } else { 25 } {
                map.remove(&key);
            } else {
                map.insert(key, ());
            }
            if i % 500 == 499 {
                print = map.keys().fold(print, |f, k| fold(f, k.0));
            }
        }
        assert_eq!((print, map.len(), map.slots.len()), (0x8c86_aedf, 1304, 4096));

        let mut map = Khash::new();
        for i in 0..1000 {
            map.insert(format!("p\u{e9}/{}", i * 7).into_bytes(), i * 7);
        }
        let print = map.values().fold(0, |f, &k| fold(f, k));
        // as with a signed "char"
        if std::ffi::c_char::MIN != 0 {
            assert_eq!(print, 0xd296_a330);
        }
    }
}
