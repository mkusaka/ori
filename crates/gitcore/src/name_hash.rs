//! Hashing names in the index state. Ported from name-hash.c.
//!
//! Copyright (C) 2008 Linus Torvalds

use crate::cstdlib::StrCase;
use crate::hashmap::{FNV32_BASE, HashMap, memihash, memihash_cont};
use crate::object::s_issparsedir;
use crate::read_cache::*;
use crate::repository::the_repository;
use crate::thread_utils::online_cpus;
use crate::trace::performance_enter;
use crate::trace2;
use std::cell::Cell;
use std::cmp::Ordering;
use std::ops::Range;
use std::thread::{Builder, scope};

/// `struct dir_entry`
struct DirEntry {
    parent: Option<u32>,
    /// The number of entries and used directories right below this one.
    nr: i32,
    name: Box<[u8]>,
}

/// The hashed names of an index.
pub(crate) struct NameHash {
    names: HashMap<CeRef>,
    dirs: HashMap<DirEntry>,
}

/// A directory that a thread has found.
struct LazyDir<'a> {
    /// The number of the parent among the directories of the same thread.
    parent: Option<u32>,
    hash: u32,
    name: &'a [u8],
}

/// What a thread has found out about its share of the index: `struct lazy_entry`
/// for each entry with the numbers of the directories.
#[derive(Default)]
struct LazyEntries<'a> {
    dirs: Vec<LazyDir<'a>>,
    /// The directory and the hash of the name of each entry.
    entries: Vec<(Option<u32>, u32)>,
}

/// Set a minimum number of cache_entries that we will handle per thread and use
/// that to decide how many threads to run (up to the number on the system).
///
/// For guidance setting the lower per-thread bound, see:
///     t/helper/test-lazy-init-name-hash --analyze
const LAZY_THREAD_COST: usize = 2000;

thread_local! {
    static LAZY_TRY_THREADED: Cell<bool> = const { Cell::new(true) };
}

/// Decide if we want to use threads (if available) to load the hash tables.
/// Returns zero when it is not worth it.
fn lookup_lazy_params(nr: usize) -> usize {
    // If we are respecting case, just use the original code to build the
    // "istate->name_hash".  We don't need the complexity here.
    let nr_cpus = online_cpus().max(0) as usize;
    if !LAZY_TRY_THREADED.get() || !the_repository().ignore_case() || nr_cpus < 2 || nr < 2 * LAZY_THREAD_COST {
        return 0;
    }
    nr_cpus.min(nr / LAZY_THREAD_COST)
}

impl<'a> LazyEntries<'a> {
    /// `handle_range_dir()`: the entries from `start` that are in the same
    /// directory, whose name has `len` bytes. Returns their number.
    fn handle_range_dir(
        &mut self,
        names: EntryNames<'a>,
        range: Range<usize>,
        parent: Option<u32>,
        len: usize,
    ) -> usize {
        let prefix = &names.get(range.start)[..len + 1];
        // Hashes go on from the one of the parent directory.
        let (seed, start) = self.seed(parent);
        self.dirs.push(LazyDir { parent, hash: memihash_cont(seed, &prefix[start..len]), name: &prefix[..len] });
        let dir = self.dirs.len() as u32 - 1;

        // Scan forward in the index array for index entries having the same
        // path prefix (that are also in this directory).
        let compare = |k: usize| {
            let name = names.get(k);
            name[..name.len().min(prefix.len())].cmp(prefix)
        };
        let end = if range.len() < 2 {
            range.end
        } else if compare(range.start + 1).is_gt() {
            range.start + 1
        } else if compare(range.end - 1).is_eq() {
            range.end
        } else {
            let (mut begin, mut end) = (range.start, range.end);
            while begin < end {
                let mid = begin + (end - begin) / 2;
                match compare(mid) {
                    Ordering::Equal => begin = mid + 1, // mid has same prefix; look in second part
                    Ordering::Greater => end = mid,     // mid is past group; look in first part
                    Ordering::Less => die!(raw "cache entry out of order"),
                }
            }
            begin
        };

        // Recurse and process what we can of this subset.
        self.handle_range(names, range.start..end, Some(dir), len + 1)
    }

    /// `handle_range_1()`, for entries with the prefix of `len` bytes of the first
    /// one. Returns the number of entries before one that does not have it.
    fn handle_range(&mut self, names: EntryNames<'a>, range: Range<usize>, dir: Option<u32>, len: usize) -> usize {
        let prefix = &names.get(range.start)[..len];
        let (seed, start) = self.seed(dir);
        let mut k = range.start;
        while k < range.end {
            let name = names.get(k);
            let Some(rest) = name.strip_prefix(prefix) else { break };
            if let Some(slash) = rest.iter().position(|&c| c == b'/') {
                k += self.handle_range_dir(names, k..range.end, dir, len + slash);
            } else {
                self.entries.push((dir, memihash_cont(seed, &name[start..])));
                k += 1;
            }
        }
        k - range.start
    }

    /// The hash of a directory and the length of its name.
    fn seed(&self, dir: Option<u32>) -> (u32, usize) {
        dir.map_or((FNV32_BASE, 0), |dir| (self.dirs[dir as usize].hash, self.dirs[dir as usize].name.len()))
    }
}

impl NameHash {
    fn new(nr: usize) -> NameHash {
        NameHash { names: HashMap::new(nr), dirs: HashMap::new(nr) }
    }

    fn find_dir_entry_hash(&self, name: &[u8], hash: u32) -> Option<u32> {
        self.dirs.find(hash, |_, dir| dir.name.strcaseeq(name))
    }

    fn find_dir_entry(&self, name: &[u8]) -> Option<u32> {
        self.find_dir_entry_hash(name, memihash(name))
    }

    fn hash_dir_entry(&mut self, name: &[u8]) -> Option<u32> {
        // Throw each directory component in the hash for quick lookup during a
        // git status. Directory components are stored without their closing
        // slash.  Despite submodules being a directory, they never reach this
        // point, because they are stored in index_state.name_hash (as ordinary
        // cache_entries).
        let name = &name[..name.iter().rposition(|&c| c == b'/')?];
        let hash = memihash(name);
        if let Some(dir) = self.find_dir_entry_hash(name, hash) {
            return Some(dir);
        }
        // not found, create it and add to hash table
        let dir = self.dirs.add(hash, DirEntry { parent: None, nr: 0, name: name.into() });
        // recursively add missing parent directories
        let parent = self.hash_dir_entry(name);
        self.dirs.get_mut(dir).parent = parent;
        Some(dir)
    }

    /// Add reference to the directory entry (and parents if 0).
    fn add_dir_entry(&mut self, name: &[u8]) {
        let mut dir = self.hash_dir_entry(name);
        while let Some(id) = dir {
            let entry = self.dirs.get_mut(id);
            entry.nr += 1;
            if entry.nr != 1 {
                break;
            }
            dir = entry.parent;
        }
    }

    /// Release reference to the directory entry. If 0, remove and continue with
    /// parent directory.
    fn remove_dir_entry(&mut self, name: &[u8]) {
        let mut dir = self.hash_dir_entry(name);
        while let Some(id) = dir {
            let entry = self.dirs.get_mut(id);
            entry.nr -= 1;
            if entry.nr != 0 {
                break;
            }
            dir = entry.parent;
            self.dirs.remove(id);
        }
    }

    fn hash_index_entry(&mut self, ce: &CeRef, ignore_case: bool) {
        if ce.has(CE_HASHED) {
            return;
        }
        ce.set_flags(CE_HASHED);
        if !s_issparsedir(ce.mode()) {
            self.names.add(memihash(ce.name()), ce.clone());
        }
        if ignore_case {
            self.add_dir_entry(ce.name());
        }
    }

    /// `threaded_lazy_init_name_hash()`: the names are hashed by threads. C lets
    /// them share the table of directories, so that the spelling of a directory
    /// that is in the index in several ways depends on their timing. Here the
    /// results are put together in the order of the index, which gives the same
    /// tables as without threads.
    fn threaded_init(&mut self, cache: &[CeRef], nr_threads: usize) {
        let names = EntryNames::new(cache);
        let nr_each = cache.len().div_ceil(nr_threads);
        let parts: Vec<LazyEntries<'_>> = scope(|s| {
            let threads: Vec<_> = (0..cache.len())
                .step_by(nr_each)
                .map(|start| {
                    let range = start..cache.len().min(start + nr_each);
                    Builder::new()
                        .spawn_scoped(s, move || {
                            let mut part = LazyEntries::default();
                            part.entries.reserve_exact(range.len());
                            part.handle_range(names, range, None, 0);
                            part
                        })
                        .unwrap_or_else(|e| die!("unable to create lazy_dir thread: {}", crate::usage::io_strerror(&e)))
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap_or_else(|_| die!("unable to join lazy_dir_thread"))).collect()
        });

        let mut ce = cache.iter();
        for part in parts {
            let mut ids: Vec<u32> = Vec::with_capacity(part.dirs.len());
            for dir in part.dirs {
                let id = self.find_dir_entry_hash(dir.name, dir.hash).unwrap_or_else(|| {
                    let parent = dir.parent.map(|parent| ids[parent as usize]);
                    if let Some(parent) = parent {
                        self.dirs.get_mut(parent).nr += 1;
                    }
                    self.dirs.add(dir.hash, DirEntry { parent, nr: 0, name: dir.name.into() })
                });
                ids.push(id);
            }
            for ((dir, hash_name), ce) in part.entries.into_iter().zip(&mut ce) {
                if let Some(dir) = dir {
                    self.dirs.get_mut(ids[dir as usize]).nr += 1;
                }
                ce.set_flags(CE_HASHED);
                if !s_issparsedir(ce.mode()) {
                    self.names.add(hash_name, ce.clone());
                }
            }
        }
    }
}

fn same_name(ce: &CacheEntry, name: &[u8], icase: bool) -> bool {
    if icase { ce.name().eq_ignore_ascii_case(name) } else { ce.name() == name }
}

impl IndexState {
    /// Returns the number of threads.
    fn lazy_init_name_hash(&self) -> usize {
        if self.name_hash.borrow().is_some() {
            return 0;
        }
        performance_enter();
        trace2::region_enter("index", "name-hash-init", Some(self.repo));
        let nr_threads = lookup_lazy_params(self.nr());
        let mut hash = NameHash::new(self.nr());
        if nr_threads != 0 {
            hash.threaded_init(&self.entries(), nr_threads);
        } else {
            let ignore_case = the_repository().ignore_case();
            for ce in self.entries().iter() {
                hash.hash_index_entry(ce, ignore_case);
            }
        }
        *self.name_hash.borrow_mut() = Some(hash);
        trace2::region_leave("index", "name-hash-init", Some(self.repo));
        trace_performance_leave!("initialize name hash");
        nr_threads
    }

    /// A test routine for t/helper/ sources.
    ///
    /// Returns the number of threads used or 0 when the non-threaded code path
    /// was used.
    ///
    /// Requesting threading WILL NOT override guards in lookup_lazy_params().
    pub fn test_lazy_init_name_hash(&self, try_threaded: bool) -> usize {
        LAZY_TRY_THREADED.set(try_threaded);
        self.lazy_init_name_hash()
    }

    /// For t/helper/ as well: calls `dir` with the hash, the number of users and
    /// the name of each directory, and `name` with the hash and each entry.
    pub fn dump_name_hash(&self, mut dir: impl FnMut(u32, i32, &[u8]), mut name: impl FnMut(u32, &CacheEntry)) {
        if let Some(hash) = &*self.name_hash.borrow() {
            hash.dirs.iter().for_each(|(h, d)| dir(h, d.nr, &d.name));
            hash.names.iter().for_each(|(h, ce)| name(h, ce));
        }
    }

    pub(crate) fn add_name_hash(&self, ce: &CeRef) {
        if let Some(hash) = &mut *self.name_hash.borrow_mut() {
            hash.hash_index_entry(ce, the_repository().ignore_case());
        }
    }

    pub(crate) fn remove_name_hash(&self, ce: &CeRef) {
        let mut hash = self.name_hash.borrow_mut();
        let Some(hash) = hash.as_mut().filter(|_| ce.has(CE_HASHED)) else { return };
        ce.clear_flags(CE_HASHED);
        if let Some(id) = hash.names.find(memihash(ce.name()), |_, item| item.is(ce)) {
            hash.names.remove(id);
        }
        if the_repository().ignore_case() {
            hash.remove_dir_entry(ce.name());
        }
    }

    /// `free_name_hash()`
    pub fn free_name_hash(&self) {
        *self.name_hash.borrow_mut() = None;
    }

    /// `index_dir_find()`: the spelling in the index of a directory, if there is
    /// anything in it. The name must not end in a slash.
    pub fn dir_find(&self, name: &[u8]) -> Option<Vec<u8>> {
        self.lazy_init_name_hash();
        self.expand_to_path(name, false);
        let hash = self.name_hash.borrow();
        let hash = hash.as_ref()?;
        let dir = hash.dirs.get(hash.find_dir_entry(name)?);
        (dir.nr != 0).then(|| dir.name.to_vec())
    }

    /// `adjust_dirname_case()`: gives the directories in `name` the spelling that
    /// they have in the index.
    pub fn adjust_dirname_case(&self, name: &mut [u8]) {
        self.lazy_init_name_hash();
        self.expand_to_path(name, false);
        let hash = self.name_hash.borrow();
        let Some(hash) = &*hash else { return };
        let mut start = 0;
        for i in 0..name.len() {
            if name[i] == b'/'
                && let Some(dir) = hash.find_dir_entry(&name[..i])
            {
                name[start..i].copy_from_slice(&hash.dirs.get(dir).name[start..]);
                start = i + 1;
            }
        }
    }

    /// `index_file_exists()`
    pub fn file_exists(&self, name: &[u8], icase: bool) -> Option<CeRef> {
        self.lazy_init_name_hash();
        self.expand_to_path(name, icase);
        let hash = self.name_hash.borrow();
        let names = &hash.as_ref()?.names;
        names.find(memihash(name), |_, ce| same_name(ce, name, icase)).map(|id| names.get(id).clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HashAlgo;

    fn entries(names: &[String]) -> Vec<CeRef> {
        let pool = CePool::new();
        names.iter().map(|name| pool.alloc(HashAlgo::Sha1.null_oid(), b"", name.as_bytes())).collect()
    }

    fn dirs(hash: &NameHash) -> Vec<(String, i32)> {
        let mut all: Vec<_> = hash.dirs.iter().map(|(_, d)| (crate::usage::b(&d.name).to_string(), d.nr)).collect();
        all.sort();
        all
    }

    #[test]
    fn threads_give_the_same_tables() {
        let mut names: Vec<String> = Vec::new();
        for i in 0..300 {
            names.push(format!("D{}/sub/f{i}", i % 7));
            names.push(format!("d{}/Sub/deep/er/f{i}", i % 7));
            names.push(format!("d{}-x/f{i}", i % 7));
            names.push(format!("f{i}"));
        }
        names.sort();
        let (a, b) = (entries(&names), entries(&names));
        let (mut plain, mut threaded) = (NameHash::new(a.len()), NameHash::new(b.len()));
        for ce in &a {
            plain.hash_index_entry(ce, true);
        }
        threaded.threaded_init(&b, 5);
        assert_eq!(dirs(&plain), dirs(&threaded));
        for name in &names {
            let find = |hash: &NameHash| {
                let hashed = memihash(name.to_uppercase().as_bytes());
                hash.names
                    .find(hashed, |_, ce| same_name(ce, name.as_bytes(), true))
                    .map(|id| crate::usage::b(hash.names.get(id).name()).to_string())
            };
            assert!(find(&plain).is_some());
            assert_eq!(find(&plain), find(&threaded));
        }
        for ce in &a {
            let id = plain.names.find(memihash(ce.name()), |_, item| item.is(ce)).expect("added");
            plain.names.remove(id);
            plain.remove_dir_entry(ce.name());
        }
        assert_eq!((plain.names.len(), plain.dirs.len()), (0, 0));
    }

    #[test]
    fn last_added_is_found_first() {
        let names = ["File".to_owned(), "FILE".to_owned(), "file".to_owned()];
        let all = entries(&names);
        let mut hash = NameHash::new(0);
        for ce in &all {
            hash.hash_index_entry(ce, false);
        }
        let find = |name: &str, icase| {
            let id = hash.names.find(memihash(b"file"), |_, ce| same_name(ce, name.as_bytes(), icase));
            id.map(|id| crate::usage::b(hash.names.get(id).name()).to_string())
        };
        assert_eq!(find("fiLe", true).as_deref(), Some("file"));
        assert_eq!(find("FILE", false).as_deref(), Some("FILE"));
        assert_eq!(find("fiLe", false), None);
    }
}
