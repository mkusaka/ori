//! Generic implementation of hash-based key value mappings. Ported from
//! hashmap.c, with its order of iteration, which output, files and the choice
//! between equally good candidates follow in many places.
//!
//! Copyright (C) 2008 Linus Torvalds

pub(crate) const FNV32_BASE: u32 = 0x811c_9dc5;
const FNV32_PRIME: u32 = 0x0100_0193;

/// `strhash()` and `memhash()`
pub fn strhash(s: &[u8]) -> u32 {
    s.iter().fold(FNV32_BASE, |hash, &c| hash.wrapping_mul(FNV32_PRIME) ^ u32::from(c))
}

/// `strihash()` and `memihash()`: ignores the case of ASCII letters.
pub fn memihash(s: &[u8]) -> u32 {
    memihash_cont(FNV32_BASE, s)
}

/// `memihash_cont()`: Incorporate another chunk of data into a memihash
/// computation.
pub fn memihash_cont(hash_seed: u32, s: &[u8]) -> u32 {
    s.iter().fold(hash_seed, |hash, c| hash.wrapping_mul(FNV32_PRIME) ^ u32::from(c.to_ascii_uppercase()))
}

const HASHMAP_INITIAL_SIZE: usize = 64;
/// grow / shrink by 2^2
const HASHMAP_RESIZE_BITS: u32 = 2;
/// load factor in percent
const HASHMAP_LOAD_FACTOR: usize = 80;

/// The end of a chain.
const NIL: u32 = u32::MAX;

#[derive(Clone, Debug)]
struct Node<T> {
    hash: u32,
    next: u32,
    item: Option<T>,
}

/// `struct hashmap`: finds items with the same hash in the order of C, the last
/// one that was added first. Items are known by numbers that do not change.
#[derive(Clone, Debug)]
pub struct HashMap<T> {
    /// The first node of each chain; empty until something is added
    table: Vec<u32>,
    nodes: Vec<Node<T>>,
    /// The head of the unused nodes.
    free: u32,
    size: usize,
    grow_at: usize,
    shrink_at: usize,
}

impl<T> Default for HashMap<T> {
    /// `HASHMAP_INIT`
    fn default() -> Self {
        HashMap { table: Vec::new(), nodes: Vec::new(), free: NIL, size: 0, grow_at: 0, shrink_at: 0 }
    }
}

impl<T> HashMap<T> {
    /// `hashmap_init()`
    pub fn new(initial_size: usize) -> HashMap<T> {
        // calculate initial table size and allocate the table
        let initial_size = initial_size * 100 / HASHMAP_LOAD_FACTOR;
        let mut size = HASHMAP_INITIAL_SIZE;
        while initial_size > size {
            size <<= HASHMAP_RESIZE_BITS;
        }
        let mut map = HashMap::default();
        map.alloc_table(size);
        map
    }

    fn alloc_table(&mut self, size: usize) {
        self.table = vec![NIL; size];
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

    fn rehash(&mut self, new_size: usize) {
        let old = std::mem::take(&mut self.table);
        self.alloc_table(new_size);
        for mut e in old {
            while e != NIL {
                let bucket = self.bucket(self.nodes[e as usize].hash);
                let next = std::mem::replace(&mut self.nodes[e as usize].next, self.table[bucket]);
                self.table[bucket] = e;
                e = next;
            }
        }
    }

    /// `hashmap_get_size()`
    pub fn len(&self) -> usize {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// `hashmap_partial_clear()`: keeps the size of the table, on which the order
    /// of future entries depends.
    pub fn partial_clear(&mut self) {
        self.table.fill(NIL);
        self.nodes.clear();
        self.free = NIL;
        (self.size, self.shrink_at) = (0, 0);
    }

    /// `hashmap_add()`
    pub fn add(&mut self, hash: u32, item: T) -> u32 {
        if self.table.is_empty() {
            self.alloc_table(HASHMAP_INITIAL_SIZE);
        }
        let bucket = self.bucket(hash);
        let node = Node { hash, next: self.table[bucket], item: Some(item) };
        let id = if self.free == NIL {
            self.nodes.push(node);
            self.nodes.len() as u32 - 1
        } else {
            let id = self.free;
            self.free = std::mem::replace(&mut self.nodes[id as usize], node).next;
            id
        };
        self.table[bucket] = id;
        self.size += 1;
        if self.size > self.grow_at {
            self.rehash(self.table.len() << HASHMAP_RESIZE_BITS);
        }
        id
    }

    /// `hashmap_get()`: the first item with the hash for which `matches` is true.
    pub fn find(&self, hash: u32, mut matches: impl FnMut(u32, &T) -> bool) -> Option<u32> {
        if self.table.is_empty() {
            return None;
        }
        let mut id = self.table[self.bucket(hash)];
        while id != NIL {
            let node = &self.nodes[id as usize];
            if node.hash == hash && node.item.as_ref().is_some_and(|item| matches(id, item)) {
                return Some(id);
            }
            id = node.next;
        }
        None
    }

    /// The items with the hash, in the order of `hashmap_get_next()`.
    pub fn with_hash(&self, hash: u32) -> Vec<u32> {
        let mut found = Vec::new();
        self.find(hash, |id, _| {
            found.push(id);
            false
        });
        found
    }

    /// `hashmap_iter_next()`: the hash and the item in the order of the table.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.table
            .iter()
            .flat_map(|&first| {
                let node = |id: u32| self.nodes.get(id as usize);
                std::iter::successors(node(first), move |n| node(n.next))
            })
            .filter_map(|n| Some((n.hash, n.item.as_ref()?)))
    }

    /// The numbers of all items in the order of the table.
    pub fn ids(&self) -> Vec<u32> {
        let mut ids = Vec::with_capacity(self.size);
        for &first in &self.table {
            let mut id = first;
            while id != NIL {
                ids.push(id);
                id = self.nodes[id as usize].next;
            }
        }
        ids
    }

    pub fn get(&self, id: u32) -> &T {
        match &self.nodes[id as usize].item {
            Some(item) => item,
            None => BUG!("use of a removed hash entry"),
        }
    }

    pub fn get_mut(&mut self, id: u32) -> &mut T {
        match &mut self.nodes[id as usize].item {
            Some(item) => item,
            None => BUG!("use of a removed hash entry"),
        }
    }

    /// `hashmap_remove()`
    pub fn remove(&mut self, id: u32) -> T {
        let next = self.nodes[id as usize].next;
        let bucket = self.bucket(self.nodes[id as usize].hash);
        if self.table[bucket] == id {
            self.table[bucket] = next;
        } else {
            let mut e = self.table[bucket] as usize;
            while self.nodes[e].next != id {
                e = self.nodes[e].next as usize;
            }
            self.nodes[e].next = next;
        }
        let old = std::mem::replace(&mut self.nodes[id as usize], Node { hash: 0, next: self.free, item: None });
        self.free = id;
        self.size -= 1;
        if self.size < self.shrink_at {
            self.rehash(self.table.len() >> HASHMAP_RESIZE_BITS);
        }
        old.item.unwrap_or_else(|| BUG!("use of a removed hash entry"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Numbers for the comparisons with programs in C.
    pub(crate) fn random() -> impl FnMut() -> u32 {
        let mut state = 1u32;
        move || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            state
        }
    }

    #[test]
    fn hashes() {
        assert_eq!(strhash(b""), 0x811c_9dc5);
        // computed by hashmap.c
        assert_eq!((strhash(b"key1"), memihash(b"kEy1")), (0x8415_3697, 0x06ef_b2b7));
        assert_eq!(strhash(b"a"), 0x050c_5d7e);
        assert_eq!(memihash(b"aBz"), strhash(b"ABZ"));
        assert_eq!(memihash_cont(memihash(b"ab"), b"c"), memihash(b"abc"));
    }

    #[test]
    fn chains_are_last_in_first_out() {
        let mut map = HashMap::new(0);
        for i in [5, 69, 6, 133] {
            map.add(i, i);
        }
        assert!(map.iter().map(|(_, &i)| i).eq([133, 69, 5, 6]));
        let id = map.find(69, |_, _| true).unwrap();
        assert_eq!((map.remove(id), map.len()), (69, 3));
        // Growing reverses the chains.
        for i in 0..49 {
            map.add(i << 8 | 63, 0);
        }
        assert_eq!(map.table.len(), 256);
        assert!(map.iter().map(|(_, &i)| i).filter(|&i| i != 0).eq([5, 6, 133]));
        map.partial_clear();
        assert_eq!((map.table.len(), map.iter().count(), map.len()), (256, 0, 0));
    }
    /// The order after many insertions and deletions, compared with a program
    /// that does the same with upstream's hashmap.c.
    #[test]
    fn order_of_upstream() {
        let mut random = random();
        let mut map = HashMap::default();
        let mut print = 0;
        for i in 0..20000 {
            let (key, op) = ((random() >> 8) % 3000, (random() >> 16) % 100);
            let hash = key * 37 % 512;
            let found = map.find(hash, |_, &k| k == key);
            match found {
                Some(id) if op < if i / 2500 % 2 == 1 { 70 } else { 25 } => _ = map.remove(id),
                None if op >= if i / 2500 % 2 == 1 { 70 } else { 25 } => _ = map.add(hash, key),
                _ => {}
            }
            if i % 500 == 499 {
                print = map.iter().fold(print, |f: u32, (_, &k)| (f ^ k).wrapping_mul(16777619));
            }
        }
        assert_eq!((print, map.len(), map.table.len()), (0x8cad_4c2b, 1304, 4096));
    }
}
