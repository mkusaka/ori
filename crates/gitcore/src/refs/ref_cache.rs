//! In-memory cache of loose references. Ported from refs/ref-cache.c.
//!
//! Directories are reference counted, so that an iterator may outlive the
//! cache it was started on.

use super::Reference;
use super::iterator::{IterStatus, REF_ITERATOR_SEEK_SET_PREFIX, RefIterator};
use crate::hash::ObjectId;
use crate::usage::b;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A level in the hierarchy of references. Loose references are read lazily,
/// one directory at a time. Entries are appended unsorted, and sorted only when
/// required.
///
/// Names of directories end with a slash, except for the top level. So the
/// depth-first traversal of sorted directories yields references in order, and
/// an empty directory does not block the creation of a reference.
pub(crate) struct RefDir {
    name: Vec<u8>,
    incomplete: Cell<bool>,
    /// Entries before this index are sorted by name.
    sorted: Cell<usize>,
    entries: RefCell<Vec<RefEntry>>,
}

struct RefValue {
    name: Vec<u8>,
    /// What the reference resolves to; null if it is broken.
    oid: ObjectId,
    referent: Option<Vec<u8>>,
    flags: u32,
}

#[derive(Clone)]
enum RefEntry {
    Ref(Rc<RefValue>),
    Dir(Rc<RefDir>),
}

impl RefEntry {
    fn name(&self) -> &[u8] {
        match self {
            RefEntry::Ref(r) => &r.name,
            RefEntry::Dir(d) => &d.name,
        }
    }
}

/// Loads the entries of the directory with the given name, which includes a
/// trailing slash.
pub(crate) type FillRefDirFn = dyn Fn(&RefDir, &[u8]);

pub(crate) struct RefCache {
    root: Rc<RefDir>,
    fill_ref_dir: Option<Box<FillRefDirFn>>,
}

/// Compares the first `len` bytes of two names like `strncmp()`.
fn strncmp(a: &[u8], b: &[u8], len: usize) -> std::cmp::Ordering {
    a[..a.len().min(len)].cmp(&b[..b.len().min(len)])
}

impl RefDir {
    pub(crate) fn new(dirname: &[u8]) -> Rc<RefDir> {
        Rc::new(RefDir {
            name: dirname.to_vec(),
            incomplete: Cell::new(true),
            sorted: Cell::new(0),
            entries: RefCell::default(),
        })
    }

    /// For caches that are filled eagerly.
    pub(crate) fn set_complete(&self) {
        self.incomplete.set(false);
    }

    fn add_entry(&self, entry: RefEntry) {
        let mut entries = self.entries.borrow_mut();
        entries.push(entry);
        // Optimize for the case that entries are added in order.
        let nr = entries.len();
        if nr == 1 || (nr == self.sorted.get() + 1 && entries[nr - 2].name() < entries[nr - 1].name()) {
            self.sorted.set(nr);
        }
    }

    pub(crate) fn add_dir(&self, dirname: &[u8]) {
        self.add_entry(RefEntry::Dir(RefDir::new(dirname)));
    }

    pub(crate) fn add_ref(&self, refname: &[u8], referent: Option<&[u8]>, oid: &ObjectId, flags: u32) {
        self.add_entry(RefEntry::Ref(Rc::new(RefValue {
            name: refname.to_vec(),
            oid: *oid,
            referent: referent.map(<[u8]>::to_vec),
            flags,
        })));
    }

    fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    fn entry(&self, idx: usize) -> RefEntry {
        self.entries.borrow()[idx].clone()
    }

    fn sort(&self) {
        let mut entries = self.entries.borrow_mut();
        if self.sorted.get() == entries.len() {
            return;
        }
        entries.sort_by(|a, b| a.name().cmp(b.name()));
        entries.dedup_by(|entry, last| is_dup_ref(last, entry));
        self.sorted.set(entries.len());
    }

    /// The position of the entry with the given name.
    fn search(&self, refname: &[u8]) -> Option<usize> {
        self.sort();
        self.entries.borrow().binary_search_by(|e| e.name().cmp(refname)).ok()
    }

    /// `search_ref_dir()`: whether the directory itself has such an entry.
    pub(crate) fn contains(&self, refname: &[u8]) -> bool {
        self.search(refname).is_some()
    }
}

/// Warns if both have the same name and value; dies if only the names agree.
fn is_dup_ref(ref1: &RefEntry, ref2: &RefEntry) -> bool {
    if ref1.name() != ref2.name() {
        return false;
    }
    let name = b(ref1.name());
    let (RefEntry::Ref(v1), RefEntry::Ref(v2)) = (ref1, ref2) else {
        // This is impossible by construction.
        die!("Reference directory conflict: {}", name)
    };
    if v1.oid != v2.oid {
        die!("Duplicated ref, and SHA1s don't match: {}", name);
    }
    warning!("Duplicated ref: {}", name);
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrefixState {
    /// All references within the directory would match the prefix.
    Contains,
    /// Some, but not all, might match.
    Within,
    Excludes,
}

fn overlaps_prefix(dirname: &[u8], prefix: &[u8]) -> PrefixState {
    if dirname.starts_with(prefix) {
        PrefixState::Contains
    } else if prefix.starts_with(dirname) {
        PrefixState::Within
    } else {
        PrefixState::Excludes
    }
}

impl RefCache {
    /// `create_ref_cache()`: the top level starts out incomplete.
    pub(crate) fn new(fill_ref_dir: Option<Box<FillRefDirFn>>) -> Rc<RefCache> {
        Rc::new(RefCache { root: RefDir::new(b""), fill_ref_dir })
    }

    /// The top level, without filling it.
    pub(crate) fn root(&self) -> &Rc<RefDir> {
        &self.root
    }

    /// `get_ref_dir()`: fills the directory if necessary.
    pub(crate) fn complete<'a>(&self, dir: &'a Rc<RefDir>) -> &'a Rc<RefDir> {
        if dir.incomplete.get() {
            let Some(fill) = &self.fill_ref_dir else { BUG!("incomplete ref_store without fill_ref_dir function") };
            fill(dir, &dir.name);
            dir.incomplete.set(false);
        }
        dir
    }

    /// The directory that should hold `refname`, or that is `refname` if it
    /// ends in a slash.
    fn find_containing_dir(&self, refname: &[u8]) -> Option<Rc<RefDir>> {
        let mut dir = self.complete(&self.root).clone();
        for (i, _) in refname.iter().enumerate().filter(|(_, c)| **c == b'/') {
            let RefEntry::Dir(subdir) = dir.entry(dir.search(&refname[..=i])?) else { return None };
            self.complete(&subdir);
            dir = subdir;
        }
        Some(dir)
    }

    /// Loads all references that could possibly match `prefix`.
    fn prime_ref_dir(&self, dir: &RefDir, prefix: Option<&[u8]>) {
        for i in 0..dir.len() {
            let RefEntry::Dir(sub) = dir.entry(i) else { continue };
            let prefix = match prefix.map_or(PrefixState::Contains, |p| overlaps_prefix(&sub.name, p)) {
                // From here down we don't have to check the prefix anymore.
                PrefixState::Contains => None,
                PrefixState::Within => prefix,
                PrefixState::Excludes => continue,
            };
            self.prime_ref_dir(self.complete(&sub), prefix);
        }
    }
}

struct Level {
    dir: Rc<RefDir>,
    prefix_state: PrefixState,
    /// The index of the next entry.
    next: usize,
}

struct CacheRefIterator {
    cache: Rc<RefCache>,
    prefix: Vec<u8>,
    levels: Vec<Level>,
    prime_dir: bool,
    current: Option<Rc<RefValue>>,
}

impl CacheRefIterator {
    fn set_prefix(&mut self, prefix: &[u8]) {
        self.levels.clear();
        let Some(dir) = self.cache.find_containing_dir(prefix) else { return };
        if self.prime_dir {
            self.cache.prime_ref_dir(&dir, Some(prefix));
        }
        self.prefix = prefix.to_vec();
        let prefix_state = if prefix.is_empty() { PrefixState::Contains } else { PrefixState::Within };
        self.levels.push(Level { dir, prefix_state, next: 0 });
    }

    /// Breaks the path down and indexes each level as needed.
    fn seek_to(&mut self, refname: &[u8]) {
        let mut dir = self.cache.complete(&self.cache.root).clone();
        if self.prime_dir {
            self.cache.prime_ref_dir(&dir, Some(refname));
        }
        self.prefix.clear();
        self.levels.clear();
        let mut pos = 0;
        loop {
            dir.sort();
            let nr = dir.len();
            let level = Level { dir: dir.clone(), prefix_state: PrefixState::Contains, next: 0 };
            self.levels.push(level);
            if nr == 0 {
                return;
            }
            let slash = refname[pos..].iter().position(|&c| c == b'/').map(|i| pos + i);
            let len = slash.unwrap_or(refname.len());
            let cmp = |i: usize| strncmp(refname, dir.entries.borrow()[i].name(), len);
            // Do not overflow the index.
            let idx = (0..nr).find(|&i| cmp(i).is_le()).unwrap_or(nr - 1);
            let level = self.levels.last_mut().expect("just added");
            match dir.entry(idx) {
                RefEntry::Dir(sub) => {
                    level.next = idx + 1;
                    dir = self.cache.complete(&sub).clone();
                    let Some(slash) = slash.filter(|_| dir.len() > 0) else {
                        self.levels.push(Level { dir, prefix_state: PrefixState::Contains, next: 0 });
                        return;
                    };
                    pos = slash + 1;
                }
                RefEntry::Ref(_) => {
                    // While the seek path may not be exhausted, our match is
                    // exhausted at a leaf. Only step over it if it is smaller.
                    level.next = if cmp(idx).is_le() && slash.is_none() { idx } else { idx + 1 };
                    return;
                }
            }
        }
    }
}

impl RefIterator for CacheRefIterator {
    fn advance(&mut self) -> IterStatus {
        while let Some(level) = self.levels.last_mut() {
            if level.next == 0 {
                level.dir.sort();
            }
            if level.next >= level.dir.len() {
                self.levels.pop();
                continue;
            }
            let entry = level.dir.entry(level.next);
            level.next += 1;
            let mut state = level.prefix_state;
            if state == PrefixState::Within {
                state = overlaps_prefix(entry.name(), &self.prefix);
                if state == PrefixState::Excludes || (state == PrefixState::Within && matches!(entry, RefEntry::Ref(_)))
                {
                    continue;
                }
            }
            match entry {
                RefEntry::Dir(dir) => {
                    self.cache.complete(&dir);
                    self.levels.push(Level { dir, prefix_state: state, next: 0 });
                }
                RefEntry::Ref(r) => {
                    self.current = Some(r);
                    return IterStatus::Ok;
                }
            }
        }
        IterStatus::Done
    }

    fn seek(&mut self, refname: &[u8], flags: u32) -> bool {
        if flags & REF_ITERATOR_SEEK_SET_PREFIX != 0 {
            self.set_prefix(refname);
        } else if !refname.is_empty() {
            self.seek_to(refname);
        }
        true
    }

    fn current(&self) -> Reference<'_> {
        let r = self.current.as_ref().unwrap_or_else(|| BUG!("cache iterator has not been advanced"));
        Reference { name: &r.name, target: r.referent.as_deref(), oid: r.oid, peeled_oid: None, flags: r.flags }
    }
}

/// Iterates over the references that start with `prefix`. With `prime_dir`,
/// incomplete directories are filled before the iteration begins.
pub(crate) fn cache_ref_iterator_begin(cache: &Rc<RefCache>, prefix: &[u8], prime_dir: bool) -> Box<dyn RefIterator> {
    let mut iter =
        CacheRefIterator { cache: cache.clone(), prefix: Vec::new(), levels: Vec::new(), prime_dir, current: None };
    iter.set_prefix(prefix);
    Box::new(iter)
}
