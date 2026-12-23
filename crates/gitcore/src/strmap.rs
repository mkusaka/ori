//! Maps from strings, on top of hashmap.c whose order of iteration they have.
//! Ported from strmap.c.

use crate::hashmap::{HashMap, strhash};

/// `struct strmap`, and `struct strintmap` for integer values, whose callers
/// supply the default.
#[derive(Clone, Debug)]
pub struct StrMap<V>(HashMap<(Vec<u8>, V)>);

/// `struct strset`
pub type StrSet = StrMap<()>;

impl<V> Default for StrMap<V> {
    fn default() -> Self {
        StrMap(HashMap::default())
    }
}

impl<V> StrMap<V> {
    pub fn new() -> StrMap<V> {
        Self::default()
    }

    fn find(&self, key: &[u8]) -> Option<u32> {
        self.0.find(strhash(key), |_, (k, _)| k == key)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `strmap_partial_clear()`: removes all entries, but keeps the size of the
    /// table, on which the order of future entries depends.
    pub fn partial_clear(&mut self) {
        self.0.partial_clear();
    }

    pub fn contains(&self, key: &[u8]) -> bool {
        self.find(key).is_some()
    }

    pub fn get(&self, key: &[u8]) -> Option<&V> {
        self.find(key).map(|id| &self.0.get(id).1)
    }

    pub fn get_mut(&mut self, key: &[u8]) -> Option<&mut V> {
        self.find(key).map(|id| &mut self.0.get_mut(id).1)
    }

    /// Returns the old value.
    pub fn put(&mut self, key: &[u8], value: V) -> Option<V> {
        if let Some(old) = self.get_mut(key) {
            return Some(std::mem::replace(old, value));
        }
        self.0.add(strhash(key), (key.to_vec(), value));
        None
    }

    pub fn get_or_insert_with(&mut self, key: &[u8], value: impl FnOnce() -> V) -> &mut V {
        let id = self.find(key).unwrap_or_else(|| self.0.add(strhash(key), (key.to_vec(), value())));
        &mut self.0.get_mut(id).1
    }

    pub fn remove(&mut self, key: &[u8]) -> Option<V> {
        self.find(key).map(|id| self.0.remove(id).1)
    }

    /// Iterates in the same order as upstream.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &V)> {
        self.0.iter().map(|(_, (key, value))| (&key[..], value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.iter().map(|(key, _)| key)
    }

    pub fn into_values(mut self) -> impl Iterator<Item = V> {
        self.0.ids().into_iter().map(move |id| self.0.remove(id).1)
    }

    /// Calls `f` for each entry in the same order as upstream.
    pub fn for_each_mut(&mut self, mut f: impl FnMut(&[u8], &mut V)) {
        for id in self.0.ids() {
            let (key, value) = self.0.get_mut(id);
            f(key, value);
        }
    }

    /// The keys, to modify the map while walking over them.
    pub fn collect_keys(&self) -> Vec<Vec<u8>> {
        self.keys().map(<[u8]>::to_vec).collect()
    }
}

impl StrSet {
    /// `strset_add()`: whether the string is new.
    pub fn add(&mut self, key: &[u8]) -> bool {
        self.put(key, ()).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_remove() {
        let mut map = StrMap::new();
        let key = |i: i32| format!("key{i}").into_bytes();
        for i in 0..1000 {
            assert_eq!(map.put(&key(i), i), None);
        }
        assert_eq!((map.put(&key(7), 8), map.len()), (Some(7), 1000));
        for i in (0..1000).filter(|i| i % 100 != 0) {
            assert!(map.remove(&key(i)).is_some());
        }
        let mut left: Vec<i32> = map.iter().map(|(_, &v)| v).collect();
        left.sort();
        assert_eq!(left, (0..10).map(|i| i * 100).collect::<Vec<_>>());
        assert_eq!(map.remove(b"nosuch"), None);
        *map.get_or_insert_with(b"n", || 1) += 1;
        assert_eq!(map.get(b"n"), Some(&2));
        assert_eq!(map.into_values().count(), 11);
    }
}
