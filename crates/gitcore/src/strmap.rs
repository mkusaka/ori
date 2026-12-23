//! Maps from strings. Ported from hashmap.c and strmap.c.
//!
//! Most of hashmap.c is replaced by the standard library. This map exists for
//! algorithms whose result depends on the order in which upstream iterates over
//! a `strmap`, such as the choice between equally good directory renames, so it
//! keeps the hash function, the growth of the table, and the order of chains.

const FNV32_BASE: u32 = 0x811c_9dc5;
const FNV32_PRIME: u32 = 0x0100_0193;

const HASHMAP_INITIAL_SIZE: usize = 64;
/// grow / shrink by 2^2
const HASHMAP_RESIZE_BITS: u32 = 2;
/// load factor in percent
const HASHMAP_LOAD_FACTOR: usize = 80;

/// The end of a chain.
const NONE: usize = usize::MAX;

/// `strhash()` and `memhash()`
pub fn strhash(s: &[u8]) -> u32 {
    s.iter().fold(FNV32_BASE, |hash, &c| hash.wrapping_mul(FNV32_PRIME) ^ u32::from(c))
}

/// `strihash()` and `memihash()`: ignores the case of ASCII letters.
pub fn strihash(s: &[u8]) -> u32 {
    memihash_cont(FNV32_BASE, s)
}

/// `memihash_cont()`: Incorporate another chunk of data into a memihash
/// computation.
pub fn memihash_cont(hash_seed: u32, s: &[u8]) -> u32 {
    s.iter().fold(hash_seed, |hash, c| hash.wrapping_mul(FNV32_PRIME) ^ u32::from(c.to_ascii_uppercase()))
}

#[derive(Clone, Debug)]
struct Entry<V> {
    hash: u32,
    next: usize,
    key: Vec<u8>,
    value: V,
}

/// `struct strmap`, and `struct strintmap` for integer values, whose callers
/// supply the default. For sets use `HashSet`.
#[derive(Clone, Debug)]
pub struct StrMap<V> {
    /// The first entry of each chain
    table: Vec<usize>,
    /// Entries refer to each other by position. Removed ones are listed in `free`.
    entries: Vec<Option<Entry<V>>>,
    free: Vec<usize>,
    grow_at: usize,
    shrink_at: usize,
    hash: fn(&[u8]) -> u32,
}

impl<V> Default for StrMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> StrMap<V> {
    pub fn new() -> StrMap<V> {
        StrMap::with_hash(strhash, 0)
    }

    /// `oidmap_init()`: a map with the raw object names as keys.
    pub fn new_oidmap(initial_size: usize) -> StrMap<V> {
        StrMap::with_hash(|oid| u32::from_ne_bytes(*oid.first_chunk().expect("an object name")), initial_size)
    }

    fn with_hash(hash: fn(&[u8]) -> u32, initial_size: usize) -> StrMap<V> {
        let (table, entries, free) = (Vec::new(), Vec::new(), Vec::new());
        let mut map = StrMap { table, entries, free, grow_at: 0, shrink_at: 0, hash };
        let mut size = HASHMAP_INITIAL_SIZE;
        while initial_size * 100 / HASHMAP_LOAD_FACTOR > size {
            size <<= HASHMAP_RESIZE_BITS;
        }
        map.alloc_table(size);
        map
    }

    fn alloc_table(&mut self, size: usize) {
        self.table = vec![NONE; size];
        // calculate resize thresholds for new size
        self.grow_at = size * HASHMAP_LOAD_FACTOR / 100;
        // The shrink-threshold must be slightly smaller than
        // (grow-threshold / resize-factor) to prevent erratic resizing,
        // thus we divide by (resize-factor + 1).
        self.shrink_at = if size <= HASHMAP_INITIAL_SIZE { 0 } else { self.grow_at / ((1 << HASHMAP_RESIZE_BITS) + 1) };
    }

    fn bucket(&self, hash: u32) -> usize {
        hash as usize & (self.table.len() - 1)
    }

    fn entry(&self, at: usize) -> Option<&Entry<V>> {
        self.entries.get(at)?.as_ref()
    }

    fn entry_mut(&mut self, at: usize) -> Option<&mut Entry<V>> {
        self.entries.get_mut(at)?.as_mut()
    }

    /// Puts an entry at the start of its chain.
    fn link(&mut self, at: usize) {
        let Some(hash) = self.entry(at).map(|e| e.hash) else { return };
        let bucket = self.bucket(hash);
        let next = std::mem::replace(&mut self.table[bucket], at);
        if let Some(entry) = self.entry_mut(at) {
            entry.next = next;
        }
    }

    fn rehash(&mut self, newsize: usize) {
        let oldtable = std::mem::take(&mut self.table);
        self.alloc_table(newsize);
        for mut at in oldtable {
            while let Some(next) = self.entry(at).map(|e| e.next) {
                self.link(at);
                at = next;
            }
        }
    }

    /// The position of an entry and of the one before it in the chain.
    fn find(&self, key: &[u8]) -> Option<(usize, usize)> {
        let hash = (self.hash)(key);
        let (mut prev, mut at) = (NONE, self.table[self.bucket(hash)]);
        while let Some(e) = self.entry(at) {
            if e.hash == hash && e.key == key {
                return Some((at, prev));
            }
            (prev, at) = (at, e.next);
        }
        None
    }

    pub fn len(&self) -> usize {
        self.entries.len() - self.free.len()
    }

    /// `strmap_partial_clear()`: removes all entries, but keeps the size of the
    /// table, on which the order of future entries depends.
    pub fn partial_clear(&mut self) {
        self.table.fill(NONE);
        self.entries.clear();
        self.free.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, key: &[u8]) -> bool {
        self.find(key).is_some()
    }

    pub fn get(&self, key: &[u8]) -> Option<&V> {
        self.entry(self.find(key)?.0).map(|e| &e.value)
    }

    pub fn get_mut(&mut self, key: &[u8]) -> Option<&mut V> {
        let (at, _) = self.find(key)?;
        self.entry_mut(at).map(|e| &mut e.value)
    }

    /// Returns the old value.
    pub fn put(&mut self, key: &[u8], value: V) -> Option<V> {
        if let Some(old) = self.get_mut(key) {
            return Some(std::mem::replace(old, value));
        }
        let entry = Some(Entry { hash: (self.hash)(key), next: NONE, key: key.to_vec(), value });
        let at = self.free.pop().unwrap_or(self.entries.len());
        if at == self.entries.len() {
            self.entries.push(entry);
        } else {
            self.entries[at] = entry;
        }
        self.link(at);
        if self.len() > self.grow_at {
            self.rehash(self.table.len() << HASHMAP_RESIZE_BITS);
        }
        None
    }

    pub fn get_or_insert_with(&mut self, key: &[u8], value: impl FnOnce() -> V) -> &mut V {
        if !self.contains(key) {
            self.put(key, value());
        }
        self.get_mut(key).unwrap_or_else(|| BUG!("entry vanished"))
    }

    pub fn remove(&mut self, key: &[u8]) -> Option<V> {
        let (at, prev) = self.find(key)?;
        let entry = self.entries[at].take()?;
        if let Some(prev) = self.entry_mut(prev) {
            prev.next = entry.next;
        } else {
            let bucket = self.bucket(entry.hash);
            self.table[bucket] = entry.next;
        }
        self.free.push(at);
        if self.len() < self.shrink_at {
            self.rehash(self.table.len() >> HASHMAP_RESIZE_BITS);
        }
        Some(entry.value)
    }

    /// Iterates in the same order as upstream.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &V)> {
        self.table.iter().flat_map(move |&first| {
            let mut at = first;
            std::iter::from_fn(move || {
                let entry = self.entry(at)?;
                at = entry.next;
                Some((&entry.key[..], &entry.value))
            })
        })
    }

    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.iter().map(|(key, _)| key)
    }

    /// The keys, to modify the map while walking over them.
    pub fn collect_keys(&self) -> Vec<Vec<u8>> {
        self.keys().map(<[u8]>::to_vec).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        assert_eq!(strhash(b""), 0x811c_9dc5);
        // values of t/unit-tests for memhash("key1") etc. follow FNV-1
        assert_eq!(strhash(b"a"), 0x050c_5d7e);
        assert_eq!(strihash(b"aBz"), strhash(b"ABZ"));
        assert_eq!(memihash_cont(strihash(b"ab"), b"c"), strihash(b"abc"));
    }

    #[test]
    fn put_get_remove() {
        let mut map = StrMap::new();
        let key = |i: i32| format!("key{i}").into_bytes();
        for i in 0..1000 {
            assert_eq!(map.put(&key(i), i), None);
        }
        assert_eq!(map.put(&key(7), 8), Some(7));
        assert_eq!((map.len(), map.table.len()), (1000, 4096));
        for i in (0..1000).filter(|i| i % 100 != 0) {
            assert!(map.remove(&key(i)).is_some());
        }
        assert_eq!((map.len(), map.table.len()), (10, 64));
        let mut left: Vec<i32> = map.iter().map(|(_, &v)| v).collect();
        left.sort();
        assert_eq!(left, (0..10).map(|i| i * 100).collect::<Vec<_>>());
        assert_eq!(map.remove(b"nosuch"), None);
        *map.get_or_insert_with(b"n", || 1) += 1;
        assert_eq!(map.get(b"n"), Some(&2));
    }

    #[test]
    fn chains_are_last_in_first_out() {
        // Same bucket of 64: find some keys by brute force.
        let mut same = (0..).map(|i: i32| format!("k{i}").into_bytes()).filter(|k| strhash(k) & 63 == 5);
        let keys: Vec<_> = (0..3).filter_map(|_| same.next()).collect();
        let mut map = StrMap::new();
        for k in &keys {
            map.put(k, ());
        }
        assert!(map.keys().eq(keys.iter().rev().map(|k| &k[..])));
    }
}
